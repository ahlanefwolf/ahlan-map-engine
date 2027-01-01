# ahlan-map-engine

Adaptive Cross-Platform 2D OSM Map Rendering Engine written in Rust (targeting Android & Desktop: Linux, Windows, macOS).

## Philosophy

- **Adaptive, not fixed-backend:** selects CPU, GPU, or Hybrid execution based on real runtime capabilities, API validation, and measured frame pacing (P95/P99), never hardcoded GPU vendor names.
- **No unnecessary bloat:** pure Rust core with explicit resource ownership and zero GC pauses.
- **Cross-platform:** designed to compile cleanly to Android (`.so` via `cargo-ndk` + `ANativeWindow`) and Desktop JVM/native (`.so`/`.dll`/`.dylib`).

## Workspace Structure

- `crates/core` (`ahlan-map-core`) — Shared core: hardware capability discovery, rendering backend trait, scene draw types, adaptive backend selector (with hysteresis), Web Mercator camera & tile math, and frame-time ring-buffer profiler.
- `crates/backend-cpu` (`ahlan-backend-cpu`) — Pure-Rust software raster backend powered by `tiny-skia` (tiles, polygons, teardrop pins, active halo).
- `crates/backend-gl` (`ahlan-backend-gl`) — Window-system-agnostic OpenGL / OpenGL ES backend powered by `glow` (auto GLSL ES 1.00 / 1.40, device capability query, reused VAO/VBO, explicit texture lifecycle).
- `crates/backend-vulkan` (`ahlan-backend-vulkan`) — Dynamic runtime Vulkan backend & hardware capability probe via `ash` (never panics when loader is missing, checks graphics queues, texture limits, and `RGBA8`/`RGB565` sampled format support).
- `crates/tile-pipeline` (`ahlan-tile-pipeline`) — Non-blocking OSM raster tile pipeline: PNG/JPEG/WebP decode, bounded worker pool, atomic disk cache, adaptive byte-budget LRU cache, and parent-tile fallback UVs.
- `crates/engine` (`ahlan-map-engine`) — Adaptive controller orchestrating hardware capabilities, `TilePipeline`, `FrameProfiler`, `AdaptiveSelector` (hysteresis), memory pressure relief, thermal updates, and zero-crash fallback migration.
- `crates/probe-cli` (`ahlan-probe`) — Validation CLI outputting real hardware capabilities, backend decision, Vulkan device probe, and a CPU raster smoke benchmark.
- `crates/bench-cli` (`ahlan-bench`) — Repeatable 8-scenario benchmark suite measuring avg/P50/P95/P99 frame times and init overhead (see [COMPATIBILITY.md](COMPATIBILITY.md)).

## Roadmap

| Stage | Focus | Status |
| :--- | :--- | :--- |
| 1 | Hardware capability detection + backend abstraction + profiler | **Done** |
| 2 | CPU raster (`tiny-skia`) + OpenGL/OpenGL ES (`glow`) backend | **Done** |
| 3 | Async OSM raster tile pipeline + adaptive byte-budget LRU cache | **Done** |
| 4 | Vulkan backend (opt-in when validated faster/more stable than GL) | **Done (probe + validated backend skeleton)** |
| 5 | Adaptive controller with runtime health & hysteresis migration | **Done** |
| 6 | Repeatable 8-scenario benchmark suite (P95/P99, latency, RAM) | **Done** |

## Windows Desktop FFI

`crates/ffi-jni/src/windows_wgl.rs` provides the headless WGL surface for Desktop JVM (`nativeDesktopGl*`): ARB pbuffer when the driver exposes it, otherwise a hidden `CS_OWNDC` 4096x4096 HWND (clamped to `MAX_VIEWPORT_DIMS`) + RGBA FBO + `glReadPixels`. GL 2.1 drivers use ES100 shaders and skip VAO; drivers without FBO fall back to direct readback without panicking. Set `AHLAN_WIN_FORCE_LEGACY_GL=1` to simulate the GL 2.1 / no-FBO / no-VAO path. Both paths feed the same `GlMapBackend` and return top-left RGBA to Compose/Skia.

## Quick Start

```bash
cargo test --workspace
cargo run --release -p ahlan-probe
cargo run --release -p ahlan-bench
```
