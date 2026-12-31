# Architecture — ahlan-map-engine

## Goals

One unified 2D OSM raster rendering engine that adapts smoothly across:

- Modern discrete & integrated GPUs (NVIDIA, AMD, modern Intel)
- Legacy integrated GPUs (older OpenGL-only hardware without Vulkan)
- Legacy Android tablets/smartboards (e.g. Android 8.1 / 3 GB RAM with OpenGL ES 2/3 or buggy Vulkan 1.0)
- Headless or software-only environments (CPU raster fallback)

## Layered Design

```text
+-------------------------------------------------------------------+
|  Host UI Layer (Kotlin Multiplatform / Compose / Native Window)   |
+-------------------------------------------------------------------+
                                |  JNI / C FFI (thin boundary)
+-------------------------------------------------------------------+
|  ahlan-map-core (Pure Rust, UI-independent)                       |
|  - MapCamera & Web Mercator Projection                            |
|  - Tile Coordinate & Viewport Culling                             |
|  - Hardware Capability Discovery (API queries + OS metrics)       |
|  - Adaptive Backend Selector (validation + hysteresis)            |
|  - Frame Profiler (ring buffer: avg / P50 / P95 / P99, alloc-free)|
+-------------------------------------------------------------------+
           |                     |                      |
   +---------------+     +---------------+      +---------------+
   | Vulkan Backend|     | GL / GLES     |      | CPU Raster    |
   | (opt-in)      |     | (compat/main) |      | (fallback)    |
   +---------------+     +---------------+      +---------------+
```

## Backend Trade-offs

| Backend | Strengths | Risks / Limitations | Role |
| :--- | :--- | :--- | :--- |
| **Vulkan** | Lowest CPU driver overhead, explicit memory/sync, great on modern GPUs | Heavy init/complexity, buggy or absent on Android 8.1 & legacy Intel iGPUs | Opt-in after capability probe + smoke draw + benchmark |
| **OpenGL / GLES (`glow`)** | Broadest compatibility on desktop & Android 8.1+, lightweight texture quads, fast init | Driver quirks across vendors | Primary practical GPU path on legacy & mid-range hardware |
| **CPU Raster (`tiny-skia`)** | Works everywhere without GPU driver crashes, deterministic | Higher CPU use on large viewports / dense animations | Reliable fallback & software-only baseline |

## Execution Strategies

- **Hybrid (default on capable GPUs):** CPU handles async fetch, parallel tile decode, projection, culling, and LRU cache; GPU handles resident texture reuse (`RGB565` / `RGBA8`), compositing, camera transforms, and overlays.
- **CPU:** Full software rasterization when GPU acceleration is unavailable, unstable, or slower than CPU for the workload.
- **GPU:** Full GPU-driven draw path when validated faster and stable.

## Anti-Ping-Pong Policy (Hysteresis)

Backend selection never switches based on a single slow frame or hardcoded GPU name. Migration to a fallback backend requires:
1. Initialization failure, context loss, or unrecoverable resource error, **OR**
2. Sustained P95 frame-time regression across a configurable observation window, with a cooldown before any re-evaluation.
