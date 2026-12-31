#![cfg(target_os = "android")]

use ahlan_backend_gl::{CameraOverlayFrame, GlMapBackend, StaticPolygonRing};
use ahlan_map_core::{RenderBackend, SceneFrame};
use jni::objects::JObject;
use jni::JNIEnv;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

type EGLDisplay = *mut c_void;
type EGLConfig = *mut c_void;
type EGLContext = *mut c_void;
type EGLSurface = *mut c_void;
type EGLint = i32;
type EGLBoolean = u32;
type ANativeWindow = c_void;

const EGL_NO_DISPLAY: EGLDisplay = std::ptr::null_mut();
const EGL_NO_CONTEXT: EGLContext = std::ptr::null_mut();
const EGL_NO_SURFACE: EGLSurface = std::ptr::null_mut();
const EGL_DEFAULT_DISPLAY: *mut c_void = std::ptr::null_mut();
const EGL_FALSE: EGLBoolean = 0;
const EGL_NONE: EGLint = 0x3038;
const EGL_RENDERABLE_TYPE: EGLint = 0x3040;
const EGL_OPENGL_ES2_BIT: EGLint = 0x0004;
const EGL_SURFACE_TYPE: EGLint = 0x3033;
const EGL_WINDOW_BIT: EGLint = 0x0004;
const EGL_RED_SIZE: EGLint = 0x3024;
const EGL_GREEN_SIZE: EGLint = 0x3023;
const EGL_BLUE_SIZE: EGLint = 0x3022;
const EGL_ALPHA_SIZE: EGLint = 0x3021;
const EGL_CONTEXT_CLIENT_VERSION: EGLint = 0x3098;

#[link(name = "EGL")]
extern "C" {
    fn eglGetDisplay(display_id: *mut c_void) -> EGLDisplay;
    fn eglInitialize(dpy: EGLDisplay, major: *mut EGLint, minor: *mut EGLint) -> EGLBoolean;
    fn eglChooseConfig(
        dpy: EGLDisplay,
        attrib_list: *const EGLint,
        configs: *mut EGLConfig,
        config_size: EGLint,
        num_config: *mut EGLint,
    ) -> EGLBoolean;
    fn eglCreateContext(
        dpy: EGLDisplay,
        config: EGLConfig,
        share_context: EGLContext,
        attrib_list: *const EGLint,
    ) -> EGLContext;
    fn eglCreateWindowSurface(
        dpy: EGLDisplay,
        config: EGLConfig,
        win: *mut ANativeWindow,
        attrib_list: *const EGLint,
    ) -> EGLSurface;
    fn eglMakeCurrent(
        dpy: EGLDisplay,
        draw: EGLSurface,
        read: EGLSurface,
        ctx: EGLContext,
    ) -> EGLBoolean;
    fn eglSwapBuffers(dpy: EGLDisplay, surface: EGLSurface) -> EGLBoolean;
    fn eglSwapInterval(dpy: EGLDisplay, interval: EGLint) -> EGLBoolean;
    fn eglDestroySurface(dpy: EGLDisplay, surface: EGLSurface) -> EGLBoolean;
    fn eglDestroyContext(dpy: EGLDisplay, ctx: EGLContext) -> EGLBoolean;
    fn eglTerminate(dpy: EGLDisplay) -> EGLBoolean;
    fn eglGetProcAddress(procname: *const c_char) -> *mut c_void;
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: *mut c_void) -> *mut ANativeWindow;
    fn ANativeWindow_release(window: *mut ANativeWindow);
}

#[link(name = "log")]
extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

fn log_info(msg: &str) {
    if let (Ok(tag), Ok(text)) = (CString::new("AhlanGlSurface"), CString::new(msg)) {
        unsafe {
            __android_log_write(4, tag.as_ptr(), text.as_ptr());
        }
    }
}

fn log_error(msg: &str) {
    if let (Ok(tag), Ok(text)) = (CString::new("AhlanGlSurface"), CString::new(msg)) {
        unsafe {
            __android_log_write(6, tag.as_ptr(), text.as_ptr());
        }
    }
}

enum SurfaceCmd {
    Resize(u32, u32),
    UploadTile {
        key: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    EvictTile(u64),
    SetStaticPolygons(Vec<StaticPolygonRing>),
    RenderScene(SceneFrame),
    RenderCameraFrame(CameraOverlayFrame),
    Shutdown,
}

struct SendWindowPtr(*mut ANativeWindow);
unsafe impl Send for SendWindowPtr {}

/// Dedicated OpenGL ES 2.0 render thread bound directly to an Android `ANativeWindow`.
/// Runs completely outside Android UI thread & HWUI!
pub struct AndroidGlSurface {
    tx: Option<Sender<SurfaceCmd>>,
    thread: Option<JoinHandle<()>>,
}

impl AndroidGlSurface {
    pub fn from_surface(env: &JNIEnv, surface: &JObject, width: u32, height: u32) -> Option<Self> {
        let win_ptr = unsafe {
            ANativeWindow_fromSurface(env.get_raw() as *mut c_void, surface.as_raw() as *mut c_void)
        };
        if win_ptr.is_null() {
            log_error("ANativeWindow_fromSurface returned null");
            return None;
        }
        let send_win = SendWindowPtr(win_ptr);
        let (tx, rx): (Sender<SurfaceCmd>, Receiver<SurfaceCmd>) = mpsc::channel();
        let w = width.max(1);
        let h = height.max(1);

        let handle = thread::Builder::new()
            .name("ahlan-gles".to_string())
            .spawn(move || {
                run_gles_loop(send_win, rx, w, h);
            })
            .ok()?;

        Some(Self {
            tx: Some(tx),
            thread: Some(handle),
        })
    }

    pub fn resize(&self, width: u32, height: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SurfaceCmd::Resize(width.max(1), height.max(1)));
        }
    }

    pub fn upload_tile(&self, key: u64, width: u32, height: u32, rgba: Vec<u8>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SurfaceCmd::UploadTile {
                key,
                width,
                height,
                rgba,
            });
        }
    }

    pub fn evict_tile(&self, key: u64) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SurfaceCmd::EvictTile(key));
        }
    }

    pub fn set_static_polygons(&self, rings: Vec<StaticPolygonRing>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SurfaceCmd::SetStaticPolygons(rings));
        }
    }

    pub fn render_scene(&self, scene: SceneFrame) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SurfaceCmd::RenderScene(scene));
        }
    }

    pub fn render_camera_frame(&self, frame: CameraOverlayFrame) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SurfaceCmd::RenderCameraFrame(frame));
        }
    }

    pub fn destroy(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(SurfaceCmd::Shutdown);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_gles_loop(win: SendWindowPtr, rx: Receiver<SurfaceCmd>, init_w: u32, init_h: u32) {
    let window = win.0;
    unsafe {
        let display = eglGetDisplay(EGL_DEFAULT_DISPLAY);
        if display == EGL_NO_DISPLAY {
            log_error("eglGetDisplay failed");
            ANativeWindow_release(window);
            return;
        }
        let mut major = 0;
        let mut minor = 0;
        if eglInitialize(display, &mut major, &mut minor) == EGL_FALSE {
            log_error("eglInitialize failed");
            ANativeWindow_release(window);
            return;
        }

        let attribs = [
            EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
            EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
            EGL_RED_SIZE, 8,
            EGL_GREEN_SIZE, 8,
            EGL_BLUE_SIZE, 8,
            EGL_ALPHA_SIZE, 8,
            EGL_NONE,
        ];
        let mut config: EGLConfig = std::ptr::null_mut();
        let mut num_cfg = 0;
        if eglChooseConfig(display, attribs.as_ptr(), &mut config, 1, &mut num_cfg) == EGL_FALSE || num_cfg == 0 {
            log_error("eglChooseConfig failed");
            eglTerminate(display);
            ANativeWindow_release(window);
            return;
        }

        let ctx_attribs = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
        let context = eglCreateContext(display, config, EGL_NO_CONTEXT, ctx_attribs.as_ptr());
        if context == EGL_NO_CONTEXT {
            log_error("eglCreateContext failed");
            eglTerminate(display);
            ANativeWindow_release(window);
            return;
        }

        let egl_surface = eglCreateWindowSurface(display, config, window, std::ptr::null());
        if egl_surface == EGL_NO_SURFACE {
            log_error("eglCreateWindowSurface failed");
            eglDestroyContext(display, context);
            eglTerminate(display);
            ANativeWindow_release(window);
            return;
        }

        if eglMakeCurrent(display, egl_surface, egl_surface, context) == EGL_FALSE {
            log_error("eglMakeCurrent failed");
            eglDestroySurface(display, egl_surface);
            eglDestroyContext(display, context);
            eglTerminate(display);
            ANativeWindow_release(window);
            return;
        }
        let _ = eglSwapInterval(display, 1);

        let gl = glow::Context::from_loader_function_cstr(|name: &CStr| {
            eglGetProcAddress(name.as_ptr()) as *const c_void
        });
        let mut backend = GlMapBackend::new(gl);
        if let Err(err) = backend.initialize(init_w, init_h) {
            log_error(&format!("GlMapBackend init failed: {err}"));
        } else if let Some(info) = backend.device_info() {
            log_info(&format!(
                "READY renderer='{}' version='{}' max_tex={} gles={}",
                info.renderer, info.version, info.max_texture_size, info.is_gles
            ));
        }

        let mut running = true;
        while running {
            let first = match rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            };
            let mut pending_scene: Option<SceneFrame> = None;
            let mut pending_cam_frame: Option<CameraOverlayFrame> = None;

            let mut apply_cmd = |cmd: SurfaceCmd,
                                 run_flag: &mut bool,
                                 scene_slot: &mut Option<SceneFrame>,
                                 cam_slot: &mut Option<CameraOverlayFrame>| {
                match cmd {
                    SurfaceCmd::Resize(w, h) => {
                        let _ = backend.resize(w, h);
                    }
                    SurfaceCmd::UploadTile { key, width, height, rgba } => {
                        let _ = backend.upload_tile(key, width, height, &rgba);
                    }
                    SurfaceCmd::EvictTile(key) => {
                        backend.evict_tile(key);
                    }
                    SurfaceCmd::SetStaticPolygons(rings) => {
                        if let Err(err) = backend.upload_static_polygons(&rings) {
                            log_error(&format!("upload_static_polygons failed: {err}"));
                        }
                    }
                    SurfaceCmd::RenderScene(scene) => {
                        *cam_slot = None;
                        *scene_slot = Some(scene);
                    }
                    SurfaceCmd::RenderCameraFrame(frame) => {
                        *scene_slot = None;
                        *cam_slot = Some(frame);
                    }
                    SurfaceCmd::Shutdown => {
                        *run_flag = false;
                    }
                }
            };

            apply_cmd(first, &mut running, &mut pending_scene, &mut pending_cam_frame);
            while running {
                match rx.try_recv() {
                    Ok(next) => apply_cmd(next, &mut running, &mut pending_scene, &mut pending_cam_frame),
                    Err(_) => break,
                }
            }

            if running {
                if let Some(cam_frame) = pending_cam_frame {
                    if backend.render_camera_frame(&cam_frame).is_ok() {
                        eglSwapBuffers(display, egl_surface);
                    }
                } else if let Some(scene) = pending_scene {
                    if backend.submit_scene(&scene).is_ok() && backend.render_frame().is_ok() {
                        eglSwapBuffers(display, egl_surface);
                    }
                }
            }
        }

        backend.shutdown();
        eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
        eglDestroySurface(display, egl_surface);
        eglDestroyContext(display, context);
        eglTerminate(display);
        ANativeWindow_release(window);
        log_info("DESTROYED cleanly");
    }
}
