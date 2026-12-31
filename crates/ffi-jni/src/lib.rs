#[cfg(target_os = "android")]
mod android_egl;
#[cfg(target_os = "linux")]
mod linux_egl;

use ahlan_backend_cpu::CpuRasterBackend;
use ahlan_backend_vulkan::{probe_vulkan_devices, VulkanProbeReport};
use ahlan_map_core::{
    probe_capabilities, AdaptiveSelector, BackendSelection, HardwareCapabilities, PinDrawCmd,
    PolygonDrawCmd, RenderBackend, SceneFrame, TileDrawCmd,
};
use jni::objects::{JBooleanArray, JByteBuffer, JClass, JFloatArray, JIntArray, JLongArray};
use jni::sys::{jboolean, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use serde::Serialize;

#[derive(Serialize)]
struct FullProbeReport {
    capabilities: HardwareCapabilities,
    backend_selection: BackendSelection,
    vulkan_probe: VulkanProbeReport,
}

#[inline]
fn argb_to_rgba(argb: i32) -> [u8; 4] {
    let u = argb as u32;
    [
        ((u >> 16) & 0xFF) as u8,
        ((u >> 8) & 0xFF) as u8,
        (u & 0xFF) as u8,
        ((u >> 24) & 0xFF) as u8,
    ]
}

fn empty_jstring(env: &JNIEnv, value: &str) -> jstring {
    env.new_string(value)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// Returns JSON report of real OS hardware capabilities, Vulkan device probe,
/// and adaptive backend selection decision.
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeProbeJson(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let capabilities = probe_capabilities();
    let backend_selection = AdaptiveSelector::select_initial(&capabilities);
    let vulkan_probe = probe_vulkan_devices();
    let report = FullProbeReport {
        capabilities,
        backend_selection,
        vulkan_probe,
    };
    let json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
    empty_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeCreate(
    _env: JNIEnv,
    _class: JClass,
    width: jint,
    height: jint,
) -> jlong {
    let mut backend = Box::new(CpuRasterBackend::new());
    if backend
        .initialize(width.max(1) as u32, height.max(1) as u32)
        .is_err()
    {
        return 0;
    }
    Box::into_raw(backend) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDestroy(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    unsafe {
        let mut backend = Box::from_raw(handle as *mut CpuRasterBackend);
        backend.shutdown();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeUploadTile(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    key: jlong,
    width: jint,
    height: jint,
    rgba_buf: JByteBuffer,
) -> jboolean {
    if handle == 0 || width <= 0 || height <= 0 {
        return JNI_FALSE;
    }
    let Ok(ptr) = env.get_direct_buffer_address(&rgba_buf) else {
        return JNI_FALSE;
    };
    let Ok(cap) = env.get_direct_buffer_capacity(&rgba_buf) else {
        return JNI_FALSE;
    };
    let expected = (width as usize) * (height as usize) * 4;
    if cap < expected {
        return JNI_FALSE;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, expected) };
    let backend = unsafe { &mut *(handle as *mut CpuRasterBackend) };
    if backend
        .upload_tile(key as u64, width as u32, height as u32, slice)
        .is_ok()
    {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeEvictTile(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    key: jlong,
) {
    if handle == 0 {
        return;
    }
    let backend = unsafe { &mut *(handle as *mut CpuRasterBackend) };
    backend.evict_tile(key as u64);
}

#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeRenderScene(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    width: jint,
    height: jint,
    clear_argb: jint,
    tile_keys: JLongArray,
    tile_rects: JFloatArray,
    poly_counts: JIntArray,
    poly_points: JFloatArray,
    poly_fill_argb: JIntArray,
    poly_stroke_argb: JIntArray,
    poly_stroke_widths: JFloatArray,
    pin_data: JFloatArray,
    pin_colors_argb: JIntArray,
    pin_active: JBooleanArray,
    out_rgba: JByteBuffer,
) -> jboolean {
    if handle == 0 || width <= 0 || height <= 0 {
        return JNI_FALSE;
    }
    let w = width as u32;
    let h = height as u32;
    let needed = (w as usize) * (h as usize) * 4;

    let Ok(out_ptr) = env.get_direct_buffer_address(&out_rgba) else {
        return JNI_FALSE;
    };
    let Ok(out_cap) = env.get_direct_buffer_capacity(&out_rgba) else {
        return JNI_FALSE;
    };
    if out_cap < needed {
        return JNI_FALSE;
    }

    // Read tiles
    let t_count = env.get_array_length(&tile_keys).unwrap_or(0).max(0) as usize;
    let mut keys_vec = vec![0i64; t_count];
    let mut rects_vec = vec![0f32; t_count * 4];
    if t_count > 0 {
        if env.get_long_array_region(&tile_keys, 0, &mut keys_vec).is_err()
            || env.get_float_array_region(&tile_rects, 0, &mut rects_vec).is_err()
        {
            return JNI_FALSE;
        }
    }
    let tiles: Vec<TileDrawCmd> = (0..t_count)
        .map(|i| TileDrawCmd {
            tile_key: keys_vec[i] as u64,
            x: rects_vec[i * 4],
            y: rects_vec[i * 4 + 1],
            w: rects_vec[i * 4 + 2],
            h: rects_vec[i * 4 + 3],
        })
        .collect();

    // Read polygons
    let p_count = env.get_array_length(&poly_counts).unwrap_or(0).max(0) as usize;
    let mut counts_vec = vec![0i32; p_count];
    let mut fills_vec = vec![0i32; p_count];
    let mut strokes_vec = vec![0i32; p_count];
    let mut widths_vec = vec![0f32; p_count];
    let pts_len = env.get_array_length(&poly_points).unwrap_or(0).max(0) as usize;
    let mut pts_vec = vec![0f32; pts_len];
    if p_count > 0 {
        if env.get_int_array_region(&poly_counts, 0, &mut counts_vec).is_err()
            || env.get_int_array_region(&poly_fill_argb, 0, &mut fills_vec).is_err()
            || env.get_int_array_region(&poly_stroke_argb, 0, &mut strokes_vec).is_err()
            || env.get_float_array_region(&poly_stroke_widths, 0, &mut widths_vec).is_err()
            || (pts_len > 0 && env.get_float_array_region(&poly_points, 0, &mut pts_vec).is_err())
        {
            return JNI_FALSE;
        }
    }
    let mut polygons = Vec::with_capacity(p_count);
    let mut cursor = 0usize;
    for i in 0..p_count {
        let n = counts_vec[i].max(0) as usize;
        let end = cursor.saturating_add(n * 2);
        if end > pts_vec.len() {
            break;
        }
        let mut points = Vec::with_capacity(n);
        for j in 0..n {
            points.push([pts_vec[cursor + j * 2], pts_vec[cursor + j * 2 + 1]]);
        }
        cursor = end;
        polygons.push(PolygonDrawCmd {
            shape_id: (i as u64 + 1) | ((n as u64) << 32),
            points,
            fill_rgba: argb_to_rgba(fills_vec[i]),
            stroke_rgba: argb_to_rgba(strokes_vec[i]),
            stroke_width: widths_vec[i],
        });
    }

    // Read pins
    let pin_count = env.get_array_length(&pin_colors_argb).unwrap_or(0).max(0) as usize;
    let mut pin_floats = vec![0f32; pin_count * 3];
    let mut pin_cols = vec![0i32; pin_count];
    let mut pin_act = vec![0u8; pin_count];
    if pin_count > 0 {
        if env.get_float_array_region(&pin_data, 0, &mut pin_floats).is_err()
            || env.get_int_array_region(&pin_colors_argb, 0, &mut pin_cols).is_err()
            || env.get_boolean_array_region(&pin_active, 0, &mut pin_act).is_err()
        {
            return JNI_FALSE;
        }
    }
    let pins: Vec<PinDrawCmd> = (0..pin_count)
        .map(|i| PinDrawCmd {
            x: pin_floats[i * 3],
            y: pin_floats[i * 3 + 1],
            radius: pin_floats[i * 3 + 2],
            color_rgba: argb_to_rgba(pin_cols[i]),
            active: pin_act[i] != 0,
        })
        .collect();

    let scene = SceneFrame {
        width: w,
        height: h,
        clear_rgba: argb_to_rgba(clear_argb),
        tiles,
        polygons,
        pins,
    };

    let backend = unsafe { &mut *(handle as *mut CpuRasterBackend) };
    if backend.submit_scene(&scene).is_err() || backend.render_frame().is_err() {
        return JNI_FALSE;
    }
    let Some(fb) = backend.framebuffer_rgba() else {
        return JNI_FALSE;
    };
    if fb.len() < needed {
        return JNI_FALSE;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(fb.as_ptr(), out_ptr, needed);
    }
    JNI_TRUE
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceCreate(
    env: JNIEnv,
    _class: JClass,
    surface: jni::objects::JObject,
    width: jint,
    height: jint,
) -> jlong {
    match android_egl::AndroidGlSurface::from_surface(
        &env,
        &surface,
        width.max(1) as u32,
        height.max(1) as u32,
    ) {
        Some(s) => Box::into_raw(Box::new(s)) as jlong,
        None => 0,
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceResize(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    width: jint,
    height: jint,
) {
    if handle == 0 {
        return;
    }
    let s = unsafe { &*(handle as *mut android_egl::AndroidGlSurface) };
    s.resize(width.max(1) as u32, height.max(1) as u32);
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceDestroy(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let s = unsafe { Box::from_raw(handle as *mut android_egl::AndroidGlSurface) };
    s.destroy();
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceUploadTile(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    key: jlong,
    width: jint,
    height: jint,
    rgba_arr: jni::objects::JByteArray,
) {
    if handle == 0 || width <= 0 || height <= 0 {
        return;
    }
    let Ok(bytes) = env.convert_byte_array(&rgba_arr) else {
        return;
    };
    let s = unsafe { &*(handle as *mut android_egl::AndroidGlSurface) };
    s.upload_tile(key as u64, width as u32, height as u32, bytes);
}

#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceSetStaticPolygons(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    region_indices: JIntArray,
    ring_counts: JIntArray,
    norm_points: jni::objects::JDoubleArray,
    fill_normal_argb: JIntArray,
    fill_selected_argb: JIntArray,
    stroke_normal_argb: JIntArray,
    stroke_selected_argb: JIntArray,
    stroke_width_normal: JFloatArray,
    stroke_width_selected: JFloatArray,
) {
    if handle == 0 {
        return;
    }
    let count = env.get_array_length(&ring_counts).unwrap_or(0).max(0) as usize;
    let pts_len = env.get_array_length(&norm_points).unwrap_or(0).max(0) as usize;
    let mut reg_idx = vec![0i32; count];
    let mut r_counts = vec![0i32; count];
    let mut fn_col = vec![0i32; count];
    let mut fs_col = vec![0i32; count];
    let mut sn_col = vec![0i32; count];
    let mut ss_col = vec![0i32; count];
    let mut swn = vec![0f32; count];
    let mut sws = vec![0f32; count];
    let mut pts = vec![0f64; pts_len];

    if count > 0
        && (env.get_int_array_region(&region_indices, 0, &mut reg_idx).is_err()
            || env.get_int_array_region(&ring_counts, 0, &mut r_counts).is_err()
            || env.get_int_array_region(&fill_normal_argb, 0, &mut fn_col).is_err()
            || env.get_int_array_region(&fill_selected_argb, 0, &mut fs_col).is_err()
            || env.get_int_array_region(&stroke_normal_argb, 0, &mut sn_col).is_err()
            || env.get_int_array_region(&stroke_selected_argb, 0, &mut ss_col).is_err()
            || env.get_float_array_region(&stroke_width_normal, 0, &mut swn).is_err()
            || env.get_float_array_region(&stroke_width_selected, 0, &mut sws).is_err()
            || (pts_len > 0 && env.get_double_array_region(&norm_points, 0, &mut pts).is_err()))
    {
        return;
    }

    let mut rings = Vec::with_capacity(count);
    let mut cursor = 0usize;
    for i in 0..count {
        let n = r_counts[i].max(0) as usize;
        let end = cursor.saturating_add(n * 2);
        if end > pts.len() {
            break;
        }
        let mut norm_pts = Vec::with_capacity(n);
        for j in 0..n {
            norm_pts.push([pts[cursor + j * 2], pts[cursor + j * 2 + 1]]);
        }
        cursor = end;
        rings.push(ahlan_backend_gl::StaticPolygonRing {
            region_index: reg_idx[i],
            norm_points: norm_pts,
            fill_normal: argb_to_rgba(fn_col[i]),
            fill_selected: argb_to_rgba(fs_col[i]),
            stroke_normal: argb_to_rgba(sn_col[i]),
            stroke_selected: argb_to_rgba(ss_col[i]),
            stroke_width_normal: swn[i],
            stroke_width_selected: sws[i],
        });
    }

    let s = unsafe { &*(handle as *mut android_egl::AndroidGlSurface) };
    s.set_static_polygons(rings);
}

#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceRenderCameraFrame(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    width: jint,
    height: jint,
    clear_argb: jint,
    center_lng: jni::sys::jdouble,
    center_lat: jni::sys::jdouble,
    zoom: jni::sys::jdouble,
    show_boundaries: jboolean,
    selected_region_index: jint,
    tile_keys: JLongArray,
    tile_rects: JFloatArray,
    pin_data: JFloatArray,
    pin_colors_argb: JIntArray,
    pin_active: JBooleanArray,
) {
    if handle == 0 || width <= 0 || height <= 0 {
        return;
    }
    let t_count = env.get_array_length(&tile_keys).unwrap_or(0).max(0) as usize;
    let mut keys_vec = vec![0i64; t_count];
    let mut rects_vec = vec![0f32; t_count * 4];
    if t_count > 0
        && (env.get_long_array_region(&tile_keys, 0, &mut keys_vec).is_err()
            || env.get_float_array_region(&tile_rects, 0, &mut rects_vec).is_err())
    {
        return;
    }
    let tiles: Vec<TileDrawCmd> = (0..t_count)
        .map(|i| TileDrawCmd {
            tile_key: keys_vec[i] as u64,
            x: rects_vec[i * 4],
            y: rects_vec[i * 4 + 1],
            w: rects_vec[i * 4 + 2],
            h: rects_vec[i * 4 + 3],
        })
        .collect();

    let pin_count = env.get_array_length(&pin_colors_argb).unwrap_or(0).max(0) as usize;
    let mut pin_floats = vec![0f32; pin_count * 3];
    let mut pin_cols = vec![0i32; pin_count];
    let mut pin_act = vec![0u8; pin_count];
    if pin_count > 0
        && (env.get_float_array_region(&pin_data, 0, &mut pin_floats).is_err()
            || env.get_int_array_region(&pin_colors_argb, 0, &mut pin_cols).is_err()
            || env.get_boolean_array_region(&pin_active, 0, &mut pin_act).is_err())
    {
        return;
    }
    let pins: Vec<PinDrawCmd> = (0..pin_count)
        .map(|i| PinDrawCmd {
            x: pin_floats[i * 3],
            y: pin_floats[i * 3 + 1],
            radius: pin_floats[i * 3 + 2],
            color_rgba: argb_to_rgba(pin_cols[i]),
            active: pin_act[i] != 0,
        })
        .collect();

    let frame = ahlan_backend_gl::CameraOverlayFrame {
        width: width as u32,
        height: height as u32,
        clear_rgba: argb_to_rgba(clear_argb),
        center_lng,
        center_lat,
        zoom,
        show_boundaries: show_boundaries != 0,
        selected_region_index,
        tiles,
        pins,
    };
    let s = unsafe { &*(handle as *mut android_egl::AndroidGlSurface) };
    s.render_camera_frame(frame);
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceEvictTile(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    key: jlong,
) {
    if handle == 0 {
        return;
    }
    let s = unsafe { &*(handle as *mut android_egl::AndroidGlSurface) };
    s.evict_tile(key as u64);
}

#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeSurfaceRenderScene(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    width: jint,
    height: jint,
    clear_argb: jint,
    tile_keys: JLongArray,
    tile_rects: JFloatArray,
    poly_counts: JIntArray,
    poly_points: JFloatArray,
    poly_fill_argb: JIntArray,
    poly_stroke_argb: JIntArray,
    poly_stroke_widths: JFloatArray,
    pin_data: JFloatArray,
    pin_colors_argb: JIntArray,
    pin_active: JBooleanArray,
) {
    if handle == 0 || width <= 0 || height <= 0 {
        return;
    }
    let t_count = env.get_array_length(&tile_keys).unwrap_or(0).max(0) as usize;
    let mut keys_vec = vec![0i64; t_count];
    let mut rects_vec = vec![0f32; t_count * 4];
    if t_count > 0 {
        if env.get_long_array_region(&tile_keys, 0, &mut keys_vec).is_err()
            || env.get_float_array_region(&tile_rects, 0, &mut rects_vec).is_err()
        {
            return;
        }
    }
    let tiles: Vec<TileDrawCmd> = (0..t_count)
        .map(|i| TileDrawCmd {
            tile_key: keys_vec[i] as u64,
            x: rects_vec[i * 4],
            y: rects_vec[i * 4 + 1],
            w: rects_vec[i * 4 + 2],
            h: rects_vec[i * 4 + 3],
        })
        .collect();

    let p_count = env.get_array_length(&poly_counts).unwrap_or(0).max(0) as usize;
    let mut counts_vec = vec![0i32; p_count];
    let mut fills_vec = vec![0i32; p_count];
    let mut strokes_vec = vec![0i32; p_count];
    let mut widths_vec = vec![0f32; p_count];
    let pts_len = env.get_array_length(&poly_points).unwrap_or(0).max(0) as usize;
    let mut pts_vec = vec![0f32; pts_len];
    if p_count > 0 {
        if env.get_int_array_region(&poly_counts, 0, &mut counts_vec).is_err()
            || env.get_int_array_region(&poly_fill_argb, 0, &mut fills_vec).is_err()
            || env.get_int_array_region(&poly_stroke_argb, 0, &mut strokes_vec).is_err()
            || env.get_float_array_region(&poly_stroke_widths, 0, &mut widths_vec).is_err()
            || (pts_len > 0 && env.get_float_array_region(&poly_points, 0, &mut pts_vec).is_err())
        {
            return;
        }
    }
    let mut polygons = Vec::with_capacity(p_count);
    let mut cursor = 0usize;
    for i in 0..p_count {
        let n = counts_vec[i].max(0) as usize;
        let end = cursor.saturating_add(n * 2);
        if end > pts_vec.len() {
            break;
        }
        let mut points = Vec::with_capacity(n);
        for j in 0..n {
            points.push([pts_vec[cursor + j * 2], pts_vec[cursor + j * 2 + 1]]);
        }
        cursor = end;
        polygons.push(PolygonDrawCmd {
            shape_id: (i as u64 + 1) | ((n as u64) << 32),
            points,
            fill_rgba: argb_to_rgba(fills_vec[i]),
            stroke_rgba: argb_to_rgba(strokes_vec[i]),
            stroke_width: widths_vec[i],
        });
    }

    let pin_count = env.get_array_length(&pin_colors_argb).unwrap_or(0).max(0) as usize;
    let mut pin_floats = vec![0f32; pin_count * 3];
    let mut pin_cols = vec![0i32; pin_count];
    let mut pin_act = vec![0u8; pin_count];
    if pin_count > 0 {
        if env.get_float_array_region(&pin_data, 0, &mut pin_floats).is_err()
            || env.get_int_array_region(&pin_colors_argb, 0, &mut pin_cols).is_err()
            || env.get_boolean_array_region(&pin_active, 0, &mut pin_act).is_err()
        {
            return;
        }
    }
    let pins: Vec<PinDrawCmd> = (0..pin_count)
        .map(|i| PinDrawCmd {
            x: pin_floats[i * 3],
            y: pin_floats[i * 3 + 1],
            radius: pin_floats[i * 3 + 2],
            color_rgba: argb_to_rgba(pin_cols[i]),
            active: pin_act[i] != 0,
        })
        .collect();

    let scene = SceneFrame {
        width: width as u32,
        height: height as u32,
        clear_rgba: argb_to_rgba(clear_argb),
        tiles,
        polygons,
        pins,
    };
    let s = unsafe { &*(handle as *mut android_egl::AndroidGlSurface) };
    s.render_scene(scene);
}

// =========================================================================
// Linux Desktop Headless EGL + OpenGL ES 2.0 (`GlMapBackend`) JNI Bridge
// =========================================================================

#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDesktopGlCreate(
    _env: JNIEnv,
    _class: JClass,
    width: jint,
    height: jint,
) -> jlong {
    match linux_egl::LinuxOffscreenGl::new(width.max(1) as u32, height.max(1) as u32) {
        Some(s) => Box::into_raw(Box::new(s)) as jlong,
        None => 0,
    }
}

#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDesktopGlInfo(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jstring {
    if handle == 0 {
        return empty_jstring(&env, "");
    }
    let s = unsafe { &*(handle as *mut linux_egl::LinuxOffscreenGl) };
    empty_jstring(&env, &s.renderer_info)
}

#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDesktopGlDestroy(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let s = unsafe { Box::from_raw(handle as *mut linux_egl::LinuxOffscreenGl) };
    s.destroy();
}

#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDesktopGlUploadTile(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    key: jlong,
    width: jint,
    height: jint,
    rgba_arr: jni::objects::JByteArray,
) {
    if handle == 0 || width <= 0 || height <= 0 {
        return;
    }
    let Ok(bytes) = env.convert_byte_array(&rgba_arr) else {
        return;
    };
    let s = unsafe { &*(handle as *mut linux_egl::LinuxOffscreenGl) };
    s.upload_tile(key as u64, width as u32, height as u32, bytes);
}

#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDesktopGlEvictTile(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    key: jlong,
) {
    if handle == 0 {
        return;
    }
    let s = unsafe { &*(handle as *mut linux_egl::LinuxOffscreenGl) };
    s.evict_tile(key as u64);
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDesktopGlSetStaticPolygons(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    region_indices: JIntArray,
    ring_counts: JIntArray,
    norm_points: jni::objects::JDoubleArray,
    fill_normal_argb: JIntArray,
    fill_selected_argb: JIntArray,
    stroke_normal_argb: JIntArray,
    stroke_selected_argb: JIntArray,
    stroke_width_normal: JFloatArray,
    stroke_width_selected: JFloatArray,
) {
    if handle == 0 {
        return;
    }
    let count = env.get_array_length(&ring_counts).unwrap_or(0).max(0) as usize;
    let pts_len = env.get_array_length(&norm_points).unwrap_or(0).max(0) as usize;
    let mut reg_idx = vec![0i32; count];
    let mut r_counts = vec![0i32; count];
    let mut fn_col = vec![0i32; count];
    let mut fs_col = vec![0i32; count];
    let mut sn_col = vec![0i32; count];
    let mut ss_col = vec![0i32; count];
    let mut swn = vec![0f32; count];
    let mut sws = vec![0f32; count];
    let mut pts = vec![0f64; pts_len];

    if count > 0
        && (env.get_int_array_region(&region_indices, 0, &mut reg_idx).is_err()
            || env.get_int_array_region(&ring_counts, 0, &mut r_counts).is_err()
            || env.get_int_array_region(&fill_normal_argb, 0, &mut fn_col).is_err()
            || env.get_int_array_region(&fill_selected_argb, 0, &mut fs_col).is_err()
            || env.get_int_array_region(&stroke_normal_argb, 0, &mut sn_col).is_err()
            || env.get_int_array_region(&stroke_selected_argb, 0, &mut ss_col).is_err()
            || env.get_float_array_region(&stroke_width_normal, 0, &mut swn).is_err()
            || env.get_float_array_region(&stroke_width_selected, 0, &mut sws).is_err()
            || (pts_len > 0 && env.get_double_array_region(&norm_points, 0, &mut pts).is_err()))
    {
        return;
    }

    let mut rings = Vec::with_capacity(count);
    let mut cursor = 0usize;
    for i in 0..count {
        let n = r_counts[i].max(0) as usize;
        let end = cursor.saturating_add(n * 2);
        if end > pts.len() {
            break;
        }
        let mut norm_pts = Vec::with_capacity(n);
        for j in 0..n {
            norm_pts.push([pts[cursor + j * 2], pts[cursor + j * 2 + 1]]);
        }
        cursor = end;
        rings.push(ahlan_backend_gl::StaticPolygonRing {
            region_index: reg_idx[i],
            norm_points: norm_pts,
            fill_normal: argb_to_rgba(fn_col[i]),
            fill_selected: argb_to_rgba(fs_col[i]),
            stroke_normal: argb_to_rgba(sn_col[i]),
            stroke_selected: argb_to_rgba(ss_col[i]),
            stroke_width_normal: swn[i],
            stroke_width_selected: sws[i],
        });
    }

    let s = unsafe { &*(handle as *mut linux_egl::LinuxOffscreenGl) };
    s.set_static_polygons(rings);
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_com_headway_hpfmaps_shared_AhlanNativeEngine_nativeDesktopGlRenderCameraFrame(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    width: jint,
    height: jint,
    clear_argb: jint,
    center_lng: jni::sys::jdouble,
    center_lat: jni::sys::jdouble,
    zoom: jni::sys::jdouble,
    show_boundaries: jboolean,
    selected_region_index: jint,
    tile_keys: JLongArray,
    tile_rects: JFloatArray,
    pin_data: JFloatArray,
    pin_colors_argb: JIntArray,
    pin_active: JBooleanArray,
    out_rgba: JByteBuffer,
) -> jboolean {
    if handle == 0 || width <= 0 || height <= 0 {
        return JNI_FALSE;
    }
    let Ok(out_ptr) = env.get_direct_buffer_address(&out_rgba) else {
        return JNI_FALSE;
    };
    let Ok(out_cap) = env.get_direct_buffer_capacity(&out_rgba) else {
        return JNI_FALSE;
    };
    let t_count = env.get_array_length(&tile_keys).unwrap_or(0).max(0) as usize;
    let mut keys_vec = vec![0i64; t_count];
    let mut rects_vec = vec![0f32; t_count * 4];
    if t_count > 0
        && (env.get_long_array_region(&tile_keys, 0, &mut keys_vec).is_err()
            || env.get_float_array_region(&tile_rects, 0, &mut rects_vec).is_err())
    {
        return JNI_FALSE;
    }
    let tiles: Vec<TileDrawCmd> = (0..t_count)
        .map(|i| TileDrawCmd {
            tile_key: keys_vec[i] as u64,
            x: rects_vec[i * 4],
            y: rects_vec[i * 4 + 1],
            w: rects_vec[i * 4 + 2],
            h: rects_vec[i * 4 + 3],
        })
        .collect();

    let pin_count = env.get_array_length(&pin_colors_argb).unwrap_or(0).max(0) as usize;
    let mut pin_floats = vec![0f32; pin_count * 3];
    let mut pin_cols = vec![0i32; pin_count];
    let mut pin_act = vec![0u8; pin_count];
    if pin_count > 0
        && (env.get_float_array_region(&pin_data, 0, &mut pin_floats).is_err()
            || env.get_int_array_region(&pin_colors_argb, 0, &mut pin_cols).is_err()
            || env.get_boolean_array_region(&pin_active, 0, &mut pin_act).is_err())
    {
        return JNI_FALSE;
    }
    let pins: Vec<PinDrawCmd> = (0..pin_count)
        .map(|i| PinDrawCmd {
            x: pin_floats[i * 3],
            y: pin_floats[i * 3 + 1],
            radius: pin_floats[i * 3 + 2],
            color_rgba: argb_to_rgba(pin_cols[i]),
            active: pin_act[i] != 0,
        })
        .collect();

    let frame = ahlan_backend_gl::CameraOverlayFrame {
        width: width as u32,
        height: height as u32,
        clear_rgba: argb_to_rgba(clear_argb),
        center_lng,
        center_lat,
        zoom,
        show_boundaries: show_boundaries != 0,
        selected_region_index,
        tiles,
        pins,
    };
    let s = unsafe { &*(handle as *mut linux_egl::LinuxOffscreenGl) };
    if s.render_camera_frame(frame, out_ptr, out_cap) {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}
