use crate::capabilities::HardwareCapabilities;
use crate::scene::SceneFrame;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    Vulkan,
    OpenGl,
    OpenGlEs,
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStrategy {
    Gpu,
    Hybrid,
    Cpu,
}

#[derive(Debug, Clone)]
pub enum RenderError {
    Unavailable(&'static str),
    InitFailed(String),
    DeviceLost(String),
    ResourceAllocationFailed(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::Unavailable(msg) => write!(f, "backend unavailable: {msg}"),
            RenderError::InitFailed(msg) => write!(f, "initialization failed: {msg}"),
            RenderError::DeviceLost(msg) => write!(f, "device lost: {msg}"),
            RenderError::ResourceAllocationFailed(msg) => write!(f, "allocation failed: {msg}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// Platform-agnostic rendering backend contract.
/// Concrete backends: CPU (`ahlan-backend-cpu`), OpenGL/GLES (`ahlan-backend-gl`), Vulkan (Stage 4).
pub trait RenderBackend: Send {
    fn kind(&self) -> BackendKind;
    fn strategy(&self) -> ExecutionStrategy;
    fn initialize(&mut self, width: u32, height: u32) -> Result<(), RenderError>;
    fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError>;
    fn upload_tile(&mut self, key: u64, width: u32, height: u32, rgba: &[u8]) -> Result<(), RenderError>;
    fn evict_tile(&mut self, key: u64);
    fn submit_scene(&mut self, scene: &SceneFrame) -> Result<(), RenderError>;
    fn render_frame(&mut self) -> Result<(), RenderError>;
    fn shutdown(&mut self);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendCandidate {
    pub kind: BackendKind,
    pub available: bool,
    pub validation_passed: bool,
    pub measured_init_ms: Option<f64>,
    pub measured_p95_frame_ms: Option<f64>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendSelection {
    pub selected: BackendKind,
    pub strategy: ExecutionStrategy,
    pub fallback_order: Vec<BackendKind>,
    pub candidates: Vec<BackendCandidate>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct HysteresisConfig {
    /// Target P95 frame time budget before considering fallback (e.g. 24 ms).
    pub max_p95_frame_ms: f64,
    /// Number of consecutive degraded observation windows required before migrating.
    pub required_degraded_windows: u32,
    /// Minimum number of frames between migrations to avoid ping-pong switching.
    pub cooldown_frames: u64,
}

impl Default for HysteresisConfig {
    fn default() -> Self {
        Self {
            max_p95_frame_ms: 24.0,
            required_degraded_windows: 3,
            cooldown_frames: 180,
        }
    }
}

/// Adaptive backend selector driven by validated capabilities and hysteresis.
pub struct AdaptiveSelector {
    config: HysteresisConfig,
    degraded_windows: u32,
    frames_since_switch: u64,
}

impl AdaptiveSelector {
    pub fn new(config: HysteresisConfig) -> Self {
        Self {
            config,
            degraded_windows: 0,
            frames_since_switch: config.cooldown_frames,
        }
    }

    pub fn select_initial(caps: &HardwareCapabilities) -> BackendSelection {
        let mut candidates = Vec::new();

        candidates.push(BackendCandidate {
            kind: BackendKind::Vulkan,
            available: caps.apis.vulkan_loader_present,
            // Stage 1 has not yet run Vulkan smoke draw validation.
            validation_passed: false,
            measured_init_ms: None,
            measured_p95_frame_ms: None,
            reason: if caps.apis.vulkan_loader_present {
                "Loader present; pending Stage 4 API capability & smoke draw validation.".to_string()
            } else {
                "Vulkan loader not found.".to_string()
            },
        });

        candidates.push(BackendCandidate {
            kind: BackendKind::OpenGlEs,
            available: caps.apis.opengl_es_library_present && caps.apis.egl_library_present,
            validation_passed: caps.apis.opengl_es_library_present && caps.apis.egl_library_present,
            measured_init_ms: None,
            measured_p95_frame_ms: None,
            reason: if caps.apis.opengl_es_library_present && caps.apis.egl_library_present {
                "GLES + EGL loaders present (broad compatibility path).".to_string()
            } else {
                "GLES/EGL loader missing.".to_string()
            },
        });

        candidates.push(BackendCandidate {
            kind: BackendKind::OpenGl,
            available: caps.apis.opengl_library_present,
            validation_passed: caps.apis.opengl_library_present,
            measured_init_ms: None,
            measured_p95_frame_ms: None,
            reason: if caps.apis.opengl_library_present {
                "Desktop OpenGL loader present.".to_string()
            } else {
                "Desktop OpenGL loader missing.".to_string()
            },
        });

        candidates.push(BackendCandidate {
            kind: BackendKind::Cpu,
            available: caps.apis.cpu_raster_available,
            validation_passed: true,
            measured_init_ms: None,
            measured_p95_frame_ms: None,
            reason: "Software CPU raster fallback always available.".to_string(),
        });

        let mut fallback_order = Vec::new();
        for kind in [
            BackendKind::OpenGl,
            BackendKind::OpenGlEs,
            BackendKind::Vulkan,
            BackendKind::Cpu,
        ] {
            if let Some(c) = candidates.iter().find(|c| c.kind == kind && c.available && c.validation_passed) {
                fallback_order.push(c.kind);
            }
        }
        if !fallback_order.contains(&BackendKind::Cpu) {
            fallback_order.push(BackendKind::Cpu);
        }

        let selected = fallback_order[0];
        let strategy = match selected {
            BackendKind::Cpu => ExecutionStrategy::Cpu,
            _ => ExecutionStrategy::Hybrid,
        };

        BackendSelection {
            selected,
            strategy,
            fallback_order,
            candidates,
        }
    }

    /// Evaluates an observation window's P95 frame time and returns `true` if the
    /// controller should migrate to the next fallback backend.
    pub fn should_migrate(&mut self, window_p95_ms: f64, frames_in_window: u64) -> bool {
        self.frames_since_switch = self.frames_since_switch.saturating_add(frames_in_window);
        if self.frames_since_switch < self.config.cooldown_frames {
            return false;
        }
        if window_p95_ms > self.config.max_p95_frame_ms {
            self.degraded_windows = self.degraded_windows.saturating_add(1);
            if self.degraded_windows >= self.config.required_degraded_windows {
                self.degraded_windows = 0;
                self.frames_since_switch = 0;
                return true;
            }
        } else {
            self.degraded_windows = 0;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::probe_capabilities;

    #[test]
    fn initial_selection_always_includes_cpu_fallback() {
        let caps = probe_capabilities();
        let sel = AdaptiveSelector::select_initial(&caps);
        assert!(sel.fallback_order.contains(&BackendKind::Cpu));
    }

    #[test]
    fn hysteresis_prevents_single_spike_migration() {
        let mut selector = AdaptiveSelector::new(HysteresisConfig {
            max_p95_frame_ms: 20.0,
            required_degraded_windows: 3,
            cooldown_frames: 60,
        });
        assert!(!selector.should_migrate(35.0, 30));
        assert!(!selector.should_migrate(35.0, 30));
        // Spike resets on healthy window
        assert!(!selector.should_migrate(12.0, 30));
        assert!(!selector.should_migrate(35.0, 30));
        assert!(!selector.should_migrate(35.0, 30));
        assert!(selector.should_migrate(35.0, 30));
        // Cooldown blocks immediate re-migration
        assert!(!selector.should_migrate(50.0, 20));
    }
}
