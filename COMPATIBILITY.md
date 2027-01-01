# Platform Compatibility & Measured Benchmarks

## Tested Environment

- **OS:** Linux (Fedora), `x86_64`
- **CPU:** 12 logical cores
- **RAM:** `7.67 GB` total (`3.57–3.78 GB` available during runs)
- **Vulkan GPU (live probed via `ash`):** `AMD Radeon Graphics (RADV RENOIR)` (`INTEGRATED_GPU`, API `1.4.363`, `2.71 GB` device-local heap, max texture `16384`, `RGBA8` & `RGB565` sampled supported)
- **Vulkan Software:** `llvmpipe (LLVM 23.1.8, 256 bits)` (`CPU`, API `1.4.363`)

## Real Measured Benchmarks (`cargo run --release -p ahlan-bench`)

All numbers below are **directly measured** on the environment above using `tiny-skia` CPU raster (except `memory_pressure`, which exercises `AdaptiveMapEngine` controller overhead on an empty offline scene).

| Scenario | Backend | Viewport | Frames | Init | Avg | P50 | P95 | P99 | Est. FPS |
| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `initial_map_loading` | `cpu_tiny_skia` | `1280×720` | 10 | `5.98 ms` | `6.22 ms` | `6.06 ms` | `7.81 ms` | `7.81 ms` | `160.7` |
| `continuous_pan` | `cpu_tiny_skia` | `1280×720` | 60 | `5.78 ms` | `6.03 ms` | `5.98 ms` | `6.23 ms` | `6.31 ms` | `165.9` |
| `continuous_zoom` | `cpu_tiny_skia` | `1280×720` | 60 | `5.35 ms` | `11.48 ms` | `11.54 ms` | `11.90 ms` | `11.99 ms` | `87.1` |
| `rapid_zoom_in_out` | `cpu_tiny_skia` | `1280×720` | 60 | `5.74 ms` | `14.79 ms` | `21.29 ms` | `22.00 ms` | `22.85 ms` | `67.6` |
| `large_viewport_1080p` | `cpu_tiny_skia` | `1920×1080` | 30 | `7.28 ms` | `13.49 ms` | `13.29 ms` | `14.42 ms` | `16.77 ms` | `74.1` |
| `high_tile_density` | `cpu_tiny_skia` | `1280×720` | 30 | `14.55 ms` | `9.07 ms` | `8.76 ms` | `10.39 ms` | `13.82 ms` | `110.2` |
| `memory_pressure` | `adaptive_cpu_engine` | `1280×720` | 30 | `0.32 ms` | `0.07 ms` | `0.07 ms` | `0.08 ms` | `0.12 ms` | *(empty scene)* |
| `long_duration_rendering` | `cpu_tiny_skia` | `1280×720` | 180 | `5.95 ms` | `6.02 ms` | `5.99 ms` | `6.19 ms` | `6.48 ms` | `166.2` |

### Key Measured Insight

- **1:1 panning** on `tiny-skia` CPU is extremely steady (`6.03 ms` avg, `6.19 ms` P95 across 180 frames — zero drift).
- **Fractional bilinear scaling (`rapid_zoom_in_out`)** raises P95 to **`22.00 ms`** (~3.5× pan cost), confirming GPU textured quad backends (GL/GLES/Vulkan) are essential specifically for smooth pinch/fractional zoom on lower-end CPUs.

## Platform Support Matrix (Honest Status)

| Platform / API | Current Status | Remaining Work |
| :--- | :--- | :--- |
| Linux `x86_64` — Core / Capability Probe | **Verified** | — |
| Linux `x86_64` — CPU Raster (`tiny-skia`) | **Verified** (pixel test + 8-scenario bench) | — |
| Linux `x86_64` — Vulkan Probe (`ash`) | **Verified** (RADV RENOIR + llvmpipe detected) | Swapchain + command buffer presentation |
| OpenGL / OpenGL ES (`glow`) | **Compiles cleanly** (GLSL ES 1.00 / 1.40) | Host EGL/GLX surface binding & live GPU bench |
| Android ARM (`arm64-v8a` / `armeabi-v7a`) | **Design ready** (`cargo-ndk` + `ANativeWindow`) | Not yet cross-compiled or tested on device |
| Windows `x86_64` - Core / Capability Probe / RAM | **Verified** | Thermal sensors are OS-level on Windows (`unknown`), no `/sys/class/thermal` |
| Windows `x86_64` - JNI FFI (`ahlan_map_ffi.dll`) | **Verified** | Offscreen WGL ARB pbuffer when exposed by the GPU driver, otherwise hidden `CS_OWNDC` HWND (4096x4096 clamped to `MAX_VIEWPORT_DIMS`) + RGBA FBO + `glReadPixels`. GL 2.1 drivers use ES100 shaders + global vertex attribs (no VAO); no-FBO drivers degrade to direct readback without panic. Simulation: `AHLAN_WIN_FORCE_LEGACY_GL=1`. |
| macOS | **Not yet tested** | Add CGL/NSOpenGL offscreen surface & CI builds |
