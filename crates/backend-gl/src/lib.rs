use ahlan_map_core::{BackendKind, ExecutionStrategy, RenderBackend, RenderError, SceneFrame};
use glow::HasContext;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct GlDeviceInfo {
    pub vendor: String,
    pub renderer: String,
    pub version: String,
    pub is_gles: bool,
    pub max_texture_size: i32,
}

const STATIC_POLY_SCALE: f64 = 65536.0;

#[derive(Debug, Clone)]
pub struct StaticPolygonRing {
    pub region_index: i32,
    /// Web Mercator normalized coords `0.0..1.0` in `f64` (projected once on load).
    pub norm_points: Vec<[f64; 2]>,
    pub fill_normal: [u8; 4],
    pub fill_selected: [u8; 4],
    pub stroke_normal: [u8; 4],
    pub stroke_selected: [u8; 4],
    pub stroke_width_normal: f32,
    pub stroke_width_selected: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct CameraTileCmd {
    pub tile_key: u64,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub u0: f32,
    pub v0: f32,
    pub u_span: f32,
    pub v_span: f32,
}

#[derive(Debug, Clone)]
pub struct CameraOverlayFrame {
    pub width: u32,
    pub height: u32,
    pub clear_rgba: [u8; 4],
    pub center_lng: f64,
    pub center_lat: f64,
    pub zoom: f64,
    pub show_boundaries: bool,
    pub selected_region_index: i32,
    pub tiles: Vec<CameraTileCmd>,
    pub pins: Vec<ahlan_map_core::PinDrawCmd>,
}

struct UploadedStaticRing {
    region_index: i32,
    fill_first: i32,
    fill_count: i32,
    stroke_first: i32,
    stroke_count: i32,
    fill_normal: [f32; 4],
    fill_selected: [f32; 4],
    stroke_normal: [f32; 4],
    stroke_selected: [f32; 4],
    stroke_width_normal: f32,
    stroke_width_selected: f32,
}

struct StaticPolygonGpu {
    origin_x: f64,
    origin_y: f64,
    fill_vbo: glow::Buffer,
    stroke_vbo: glow::Buffer,
    rings: Vec<UploadedStaticRing>,
}

/// Window-system-agnostic OpenGL / OpenGL ES backend built on `glow`.
/// Supports:
/// - Textured OSM raster tile quads (RGBA8 & RGB565 for low-RAM Android GPUs)
/// - GPU-resident static polygon overlays transformed by camera uniform (ZERO per-frame vertex upload!)
/// - Filled & stroked polygon overlays (dynamic fallback buffer)
/// - Anti-aliased SDF circular pins with crisp white border
pub struct GlMapBackend {
    gl: glow::Context,
    info: Option<GlDeviceInfo>,
    width: u32,
    height: u32,
    program: Option<glow::Program>,
    vao: Option<glow::VertexArray>,
    vbo: Option<glow::Buffer>,
    poly_vbo: Option<glow::Buffer>,
    static_polys: Option<StaticPolygonGpu>,
    u_rect: Option<glow::UniformLocation>,
    u_uv_rect: Option<glow::UniformLocation>,
    u_viewport: Option<glow::UniformLocation>,
    u_color: Option<glow::UniformLocation>,
    u_mode: Option<glow::UniformLocation>,
    u_world_space: Option<glow::UniformLocation>,
    u_line_half_width: Option<glow::UniformLocation>,
    u_line_core: Option<glow::UniformLocation>,
    textures: HashMap<u64, glow::Texture>,
    poly_scratch: Vec<f32>,
    earcut_coords: Vec<f64>,
    earcut_cache: HashMap<(u64, usize), Vec<usize>>,
    pending_scene: Option<SceneFrame>,
}

// Safety: host guarantees GL context is bound on the owning render thread.
unsafe impl Send for GlMapBackend {}

const QUAD_VERTICES: [f32; 24] = [
    0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 1.0, 0.0,
    1.0, 1.0, 1.0, 1.0,
    0.0, 0.0, 0.0, 0.0,
    1.0, 1.0, 1.0, 1.0,
    0.0, 1.0, 0.0, 1.0,
];

// uMode: 0.0 = textured tile, 1.0 = solid polygon fill, 2.0 = SDF circle pin, 3.0 = SDF AA miter polyline
const VS_GLSL_ES100: &str = r#"
attribute vec2 aPos;
attribute vec2 aUv;
attribute vec2 aNormal;
uniform vec4 uRect;
uniform vec4 uUvRect;
uniform vec2 uViewport;
uniform float uWorldSpace;
uniform mediump float uMode;
uniform float uLineHalfWidth;
varying vec2 vUv;
void main() {
    vec2 px;
    if (uMode > 2.5) {
        px = uRect.xy + aPos * uRect.zw + aNormal * uLineHalfWidth;
    } else {
        px = mix(uRect.xy + aPos * uRect.zw, aPos, uWorldSpace);
    }
    vec2 ndc = (px / uViewport) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
    vUv = uUvRect.xy + aUv * uUvRect.zw;
}
"#;

const FS_GLSL_ES100: &str = r#"
precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec4 uColor;
uniform float uMode;
uniform float uLineCore;
void main() {
    if (uMode < 0.5) {
        gl_FragColor = texture2D(uTex, vUv);
    } else if (uMode < 1.5) {
        gl_FragColor = uColor;
    } else if (uMode < 2.5) {
        float dist = length(vUv - vec2(0.5, 0.5));
        float outer = 1.0 - smoothstep(0.45, 0.50, dist);
        float border = smoothstep(0.36, 0.40, dist);
        vec3 rgb = mix(uColor.rgb, vec3(1.0, 1.0, 1.0), border);
        gl_FragColor = vec4(rgb, uColor.a * outer);
    } else {
        float edge = abs(vUv.x);
        float aa = 1.0 - smoothstep(uLineCore, 1.0, edge);
        gl_FragColor = vec4(uColor.rgb, uColor.a * aa);
    }
}
"#;

const VS_GLSL_140: &str = r#"
#version 140
in vec2 aPos;
in vec2 aUv;
in vec2 aNormal;
uniform vec4 uRect;
uniform vec4 uUvRect;
uniform vec2 uViewport;
uniform float uWorldSpace;
uniform float uMode;
uniform float uLineHalfWidth;
out vec2 vUv;
void main() {
    vec2 px;
    if (uMode > 2.5) {
        px = uRect.xy + aPos * uRect.zw + aNormal * uLineHalfWidth;
    } else {
        px = mix(uRect.xy + aPos * uRect.zw, aPos, uWorldSpace);
    }
    vec2 ndc = (px / uViewport) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
    vUv = uUvRect.xy + aUv * uUvRect.zw;
}
"#;

const FS_GLSL_140: &str = r#"
#version 140
in vec2 vUv;
uniform sampler2D uTex;
uniform vec4 uColor;
uniform float uMode;
uniform float uLineCore;
out vec4 fragColor;
void main() {
    if (uMode < 0.5) {
        fragColor = texture(uTex, vUv);
    } else if (uMode < 1.5) {
        fragColor = uColor;
    } else if (uMode < 2.5) {
        float dist = length(vUv - vec2(0.5, 0.5));
        float outer = 1.0 - smoothstep(0.45, 0.50, dist);
        float border = smoothstep(0.36, 0.40, dist);
        vec3 rgb = mix(uColor.rgb, vec3(1.0, 1.0, 1.0), border);
        fragColor = vec4(rgb, uColor.a * outer);
    } else {
        float edge = abs(vUv.x);
        float aa = 1.0 - smoothstep(uLineCore, 1.0, edge);
        fragColor = vec4(uColor.rgb, uColor.a * aa);
    }
}
"#;

impl GlMapBackend {
    pub fn new(gl: glow::Context) -> Self {
        Self {
            gl,
            info: None,
            width: 1,
            height: 1,
            program: None,
            vao: None,
            vbo: None,
            poly_vbo: None,
            static_polys: None,
            u_rect: None,
            u_uv_rect: None,
            u_viewport: None,
            u_color: None,
            u_mode: None,
            u_world_space: None,
            u_line_half_width: None,
            u_line_core: None,
            textures: HashMap::new(),
            poly_scratch: Vec::with_capacity(8192),
            earcut_coords: Vec::with_capacity(2048),
            earcut_cache: HashMap::new(),
            pending_scene: None,
        }
    }

    pub fn device_info(&self) -> Option<&GlDeviceInfo> {
        self.info.as_ref()
    }

    pub fn cached_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Uploads static region polygons (normalized Web Mercator `0..1`) ONCE into `GL_STATIC_DRAW` VRAM.
    /// Subsequent camera pan/zoom/pinch frames transform them purely in the GPU vertex shader via `uRect`!
    pub fn upload_static_polygons(&mut self, rings: &[StaticPolygonRing]) -> Result<(), RenderError> {
        unsafe {
            if let Some(old) = self.static_polys.take() {
                self.gl.delete_buffer(old.fill_vbo);
                self.gl.delete_buffer(old.stroke_vbo);
            }
            if rings.is_empty() {
                return Ok(());
            }
            let mut origin_x = f64::INFINITY;
            let mut origin_y = f64::INFINITY;
            for r in rings {
                for pt in &r.norm_points {
                    if pt[0] < origin_x {
                        origin_x = pt[0];
                    }
                    if pt[1] < origin_y {
                        origin_y = pt[1];
                    }
                }
            }
            if !origin_x.is_finite() || !origin_y.is_finite() {
                return Ok(());
            }

            let mut fill_verts: Vec<f32> = Vec::new();
            let mut stroke_verts: Vec<f32> = Vec::new();
            let mut uploaded: Vec<UploadedStaticRing> = Vec::with_capacity(rings.len());
            let mut ear_coords: Vec<f64> = Vec::new();
            let rgba_f32 = |c: [u8; 4]| [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, c[3] as f32 / 255.0];

            for r in rings {
                let n = r.norm_points.len();
                if n < 3 {
                    continue;
                }
                // Local Mercator coordinates relative to layer origin (f64 precision!)
                ear_coords.clear();
                ear_coords.reserve(n * 2);
                let mut local_pts: Vec<[f64; 2]> = Vec::with_capacity(n);
                for pt in &r.norm_points {
                    let lx = (pt[0] - origin_x) * STATIC_POLY_SCALE;
                    let ly = (pt[1] - origin_y) * STATIC_POLY_SCALE;
                    ear_coords.push(lx);
                    ear_coords.push(ly);
                    local_pts.push([lx, ly]);
                }

                // Compute clamped miter-join perpendicular normals once on upload (zero CPU work per frame!)
                let mut miters: Vec<[f32; 2]> = Vec::with_capacity(n);
                let seg_normal = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
                    let dx = b[0] - a[0];
                    let dy = b[1] - a[1];
                    let len = (dx * dx + dy * dy).sqrt();
                    if len < 1e-12 {
                        [0.0, 0.0]
                    } else {
                        [-dy / len, dx / len]
                    }
                };
                for i in 0..n {
                    let prev = local_pts[(i + n - 1) % n];
                    let curr = local_pts[i];
                    let next = local_pts[(i + 1) % n];
                    let n0 = seg_normal(prev, curr);
                    let n1 = seg_normal(curr, next);
                    let mx = n0[0] + n1[0];
                    let my = n0[1] + n1[1];
                    let mlen = (mx * mx + my * my).sqrt();
                    let (ux, uy) = if mlen < 1e-6 { (n1[0], n1[1]) } else { (mx / mlen, my / mlen) };
                    let dot = (ux * n1[0] + uy * n1[1]).max(0.5); // Clamp acute miter spike <= 2.0x
                    miters.push([(ux / dot) as f32, (uy / dot) as f32]);
                }

                // Expand closed ring into mitered AA quad strip (TRIANGLES, stride = 6 floats: x, y, side, 0, nx, ny)
                let stroke_first = (stroke_verts.len() / 6) as i32;
                let push_sv = |out: &mut Vec<f32>, p: [f64; 2], side: f32, m: [f32; 2]| {
                    out.push(p[0] as f32);
                    out.push(p[1] as f32);
                    out.push(side);
                    out.push(0.0);
                    out.push(m[0] * side);
                    out.push(m[1] * side);
                };
                stroke_verts.reserve(n * 36);
                for i in 0..n {
                    let j = (i + 1) % n;
                    let p0 = local_pts[i];
                    let p1 = local_pts[j];
                    let m0 = miters[i];
                    let m1 = miters[j];
                    // Triangle 1: (p0, -), (p0, +), (p1, +)
                    push_sv(&mut stroke_verts, p0, -1.0, m0);
                    push_sv(&mut stroke_verts, p0, 1.0, m0);
                    push_sv(&mut stroke_verts, p1, 1.0, m1);
                    // Triangle 2: (p0, -), (p1, +), (p1, -)
                    push_sv(&mut stroke_verts, p0, -1.0, m0);
                    push_sv(&mut stroke_verts, p1, 1.0, m1);
                    push_sv(&mut stroke_verts, p1, -1.0, m1);
                }
                let stroke_count = (n * 6) as i32;

                let fill_first = (fill_verts.len() / 4) as i32;
                let mut fill_count = 0i32;
                if let Ok(indices) = earcutr::earcut(&ear_coords, &[], 2) {
                    fill_verts.reserve(indices.len() * 4);
                    for idx in indices {
                        if idx >= n {
                            continue;
                        }
                        let lp = local_pts[idx];
                        fill_verts.push(lp[0] as f32);
                        fill_verts.push(lp[1] as f32);
                        fill_verts.push(0.0);
                        fill_verts.push(0.0);
                        fill_count += 1;
                    }
                }

                uploaded.push(UploadedStaticRing {
                    region_index: r.region_index,
                    fill_first,
                    fill_count,
                    stroke_first,
                    stroke_count,
                    fill_normal: rgba_f32(r.fill_normal),
                    fill_selected: rgba_f32(r.fill_selected),
                    stroke_normal: rgba_f32(r.stroke_normal),
                    stroke_selected: rgba_f32(r.stroke_selected),
                    stroke_width_normal: r.stroke_width_normal,
                    stroke_width_selected: r.stroke_width_selected,
                });
            }

            let fill_vbo = self
                .gl
                .create_buffer()
                .map_err(|e| RenderError::ResourceAllocationFailed(format!("static fill_vbo: {e}")))?;
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(fill_vbo));
            self.gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                Self::bytes_of_f32_slice(&fill_verts),
                glow::STATIC_DRAW,
            );

            let stroke_vbo = self
                .gl
                .create_buffer()
                .map_err(|e| RenderError::ResourceAllocationFailed(format!("static stroke_vbo: {e}")))?;
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(stroke_vbo));
            self.gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                Self::bytes_of_f32_slice(&stroke_verts),
                glow::STATIC_DRAW,
            );

            self.static_polys = Some(StaticPolygonGpu {
                origin_x,
                origin_y,
                fill_vbo,
                stroke_vbo,
                rings: uploaded,
            });
        }
        Ok(())
    }

    /// Renders a full frame using GPU-resident static polygons transformed purely by camera uniform.
    /// Zero per-frame polygon vertex upload, zero earcut, zero vertex Vec allocation!
    pub fn render_camera_frame(&mut self, frame: &CameraOverlayFrame) -> Result<(), RenderError> {
        let program = self
            .program
            .ok_or_else(|| RenderError::InitFailed("GL backend not initialized".into()))?;
        if frame.width != self.width || frame.height != self.height {
            self.resize(frame.width, frame.height)?;
        }

        unsafe {
            let [r, g, b, a] = frame.clear_rgba;
            self.gl.clear_color(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);

            self.gl.use_program(Some(program));
            if let Some(v) = self.vao {
                self.gl.bind_vertex_array(Some(v));
            }
            self.gl.uniform_2_f32(self.u_viewport.as_ref(), self.width as f32, self.height as f32);

            // 1. Textured OSM tile quads (supports UV sub-rect for seamless parent tile fallback)
            if let Some(vbo) = self.vbo {
                self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                Self::bind_pos_uv_attribs(&self.gl);
            }
            self.gl.uniform_1_f32(self.u_world_space.as_ref(), 0.0);
            self.gl.uniform_1_f32(self.u_mode.as_ref(), 0.0);
            for cmd in &frame.tiles {
                if let Some(tex) = self.textures.get(&cmd.tile_key).copied() {
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                    self.gl.uniform_4_f32(self.u_rect.as_ref(), cmd.x, cmd.y, cmd.w, cmd.h);
                    self.gl.uniform_4_f32(self.u_uv_rect.as_ref(), cmd.u0, cmd.v0, cmd.u_span, cmd.v_span);
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 6);
                }
            }
            self.gl.uniform_4_f32(self.u_uv_rect.as_ref(), 0.0, 0.0, 1.0, 1.0);

            // 2. GPU-resident static polygons transformed via `uRect = (tx, ty, scale, scale)`
            if frame.show_boundaries {
                if let Some(layer) = self.static_polys.as_ref() {
                    let ws = 256.0 * 2.0_f64.powf(frame.zoom);
                    let cx = ((frame.center_lng + 180.0) / 360.0) * ws;
                    let safe_lat = frame.center_lat.clamp(-85.0511, 85.0511);
                    let rad = safe_lat.to_radians();
                    let cy = ((1.0 - (rad.tan() + 1.0 / rad.cos()).ln() / std::f64::consts::PI) / 2.0) * ws;
                    let scale = (ws / STATIC_POLY_SCALE) as f32;
                    let tx = (layer.origin_x * ws - cx + self.width as f64 * 0.5) as f32;
                    let ty = (layer.origin_y * ws - cy + self.height as f64 * 0.5) as f32;

                    self.gl.uniform_1_f32(self.u_world_space.as_ref(), 0.0);
                    self.gl.uniform_1_f32(self.u_mode.as_ref(), 1.0);
                    self.gl.uniform_4_f32(self.u_rect.as_ref(), tx, ty, scale, scale);

                    // Fill pass (single VBO bind for all regions!)
                    self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(layer.fill_vbo));
                    Self::bind_pos_uv_attribs(&self.gl);
                    for ring in &layer.rings {
                        if ring.fill_count <= 0 {
                            continue;
                        }
                        let col = if ring.region_index == frame.selected_region_index {
                            ring.fill_selected
                        } else {
                            ring.fill_normal
                        };
                        if col[3] <= 0.0 {
                            continue;
                        }
                        self.gl.uniform_4_f32(self.u_color.as_ref(), col[0], col[1], col[2], col[3]);
                        self.gl.draw_arrays(glow::TRIANGLES, ring.fill_first, ring.fill_count);
                    }

                    // Anti-aliased SDF miter polyline stroke pass (zero jagged GL_LINE_LOOP!)
                    self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(layer.stroke_vbo));
                    Self::bind_stroke_attribs(&self.gl);
                    self.gl.uniform_1_f32(self.u_mode.as_ref(), 3.0);
                    for ring in &layer.rings {
                        if ring.stroke_count <= 0 {
                            continue;
                        }
                        let is_sel = ring.region_index == frame.selected_region_index;
                        let col = if is_sel { ring.stroke_selected } else { ring.stroke_normal };
                        let sw = if is_sel { ring.stroke_width_selected } else { ring.stroke_width_normal };
                        if col[3] <= 0.0 || sw <= 0.0 {
                            continue;
                        }
                        let half_core = (sw * 0.5).max(0.45);
                        let half_total = half_core + 0.85; // Sub-pixel AA feather zone
                        let core_ratio = (half_core / half_total).clamp(0.15, 0.92);
                        self.gl.uniform_1_f32(self.u_line_half_width.as_ref(), half_total);
                        self.gl.uniform_1_f32(self.u_line_core.as_ref(), core_ratio);
                        self.gl.uniform_4_f32(self.u_color.as_ref(), col[0], col[1], col[2], col[3]);
                        self.gl.draw_arrays(glow::TRIANGLES, ring.stroke_first, ring.stroke_count);
                    }
                }
            }

            // 3. Anti-aliased SDF circular pins with crisp white border
            if let Some(vbo) = self.vbo {
                self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                Self::bind_pos_uv_attribs(&self.gl);
            }
            self.gl.uniform_1_f32(self.u_world_space.as_ref(), 0.0);
            self.gl.uniform_1_f32(self.u_mode.as_ref(), 2.0);
            for pass_active in [false, true] {
                for pin in &frame.pins {
                    if pin.active != pass_active {
                        continue;
                    }
                    let r = pin.radius.max(4.0);
                    let [pr, pg, pb, pa] = pin.color_rgba;
                    self.gl.uniform_4_f32(
                        self.u_color.as_ref(),
                        pr as f32 / 255.0,
                        pg as f32 / 255.0,
                        pb as f32 / 255.0,
                        pa as f32 / 255.0,
                    );
                    self.gl.uniform_4_f32(self.u_rect.as_ref(), pin.x - r, pin.y - r * 2.0, r * 2.0, r * 2.0);
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 6);
                }
            }
        }
        Ok(())
    }

    /// Uploads a 16-bit `RGB565` opaque tile (50% less VRAM & faster upload on Android GLES).
    pub fn upload_tile_rgb565(&mut self, key: u64, width: u32, height: u32, rgb565: &[u8]) -> Result<(), RenderError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(2))
            .ok_or_else(|| RenderError::ResourceAllocationFailed("tile size overflow".into()))?;
        if rgb565.len() != expected {
            return Err(RenderError::ResourceAllocationFailed("rgb565 byte length mismatch".into()));
        }
        unsafe {
            let _tex = self.get_or_create_texture(key)?;
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGB as i32,
                width as i32,
                height as i32,
                0,
                glow::RGB,
                glow::UNSIGNED_SHORT_5_6_5,
                glow::PixelUnpackData::Slice(Some(rgb565)),
            );
        }
        Ok(())
    }

    unsafe fn get_or_create_texture(&mut self, key: u64) -> Result<glow::Texture, RenderError> {
        let tex = if let Some(existing) = self.textures.get(&key).copied() {
            existing
        } else {
            let created = self
                .gl
                .create_texture()
                .map_err(|e| RenderError::ResourceAllocationFailed(format!("create_texture failed: {e}")))?;
            self.textures.insert(key, created);
            created
        };
        self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        Ok(tex)
    }

    unsafe fn compile_shader(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader, RenderError> {
        let shader = gl
            .create_shader(kind)
            .map_err(|e| RenderError::InitFailed(format!("create_shader failed: {e}")))?;
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(RenderError::InitFailed(format!("shader compile failed: {log}")));
        }
        Ok(shader)
    }

    fn gl_version_at_least(version: &str, major: u32, minor: u32) -> bool {
        // Parse leading "X.Y" from strings like "3.1.0 - Build 8.15.10.2812" or "4.6.0 ...".
        let mut nums = version.split(|c: char| !c.is_ascii_digit() && c != '.').filter(|s| !s.is_empty());
        let parse = |s: Option<&str>| -> Option<u32> {
            let s = s?;
            let end = s.find('.').unwrap_or(s.len());
            s[..end].parse::<u32>().ok()
        };
        match (parse(nums.next()), parse(nums.next())) {
            (Some(vmaj), Some(vmin)) => (vmaj, vmin) >= (major, minor),
            (Some(vmaj), None) => vmaj > major,
            _ => false,
        }
    }

    unsafe fn query_info(gl: &glow::Context) -> GlDeviceInfo {
        let vendor = gl.get_parameter_string(glow::VENDOR);
        let renderer = gl.get_parameter_string(glow::RENDERER);
        let version = gl.get_parameter_string(glow::VERSION);
        let max_texture_size = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
        let is_gles = version.contains("OpenGL ES");
        GlDeviceInfo {
            vendor,
            renderer,
            version,
            is_gles,
            max_texture_size,
        }
    }

    unsafe fn bytes_of_f32_slice(slice: &[f32]) -> &[u8] {
        std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice))
    }

    unsafe fn bind_pos_uv_attribs(gl: &glow::Context) {
        let stride = (4 * std::mem::size_of::<f32>()) as i32;
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(
            1,
            2,
            glow::FLOAT,
            false,
            stride,
            (2 * std::mem::size_of::<f32>()) as i32,
        );
        gl.disable_vertex_attrib_array(2);
    }

    unsafe fn bind_stroke_attribs(gl: &glow::Context) {
        let stride = (6 * std::mem::size_of::<f32>()) as i32;
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(
            1,
            2,
            glow::FLOAT,
            false,
            stride,
            (2 * std::mem::size_of::<f32>()) as i32,
        );
        gl.enable_vertex_attrib_array(2);
        gl.vertex_attrib_pointer_f32(
            2,
            2,
            glow::FLOAT,
            false,
            stride,
            (4 * std::mem::size_of::<f32>()) as i32,
        );
    }
}

impl RenderBackend for GlMapBackend {
    fn kind(&self) -> BackendKind {
        match self.info.as_ref().map(|i| i.is_gles) {
            Some(true) => BackendKind::OpenGlEs,
            _ => BackendKind::OpenGl,
        }
    }

    fn strategy(&self) -> ExecutionStrategy {
        ExecutionStrategy::Hybrid
    }

    fn initialize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        self.width = width.max(1);
        self.height = height.max(1);

        unsafe {
            let info = Self::query_info(&self.gl);
            // GLSL 1.40 requires OpenGL 3.1+. Older desktop GL 2.1 drivers (e.g. Intel HD 3000
            // with legacy WGL) only accept ES 1.00 / GLSL 1.20 syntax.
            let gl3_desktop = !info.is_gles && Self::gl_version_at_least(&info.version, 3, 1);
            let (vs_src, fs_src) = if info.is_gles || !gl3_desktop {
                (VS_GLSL_ES100, FS_GLSL_ES100)
            } else {
                (VS_GLSL_140, FS_GLSL_140)
            };

            let vs = Self::compile_shader(&self.gl, glow::VERTEX_SHADER, vs_src)?;
            let fs = Self::compile_shader(&self.gl, glow::FRAGMENT_SHADER, fs_src)?;
            let program = self
                .gl
                .create_program()
                .map_err(|e| RenderError::InitFailed(format!("create_program failed: {e}")))?;

            self.gl.attach_shader(program, vs);
            self.gl.attach_shader(program, fs);
            self.gl.bind_attrib_location(program, 0, "aPos");
            self.gl.bind_attrib_location(program, 1, "aUv");
            self.gl.bind_attrib_location(program, 2, "aNormal");
            self.gl.link_program(program);
            self.gl.delete_shader(vs);
            self.gl.delete_shader(fs);

            if !self.gl.get_program_link_status(program) {
                let log = self.gl.get_program_info_log(program);
                self.gl.delete_program(program);
                return Err(RenderError::InitFailed(format!("program link failed: {log}")));
            }

            // VAO requires GL 3.0 / ARB_vertex_array_object. On GL 2.1 we keep global vertex attrib state.
            let vao = if gl3_desktop {
                let v = self.gl.create_vertex_array().ok();
                if let Some(v) = v {
                    self.gl.bind_vertex_array(Some(v));
                }
                v
            } else {
                None
            };
            let vbo = self
                .gl
                .create_buffer()
                .map_err(|e| RenderError::InitFailed(format!("create_buffer failed: {e}")))?;
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            self.gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                Self::bytes_of_f32_slice(&QUAD_VERTICES),
                glow::STATIC_DRAW,
            );
            Self::bind_pos_uv_attribs(&self.gl);

            let poly_vbo = self.gl.create_buffer().ok();

            self.gl.enable(glow::BLEND);
            // Keep destination alpha at 1.0 (Porter-Duff SrcOver) so polygon fills never wash out!
            self.gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            self.gl.viewport(0, 0, self.width as i32, self.height as i32);

            self.u_rect = self.gl.get_uniform_location(program, "uRect");
            self.u_uv_rect = self.gl.get_uniform_location(program, "uUvRect");
            self.u_viewport = self.gl.get_uniform_location(program, "uViewport");
            self.u_color = self.gl.get_uniform_location(program, "uColor");
            self.u_mode = self.gl.get_uniform_location(program, "uMode");
            self.u_world_space = self.gl.get_uniform_location(program, "uWorldSpace");
            self.u_line_half_width = self.gl.get_uniform_location(program, "uLineHalfWidth");
            self.u_line_core = self.gl.get_uniform_location(program, "uLineCore");
            self.program = Some(program);
            self.vao = vao;
            self.vbo = Some(vbo);
            self.poly_vbo = poly_vbo;
            self.info = Some(info);
        }
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        self.width = width.max(1);
        self.height = height.max(1);
        unsafe {
            self.gl.viewport(0, 0, self.width as i32, self.height as i32);
        }
        Ok(())
    }

    fn upload_tile(&mut self, key: u64, width: u32, height: u32, rgba: &[u8]) -> Result<(), RenderError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| RenderError::ResourceAllocationFailed("tile size overflow".into()))?;
        if rgba.len() != expected {
            return Err(RenderError::ResourceAllocationFailed("tile byte length mismatch".into()));
        }
        unsafe {
            let _ = self.get_or_create_texture(key)?;
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(rgba)),
            );
        }
        Ok(())
    }

    fn evict_tile(&mut self, key: u64) {
        if let Some(tex) = self.textures.remove(&key) {
            unsafe {
                self.gl.delete_texture(tex);
            }
        }
    }

    fn submit_scene(&mut self, scene: &SceneFrame) -> Result<(), RenderError> {
        if scene.width != self.width || scene.height != self.height {
            self.resize(scene.width, scene.height)?;
        }
        self.pending_scene = Some(scene.clone());
        Ok(())
    }

    fn render_frame(&mut self) -> Result<(), RenderError> {
        let program = self
            .program
            .ok_or_else(|| RenderError::InitFailed("GL backend not initialized".into()))?;
        let Some(scene) = self.pending_scene.as_ref() else {
            return Ok(());
        };

        unsafe {
            let [r, g, b, a] = scene.clear_rgba;
            self.gl.clear_color(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);

            self.gl.use_program(Some(program));
            if let Some(v) = self.vao {
                self.gl.bind_vertex_array(Some(v));
            }
            self.gl.uniform_2_f32(self.u_viewport.as_ref(), self.width as f32, self.height as f32);

            // 1. Textured OSM tile quads
            if let Some(vbo) = self.vbo {
                self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                Self::bind_pos_uv_attribs(&self.gl);
            }
            self.gl.uniform_1_f32(self.u_world_space.as_ref(), 0.0);
            self.gl.uniform_1_f32(self.u_mode.as_ref(), 0.0);
            self.gl.uniform_4_f32(self.u_uv_rect.as_ref(), 0.0, 0.0, 1.0, 1.0);
            for cmd in &scene.tiles {
                if let Some(tex) = self.textures.get(&cmd.tile_key).copied() {
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                    self.gl.uniform_4_f32(self.u_rect.as_ref(), cmd.x, cmd.y, cmd.w, cmd.h);
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 6);
                }
            }

            // 2. Concave-safe Polygon fills (earcutr triangulation -> TRIANGLES) & clean borders (LINE_LOOP)
            if !scene.polygons.is_empty() {
                if let Some(pvbo) = self.poly_vbo {
                    self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(pvbo));
                    Self::bind_pos_uv_attribs(&self.gl);
                    self.gl.uniform_1_f32(self.u_world_space.as_ref(), 1.0);
                    self.gl.uniform_1_f32(self.u_mode.as_ref(), 1.0);

                    for poly in &scene.polygons {
                        let n = poly.points.len();
                        if n < 3 {
                            continue;
                        }
                        // Exact ear-clipping triangulation cached by (shape_id, vertex_count)
                        // so pan/drag/pinch/zoom reuse triangles with ZERO re-triangulation!
                        if poly.fill_rgba[3] > 0 {
                            let cache_key = (poly.shape_id, n);
                            let use_cache = poly.shape_id != 0;
                            let indices_opt = if use_cache && self.earcut_cache.contains_key(&cache_key) {
                                self.earcut_cache.get(&cache_key)
                            } else {
                                self.earcut_coords.clear();
                                for pt in &poly.points {
                                    self.earcut_coords.push(pt[0] as f64);
                                    self.earcut_coords.push(pt[1] as f64);
                                }
                                if let Ok(computed) = earcutr::earcut(&self.earcut_coords, &[], 2) {
                                    if use_cache {
                                        self.earcut_cache.insert(cache_key, computed);
                                        self.earcut_cache.get(&cache_key)
                                    } else {
                                        // Uncached shape_id == 0: store under transient key 0
                                        self.earcut_cache.insert((0, n), computed);
                                        self.earcut_cache.get(&(0, n))
                                    }
                                } else {
                                    None
                                }
                            };
                            if let Some(indices) = indices_opt {
                                self.poly_scratch.clear();
                                self.poly_scratch.reserve(indices.len() * 4);
                                for &idx in indices {
                                    if idx >= n {
                                        continue;
                                    }
                                    let pt = poly.points[idx];
                                    self.poly_scratch.push(pt[0]);
                                    self.poly_scratch.push(pt[1]);
                                    self.poly_scratch.push(0.0);
                                    self.poly_scratch.push(0.0);
                                }
                                if !self.poly_scratch.is_empty() {
                                    self.gl.buffer_data_u8_slice(
                                        glow::ARRAY_BUFFER,
                                        Self::bytes_of_f32_slice(&self.poly_scratch),
                                        glow::DYNAMIC_DRAW,
                                    );
                                    let [fr, fg, fb, fa] = poly.fill_rgba;
                                    self.gl.uniform_4_f32(
                                        self.u_color.as_ref(),
                                        fr as f32 / 255.0,
                                        fg as f32 / 255.0,
                                        fb as f32 / 255.0,
                                        fa as f32 / 255.0,
                                    );
                                    self.gl.draw_arrays(
                                        glow::TRIANGLES,
                                        0,
                                        (self.poly_scratch.len() / 4) as i32,
                                    );
                                }
                            }
                        }
                        // Clean closed border outline
                        if poly.stroke_rgba[3] > 0 && poly.stroke_width > 0.0 {
                            self.poly_scratch.clear();
                            self.poly_scratch.reserve(n * 4);
                            for pt in &poly.points {
                                self.poly_scratch.push(pt[0]);
                                self.poly_scratch.push(pt[1]);
                                self.poly_scratch.push(0.0);
                                self.poly_scratch.push(0.0);
                            }
                            self.gl.buffer_data_u8_slice(
                                glow::ARRAY_BUFFER,
                                Self::bytes_of_f32_slice(&self.poly_scratch),
                                glow::DYNAMIC_DRAW,
                            );
                            let [sr, sg, sb, sa] = poly.stroke_rgba;
                            self.gl.uniform_4_f32(
                                self.u_color.as_ref(),
                                sr as f32 / 255.0,
                                sg as f32 / 255.0,
                                sb as f32 / 255.0,
                                sa as f32 / 255.0,
                            );
                            self.gl.line_width(poly.stroke_width.clamp(1.0, 6.0));
                            self.gl.draw_arrays(glow::LINE_LOOP, 0, n as i32);
                        }
                    }
                }
            }

            // 3. Anti-aliased SDF circular pins with crisp white border
            if let Some(vbo) = self.vbo {
                self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                Self::bind_pos_uv_attribs(&self.gl);
            }
            self.gl.uniform_1_f32(self.u_world_space.as_ref(), 0.0);
            self.gl.uniform_1_f32(self.u_mode.as_ref(), 2.0);
            for pass_active in [false, true] {
                for pin in &scene.pins {
                    if pin.active != pass_active {
                        continue;
                    }
                    let r = pin.radius.max(4.0);
                    let [pr, pg, pb, pa] = pin.color_rgba;
                    self.gl.uniform_4_f32(
                        self.u_color.as_ref(),
                        pr as f32 / 255.0,
                        pg as f32 / 255.0,
                        pb as f32 / 255.0,
                        pa as f32 / 255.0,
                    );
                    self.gl.uniform_4_f32(self.u_rect.as_ref(), pin.x - r, pin.y - r * 2.0, r * 2.0, r * 2.0);
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 6);
                }
            }
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        unsafe {
            for (_, tex) in self.textures.drain() {
                self.gl.delete_texture(tex);
            }
            if let Some(old) = self.static_polys.take() {
                self.gl.delete_buffer(old.fill_vbo);
                self.gl.delete_buffer(old.stroke_vbo);
            }
            if let Some(pvbo) = self.poly_vbo.take() {
                self.gl.delete_buffer(pvbo);
            }
            if let Some(vbo) = self.vbo.take() {
                self.gl.delete_buffer(vbo);
            }
            if let Some(vao) = self.vao.take() {
                self.gl.delete_vertex_array(vao);
            }
            if let Some(prog) = self.program.take() {
                self.gl.delete_program(prog);
            }
        }
        self.earcut_cache.clear();
        self.pending_scene = None;
    }
}
