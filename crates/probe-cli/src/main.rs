use ahlan_map_core::{probe_capabilities, AdaptiveSelector, MapCamera};
use serde::Serialize;

#[derive(Serialize)]
struct ProbeReport {
    capabilities: ahlan_map_core::HardwareCapabilities,
    backend_selection: ahlan_map_core::BackendSelection,
    sample_viewport_tiles: ahlan_map_core::VisibleTileRange,
}

fn main() {
    let capabilities = probe_capabilities();
    let backend_selection = AdaptiveSelector::select_initial(&capabilities);
    let sample_viewport_tiles = MapCamera::default().visible_tiles(1280.0, 720.0);

    let report = ProbeReport {
        capabilities,
        backend_selection,
        sample_viewport_tiles,
    };

    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("serialize probe report")
    );
}
