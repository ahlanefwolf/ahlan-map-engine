#![cfg(target_os = "windows")]

use ahlan_backend_gl::{CameraOverlayFrame, GlMapBackend, StaticPolygonRing};
use ahlan_map_core::RenderBackend;
use glow::HasContext;
use libloading::{Library, Symbol};
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use windows_sys::Win32::Foundation::{BOOL, FreeLibrary, HANDLE, HWND, LPARAM, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
use windows_sys::Win32::Graphics::OpenGL::{
    wglGetProcAddress, ChoosePixelFormat, DescribePixelFormat, SetPixelFormat, PFD_DRAW_TO_WINDOW,
    PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA, PIXELFORMATDESCRIPTOR,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, CS_OWNDC,
    SWP_NOMOVE, SWP_NOZORDER, WS_POPUP, WNDCLASSW,
};

type Hdc = isize;
type Hglrc = isize;
type Atom = u16;

type WglCreateContextFn = unsafe extern "system" fn(Hdc) -> Hglrc;
type WglDeleteContextFn = unsafe extern "system" fn(Hglrc) -> BOOL;
type WglMakeCurrentFn = unsafe extern "system" fn(Hdc, Hglrc) -> BOOL;
type WglGetProcAddressFn = unsafe extern "system" fn(*const u8) -> *mut c_void;
type WglCreatePbufferARB = unsafe extern "system" fn(Hdc, i32, i32, i32, *const i32) -> HANDLE;
type WglDestroyPbufferARB = unsafe extern "system" fn(HANDLE) -> i32;
type WglGetPbufferDCARB = unsafe extern "system" fn(HANDLE) -> Hdc;
type WglReleasePbufferDCARB = unsafe extern "system" fn(HANDLE, Hdc) -> i32;
type WglChoosePixelFormatARB = unsafe extern "system" fn(
    Hdc,
    *const i32,
    *const f32,
    u32,
    *mut i32,
    *mut u32,
) -> BOOL;

const WGL_PBUFFER_WIDTH_ARB: i32 = 0x2008;
const WGL_PBUFFER_HEIGHT_ARB: i32 = 0x2009;
const WGL_DRAW_TO_PBUFFER_ARB: i32 = 0x202D;
const WGL_RED_BITS_ARB: i32 = 0x2015;
const WGL_GREEN_BITS_ARB: i32 = 0x2017;
const WGL_BLUE_BITS_ARB: i32 = 0x2019;
const WGL_ALPHA_BITS_ARB: i32 = 0x201B;
const WGL_SUPPORT_OPENGL_ARB: i32 = 0x2010;
const WGL_PIXEL_TYPE_ARB: i32 = 0x2013;
const WGL_TYPE_RGBA_ARB: i32 = 0x202B;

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

struct WglExts {
    _lib: Library,
    create_context: WglCreateContextFn,
    delete_context: WglDeleteContextFn,
    make_current: WglMakeCurrentFn,
    get_proc: WglGetProcAddressFn,
    create_pbuffer: Option<WglCreatePbufferARB>,
    destroy_pbuffer: Option<WglDestroyPbufferARB>,
    get_pbuffer_dc: Option<WglGetPbufferDCARB>,
    release_pbuffer_dc: Option<WglReleasePbufferDCARB>,
    choose_pixel_format: Option<WglChoosePixelFormatARB>,
}

impl WglExts {
    /// Loads core WGL 1.0 functions (available without a current context).
    fn load() -> Option<Self> {
        let lib = unsafe { Library::new("opengl32.dll").ok()? };
        unsafe {
            let sym = |name: &[u8]| -> Option<*mut c_void> {
                let f: Symbol<unsafe extern "system" fn() -> isize> = lib.get(name).ok()?;
                Some((*f) as *mut c_void)
            };
            let create_context: WglCreateContextFn = std::mem::transmute(sym(b"wglCreateContext\0")?);
            let delete_context: WglDeleteContextFn = std::mem::transmute(sym(b"wglDeleteContext\0")?);
            let make_current: WglMakeCurrentFn = std::mem::transmute(sym(b"wglMakeCurrent\0")?);
            let get_proc: WglGetProcAddressFn = std::mem::transmute(sym(b"wglGetProcAddress\0")?);
            Some(Self {
                _lib: lib,
                create_context,
                delete_context,
                make_current,
                get_proc,
                create_pbuffer: None,
                destroy_pbuffer: None,
                get_pbuffer_dc: None,
                release_pbuffer_dc: None,
                choose_pixel_format: None,
            })
        }
    }

    /// MUST be called while a WGL context is current: wglGetProcAddress is
    /// context-dependent on Intel/AMD drivers and returns NULL/invalid before that.
    fn load_exts(&mut self) {
        unsafe {
            let ext = |name: &[u8]| -> Option<*mut c_void> {
                let p = (self.get_proc)(name.as_ptr());
                if p.is_null() || p as usize <= 0xFFFF {
                    None
                } else {
                    Some(p)
                }
            };
            self.create_pbuffer = ext(b"wglCreatePbufferARB\0").map(|p| std::mem::transmute(p));
            self.destroy_pbuffer = ext(b"wglDestroyPbufferARB\0").map(|p| std::mem::transmute(p));
            self.get_pbuffer_dc = ext(b"wglGetPbufferDCARB\0").map(|p| std::mem::transmute(p));
            self.release_pbuffer_dc = ext(b"wglReleasePbufferDCARB\0").map(|p| std::mem::transmute(p));
            self.choose_pixel_format = ext(b"wglChoosePixelFormatARB\0").map(|p| std::mem::transmute(p));
        }
    }

    fn has_pbuffer(&self) -> bool {
        self.create_pbuffer.is_some()
            && self.destroy_pbuffer.is_some()
            && self.get_pbuffer_dc.is_some()
            && self.release_pbuffer_dc.is_some()
            && self.choose_pixel_format.is_some()
    }
}

enum Surface {
    Pbuffer {
        buffer: HANDLE,
        dc: Hdc,
        ctx: Hglrc,
    },
    Window {
        hwnd: HWND,
        dc: Hdc,
        ctx: Hglrc,
        atom: Atom,
    },
}

struct OffscreenSurface {
    surface: Surface,
    width: u32,
    height: u32,
}

impl OffscreenSurface {
    /// Re-asserts our WGL context on this dedicated render thread before any GL call.
    unsafe fn ensure_current(&self, exts: &WglExts) {
        let (dc, ctx) = match &self.surface {
            Surface::Pbuffer { dc, ctx, .. } | Surface::Window { dc, ctx, .. } => (*dc, *ctx),
        };
        if (exts.make_current)(dc, ctx) == 0 {
            eprintln!("[AhlanDesktopGL] wglMakeCurrent FAILED dc={dc} ctx={ctx}");
        }
    }
}

unsafe fn cleanup_surface(surface: &Surface, exts: &WglExts) {
    match surface {
        Surface::Pbuffer { buffer, dc, ctx } => {
            (exts.make_current)(0, 0);
            if *ctx != 0 { (exts.delete_context)(*ctx); }
            if *dc != 0 {
                if let Some(release) = exts.release_pbuffer_dc { release(*buffer, *dc); }
            }
            if let Some(destroy) = exts.destroy_pbuffer { destroy(*buffer); }
        }
        Surface::Window { hwnd, dc, ctx, .. } => {
            (exts.make_current)(0, 0);
            if *ctx != 0 { (exts.delete_context)(*ctx); }
            if *hwnd != 0 {
                ReleaseDC(*hwnd, *dc);
                DestroyWindow(*hwnd);
            }
            // Keep the registered window class atom alive for future OffscreenGl instances.
        }
    }
}

unsafe extern "system" fn dummy_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LPARAM {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Hidden CS_OWNDC HWND with an OpenGL-capable pixel format.
/// Used both for the dummy context (extension probing) and the final offscreen surface,
/// avoiding SetPixelFormat on GetDC(0) (the shared desktop DC), which fails/misbehaves
/// on some Intel WGL drivers.
unsafe fn create_gl_hwnd(exts: &WglExts, w: i32, h: i32) -> Option<(HWND, Hdc, Hglrc, Atom)> {
    static CLASS_ATOM: AtomicU16 = AtomicU16::new(0);
    let hinstance = GetModuleHandleW(std::ptr::null());
    let class_name: [u16; 20] = [
        'A' as u16, 'h' as u16, 'l' as u16, 'a' as u16, 'n' as u16, 'G' as u16,
        'L' as u16, 'W' as u16, 'i' as u16, 'n' as u16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut atom = CLASS_ATOM.load(Ordering::Acquire);
    if atom == 0 {
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.style = CS_OWNDC;
        wc.lpfnWndProc = Some(dummy_wndproc);
        wc.hInstance = hinstance;
        wc.lpszClassName = class_name.as_ptr();
        atom = RegisterClassW(&wc);
        if atom != 0 {
            CLASS_ATOM.store(atom, Ordering::Release);
        }
    }
    if atom == 0 {
        eprintln!("[AhlanDesktopGL] RegisterClassW failed");
        return None;
    }
    let hwnd = CreateWindowExW(
        0,
        atom as *const u16,
        std::ptr::null(),
        WS_POPUP,
        0,
        0,
        w,
        h,
        0,
        0,
        hinstance,
        std::ptr::null(),
    );
    if hwnd == 0 {
        eprintln!("[AhlanDesktopGL] CreateWindowExW failed");
        return None;
    }
    let dc = GetDC(hwnd);
    let mut pfd: PIXELFORMATDESCRIPTOR = std::mem::zeroed();
    pfd.nSize = std::mem::size_of::<PIXELFORMATDESCRIPTOR>() as u16;
    pfd.nVersion = 1;
    pfd.dwFlags = (PFD_SUPPORT_OPENGL | PFD_DRAW_TO_WINDOW) as u32;
    pfd.iPixelType = PFD_TYPE_RGBA;
    pfd.cColorBits = 32;
    let fmt = ChoosePixelFormat(dc, &pfd);
    let mut chosen: PIXELFORMATDESCRIPTOR = std::mem::zeroed();
    DescribePixelFormat(dc, fmt, std::mem::size_of::<PIXELFORMATDESCRIPTOR>() as u32, &mut chosen);
    if fmt == 0 || SetPixelFormat(dc, fmt, &chosen) == 0 {
        eprintln!("[AhlanDesktopGL] HWND SetPixelFormat failed");
        ReleaseDC(hwnd, dc);
        DestroyWindow(hwnd);
        return None;
    }
    let ctx = (exts.create_context)(dc);
    if ctx == 0 || (exts.make_current)(dc, ctx) == 0 {
        eprintln!("[AhlanDesktopGL] HWND WGL context failed");
        if ctx != 0 { (exts.delete_context)(ctx); }
        ReleaseDC(hwnd, dc);
        DestroyWindow(hwnd);
        return None;
    }
    Some((hwnd, dc, ctx, atom))
}

impl OffscreenSurface {
    fn new(exts: &mut WglExts, width: u32, height: u32) -> Option<Self> {
        let w = width.max(1);
        let h = height.max(1);
        unsafe {
            // 1. Temporary hidden GL context to safely query WGL extension functions.
            let (dummy_hwnd, dummy_dc, dummy_ctx, _) = create_gl_hwnd(exts, 16, 16)?;
            exts.load_exts();

            // 2. Prefer ARB pbuffer when exposed (exact requested size, no HWND clipping).
            let mut pb: Option<(HANDLE, Hdc, Hglrc)> = None;
            if exts.has_pbuffer() {
                let attribs = [
                    WGL_SUPPORT_OPENGL_ARB, 1,
                    WGL_DRAW_TO_PBUFFER_ARB, 1,
                    WGL_PIXEL_TYPE_ARB, WGL_TYPE_RGBA_ARB,
                    WGL_RED_BITS_ARB, 8,
                    WGL_GREEN_BITS_ARB, 8,
                    WGL_BLUE_BITS_ARB, 8,
                    WGL_ALPHA_BITS_ARB, 8,
                    0,
                ];
                let mut fmt = 0;
                let mut num_fmt = 0u32;
                let choose = exts.choose_pixel_format.unwrap();
                if choose(dummy_dc, attribs.as_ptr(), std::ptr::null(), 1, &mut fmt, &mut num_fmt) != 0
                    && num_fmt > 0
                {
                    let pb_attribs = [WGL_PBUFFER_WIDTH_ARB, w as i32, WGL_PBUFFER_HEIGHT_ARB, h as i32, 0];
                    let buffer = (exts.create_pbuffer.unwrap())(dummy_dc, fmt, w as i32, h as i32, pb_attribs.as_ptr());
                    if buffer != 0 {
                        let dc = (exts.get_pbuffer_dc.unwrap())(buffer);
                        let ctx = if dc != 0 { (exts.create_context)(dc) } else { 0 };
                        if dc != 0 && ctx != 0 && (exts.make_current)(dc, ctx) != 0 {
                            pb = Some((buffer, dc, ctx));
                        } else {
                            if ctx != 0 { (exts.delete_context)(ctx); }
                            if dc != 0 { (exts.release_pbuffer_dc.unwrap())(buffer, dc); }
                            (exts.destroy_pbuffer.unwrap())(buffer);
                        }
                    }
                }
            }

            let surface = if let Some((buffer, dc, ctx)) = pb {
                (exts.make_current)(0, 0);
                (exts.delete_context)(dummy_ctx);
                ReleaseDC(dummy_hwnd, dummy_dc);
                DestroyWindow(dummy_hwnd);
                (exts.make_current)(dc, ctx);
                Surface::Pbuffer { buffer, dc, ctx }
            } else {
                // 3. Hidden oversized HWND fallback (no WGL ARB pbuffer required).
                (exts.make_current)(0, 0);
                (exts.delete_context)(dummy_ctx);
                ReleaseDC(dummy_hwnd, dummy_dc);
                DestroyWindow(dummy_hwnd);
                let (hwnd, dc, ctx, atom) = create_gl_hwnd(exts, 4096, 4096)?;
                eprintln!("[AhlanDesktopGL] using offscreen HWND fallback (no WGL ARB pbuffer)");
                Surface::Window { hwnd, dc, ctx, atom }
            };
            Some(Self { surface, width: w, height: h })
        }
    }

    fn resize(&mut self, exts: &WglExts, width: u32, height: u32) -> bool {
        let w = width.max(1);
        let h = height.max(1);
        if w == self.width && h == self.height {
            return true;
        }
        unsafe {
            match &self.surface {
                Surface::Pbuffer { .. } => {
                    cleanup_surface(&self.surface, exts);
                    let mut next_exts = WglExts::load().unwrap();
                    let Some(next) = Self::new(&mut next_exts, w, h) else { return false };
                    *self = next;
                    true
                }
                Surface::Window { .. } => {
                    // Hidden 4096x4096 HWND stays large enough; no resize needed.
                    self.width = w;
                    self.height = h;
                    true
                }
            }
        }
    }
}

impl Drop for OffscreenSurface {
    fn drop(&mut self) {
        unsafe {
            if let Some(exts) = WglExts::load() {
                cleanup_surface(&self.surface, &exts);
            }
        }
    }
}

/// Resizable offscreen RGBA render target (FBO) decoupled from the HWND/pbuffer size.
/// Windows WGL hidden-window contexts clip rendering to their client area even if
/// glViewport/uViewport are larger; an FBO always renders the full requested frame.
struct OffscreenFbo {
    gl: glow::Context,
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    width: u32,
    height: u32,
}

impl OffscreenFbo {
    fn new(gl: glow::Context, width: u32, height: u32) -> Result<Self, String> {
        let tex = unsafe {
            let tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            tex
        };
        let fbo = unsafe {
            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(fbo);
                gl.delete_texture(tex);
                return Err(format!("FBO incomplete: 0x{:x}", status));
            }
            fbo
        };
        Ok(Self { gl, fbo, tex, width, height })
    }

    fn ensure(&mut self, width: u32, height: u32) -> Result<(), String> {
        if self.width == width && self.height == height {
            return Ok(());
        }
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            self.gl.bind_texture(glow::TEXTURE_2D, None);
        }
        self.width = width;
        self.height = height;
        Ok(())
    }
}

impl Drop for OffscreenFbo {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_framebuffer(self.fbo);
            self.gl.delete_texture(self.tex);
        }
    }
}

/// Dedicated headless WGL OpenGL render thread for Windows JVM Desktop.
/// Prefers ARB pbuffer + FBO; falls back to hidden HWND + FBO; if the driver lacks
/// FBO support entirely, degrades to direct default-framebuffer readback (no panic).
pub struct OffscreenGl {
    tx: Option<Sender<DesktopGlCmd>>,
    thread: Option<JoinHandle<()>>,
    pub renderer_info: String,
}

impl OffscreenGl {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let (tx, rx): (Sender<DesktopGlCmd>, Receiver<DesktopGlCmd>) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<String>>(1);
        let w = width.max(1);
        let h = height.max(1);
        let handle = thread::Builder::new()
            .name("ahlan-desktop-gl".to_string())
            .spawn(move || unsafe { run_desktop_gl_loop(rx, ready_tx, w, h) })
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
            let _ = tx.send(DesktopGlCmd::UploadTile { key, width, height, rgba });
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

    pub fn render_camera_frame(&self, frame: CameraOverlayFrame, out_ptr: *mut u8, out_len: usize) -> bool {
        let Some(tx) = &self.tx else { return false };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if tx.send(DesktopGlCmd::RenderCameraFrame {
            frame,
            out_ptr: out_ptr as usize,
            out_len,
            reply: reply_tx,
        }).is_err() {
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

unsafe fn run_desktop_gl_loop(
    rx: Receiver<DesktopGlCmd>,
    ready_tx: SyncSender<Option<String>>,
    init_w: u32,
    init_h: u32,
) {
    let Some(mut exts) = WglExts::load() else {
        eprintln!("[AhlanDesktopGL] opengl32.dll / WGL unavailable");
        let _ = ready_tx.send(None);
        return;
    };
    let Some(mut pb) = OffscreenSurface::new(&mut exts, init_w, init_h) else {
        let _ = ready_tx.send(None);
        return;
    };
    pb.ensure_current(&exts);

    // RAII guard for LoadLibraryW("opengl32.dll") so its refcount is released on every exit.
    struct ModuleGuard(isize);
    impl Drop for ModuleGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { FreeLibrary(self.0) };
            }
        }
    }
    let opengl32_guard = ModuleGuard(unsafe { LoadLibraryW(windows_sys::core::w!("opengl32.dll")) });
    let opengl32_handle = opengl32_guard.0;
    let resolve = |name: &CStr| -> *const c_void {
        // Core OpenGL 1.1 functions MUST come from GetProcAddress(opengl32.dll);
        // wglGetProcAddress on some Windows drivers returns bogus pointers for them.
        if opengl32_handle != 0 {
            let core = unsafe { GetProcAddress(opengl32_handle, name.as_ptr() as *const u8) };
            if let Some(f) = core {
                return f as *const c_void;
            }
        }
        let p = unsafe { wglGetProcAddress(name.as_ptr() as *const u8) };
        if let Some(f) = p {
            if f as usize > 0xFFFF {
                return f as *const c_void;
            }
        }
        std::ptr::null()
    };
    let force_legacy = std::env::var("AHLAN_WIN_FORCE_LEGACY_GL").as_deref() == Ok("1");
    unsafe extern "system" fn fake_gl_get_string(name: u32) -> *const u8 {
        match name {
            glow::VERSION => b"2.1.0 - Legacy Intel Simulation\0".as_ptr(),
            glow::RENDERER => b"Legacy Intel Simulation\0".as_ptr(),
            glow::VENDOR => b"Simulated\0".as_ptr(),
            _ => b"\0".as_ptr(),
        }
    }
    let resolve = if force_legacy {
        let inner = resolve;
        std::sync::Arc::new(move |name: &CStr| -> *const c_void {
            let s = name.to_bytes();
            if s == b"glCreateFramebuffer\0"
                || s == b"glGenFramebuffers\0"
                || s == b"glDeleteFramebuffers\0"
                || s == b"glCheckFramebufferStatus\0"
                || s == b"glFramebufferTexture2D\0"
                || s == b"glBindFramebuffer\0"
                || s == b"glCreateVertexArrays\0"
                || s == b"glGenVertexArrays\0"
            {
                return std::ptr::null();
            }
            if s == b"glGetString\0" {
                // Simulate GL 2.1 so GlMapBackend picks ES100 shaders and skips VAO.
                return fake_gl_get_string as *const c_void;
            }
            inner(name)
        }) as std::sync::Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>
    } else {
        std::sync::Arc::new(resolve) as std::sync::Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>
    };
    let resolve_ref = |name: &CStr| -> *const c_void { resolve(name) };
    if force_legacy {
        eprintln!("[AhlanDesktopGL] AHLAN_WIN_FORCE_LEGACY_GL=1: simulating GL 2.1 / no-FBO / no-VAO");
    }
    let read_gl = std::sync::Arc::new(glow::Context::from_loader_function_cstr(resolve_ref));
    let gl = glow::Context::from_loader_function_cstr(resolve_ref);
    let mut backend = GlMapBackend::new(gl);
    if let Err(err) = backend.initialize(pb.width, pb.height) {
        eprintln!("[AhlanDesktopGL] GlMapBackend init failed: {err}");
        let _ = ready_tx.send(None);
        return;
    }

    // Clamp the hidden HWND to the driver's max viewport dimensions (e.g. old Intel GPUs).
    let mut vp_dims = [0i32; 2];
    unsafe { read_gl.get_parameter_i32_slice(glow::MAX_VIEWPORT_DIMS, &mut vp_dims) };
    let max_side = vp_dims[0].min(vp_dims[1]).max(1) as u32;
    let surface_side = 4096.min(max_side);
    if let Surface::Window { hwnd, .. } = pb.surface {
        unsafe {
            SetWindowPos(
                hwnd,
                0,
                0,
                0,
                surface_side as i32,
                surface_side as i32,
                SWP_NOZORDER | SWP_NOMOVE,
            );
        }
    }

    let mode = match pb.surface {
        Surface::Pbuffer { .. } => "WGL pbuffer",
        Surface::Window { .. } => "WGL offscreen HWND",
    };
    // FBO is required for full-viewport rendering independent of the HWND client size.
    // On drivers without FBO (e.g. legacy GL 2.1 without EXT_framebuffer_object) we
    // degrade gracefully to direct readback instead of panicking.
    let mut read_target = if force_legacy {
        eprintln!("[AhlanDesktopGL] legacy simulation: skipping FBO creation");
        None
    } else {
        match OffscreenFbo::new(glow::Context::from_loader_function_cstr(resolve_ref), pb.width, pb.height) {
            Ok(fbo) => {
                eprintln!("[AhlanDesktopGL] offscreen RGBA FBO ready");
                Some(fbo)
            }
            Err(err) => {
                eprintln!("[AhlanDesktopGL] FBO unavailable ({err}); using direct readback (no panic)");
                None
            }
        }
    };
    let info_str = backend
        .device_info()
        .map(|i| {
            format!(
                "{mode}{} | renderer='{}' | version='{}' | max_tex={}",
                if read_target.is_some() { " + FBO" } else { " (direct)" },
                i.renderer, i.version, i.max_texture_size
            )
        })
        .unwrap_or_else(|| format!("{mode} ready"));
    eprintln!("[AhlanDesktopGL] READY {info_str}");
    let _ = ready_tx.send(Some(info_str));

    let mut gl_scratch: Vec<u8> = Vec::with_capacity((pb.width * pb.height * 4) as usize);
    while let Ok(cmd) = rx.recv() {
        pb.ensure_current(&exts);
        match cmd {
            DesktopGlCmd::UploadTile { key, width, height, rgba } => {
                let _ = backend.upload_tile(key, width, height, &rgba);
            }
            DesktopGlCmd::EvictTile(key) => backend.evict_tile(key),
            DesktopGlCmd::SetStaticPolygons(rings) => {
                if let Err(err) = backend.upload_static_polygons(&rings) {
                    eprintln!("[AhlanDesktopGL] upload_static_polygons failed: {err}");
                }
            }
            DesktopGlCmd::RenderCameraFrame { frame, out_ptr, out_len, reply } => {
                let fw = frame.width.max(1);
                let fh = frame.height.max(1);
                let needed = (fw as usize) * (fh as usize) * 4;
                if out_len < needed || out_ptr == 0 {
                    let _ = reply.send(false);
                    continue;
                }
                if fw != pb.width || fh != pb.height {
                    // When rendering to an offscreen FBO, the underlying surface size is decoupled
                    // from the frame size. Avoid recreating a Pbuffer context on resize so uploaded
                    // tile textures, shaders, static polygon VBOs, and the FBO stay valid.
                    if read_target.is_none() {
                        if !pb.resize(&exts, fw, fh) {
                            eprintln!("[AhlanDesktopGL] surface resize failed");
                            let _ = reply.send(false);
                            continue;
                        }
                    } else {
                        pb.width = fw;
                        pb.height = fh;
                    }
                    let _ = backend.resize(pb.width, pb.height);
                }
                if let Some(fbo) = read_target.as_mut() {
                    if let Err(err) = fbo.ensure(fw, fh) {
                        eprintln!("[AhlanDesktopGL] FBO resize failed: {err}");
                        let _ = reply.send(false);
                        continue;
                    }
                }

                let clear_rgba = frame.clear_rgba;
                let gl_ctx: &glow::Context = match read_target.as_ref() {
                    Some(fbo) => &fbo.gl,
                    None => &read_gl,
                };
                if let Some(fbo) = read_target.as_ref() {
                    gl_ctx.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo.fbo));
                }
                let ok = if backend.render_camera_frame(&frame).is_ok() {
                    let read_w = match read_target.as_ref() {
                        Some(_) => fw,
                        None => fw.min(pb.width),
                    };
                    let read_h = match read_target.as_ref() {
                        Some(_) => fh,
                        None => fh.min(pb.height),
                    };
                    let read_bytes = (read_w as usize) * (read_h as usize) * 4;
                    if gl_scratch.len() < read_bytes {
                        gl_scratch.resize(read_bytes, 0);
                    }
                    gl_ctx.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
                    gl_ctx.read_pixels(
                        0,
                        0,
                        read_w as i32,
                        read_h as i32,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut gl_scratch[..read_bytes])),
                    );
                    // Flip bottom-left GL RGBA to top-left Compose RGBA (RGBA -> RGBA).
                    let row_bytes = (read_w as usize) * 4;
                    let dst = std::slice::from_raw_parts_mut(out_ptr as *mut u8, needed);
                    if read_w == fw && read_h == fh {
                        for y in 0..(fh as usize) {
                            let gl_row = &gl_scratch[(fh as usize - 1 - y) * row_bytes..][..row_bytes];
                            dst[y * row_bytes..][..row_bytes].copy_from_slice(gl_row);
                        }
                    } else {
                        // Direct-readback degraded path: fill uncovered area with clear color.
                        for chunk in dst.chunks_exact_mut(4) {
                            chunk.copy_from_slice(&clear_rgba);
                        }
                        let out_row = (fw as usize) * 4;
                        for y in 0..(read_h as usize) {
                            let gl_row = &gl_scratch[(read_h as usize - 1 - y) * row_bytes..][..row_bytes];
                            dst[y * out_row..][..row_bytes].copy_from_slice(gl_row);
                        }
                    }
                    true
                } else {
                    false
                };
                if read_target.is_some() {
                    gl_ctx.bind_framebuffer(glow::FRAMEBUFFER, None);
                }
                let _ = reply.send(ok);
            }
            DesktopGlCmd::Shutdown => break,
        }
    }
    backend.shutdown();
    eprintln!("[AhlanDesktopGL] DESTROYED cleanly");
}
