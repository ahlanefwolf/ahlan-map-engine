pub mod backend;
pub mod camera;
pub mod capabilities;
pub mod profiler;
pub mod scene;

pub use backend::{
    AdaptiveSelector, BackendCandidate, BackendKind, BackendSelection, ExecutionStrategy,
    HysteresisConfig, RenderBackend, RenderError,
};
pub use camera::{MapCamera, TileCoord, VisibleTileRange};
pub use capabilities::{
    probe_capabilities, GraphicsApiAvailability, HardwareCapabilities, ThermalState,
};
pub use profiler::{FrameMetricsSnapshot, FrameProfiler};
pub use scene::{PinDrawCmd, PolygonDrawCmd, SceneFrame, TileDrawCmd};
