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
/// Works on both Desktop OpenGL (including legacy GPUs) and Android GLES 2/3
/// by injecting an active `glow::Context` from the host surface (EGL/GLX/WGL/CGL).
pub struct GlMapBackend {
    gl: glow::Context,
    info: Option<GlDeviceInfo>,
    width: u32,
    height: u32,
    program: Option<glow::Program>,
    vao: Option<glow::VertexArray>,
    vbo: Option<glow::Buffer>,
    u_rect: Option<glow::UniformLocation>,
    u_viewport: Option<glow::UniformLocation>,
    u_color: Option<glow::UniformLocation>,
    u_use_tex: Option<glow::UniformLocation>,
    textures: HashMap<u64, glow::Texture>,
    pending_scene: Option<SceneFrame>,
}

// Safety: host guarantees GL context is bound on the owning render thread.
unsafe impl Send for GlMapBackend {}

const QUAD_VERTICES: [f32; 24] = [
    // pos (x, y), uv (u, v)
    0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 1.0, 0.0,
    1.0, 1.0, 1.0, 1.0,
    0.0, 0.0, 0.0, 0.0,
    1.0, 1.0, 1.0, 1.0,
    0.0, 1.0, 0.0, 1.0,
];

const VS_GLSL_ES100: &str = r#"
attribute vec2 aPos;
attribute vec2 aUv;
uniform vec4 uRect;
uniform vec2 uViewport;
varying vec2 vUv;
void main() {
    vec2 px = uRect.xy + aPos * uRect.zw;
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
uniform float uUseTex;
void main() {
    vec4 texCol = texture2D(uTex, vUv);
    gl_FragColor = mix(uColor, texCol, uUseTex);
}
"#;

const VS_GLSL_140: &str = r#"
#version 140
in vec2 aPos;
in vec2 aUv;
uniform vec4 uRect;
uniform vec2 uViewport;
out vec2 vUv;
void main() {
    vec2 px = uRect.xy + aPos * uRect.zw;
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
uniform float uUseTex;
out vec4 fragColor;
void main() {
    vec4 texCol = texture(uTex, vUv);
    fragColor = mix(uColor, texCol, uUseTex);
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
            u_rect: None,
            u_viewport: None,
            u_color: None,
            u_use_tex: None,
            textures: HashMap::new(),
            pending_scene: None,
        }
    }

    pub fn device_info(&self) -> Option<&GlDeviceInfo> {
        self.info.as_ref()
    }

    pub fn cached_texture_count(&self) -> usize {
        self.textures.len()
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

            let stride = (4 * std::mem::size_of::<f32>()) as i32;
            self.gl.enable_vertex_attrib_array(0);
            self.gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            self.gl.enable_vertex_attrib_array(1);
            self.gl.vertex_attrib_pointer_f32(
                1,
                2,
                glow::FLOAT,
                false,
                stride,
                (2 * std::mem::size_of::<f32>()) as i32,
            );

            self.gl.enable(glow::BLEND);
            self.gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            self.gl.viewport(0, 0, self.width as i32, self.height as i32);

            self.u_rect = self.gl.get_uniform_location(program, "uRect");
            self.u_viewport = self.gl.get_uniform_location(program, "uViewport");
            self.u_color = self.gl.get_uniform_location(program, "uColor");
            self.u_use_tex = self.gl.get_uniform_location(program, "uUseTex");
            self.program = Some(program);
            self.vao = vao;
            self.vbo = Some(vbo);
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
            self.gl.uniform_1_f32(self.u_use_tex.as_ref(), 1.0);
            for cmd in &scene.tiles {
                if let Some(tex) = self.textures.get(&cmd.tile_key).copied() {
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                    self.gl.uniform_4_f32(self.u_rect.as_ref(), cmd.x, cmd.y, cmd.w, cmd.h);
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 6);
                }
            }

            // 2. Pin quads (Stage 3 adds SDF circle shader + polygon triangulation)
            self.gl.uniform_1_f32(self.u_use_tex.as_ref(), 0.0);
            for pin in &scene.pins {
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
        Ok(())
    }

    fn shutdown(&mut self) {
        unsafe {
            for (_, tex) in self.textures.drain() {
                self.gl.delete_texture(tex);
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
        self.pending_scene = None;
    }
}
