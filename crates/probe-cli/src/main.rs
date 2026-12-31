use ahlan_backend_cpu::CpuRasterBackend;
use ahlan_backend_vulkan::{probe_vulkan_devices, VulkanProbeReport};
use ahlan_map_core::{
    probe_capabilities, AdaptiveSelector, FrameMetricsSnapshot, FrameProfiler, MapCamera,
    PinDrawCmd, PolygonDrawCmd, RenderBackend, SceneFrame, TileDrawCmd,
};
use serde::Serialize;
use std::time::Instant;

#[derive(Serialize)]
struct CpuBenchResult {
    viewport: String,
    tile_count: usize,
    polygon_count: usize,
    pin_count: usize,
    frames: usize,
    init_ms: f64,
    metrics: FrameMetricsSnapshot,
}

#[derive(Serialize)]
struct ProbeReport {
    capabilities: ahlan_map_core::HardwareCapabilities,
    backend_selection: ahlan_map_core::BackendSelection,
    vulkan_probe: VulkanProbeReport,
    sample_viewport_tiles: ahlan_map_core::VisibleTileRange,
    cpu_benchmark: CpuBenchResult,
}

fn run_cpu_smoke_benchmark() -> CpuBenchResult {
    let w = 1280u32;
    let h = 720u32;
    let t_init = Instant::now();
    let mut backend = CpuRasterBackend::new();
    backend.initialize(w, h).expect("init CPU backend");

    // Synthetic 256x256 OSM-like tile textures (40 tiles)
    let mut tiles = Vec::with_capacity(40);
    for idx in 0..40u64 {
        let mut rgba = vec![0u8; 256 * 256 * 4];
        let base_r = 210u8.wrapping_add((idx * 7) as u8 % 30);
        let base_g = 222u8.wrapping_add((idx * 5) as u8 % 25);
        let base_b = 235u8.wrapping_add((idx * 3) as u8 % 15);
        for px in rgba.chunks_exact_mut(4) {
            px[0] = base_r;
            px[1] = base_g;
            px[2] = base_b;
            px[3] = 255;
        }
        backend.upload_tile(idx, 256, 256, &rgba).expect("upload tile");
        let col = (idx % 8) as f32;
        let row = (idx / 8) as f32;
        tiles.push(TileDrawCmd {
            tile_key: idx,
            x: col * 256.0 - 120.0,
            y: row * 256.0 - 80.0,
            w: 256.0,
            h: 256.0,
        });
    }
    let init_ms = t_init.elapsed().as_secs_f64() * 1000.0;

    let polygons: Vec<PolygonDrawCmd> = (0..5)
        .map(|i| {
            let ox = 120.0 + (i as f32) * 190.0;
            let oy = 140.0 + (i as f32) * 45.0;
            PolygonDrawCmd {
                shape_id: i as u64 + 1,
                points: vec![
                    [ox, oy],
                    [ox + 160.0, oy + 20.0],
                    [ox + 180.0, oy + 140.0],
                    [ox + 40.0, oy + 160.0],
                    [ox - 20.0, oy + 80.0],
                ],
                fill_rgba: [183, 17, 24, 65],
                stroke_rgba: [183, 17, 24, 230],
                stroke_width: 2.0,
            }
        })
        .collect();

    let pins: Vec<PinDrawCmd> = (0..20)
        .map(|i| PinDrawCmd {
            x: 100.0 + (i as f32) * 55.0,
            y: 220.0 + ((i % 4) as f32) * 95.0,
            radius: if i == 5 { 19.0 } else { 15.5 },
            color_rgba: [183, 17, 24, 255],
            active: i == 5,
        })
        .collect();

    let mut scene = SceneFrame {
        width: w,
        height: h,
        clear_rgba: [229, 237, 245, 255],
        tiles,
        polygons,
        pins,
    };

    let mut profiler = FrameProfiler::with_capacity(60);
    let frames = 30usize;
    for f in 0..frames {
        let shift = (f as f32) * 2.0;
        for t in &mut scene.tiles {
            t.x += if f == 0 { 0.0 } else { 2.0 };
        }
        if f > 0 {
            scene.pins[5].x = 375.0 + shift;
        }
        let start = Instant::now();
        backend.submit_scene(&scene).expect("submit scene");
        backend.render_frame().expect("render frame");
        profiler.record_frame_ms(start.elapsed().as_secs_f64() * 1000.0);
    }
    backend.shutdown();

    CpuBenchResult {
        viewport: format!("{w}x{h}"),
        tile_count: 40,
        polygon_count: 5,
        pin_count: 20,
        frames,
        init_ms,
        metrics: profiler.snapshot(),
    }
}

fn main() {
    let capabilities = probe_capabilities();
    let backend_selection = AdaptiveSelector::select_initial(&capabilities);
    let vulkan_probe = probe_vulkan_devices();
    let sample_viewport_tiles = MapCamera::default().visible_tiles(1280.0, 720.0);
    let cpu_benchmark = run_cpu_smoke_benchmark();

    let report = ProbeReport {
        capabilities,
        backend_selection,
        vulkan_probe,
        sample_viewport_tiles,
        cpu_benchmark,
    };

    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("serialize probe report")
    );
}
