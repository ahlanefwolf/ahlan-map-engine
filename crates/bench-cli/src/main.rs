use ahlan_backend_cpu::CpuRasterBackend;
use ahlan_backend_vulkan::probe_vulkan_devices;
use ahlan_map_core::{
    probe_capabilities, FrameMetricsSnapshot, FrameProfiler, PinDrawCmd, PolygonDrawCmd,
    RenderBackend, SceneFrame, TileDrawCmd,
};
use ahlan_map_engine::{AdaptiveMapEngine, EngineConfig, MemoryPressure};
use serde::Serialize;
use std::time::Instant;

#[derive(Serialize)]
struct ScenarioResult {
    name: &'static str,
    backend: &'static str,
    viewport: String,
    frames: usize,
    init_ms: f64,
    notes: &'static str,
    metrics: FrameMetricsSnapshot,
}

#[derive(Serialize)]
struct BenchmarkReport {
    os_name: String,
    cpu_arch: String,
    logical_cores: usize,
    total_ram_bytes: Option<u64>,
    vulkan_selected_device: Option<String>,
    scenarios: Vec<ScenarioResult>,
}

fn synthetic_tile(seed: u64) -> Vec<u8> {
    let mut rgba = vec![0u8; 256 * 256 * 4];
    let r = 195u8.wrapping_add(((seed * 13) % 45) as u8);
    let g = 212u8.wrapping_add(((seed * 7) % 35) as u8);
    let b = 228u8.wrapping_add(((seed * 5) % 25) as u8);
    for px in rgba.chunks_exact_mut(4) {
        px[0] = r;
        px[1] = g;
        px[2] = b;
        px[3] = 255;
    }
    rgba
}

fn build_scene(w: u32, h: u32, tile_count: usize, poly_count: usize, pin_count: usize) -> SceneFrame {
    let cols = ((tile_count as f32).sqrt().ceil() as usize).max(1);
    let tiles = (0..tile_count)
        .map(|i| TileDrawCmd {
            tile_key: i as u64,
            x: ((i % cols) as f32) * 256.0 - 80.0,
            y: ((i / cols) as f32) * 256.0 - 60.0,
            w: 256.0,
            h: 256.0,
        })
        .collect();
    let polygons = (0..poly_count)
        .map(|i| {
            let ox = 40.0 + ((i % 5) as f32) * 210.0;
            let oy = 50.0 + ((i / 5) as f32) * 180.0;
            PolygonDrawCmd {
                shape_id: i as u64 + 1,
                points: vec![
                    [ox, oy],
                    [ox + 150.0, oy + 15.0],
                    [ox + 170.0, oy + 130.0],
                    [ox + 35.0, oy + 145.0],
                    [ox - 15.0, oy + 75.0],
                ],
                fill_rgba: [183, 17, 24, 58],
                stroke_rgba: [183, 17, 24, 220],
                stroke_width: 1.8,
            }
        })
        .collect();
    let pins = (0..pin_count)
        .map(|i| PinDrawCmd {
            x: 60.0 + ((i * 53) % (w.saturating_sub(120).max(1) as usize)) as f32,
            y: 80.0 + ((i * 97) % (h.saturating_sub(120).max(1) as usize)) as f32,
            radius: if i == 0 { 19.0 } else { 15.5 },
            color_rgba: [183, 17, 24, 255],
            active: i == 0,
        })
        .collect();
    SceneFrame {
        width: w,
        height: h,
        clear_rgba: [229, 237, 245, 255],
        tiles,
        polygons,
        pins,
    }
}

fn setup_cpu(w: u32, h: u32, tile_count: usize) -> (CpuRasterBackend, f64) {
    let t0 = Instant::now();
    let mut backend = CpuRasterBackend::new();
    backend.initialize(w, h).expect("init cpu");
    for i in 0..tile_count {
        let bytes = synthetic_tile(i as u64);
        backend.upload_tile(i as u64, 256, 256, &bytes).expect("upload");
    }
    let init_ms = t0.elapsed().as_secs_f64() * 1000.0;
    (backend, init_ms)
}

fn run_cpu_scenario(
    name: &'static str,
    w: u32,
    h: u32,
    tile_count: usize,
    poly_count: usize,
    pin_count: usize,
    frames: usize,
    notes: &'static str,
    mut update: impl FnMut(&mut SceneFrame, usize),
) -> ScenarioResult {
    let (mut backend, init_ms) = setup_cpu(w, h, tile_count);
    let mut scene = build_scene(w, h, tile_count, poly_count, pin_count);
    let mut profiler = FrameProfiler::with_capacity(frames.max(16));

    for f in 0..frames {
        update(&mut scene, f);
        let t = Instant::now();
        backend.submit_scene(&scene).expect("submit");
        backend.render_frame().expect("render");
        profiler.record_frame_ms(t.elapsed().as_secs_f64() * 1000.0);
    }
    backend.shutdown();

    ScenarioResult {
        name,
        backend: "cpu_tiny_skia",
        viewport: format!("{w}x{h}"),
        frames,
        init_ms,
        notes,
        metrics: profiler.snapshot(),
    }
}

fn main() {
    let caps = probe_capabilities();
    let vk = probe_vulkan_devices();
    let vulkan_selected_device = vk
        .selected_device_index
        .and_then(|idx| vk.devices.get(idx))
        .map(|d| format!("{} ({}, API {})", d.device_name, d.device_type, d.api_version));

    let mut scenarios = Vec::new();

    // 1. Initial map loading
    scenarios.push(run_cpu_scenario(
        "initial_map_loading",
        1280,
        720,
        40,
        5,
        20,
        10,
        "Measured init + upload 40 tiles (256x256 RGBA) + cold frames",
        |_, _| {},
    ));

    // 2. Continuous pan
    scenarios.push(run_cpu_scenario(
        "continuous_pan",
        1280,
        720,
        40,
        5,
        20,
        60,
        "Constant horizontal/vertical pan across 60 frames",
        |scene, f| {
            let dx = if f == 0 { 0.0 } else { 3.0 };
            for t in &mut scene.tiles {
                t.x -= dx;
            }
            for p in &mut scene.pins {
                p.x -= dx;
            }
        },
    ));

    // 3. Continuous zoom
    scenarios.push(run_cpu_scenario(
        "continuous_zoom",
        1280,
        720,
        40,
        5,
        20,
        60,
        "Smooth fractional tile scaling 1.0x -> 1.8x",
        |scene, f| {
            let s = 1.0 + (f as f32 / 60.0) * 0.8;
            for (i, t) in scene.tiles.iter_mut().enumerate() {
                t.w = 256.0 * s;
                t.h = 256.0 * s;
                t.x = ((i % 7) as f32) * t.w - 100.0;
                t.y = ((i / 7) as f32) * t.h - 80.0;
            }
        },
    ));

    // 4. Rapid zoom in/out
    scenarios.push(run_cpu_scenario(
        "rapid_zoom_in_out",
        1280,
        720,
        40,
        5,
        20,
        60,
        "Alternating zoom scale every 5 frames",
        |scene, f| {
            let s = if (f / 5) % 2 == 0 { 0.8 } else { 1.5 };
            for t in &mut scene.tiles {
                t.w = 256.0 * s;
                t.h = 256.0 * s;
            }
        },
    ));

    // 5. Large viewport (Full HD 1080p)
    scenarios.push(run_cpu_scenario(
        "large_viewport_1080p",
        1920,
        1080,
        60,
        10,
        40,
        30,
        "Full HD 1920x1080 viewport with 60 tiles, 10 polygons, 40 pins",
        |scene, f| {
            if f > 0 {
                for t in &mut scene.tiles {
                    t.x -= 1.5;
                }
            }
        },
    ));

    // 6. High tile density
    scenarios.push(run_cpu_scenario(
        "high_tile_density",
        1280,
        720,
        100,
        15,
        80,
        30,
        "Stress load: 100 tiles, 15 polygons, 80 pins",
        |scene, f| {
            if f > 0 {
                for t in &mut scene.tiles {
                    t.y -= 1.0;
                }
            }
        },
    ));

    // 7. Memory pressure (AdaptiveMapEngine orchestrator)
    {
        let t0 = Instant::now();
        let mut cfg = EngineConfig {
            width: 1280,
            height: 720,
            ..EngineConfig::default()
        };
        cfg.tile_config.allow_network = false;
        let mut engine = AdaptiveMapEngine::new_cpu_only(cfg).expect("engine");
        let init_ms = t0.elapsed().as_secs_f64() * 1000.0;
        for f in 0..30 {
            if f == 8 {
                engine.apply_memory_pressure(MemoryPressure::Moderate);
            } else if f == 16 {
                engine.apply_memory_pressure(MemoryPressure::Critical);
            } else if f == 24 {
                engine.apply_memory_pressure(MemoryPressure::Normal);
            }
            engine.tick_frame(vec![], vec![]).expect("tick");
        }
        let metrics = engine.frame_metrics();
        engine.shutdown();
        scenarios.push(ScenarioResult {
            name: "memory_pressure",
            backend: "adaptive_cpu_engine",
            viewport: "1280x720".to_string(),
            frames: 30,
            init_ms,
            notes: "Normal -> Moderate (50%) -> Critical (25%) -> Normal transitions",
            metrics,
        });
    }

    // 8. Long-duration rendering (180 frames)
    scenarios.push(run_cpu_scenario(
        "long_duration_rendering",
        1280,
        720,
        40,
        5,
        20,
        180,
        "Sustained 180-frame stability check (verifies P95/P99 consistency)",
        |scene, f| {
            let phase = (f % 60) as f32;
            let dx = if phase < 30.0 { 2.0 } else { -2.0 };
            for t in &mut scene.tiles {
                t.x += dx;
            }
        },
    ));

    let report = BenchmarkReport {
        os_name: caps.os_name,
        cpu_arch: caps.cpu_arch,
        logical_cores: caps.logical_cores,
        total_ram_bytes: caps.total_ram_bytes,
        vulkan_selected_device,
        scenarios,
    };

    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("serialize benchmark")
    );
}
