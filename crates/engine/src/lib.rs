use ahlan_backend_cpu::CpuRasterBackend;
use ahlan_map_core::camera::TILE_SIZE;
use ahlan_map_core::{
    probe_capabilities, AdaptiveSelector, BackendKind, ExecutionStrategy, FrameMetricsSnapshot,
    FrameProfiler, HardwareCapabilities, HysteresisConfig, MapCamera, PinDrawCmd, PolygonDrawCmd,
    RenderBackend, RenderError, SceneFrame, ThermalState, TileCoord, TileDrawCmd,
};
use ahlan_tile_pipeline::{PipelineStats, TilePipeline, TileProviderConfig};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressure {
    Normal,
    Moderate,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EngineEvent {
    Initialized {
        backend: BackendKind,
        strategy: ExecutionStrategy,
    },
    Migrated {
        from: BackendKind,
        to: BackendKind,
        reason: String,
    },
    CacheBudgetAdjusted {
        new_max_bytes: usize,
        evicted_count: usize,
    },
    ThermalUpdated {
        state: ThermalState,
    },
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub width: u32,
    pub height: u32,
    pub camera: MapCamera,
    pub tile_config: TileProviderConfig,
    pub hysteresis: HysteresisConfig,
    /// Number of frames per adaptive observation window.
    pub observation_window_frames: u64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            camera: MapCamera::default(),
            tile_config: TileProviderConfig::default(),
            hysteresis: HysteresisConfig::default(),
            observation_window_frames: 60,
        }
    }
}

pub type BackendFactory = Box<dyn FnMut(BackendKind) -> Result<Box<dyn RenderBackend>, RenderError>>;

/// Adaptive OSM map engine orchestrating hardware capabilities, tile pipeline,
/// frame-time profiler, hysteresis backend selector, and explicit fallback migration.
pub struct AdaptiveMapEngine {
    pub capabilities: HardwareCapabilities,
    pub camera: MapCamera,
    selector: AdaptiveSelector,
    profiler: FrameProfiler,
    pipeline: TilePipeline,
    backend: Box<dyn RenderBackend>,
    backend_factory: BackendFactory,
    fallback_order: Vec<BackendKind>,
    active_index: usize,
    base_cache_bytes: usize,
    width: u32,
    height: u32,
    frames_in_window: u64,
    observation_window_frames: u64,
    thermal_state: ThermalState,
    events: Vec<EngineEvent>,
}

impl AdaptiveMapEngine {
    pub fn new(mut config: EngineConfig, mut factory: BackendFactory) -> Result<Self, RenderError> {
        let capabilities = probe_capabilities();
        let selection = AdaptiveSelector::select_initial(&capabilities);
        let base_cache_bytes = config
            .tile_config
            .max_memory_bytes
            .min(capabilities.recommended_tile_cache_bytes as usize)
            .max(16 * 1024 * 1024);
        config.tile_config.max_memory_bytes = base_cache_bytes;
        config.tile_config.worker_threads = config
            .tile_config
            .worker_threads
            .min(capabilities.recommended_decode_threads)
            .max(1);

        let mut fallback_order = selection.fallback_order;
        if !fallback_order.contains(&BackendKind::Cpu) {
            fallback_order.push(BackendKind::Cpu);
        }

        let (active_index, backend) =
            Self::init_first_available(&fallback_order, 0, config.width, config.height, &mut factory)?;

        let events = vec![EngineEvent::Initialized {
            backend: backend.kind(),
            strategy: backend.strategy(),
        }];

        Ok(Self {
            thermal_state: capabilities.thermal_state,
            capabilities,
            camera: config.camera,
            selector: AdaptiveSelector::new(config.hysteresis),
            profiler: FrameProfiler::default(),
            pipeline: TilePipeline::new(config.tile_config),
            backend,
            backend_factory: factory,
            fallback_order,
            active_index,
            base_cache_bytes,
            width: config.width.max(1),
            height: config.height.max(1),
            frames_in_window: 0,
            observation_window_frames: config.observation_window_frames.max(10),
            events,
        })
    }

    /// Convenience constructor using the pure-Rust CPU raster backend (always succeeds).
    pub fn new_cpu_only(config: EngineConfig) -> Result<Self, RenderError> {
        Self::new(
            config,
            Box::new(|kind| match kind {
                BackendKind::Cpu => Ok(Box::new(CpuRasterBackend::new())),
                _ => Err(RenderError::Unavailable("CPU-only engine factory")),
            }),
        )
    }

    fn init_first_available(
        order: &[BackendKind],
        start_idx: usize,
        width: u32,
        height: u32,
        factory: &mut BackendFactory,
    ) -> Result<(usize, Box<dyn RenderBackend>), RenderError> {
        for (offset, &kind) in order[start_idx..].iter().enumerate() {
            if let Ok(mut candidate) = factory(kind) {
                if candidate.initialize(width, height).is_ok() {
                    return Ok((start_idx + offset, candidate));
                }
            }
        }
        // Guaranteed ultimate fallback: CPU raster
        let mut cpu = Box::new(CpuRasterBackend::new());
        cpu.initialize(width, height)?;
        Ok((order.len().saturating_sub(1), cpu))
    }

    pub fn active_backend(&self) -> BackendKind {
        self.backend.kind()
    }

    pub fn active_strategy(&self) -> ExecutionStrategy {
        self.backend.strategy()
    }

    pub fn drain_events(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn frame_metrics(&mut self) -> FrameMetricsSnapshot {
        self.profiler.snapshot()
    }

    pub fn pipeline_stats(&self) -> PipelineStats {
        self.pipeline.stats()
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        self.width = width.max(1);
        self.height = height.max(1);
        if let Err(err) = self.backend.resize(self.width, self.height) {
            self.migrate_to_next_fallback(&format!("resize error: {err}"))?;
        }
        Ok(())
    }

    pub fn apply_memory_pressure(&mut self, level: MemoryPressure) {
        let target = match level {
            MemoryPressure::Normal => self.base_cache_bytes,
            MemoryPressure::Moderate => (self.base_cache_bytes / 2).max(8 * 1024 * 1024),
            MemoryPressure::Critical => (self.base_cache_bytes / 4).max(4 * 1024 * 1024),
        };
        let evicted = self.pipeline.set_memory_budget(target);
        for key in &evicted {
            self.backend.evict_tile(*key);
        }
        self.events.push(EngineEvent::CacheBudgetAdjusted {
            new_max_bytes: target,
            evicted_count: evicted.len(),
        });
    }

    pub fn apply_thermal_state(&mut self, state: ThermalState) {
        if state != self.thermal_state {
            self.thermal_state = state;
            self.events.push(EngineEvent::ThermalUpdated { state });
        }
    }

    fn migrate_to_next_fallback(&mut self, reason: &str) -> Result<(), RenderError> {
        let from = self.backend.kind();
        let next_start = self.active_index + 1;
        if next_start >= self.fallback_order.len() {
            return Err(RenderError::Unavailable("no remaining fallback backend"));
        }
        self.backend.shutdown();
        let (new_idx, new_backend) = Self::init_first_available(
            &self.fallback_order,
            next_start,
            self.width,
            self.height,
            &mut self.backend_factory,
        )?;
        let to = new_backend.kind();
        self.active_index = new_idx;
        self.backend = new_backend;
        self.events.push(EngineEvent::Migrated {
            from,
            to,
            reason: reason.to_string(),
        });
        Ok(())
    }

    /// Executes a single non-blocking engine tick:
    /// 1. Drains finished tiles from background workers and uploads/evicts them on backend.
    /// 2. Requests visible OSM tiles for current camera.
    /// 3. Builds `SceneFrame` with parent-tile fallback geometry where needed.
    /// 4. Renders frame, records timing into `FrameProfiler`, and runs hysteresis check.
    pub fn tick_frame(
        &mut self,
        polygons: Vec<PolygonDrawCmd>,
        pins: Vec<PinDrawCmd>,
    ) -> Result<FrameMetricsSnapshot, RenderError> {
        let frame_start = Instant::now();

        let (ready, evicted) = self.pipeline.drain_completed();
        for key in evicted {
            self.backend.evict_tile(key);
        }
        for tile in ready {
            if let Err(err) = self
                .backend
                .upload_tile(tile.key, tile.width, tile.height, &tile.rgba)
            {
                let _ = self.migrate_to_next_fallback(&format!("upload failed: {err}"));
                let _ = self
                    .backend
                    .upload_tile(tile.key, tile.width, tile.height, &tile.rgba);
            }
        }

        let range = self.camera.visible_tiles(self.width as f64, self.height as f64);
        let max_tile = 1i32 << range.z;
        let world_px = TILE_SIZE * f64::from(max_tile);
        let scale = 2.0f64.powf(self.camera.zoom - f64::from(range.z));
        let draw_tile_px = TILE_SIZE * scale;
        let cx = MapCamera::lng_to_norm_x(self.camera.center_lng) * world_px * scale;
        let cy = MapCamera::lat_to_norm_y(self.camera.center_lat) * world_px * scale;
        let half_w = self.width as f64 * 0.5;
        let half_h = self.height as f64 * 0.5;

        let mut tile_cmds = Vec::new();
        for ty in range.min_y..=range.max_y {
            for tx in range.min_x..=range.max_x {
                let wx = MapCamera::wrap_tile_x(tx, range.z);
                let coord = TileCoord {
                    z: range.z,
                    x: wx,
                    y: ty as u32,
                };
                if let Some(tile) = self.pipeline.request_tile(coord) {
                    tile_cmds.push(TileDrawCmd {
                        tile_key: tile.key,
                        x: (f64::from(tx) * draw_tile_px - cx + half_w) as f32,
                        y: (f64::from(ty) * draw_tile_px - cy + half_h) as f32,
                        w: (draw_tile_px + 1.0) as f32,
                        h: (draw_tile_px + 1.0) as f32,
                    });
                }
            }
        }

        let scene = SceneFrame {
            width: self.width,
            height: self.height,
            clear_rgba: [229, 237, 245, 255],
            tiles: tile_cmds,
            polygons,
            pins,
        };

        if let Err(err) = self
            .backend
            .submit_scene(&scene)
            .and_then(|_| self.backend.render_frame())
        {
            self.migrate_to_next_fallback(&format!("runtime render error: {err}"))?;
            self.backend.submit_scene(&scene)?;
            self.backend.render_frame()?;
        }

        let frame_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
        self.profiler.record_frame_ms(frame_ms);
        self.frames_in_window += 1;

        let snapshot = self.profiler.snapshot();
        if self.frames_in_window >= self.observation_window_frames {
            let frames = self.frames_in_window;
            self.frames_in_window = 0;
            if self.selector.should_migrate(snapshot.p95_frame_ms, frames) {
                let _ = self.migrate_to_next_fallback(&format!(
                    "sustained P95 {:.2}ms exceeded budget",
                    snapshot.p95_frame_ms
                ));
            }
        }

        Ok(snapshot)
    }

    pub fn shutdown(&mut self) {
        self.backend.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingGpuBackend {
        kind: BackendKind,
        fail_on_frame: u32,
        frames: u32,
    }

    impl RenderBackend for FailingGpuBackend {
        fn kind(&self) -> BackendKind {
            self.kind
        }
        fn strategy(&self) -> ExecutionStrategy {
            ExecutionStrategy::Hybrid
        }
        fn initialize(&mut self, _w: u32, _h: u32) -> Result<(), RenderError> {
            Ok(())
        }
        fn resize(&mut self, _w: u32, _h: u32) -> Result<(), RenderError> {
            Ok(())
        }
        fn upload_tile(&mut self, _k: u64, _w: u32, _h: u32, _rgba: &[u8]) -> Result<(), RenderError> {
            Ok(())
        }
        fn evict_tile(&mut self, _k: u64) {}
        fn submit_scene(&mut self, _scene: &SceneFrame) -> Result<(), RenderError> {
            Ok(())
        }
        fn render_frame(&mut self) -> Result<(), RenderError> {
            self.frames += 1;
            if self.frames >= self.fail_on_frame {
                Err(RenderError::DeviceLost("simulated GPU context loss".into()))
            } else {
                Ok(())
            }
        }
        fn shutdown(&mut self) {}
    }

    #[test]
    fn migrates_gracefully_on_device_lost() {
        let mut cfg = EngineConfig {
            width: 320,
            height: 240,
            ..EngineConfig::default()
        };
        cfg.tile_config.allow_network = false;

        let mut engine = AdaptiveMapEngine::new(
            cfg,
            Box::new(|kind| match kind {
                BackendKind::OpenGl | BackendKind::OpenGlEs => Ok(Box::new(FailingGpuBackend {
                    kind,
                    fail_on_frame: 2,
                    frames: 0,
                })),
                BackendKind::Cpu => Ok(Box::new(CpuRasterBackend::new())),
                BackendKind::Vulkan => Err(RenderError::Unavailable("not under test")),
            }),
        )
        .expect("engine init");

        // Frame 1 succeeds on primary backend
        engine.tick_frame(vec![], vec![]).expect("frame 1");
        let first_kind = engine.active_backend();
        assert_ne!(first_kind, BackendKind::Cpu);

        // Frame 2 triggers DeviceLost and migrates cleanly without crashing
        engine.tick_frame(vec![], vec![]).expect("frame 2 fallback");
        let events = engine.drain_events();
        assert!(events.iter().any(|e| matches!(e, EngineEvent::Migrated { .. })));

        engine.shutdown();
    }

    #[test]
    fn memory_pressure_adjusts_cache_budget() {
        let mut cfg = EngineConfig::default();
        cfg.tile_config.allow_network = false;
        let mut engine = AdaptiveMapEngine::new_cpu_only(cfg).expect("init");
        let initial = engine.pipeline_stats().cache.max_bytes;

        engine.apply_memory_pressure(MemoryPressure::Moderate);
        let moderate = engine.pipeline_stats().cache.max_bytes;
        assert!(moderate < initial);

        engine.apply_memory_pressure(MemoryPressure::Critical);
        let critical = engine.pipeline_stats().cache.max_bytes;
        assert!(critical < moderate);

        engine.apply_memory_pressure(MemoryPressure::Normal);
        assert_eq!(engine.pipeline_stats().cache.max_bytes, initial);
    }

    #[test]
    fn cpu_engine_ticks_frames_and_records_profiler() {
        let mut cfg = EngineConfig {
            width: 320,
            height: 240,
            ..EngineConfig::default()
        };
        cfg.tile_config.allow_network = false;
        let mut engine = AdaptiveMapEngine::new_cpu_only(cfg).expect("init");

        for _ in 0..5 {
            engine.tick_frame(vec![], vec![]).expect("tick");
        }
        let metrics = engine.frame_metrics();
        assert_eq!(metrics.sample_count, 5);
        assert!(metrics.avg_frame_ms >= 0.0);
        engine.shutdown();
    }
}
