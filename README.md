# ahlan-map-engine

Adaptive Cross-Platform 2D OSM Map Rendering Engine written in Rust (targeting Android & Desktop: Linux, Windows, macOS).

## Philosophy

- **Adaptive, not fixed-backend:** selects CPU, GPU, or Hybrid execution based on real runtime capabilities, API validation, and measured frame pacing (P95/P99), never hardcoded GPU vendor names.
- **No unnecessary bloat:** pure Rust core with explicit resource ownership and zero GC pauses.
- **Cross-platform:** designed to compile cleanly to Android (`.so` via `cargo-ndk` + `ANativeWindow`) and Desktop JVM/native (`.so`/`.dll`/`.dylib`).

## Workspace Structure

- `crates/core` (`ahlan-map-core`) — Shared core: hardware capability discovery, rendering backend trait, adaptive backend selector (with hysteresis), Web Mercator camera & tile math, and frame-time ring-buffer profiler.
- `crates/probe-cli` (`ahlan-probe`) — Stage 1 validation CLI that prints a JSON capability report and backend selection decision for the current machine.

## Roadmap

| Stage | Focus | Status |
| :--- | :--- | :--- |
| 1 | Hardware capability detection + backend abstraction + profiler | **In Progress** |
| 2 | CPU raster (`tiny-skia`) + OpenGL/OpenGL ES (`glow`) backend | Planned |
| 3 | Async OSM raster tile pipeline + adaptive byte-budget LRU cache | Planned |
| 4 | Vulkan backend (opt-in when validated faster/more stable than GL) | Planned |
| 5 | Adaptive controller with runtime health & hysteresis migration | Planned |
| 6 | Repeatable 8-scenario benchmark suite (P95/P99, latency, RAM) | Planned |

## Quick Start (Stage 1)

```bash
cargo test
cargo run -p ahlan-probe
```
