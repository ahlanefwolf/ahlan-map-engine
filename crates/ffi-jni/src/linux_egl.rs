#![cfg(target_os = "linux")]

use ahlan_backend_gl::{CameraOverlayFrame, GlMapBackend, StaticPolygonRing};
use ahlan_map_core::RenderBackend;
use glow::HasContext;
use libloading::{Library, Symbol};
use std::ffi::{c_char, c_void, CStr};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};

type EGLDisplay = *mut c_void;
type EGLConfig = *mut c_void;
type EGLContext = *mut c_void;
type EGLSurface = *mut c_void;
type EGLint = i32;
type EGLBoolean = u32;
type EGLenum = u32;

const EGL_NO_DISPLAY: EGLDisplay = std::ptr::null_mut();
const EGL_NO_CONTEXT: EGLContext = std::ptr::null_mut();
const EGL_NO_SURFACE: EGLSurface = std::ptr::null_mut();
const EGL_DEFAULT_DISPLAY: *mut c_void = std::ptr::null_mut();
const EGL_FALSE: EGLBoolean = 0;
const EGL_NONE: EGLint = 0x3038;
const EGL_WIDTH: EGLint = 0x3057;
const EGL_HEIGHT: EGLint = 0x3056;
const EGL_RENDERABLE_TYPE: EGLint = 0x3040;
const EGL_OPENGL_ES2_BIT: EGLint = 0x0004;
const EGL_SURFACE_TYPE: EGLint = 0x3033;
const EGL_PBUFFER_BIT: EGLint = 0x0001;
const EGL_RED_SIZE: EGLint = 0x3024;
const EGL_GREEN_SIZE: EGLint = 0x3023;
const EGL_BLUE_SIZE: EGLint = 0x3022;
const EGL_ALPHA_SIZE: EGLint = 0x3021;
const EGL_CONTEXT_CLIENT_VERSION: EGLint = 0x3098;
const EGL_OPENGL_ES_API: EGLenum = 0x30A0;

struct EglFns {
    _lib: Library,
    egl_get_display: unsafe extern "C" fn(*mut c_void) -> EGLDisplay,
    egl_initialize: unsafe extern "C" fn(EGLDisplay, *mut EGLint, *mut EGLint) -> EGLBoolean,
    egl_bind_api: unsafe extern "C" fn(EGLenum) -> EGLBoolean,
    egl_choose_config: unsafe extern "C" fn(EGLDisplay, *const EGLint, *mut EGLConfig, EGLint, *mut EGLint) -> EGLBoolean,
    egl_create_context: unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLContext, *const EGLint) -> EGLContext,
    egl_create_pbuffer_surface: unsafe extern "C" fn(EGLDisplay, EGLConfig, *const EGLint) -> EGLSurface,
    egl_make_current: unsafe extern "C" fn(EGLDisplay, EGLSurface, EGLSurface, EGLContext) -> EGLBoolean,
    egl_destroy_surface: unsafe extern "C" fn(EGLDisplay, EGLSurface) -> EGLBoolean,
    egl_destroy_context: unsafe extern "C" fn(EGLDisplay, EGLContext) -> EGLBoolean,
    egl_terminate: unsafe extern "C" fn(EGLDisplay) -> EGLBoolean,
    egl_get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void,
}

impl EglFns {
    fn load() -> Option<Self> {
        unsafe {
            let lib = Library::new("libEGL.so.1")
                .or_else(|_| Library::new("libEGL.so"))
                .ok()?;

            macro_rules! sym {
                ($name:expr, $ty:ty) => {{
                    let s: Symbol<$ty> = lib.get($name).ok()?;
                    *s
                }};
            }

            let egl_get_display = sym!(b"eglGetDisplay\0", unsafe extern "C" fn(*mut c_void) -> EGLDisplay);
            let egl_initialize = sym!(b"eglInitialize\0", unsafe extern "C" fn(EGLDisplay, *mut EGLint, *mut EGLint) -> EGLBoolean);
            let egl_bind_api = sym!(b"eglBindAPI\0", unsafe extern "C" fn(EGLenum) -> EGLBoolean);
            let egl_choose_config = sym!(b"eglChooseConfig\0", unsafe extern "C" fn(EGLDisplay, *const EGLint, *mut EGLConfig, EGLint, *mut EGLint) -> EGLBoolean);
            let egl_create_context = sym!(b"eglCreateContext\0", unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLContext, *const EGLint) -> EGLContext);
            let egl_create_pbuffer_surface = sym!(b"eglCreatePbufferSurface\0", unsafe extern "C" fn(EGLDisplay, EGLConfig, *const EGLint) -> EGLSurface);
            let egl_make_current = sym!(b"eglMakeCurrent\0", unsafe extern "C" fn(EGLDisplay, EGLSurface, EGLSurface, EGLContext) -> EGLBoolean);
            let egl_destroy_surface = sym!(b"eglDestroySurface\0", unsafe extern "C" fn(EGLDisplay, EGLSurface) -> EGLBoolean);
            let egl_destroy_context = sym!(b"eglDestroyContext\0", unsafe extern "C" fn(EGLDisplay, EGLContext) -> EGLBoolean);
            let egl_terminate = sym!(b"eglTerminate\0", unsafe extern "C" fn(EGLDisplay) -> EGLBoolean);
            let egl_get_proc_address = sym!(b"eglGetProcAddress\0", unsafe extern "C" fn(*const c_char) -> *mut c_void);

            Some(Self {
                _lib: lib,
                egl_get_display,
                egl_initialize,
                egl_bind_api,
                egl_choose_config,
                egl_create_context,
                egl_create_pbuffer_surface,
                egl_make_current,
                egl_destroy_surface,
                egl_destroy_context,
                egl_terminate,
                egl_get_proc_address,
            })
        }
    }
}

enum DesktopGlCmd {
    UploadTile {
        key: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    EvictTile(u64),
    SetStaticPolygons(Vec<StaticPolygonRing>),
    RenderCameraFrame {
        frame: CameraOverlayFrame,
        out_ptr: usize,
        out_len: usize,
        reply: SyncSender<bool>,
    },
    Shutdown,
}

/// Dedicated headless EGL + OpenGL ES 2.0 render thread for Linux JVM Desktop.
/// Reuses the exact same `GlMapBackend` (GPU-resident static polygons, SDF pins, textured tiles)
/// proven on Android, reading back only the final viewport image into a reusable direct buffer.
pub struct LinuxOffscreenGl {
    tx: Option<Sender<DesktopGlCmd>>,
    thread: Option<JoinHandle<()>>,
    pub renderer_info: String,
}

impl LinuxOffscreenGl {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let (tx, rx): (Sender<DesktopGlCmd>, Receiver<DesktopGlCmd>) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<String>>(1);
        let w = width.max(1);
        let h = height.max(1);

        let handle = thread::Builder::new()
            .name("ahlan-desktop-gl".to_string())
            .spawn(move || {
                run_desktop_gl_loop(rx, ready_tx, w, h);
            })
            .ok()?;

        let info = ready_rx.recv().ok()??;
        Some(Self {
            tx: Some(tx),
            thread: Some(handle),
            renderer_info: info,
        })
    }

    pub fn upload_tile(&self, key: u64, width: u32, height: u32, rgba: Vec<u8>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DesktopGlCmd::UploadTile {
                key,
                width,
                height,
                rgba,
            });
        }
    }

    pub fn evict_tile(&self, key: u64) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DesktopGlCmd::EvictTile(key));
        }
    }

    pub fn set_static_polygons(&self, rings: Vec<StaticPolygonRing>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DesktopGlCmd::SetStaticPolygons(rings));
        }
    }

    /// Safety: caller guarantees `out_slice` stays valid until this synchronous method returns.
    pub fn render_camera_frame(&self, frame: CameraOverlayFrame, out_ptr: *mut u8, out_len: usize) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if tx
            .send(DesktopGlCmd::RenderCameraFrame {
                frame,
                out_ptr: out_ptr as usize,
                out_len,
                reply: reply_tx,
            })
            .is_err()
        {
            return false;
        }
        reply_rx.recv().unwrap_or(false)
    }

    pub fn destroy(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(DesktopGlCmd::Shutdown);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_desktop_gl_loop(
    rx: Receiver<DesktopGlCmd>,
    ready_tx: SyncSender<Option<String>>,
    init_w: u32,
    init_h: u32,
) {
    let Some(egl) = EglFns::load() else {
        eprintln!("[AhlanDesktopGL] libEGL.so.1 not available");
        let _ = ready_tx.send(None);
        return;
    };

    unsafe {
        let display = (egl.egl_get_display)(EGL_DEFAULT_DISPLAY);
        if display == EGL_NO_DISPLAY {
            eprintln!("[AhlanDesktopGL] eglGetDisplay failed");
            let _ = ready_tx.send(None);
            return;
        }
        let mut major = 0;
        let mut minor = 0;
        if (egl.egl_initialize)(display, &mut major, &mut minor) == EGL_FALSE {
            eprintln!("[AhlanDesktopGL] eglInitialize failed");
            let _ = ready_tx.send(None);
            return;
        }
        let _ = (egl.egl_bind_api)(EGL_OPENGL_ES_API);

        let cfg_attribs = [
            EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
            EGL_SURFACE_TYPE, EGL_PBUFFER_BIT,
            EGL_RED_SIZE, 8,
            EGL_GREEN_SIZE, 8,
            EGL_BLUE_SIZE, 8,
            EGL_ALPHA_SIZE, 8,
            EGL_NONE,
        ];
        let mut config: EGLConfig = std::ptr::null_mut();
        let mut num_cfg = 0;
        if (egl.egl_choose_config)(display, cfg_attribs.as_ptr(), &mut config, 1, &mut num_cfg) == EGL_FALSE
            || num_cfg == 0
        {
            eprintln!("[AhlanDesktopGL] eglChooseConfig failed");
            (egl.egl_terminate)(display);
            let _ = ready_tx.send(None);
            return;
        }

        let ctx_attribs = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
        let context = (egl.egl_create_context)(display, config, EGL_NO_CONTEXT, ctx_attribs.as_ptr());
        if context == EGL_NO_CONTEXT {
            eprintln!("[AhlanDesktopGL] eglCreateContext failed");
            (egl.egl_terminate)(display);
            let _ = ready_tx.send(None);
            return;
        }

        let mut cur_w = init_w.max(1);
        let mut cur_h = init_h.max(1);
        let pb_attribs = [EGL_WIDTH, cur_w as EGLint, EGL_HEIGHT, cur_h as EGLint, EGL_NONE];
        let mut surface = (egl.egl_create_pbuffer_surface)(display, config, pb_attribs.as_ptr());
        if surface == EGL_NO_SURFACE {
            eprintln!("[AhlanDesktopGL] eglCreatePbufferSurface failed");
            (egl.egl_destroy_context)(display, context);
            (egl.egl_terminate)(display);
            let _ = ready_tx.send(None);
            return;
        }

        if (egl.egl_make_current)(display, surface, surface, context) == EGL_FALSE {
            eprintln!("[AhlanDesktopGL] eglMakeCurrent failed");
            (egl.egl_destroy_surface)(display, surface);
            (egl.egl_destroy_context)(display, context);
            (egl.egl_terminate)(display);
            let _ = ready_tx.send(None);
            return;
        }

        let gles_lib = Library::new("libGLESv2.so.2")
            .or_else(|_| Library::new("libGLESv2.so"))
            .ok();
        let get_proc = egl.egl_get_proc_address;
        let resolve = |name: &CStr| -> *const c_void {
            let p = get_proc(name.as_ptr());
            if !p.is_null() {
                return p;
            }
            if let Some(ref lib) = gles_lib {
                if let Ok(sym) = lib.get::<unsafe extern "C" fn()>(name.to_bytes_with_nul()) {
                    return sym.into_raw().into_raw() as *const c_void;
                }
            }
            std::ptr::null()
        };
        let gl = glow::Context::from_loader_function_cstr(resolve);
        let read_gl = glow::Context::from_loader_function_cstr(resolve);

        let mut backend = GlMapBackend::new(gl);
        if let Err(err) = backend.initialize(cur_w, cur_h) {
            eprintln!("[AhlanDesktopGL] GlMapBackend init failed: {err}");
            (egl.egl_make_current)(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
            (egl.egl_destroy_surface)(display, surface);
            (egl.egl_destroy_context)(display, context);
            (egl.egl_terminate)(display);
            let _ = ready_tx.send(None);
            return;
        }

        let info_str = backend
            .device_info()
            .map(|i| {
                format!(
                    "EGL {}.{} | renderer='{}' | version='{}' | max_tex={}",
                    major, minor, i.renderer, i.version, i.max_texture_size
                )
            })
            .unwrap_or_else(|| "EGL ready".to_string());
        eprintln!("[AhlanDesktopGL] READY {info_str}");
        let _ = ready_tx.send(Some(info_str));

        let mut read_scratch: Vec<u8> = Vec::with_capacity((cur_w * cur_h * 4) as usize);

        while let Ok(cmd) = rx.recv() {
            match cmd {
                DesktopGlCmd::UploadTile { key, width, height, rgba } => {
                    let _ = backend.upload_tile(key, width, height, &rgba);
                }
                DesktopGlCmd::EvictTile(key) => {
                    backend.evict_tile(key);
                }
                DesktopGlCmd::SetStaticPolygons(rings) => {
                    if let Err(err) = backend.upload_static_polygons(&rings) {
                        eprintln!("[AhlanDesktopGL] upload_static_polygons failed: {err}");
                    }
                }
                DesktopGlCmd::RenderCameraFrame {
                    frame,
                    out_ptr,
                    out_len,
                    reply,
                } => {
                    let fw = frame.width.max(1);
                    let fh = frame.height.max(1);
                    let needed = (fw as usize) * (fh as usize) * 4;
                    if out_len < needed || out_ptr == 0 {
                        let _ = reply.send(false);
                        continue;
                    }
                    if fw != cur_w || fh != cur_h {
                        let new_pb_attribs = [EGL_WIDTH, fw as EGLint, EGL_HEIGHT, fh as EGLint, EGL_NONE];
                        let new_surf = (egl.egl_create_pbuffer_surface)(display, config, new_pb_attribs.as_ptr());
                        if new_surf == EGL_NO_SURFACE {
                            let _ = reply.send(false);
                            continue;
                        }
                        if (egl.egl_make_current)(display, new_surf, new_surf, context) == EGL_FALSE {
                            (egl.egl_destroy_surface)(display, new_surf);
                            let _ = reply.send(false);
                            continue;
                        }
                        (egl.egl_destroy_surface)(display, surface);
                        surface = new_surf;
                        cur_w = fw;
                        cur_h = fh;
                        let _ = backend.resize(cur_w, cur_h);
                    }

                    let ok = if backend.render_camera_frame(&frame).is_ok() {
                        read_scratch.resize(needed, 0);
                        read_gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
                        read_gl.read_pixels(
                            0,
                            0,
                            cur_w as i32,
                            cur_h as i32,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelPackData::Slice(Some(&mut read_scratch)),
                        );
                        // Flip bottom-left GL framebuffer rows to top-left Compose/Skia Bitmap rows
                        let row_bytes = (cur_w as usize) * 4;
                        let dst = std::slice::from_raw_parts_mut(out_ptr as *mut u8, needed);
                        for y in 0..(cur_h as usize) {
                            let src_row = &read_scratch[(cur_h as usize - 1 - y) * row_bytes..][..row_bytes];
                            dst[y * row_bytes..][..row_bytes].copy_from_slice(src_row);
                        }
                        true
                    } else {
                        false
                    };
                    let _ = reply.send(ok);
                }
                DesktopGlCmd::Shutdown => break,
            }
        }

        backend.shutdown();
        (egl.egl_make_current)(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
        (egl.egl_destroy_surface)(display, surface);
        (egl.egl_destroy_context)(display, context);
        (egl.egl_terminate)(display);
        eprintln!("[AhlanDesktopGL] DESTROYED cleanly");
    }
}
