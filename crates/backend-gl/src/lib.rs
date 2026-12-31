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

/// Window-system-agnostic OpenGL / OpenGL ES backend built on `glow`.
/// Supports:
/// - Textured OSM raster tile quads (RGBA8 & RGB565 for low-RAM Android GPUs)
/// - Filled & stroked polygon overlays (dynamic GPU vertex buffer, zero HWUI Path tessellation)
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
    u_rect: Option<glow::UniformLocation>,
    u_viewport: Option<glow::UniformLocation>,
    u_color: Option<glow::UniformLocation>,
    u_mode: Option<glow::UniformLocation>,
    u_world_space: Option<glow::UniformLocation>,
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

// uMode: 0.0 = textured tile, 1.0 = solid color polygon, 2.0 = SDF circle pin with white border
const VS_GLSL_ES100: &str = r#"
attribute vec2 aPos;
attribute vec2 aUv;
uniform vec4 uRect;
uniform vec2 uViewport;
uniform float uWorldSpace;
varying vec2 vUv;
void main() {
    vec2 px = mix(uRect.xy + aPos * uRect.zw, aPos, uWorldSpace);
    vec2 ndc = (px / uViewport) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
    vUv = aUv;
}
"#;

const FS_GLSL_ES100: &str = r#"
precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec4 uColor;
uniform float uMode;
void main() {
    if (uMode < 0.5) {
        gl_FragColor = texture2D(uTex, vUv);
    } else if (uMode < 1.5) {
        gl_FragColor = uColor;
    } else {
        float dist = length(vUv - vec2(0.5, 0.5));
        float outer = 1.0 - smoothstep(0.45, 0.50, dist);
        float border = smoothstep(0.36, 0.40, dist);
        vec3 rgb = mix(uColor.rgb, vec3(1.0, 1.0, 1.0), border);
        gl_FragColor = vec4(rgb, uColor.a * outer);
    }
}
"#;

const VS_GLSL_140: &str = r#"
#version 140
in vec2 aPos;
in vec2 aUv;
uniform vec4 uRect;
uniform vec2 uViewport;
uniform float uWorldSpace;
out vec2 vUv;
void main() {
    vec2 px = mix(uRect.xy + aPos * uRect.zw, aPos, uWorldSpace);
    vec2 ndc = (px / uViewport) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
    vUv = aUv;
}
"#;

const FS_GLSL_140: &str = r#"
#version 140
in vec2 vUv;
uniform sampler2D uTex;
uniform vec4 uColor;
uniform float uMode;
out vec4 fragColor;
void main() {
    if (uMode < 0.5) {
        fragColor = texture(uTex, vUv);
    } else if (uMode < 1.5) {
        fragColor = uColor;
    } else {
        float dist = length(vUv - vec2(0.5, 0.5));
        float outer = 1.0 - smoothstep(0.45, 0.50, dist);
        float border = smoothstep(0.36, 0.40, dist);
        vec3 rgb = mix(uColor.rgb, vec3(1.0, 1.0, 1.0), border);
        fragColor = vec4(rgb, uColor.a * outer);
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
            u_rect: None,
            u_viewport: None,
            u_color: None,
            u_mode: None,
            u_world_space: None,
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
            let (vs_src, fs_src) = if info.is_gles {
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
            self.gl.link_program(program);
            self.gl.delete_shader(vs);
            self.gl.delete_shader(fs);

            if !self.gl.get_program_link_status(program) {
                let log = self.gl.get_program_info_log(program);
                self.gl.delete_program(program);
                return Err(RenderError::InitFailed(format!("program link failed: {log}")));
            }

            let vao = self.gl.create_vertex_array().ok();
            if let Some(v) = vao {
                self.gl.bind_vertex_array(Some(v));
            }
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
            self.gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            self.gl.viewport(0, 0, self.width as i32, self.height as i32);

            self.u_rect = self.gl.get_uniform_location(program, "uRect");
            self.u_viewport = self.gl.get_uniform_location(program, "uViewport");
            self.u_color = self.gl.get_uniform_location(program, "uColor");
            self.u_mode = self.gl.get_uniform_location(program, "uMode");
            self.u_world_space = self.gl.get_uniform_location(program, "uWorldSpace");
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
