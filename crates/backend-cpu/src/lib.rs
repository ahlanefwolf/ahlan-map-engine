use ahlan_map_core::{BackendKind, ExecutionStrategy, RenderBackend, RenderError, SceneFrame};
use std::collections::HashMap;
use tiny_skia::{
    Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform,
};

/// Pure-Rust software rasterization backend powered by `tiny-skia`.
/// Always available as the safe baseline & fallback when GPU drivers are missing or unstable.
pub struct CpuRasterBackend {
    framebuffer: Option<Pixmap>,
    tiles: HashMap<u64, Pixmap>,
    pending_scene: Option<SceneFrame>,
}

impl Default for CpuRasterBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuRasterBackend {
    pub fn new() -> Self {
        Self {
            framebuffer: None,
            tiles: HashMap::new(),
            pending_scene: None,
        }
    }

    pub fn framebuffer_rgba(&self) -> Option<&[u8]> {
        self.framebuffer.as_ref().map(|p| p.data())
    }

    pub fn cached_tile_count(&self) -> usize {
        self.tiles.len()
    }
}

fn to_skia_color(rgba: [u8; 4]) -> Color {
    Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3])
}

impl RenderBackend for CpuRasterBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Cpu
    }

    fn strategy(&self) -> ExecutionStrategy {
        ExecutionStrategy::Cpu
    }

    fn initialize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        let w = width.max(1);
        let h = height.max(1);
        let fb = Pixmap::new(w, h).ok_or_else(|| {
            RenderError::ResourceAllocationFailed(format!("failed to allocate CPU pixmap {w}x{h}"))
        })?;
        self.framebuffer = Some(fb);
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        if let Some(fb) = &self.framebuffer {
            if fb.width() == width.max(1) && fb.height() == height.max(1) {
                return Ok(());
            }
        }
        self.initialize(width, height)
    }

    fn upload_tile(&mut self, key: u64, width: u32, height: u32, rgba: &[u8]) -> Result<(), RenderError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| RenderError::ResourceAllocationFailed("tile size overflow".into()))?;
        if rgba.len() != expected {
            return Err(RenderError::ResourceAllocationFailed(format!(
                "tile byte length mismatch: expected {expected}, got {}",
                rgba.len()
            )));
        }
        let mut pixmap = Pixmap::new(width, height).ok_or_else(|| {
            RenderError::ResourceAllocationFailed(format!("failed to allocate tile {width}x{height}"))
        })?;
        // Premultiply RGBA into tiny-skia pixmap layout
        let dst = pixmap.data_mut();
        for (s, d) in rgba.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            let a = s[3] as u32;
            if a == 255 {
                d.copy_from_slice(s);
            } else if a == 0 {
                d.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                d[0] = ((s[0] as u32 * a + 127) / 255) as u8;
                d[1] = ((s[1] as u32 * a + 127) / 255) as u8;
                d[2] = ((s[2] as u32 * a + 127) / 255) as u8;
                d[3] = a as u8;
            }
        }
        self.tiles.insert(key, pixmap);
        Ok(())
    }

    fn evict_tile(&mut self, key: u64) {
        self.tiles.remove(&key);
    }

    fn submit_scene(&mut self, scene: &SceneFrame) -> Result<(), RenderError> {
        self.resize(scene.width, scene.height)?;
        self.pending_scene = Some(scene.clone());
        Ok(())
    }

    fn render_frame(&mut self) -> Result<(), RenderError> {
        let fb = self
            .framebuffer
            .as_mut()
            .ok_or_else(|| RenderError::InitFailed("CPU backend not initialized".into()))?;
        let Some(scene) = self.pending_scene.as_ref() else {
            return Ok(());
        };

        fb.fill(to_skia_color(scene.clear_rgba));

        // 1. Draw OSM raster tiles
        let tile_paint = PixmapPaint {
            opacity: 1.0,
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        for cmd in &scene.tiles {
            if let Some(tile) = self.tiles.get(&cmd.tile_key) {
                let sx = cmd.w / (tile.width() as f32).max(1.0);
                let sy = cmd.h / (tile.height() as f32).max(1.0);
                let tx = Transform::from_scale(sx, sy).post_translate(cmd.x, cmd.y);
                fb.draw_pixmap(0, 0, tile.as_ref(), &tile_paint, tx, None);
            }
        }

        // 2. Draw region polygons
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        for poly in &scene.polygons {
            if poly.points.len() < 3 {
                continue;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(poly.points[0][0], poly.points[0][1]);
            for pt in &poly.points[1..] {
                pb.line_to(pt[0], pt[1]);
            }
            pb.close();
            let Some(path) = pb.finish() else {
                continue;
            };
            if poly.fill_rgba[3] > 0 {
                paint.set_color(to_skia_color(poly.fill_rgba));
                fb.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
            if poly.stroke_rgba[3] > 0 && poly.stroke_width > 0.0 {
                paint.set_color(to_skia_color(poly.stroke_rgba));
                let stroke = Stroke {
                    width: poly.stroke_width,
                    ..Stroke::default()
                };
                fb.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }

        // 3. Draw pins (active pins last so they stay on top)
        for pass_active in [false, true] {
            for pin in &scene.pins {
                if pin.active != pass_active {
                    continue;
                }
                let r = pin.radius.max(4.0);
                let cy = pin.y - r - 6.0;

                if pin.active {
                    if let Some(halo) = PathBuilder::from_circle(pin.x, cy, r + 5.0) {
                        paint.set_color(Color::from_rgba8(183, 17, 24, 68));
                        fb.fill_path(&halo, &paint, FillRule::Winding, Transform::identity(), None);
                    }
                }

                // Tail triangle
                let mut tail = PathBuilder::new();
                tail.move_to(pin.x - r * 0.52, cy + r * 0.55);
                tail.line_to(pin.x + r * 0.52, cy + r * 0.55);
                tail.line_to(pin.x, pin.y);
                tail.close();
                if let Some(tail_path) = tail.finish() {
                    paint.set_color(to_skia_color(pin.color_rgba));
                    fb.fill_path(&tail_path, &paint, FillRule::Winding, Transform::identity(), None);
                }

                // White border & colored inner circle
                if let Some(outer) = PathBuilder::from_circle(pin.x, cy, r) {
                    paint.set_color(Color::WHITE);
                    fb.fill_path(&outer, &paint, FillRule::Winding, Transform::identity(), None);
                }
                if let Some(inner) = PathBuilder::from_circle(pin.x, cy, (r - 2.4).max(1.0)) {
                    paint.set_color(to_skia_color(pin.color_rgba));
                    fb.fill_path(&inner, &paint, FillRule::Winding, Transform::identity(), None);
                }
            }
        }

        Ok(())
    }

    fn shutdown(&mut self) {
        self.tiles.clear();
        self.pending_scene = None;
        self.framebuffer = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahlan_map_core::{PinDrawCmd, PolygonDrawCmd, TileDrawCmd};

    #[test]
    fn renders_tile_polygon_and_pin_pixels() {
        let mut backend = CpuRasterBackend::new();
        backend.initialize(256, 256).expect("init");

        // Green solid tile 16x16
        let mut tile_rgba = vec![0u8; 16 * 16 * 4];
        for px in tile_rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 180, 90, 255]);
        }
        backend.upload_tile(1, 16, 16, &tile_rgba).expect("upload");
        assert_eq!(backend.cached_tile_count(), 1);

        let scene = SceneFrame {
            width: 256,
            height: 256,
            clear_rgba: [10, 20, 30, 255],
            tiles: vec![TileDrawCmd {
                tile_key: 1,
                x: 0.0,
                y: 0.0,
                w: 64.0,
                h: 64.0,
            }],
            polygons: vec![PolygonDrawCmd {
                shape_id: 1,
                points: vec![[80.0, 80.0], [180.0, 80.0], [180.0, 180.0], [80.0, 180.0]],
                fill_rgba: [200, 40, 40, 180],
                stroke_rgba: [255, 255, 255, 255],
                stroke_width: 2.0,
            }],
            pins: vec![PinDrawCmd {
                x: 200.0,
                y: 200.0,
                radius: 14.0,
                color_rgba: [183, 17, 24, 255],
                active: true,
            }],
        };

        backend.submit_scene(&scene).expect("submit");
        backend.render_frame().expect("render");
        let fb = backend.framebuffer_rgba().expect("fb");

        // Top-left pixel inside tile should be green
        assert_eq!(&fb[0..4], &[20, 180, 90, 255]);

        // Inside pin circle (200, 200 - 14 - 6 = 180) should be HPF red
        let idx = ((180 * 256) + 200) * 4;
        assert_eq!(fb[idx], 183);
        assert_eq!(fb[idx + 1], 17);
        assert_eq!(fb[idx + 2], 24);

        backend.evict_tile(1);
        assert_eq!(backend.cached_tile_count(), 0);
        backend.shutdown();
        assert!(backend.framebuffer_rgba().is_none());
    }
}
