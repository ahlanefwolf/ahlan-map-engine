use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::fs;
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalState {
    Normal,
    Elevated,
    Critical,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphicsApiAvailability {
    pub vulkan_loader_present: bool,
    pub opengl_library_present: bool,
    pub opengl_es_library_present: bool,
    pub egl_library_present: bool,
    pub cpu_raster_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareCapabilities {
    pub os_name: String,
    pub cpu_arch: String,
    pub logical_cores: usize,
    pub total_ram_bytes: Option<u64>,
    pub available_ram_bytes: Option<u64>,
    pub recommended_tile_cache_bytes: u64,
    pub recommended_decode_threads: usize,
    pub thermal_state: ThermalState,
    pub max_thermal_temp_c: Option<f32>,
    pub apis: GraphicsApiAvailability,
    pub notes: Vec<String>,
}

/// Discovers real runtime hardware and graphics API loader availability.
/// Never relies on hardcoded GPU vendor rankings.
pub fn probe_capabilities() -> HardwareCapabilities {
    let os_name = std::env::consts::OS.to_string();
    let cpu_arch = std::env::consts::ARCH.to_string();
    let logical_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let (total_ram_bytes, available_ram_bytes) = read_memory_info();
    let (thermal_state, max_thermal_temp_c) = read_thermal_info();
    let apis = probe_graphics_loaders();

    // Adaptive tile cache budget: ~6% of available RAM (fallback: 24 MB), clamped [16 MB .. 192 MB].
    let recommended_tile_cache_bytes = available_ram_bytes
        .or(total_ram_bytes.map(|t| t / 3))
        .map(|avail| ((avail as f64) * 0.06) as u64)
        .unwrap_or(24 * 1024 * 1024)
        .clamp(16 * 1024 * 1024, 192 * 1024 * 1024);

    // Reserve cores for UI/compositor and avoid oversubscribing low-core devices.
    let recommended_decode_threads = match logical_cores {
        0..=2 => 1,
        3..=4 => 2,
        5..=8 => 3,
        _ => 4,
    };

    let mut notes = Vec::new();
    notes.push("Stage 1 probe checks OS loader presence only; Stage 2/4 will execute full API capability & smoke draw queries.".to_string());
    if !apis.vulkan_loader_present {
        notes.push("No Vulkan loader detected; engine will prioritize GL/GLES or CPU fallback.".to_string());
    }
    if thermal_state == ThermalState::Critical {
        notes.push("Elevated thermal reading detected; prefer lower power/thread budget.".to_string());
    }

    HardwareCapabilities {
        os_name,
        cpu_arch,
        logical_cores,
        total_ram_bytes,
        available_ram_bytes,
        recommended_tile_cache_bytes,
        recommended_decode_threads,
        thermal_state,
        max_thermal_temp_c,
        apis,
        notes,
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_memory_info() -> (Option<u64>, Option<u64>) {
    let Ok(text) = fs::read_to_string("/proc/meminfo") else {
        return (None, None);
    };
    let mut total_kb = None;
    let mut avail_kb = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok());
        }
    }
    (total_kb.map(|k| k * 1024), avail_kb.map(|k| k * 1024))
}

#[cfg(target_os = "windows")]
fn read_memory_info() -> (Option<u64>, Option<u64>) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        (Some(status.ullTotalPhys), Some(status.ullAvailPhys))
    } else {
        (None, None)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "windows")))]
fn read_memory_info() -> (Option<u64>, Option<u64>) {
    (None, None)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_thermal_info() -> (ThermalState, Option<f32>) {
    let Ok(entries) = fs::read_dir("/sys/class/thermal") else {
        return (ThermalState::Unknown, None);
    };
    let mut max_temp: Option<f32> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("thermal_zone") {
            continue;
        }
        let temp_path = entry.path().join("temp");
        if let Ok(raw) = fs::read_to_string(temp_path) {
            if let Ok(milli) = raw.trim().parse::<f32>() {
                let c = if milli > 200.0 { milli / 1000.0 } else { milli };
                if c > 0.0 && c < 130.0 {
                    max_temp = Some(max_temp.map_or(c, |m| m.max(c)));
                }
            }
        }
    }
    let state = match max_temp {
        Some(t) if t >= 80.0 => ThermalState::Critical,
        Some(t) if t >= 68.0 => ThermalState::Elevated,
        Some(_) => ThermalState::Normal,
        None => ThermalState::Unknown,
    };
    (state, max_temp)
}

#[cfg(any(target_os = "windows", not(any(target_os = "linux", target_os = "android"))))]
fn read_thermal_info() -> (ThermalState, Option<f32>) {
    (ThermalState::Unknown, None)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn any_path_exists(paths: &[&str]) -> bool {
    paths.iter().any(|p| Path::new(p).exists())
}

#[cfg(target_os = "linux")]
fn probe_graphics_loaders() -> GraphicsApiAvailability {
    GraphicsApiAvailability {
        vulkan_loader_present: any_path_exists(&[
            "/usr/lib64/libvulkan.so.1",
            "/usr/lib/x86_64-linux-gnu/libvulkan.so.1",
            "/usr/lib/aarch64-linux-gnu/libvulkan.so.1",
            "/usr/lib/libvulkan.so.1",
        ]),
        opengl_library_present: any_path_exists(&[
            "/usr/lib64/libGL.so.1",
            "/usr/lib/x86_64-linux-gnu/libGL.so.1",
            "/usr/lib/aarch64-linux-gnu/libGL.so.1",
            "/usr/lib/libGL.so.1",
        ]),
        opengl_es_library_present: any_path_exists(&[
            "/usr/lib64/libGLESv2.so.2",
            "/usr/lib/x86_64-linux-gnu/libGLESv2.so.2",
            "/usr/lib/aarch64-linux-gnu/libGLESv2.so.2",
            "/usr/lib/libGLESv2.so.2",
        ]),
        egl_library_present: any_path_exists(&[
            "/usr/lib64/libEGL.so.1",
            "/usr/lib/x86_64-linux-gnu/libEGL.so.1",
            "/usr/lib/aarch64-linux-gnu/libEGL.so.1",
            "/usr/lib/libEGL.so.1",
        ]),
        cpu_raster_available: true,
    }
}

#[cfg(target_os = "android")]
fn probe_graphics_loaders() -> GraphicsApiAvailability {
    GraphicsApiAvailability {
        vulkan_loader_present: any_path_exists(&[
            "/system/lib64/libvulkan.so",
            "/system/lib/libvulkan.so",
        ]),
        opengl_library_present: false,
        opengl_es_library_present: any_path_exists(&[
            "/system/lib64/libGLESv2.so",
            "/system/lib/libGLESv2.so",
            "/system/lib64/libGLESv3.so",
            "/system/lib/libGLESv3.so",
        ]),
        egl_library_present: any_path_exists(&[
            "/system/lib64/libEGL.so",
            "/system/lib/libEGL.so",
        ]),
        cpu_raster_available: true,
    }
}

#[cfg(target_os = "windows")]
fn probe_graphics_loaders() -> GraphicsApiAvailability {
    let system32 = std::env::var_os("SystemRoot")
        .map(|root| std::path::PathBuf::from(root).join("System32"))
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows\System32"));
    let dll = |name: &str| system32.join(name).exists();
    GraphicsApiAvailability {
        vulkan_loader_present: dll("vulkan-1.dll"),
        opengl_library_present: dll("opengl32.dll"),
        opengl_es_library_present: dll("opengl32.dll"), // desktop GLSL 1.40 over WGL OpenGL 2.1+
        egl_library_present: dll("opengl32.dll"), // WGL offscreen (pbuffer or hidden HWND)
        cpu_raster_available: true,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "windows")))]
fn probe_graphics_loaders() -> GraphicsApiAvailability {
    GraphicsApiAvailability {
        vulkan_loader_present: false,
        opengl_library_present: false,
        opengl_es_library_present: false,
        egl_library_present: false,
        cpu_raster_available: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_returns_sane_defaults() {
        let caps = probe_capabilities();
        assert!(caps.logical_cores >= 1);
        assert!(caps.recommended_decode_threads >= 1);
        assert!(caps.recommended_tile_cache_bytes >= 16 * 1024 * 1024);
        assert!(caps.apis.cpu_raster_available);
    }
}
