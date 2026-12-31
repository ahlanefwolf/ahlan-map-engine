use ahlan_map_core::{BackendKind, ExecutionStrategy, RenderBackend, RenderError, SceneFrame};
use ash::vk;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{CStr, CString};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VulkanDeviceInfo {
    pub device_name: String,
    pub device_type: String,
    pub api_version: String,
    pub driver_version_raw: u32,
    pub max_image_dimension_2d: u32,
    pub device_local_memory_bytes: u64,
    pub has_graphics_queue: bool,
    pub supports_rgba8_sampled: bool,
    pub supports_rgb565_sampled: bool,
    pub passes_minimum_requirements: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VulkanProbeReport {
    pub loader_loaded: bool,
    pub instance_api_version: Option<String>,
    pub devices: Vec<VulkanDeviceInfo>,
    pub selected_device_index: Option<usize>,
    pub probe_error: Option<String>,
}

fn format_api_version(v: u32) -> String {
    format!(
        "{}.{}.{}",
        vk::api_version_major(v),
        vk::api_version_minor(v),
        vk::api_version_patch(v)
    )
}

fn device_type_score(dt: vk::PhysicalDeviceType) -> u8 {
    match dt {
        vk::PhysicalDeviceType::DISCRETE_GPU => 4,
        vk::PhysicalDeviceType::INTEGRATED_GPU => 3,
        vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
        vk::PhysicalDeviceType::CPU => 1,
        _ => 0,
    }
}

/// Safely probes Vulkan loader & physical devices via runtime dynamic loading (`ash::Entry::load`).
/// Never crashes or hardcodes GPU vendor rankings; cleanly reports missing loaders/drivers.
pub fn probe_vulkan_devices() -> VulkanProbeReport {
    let entry = match unsafe { ash::Entry::load() } {
        Ok(e) => e,
        Err(err) => {
            return VulkanProbeReport {
                loader_loaded: false,
                instance_api_version: None,
                devices: Vec::new(),
                selected_device_index: None,
                probe_error: Some(format!("Vulkan loader unavailable: {err}")),
            };
        }
    };

    let inst_ver = unsafe { entry.try_enumerate_instance_version() }
        .ok()
        .flatten()
        .unwrap_or(vk::API_VERSION_1_0);

    let app_name = CString::new("ahlan-map-engine").unwrap();
    let engine_name = CString::new("ahlan-map-core").unwrap();
    let app_info = vk::ApplicationInfo::default()
        .application_name(&app_name)
        .application_version(vk::make_api_version(0, 0, 1, 0))
        .engine_name(&engine_name)
        .engine_version(vk::make_api_version(0, 0, 1, 0))
        .api_version(vk::API_VERSION_1_0);

    let create_info = vk::InstanceCreateInfo::default().application_info(&app_info);
    let instance = match unsafe { entry.create_instance(&create_info, None) } {
        Ok(i) => i,
        Err(err) => {
            return VulkanProbeReport {
                loader_loaded: true,
                instance_api_version: Some(format_api_version(inst_ver)),
                devices: Vec::new(),
                selected_device_index: None,
                probe_error: Some(format!("vkCreateInstance failed: {err}")),
            };
        }
    };

    let pdevs = match unsafe { instance.enumerate_physical_devices() } {
        Ok(list) => list,
        Err(err) => {
            unsafe { instance.destroy_instance(None) };
            return VulkanProbeReport {
                loader_loaded: true,
                instance_api_version: Some(format_api_version(inst_ver)),
                devices: Vec::new(),
                selected_device_index: None,
                probe_error: Some(format!("vkEnumeratePhysicalDevices failed: {err}")),
            };
        }
    };

    let mut devices = Vec::with_capacity(pdevs.len());
    let mut best: Option<(usize, u8, u64)> = None;

    for (idx, pdev) in pdevs.into_iter().enumerate() {
        let props = unsafe { instance.get_physical_device_properties(pdev) };
        let mem = unsafe { instance.get_physical_device_memory_properties(pdev) };
        let queues = unsafe { instance.get_physical_device_queue_family_properties(pdev) };
        let rgba8_props = unsafe {
            instance.get_physical_device_format_properties(pdev, vk::Format::R8G8B8A8_UNORM)
        };
        let rgb565_props = unsafe {
            instance.get_physical_device_format_properties(pdev, vk::Format::R5G6B5_UNORM_PACK16)
        };

        let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        let has_graphics_queue = queues
            .iter()
            .any(|q| q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::GRAPHICS));

        let mut device_local_memory_bytes = 0u64;
        for i in 0..(mem.memory_heap_count as usize) {
            let heap = mem.memory_heaps[i];
            if heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL) {
                device_local_memory_bytes = device_local_memory_bytes.saturating_add(heap.size);
            }
        }

        let supports_rgba8_sampled = rgba8_props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);
        let supports_rgb565_sampled = rgb565_props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);

        let passes_minimum_requirements = has_graphics_queue
            && supports_rgba8_sampled
            && props.limits.max_image_dimension2_d >= 2048;

        let info = VulkanDeviceInfo {
            device_name: name,
            device_type: format!("{:?}", props.device_type),
            api_version: format_api_version(props.api_version),
            driver_version_raw: props.driver_version,
            max_image_dimension_2d: props.limits.max_image_dimension2_d,
            device_local_memory_bytes,
            has_graphics_queue,
            supports_rgba8_sampled,
            supports_rgb565_sampled,
            passes_minimum_requirements,
        };

        if passes_minimum_requirements {
            let dt_score = device_type_score(props.device_type);
            let should_take = match best {
                None => true,
                Some((_, b_dt, b_mem)) => (dt_score, device_local_memory_bytes) > (b_dt, b_mem),
            };
            if should_take {
                best = Some((idx, dt_score, device_local_memory_bytes));
            }
        }

        devices.push(info);
    }

    unsafe { instance.destroy_instance(None) };

    VulkanProbeReport {
        loader_loaded: true,
        instance_api_version: Some(format_api_version(inst_ver)),
        devices,
        selected_device_index: best.map(|(i, _, _)| i),
        probe_error: None,
    }
}

/// Opt-in Vulkan backend skeleton validated against runtime hardware capabilities.
/// Full swapchain + command buffer presentation binds to host surface (`ANativeWindow` / `Surface`).
pub struct VulkanMapBackend {
    device_info: Option<VulkanDeviceInfo>,
    width: u32,
    height: u32,
    tiles: HashMap<u64, (u32, u32)>,
    initialized: bool,
}

impl Default for VulkanMapBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl VulkanMapBackend {
    pub fn new() -> Self {
        Self {
            device_info: None,
            width: 1,
            height: 1,
            tiles: HashMap::new(),
            initialized: false,
        }
    }

    pub fn device_info(&self) -> Option<&VulkanDeviceInfo> {
        self.device_info.as_ref()
    }
}

impl RenderBackend for VulkanMapBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Vulkan
    }

    fn strategy(&self) -> ExecutionStrategy {
        ExecutionStrategy::Hybrid
    }

    fn initialize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        let report = probe_vulkan_devices();
        let Some(idx) = report.selected_device_index else {
            return Err(RenderError::Unavailable(
                "no validated Vulkan device meeting minimum requirements",
            ));
        };
        self.device_info = Some(report.devices[idx].clone());
        self.width = width.max(1);
        self.height = height.max(1);
        self.initialized = true;
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        if !self.initialized {
            return Err(RenderError::InitFailed("Vulkan backend not initialized".into()));
        }
        self.width = width.max(1);
        self.height = height.max(1);
        Ok(())
    }

    fn upload_tile(&mut self, key: u64, width: u32, height: u32, rgba: &[u8]) -> Result<(), RenderError> {
        if !self.initialized {
            return Err(RenderError::InitFailed("Vulkan backend not initialized".into()));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| RenderError::ResourceAllocationFailed("tile size overflow".into()))?;
        if rgba.len() != expected {
            return Err(RenderError::ResourceAllocationFailed("tile byte length mismatch".into()));
        }
        self.tiles.insert(key, (width, height));
        Ok(())
    }

    fn evict_tile(&mut self, key: u64) {
        self.tiles.remove(&key);
    }

    fn submit_scene(&mut self, scene: &SceneFrame) -> Result<(), RenderError> {
        if !self.initialized {
            return Err(RenderError::InitFailed("Vulkan backend not initialized".into()));
        }
        self.resize(scene.width, scene.height)
    }

    fn render_frame(&mut self) -> Result<(), RenderError> {
        if !self.initialized {
            return Err(RenderError::InitFailed("Vulkan backend not initialized".into()));
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        self.tiles.clear();
        self.device_info = None;
        self.initialized = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vulkan_probe_never_panics() {
        let report = probe_vulkan_devices();
        if report.loader_loaded && report.selected_device_index.is_some() {
            let idx = report.selected_device_index.unwrap();
            assert!(report.devices[idx].passes_minimum_requirements);
        }
    }
}
