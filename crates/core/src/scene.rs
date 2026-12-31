use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TileDrawCmd {
    pub tile_key: u64,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolygonDrawCmd {
    /// Optional stable identifier for caching ear-clipping triangulation across pan/zoom frames.
    #[serde(default)]
    pub shape_id: u64,
    pub points: Vec<[f32; 2]>,
    pub fill_rgba: [u8; 4],
    pub stroke_rgba: [u8; 4],
    pub stroke_width: f32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PinDrawCmd {
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub color_rgba: [u8; 4],
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneFrame {
    pub width: u32,
    pub height: u32,
    pub clear_rgba: [u8; 4],
    pub tiles: Vec<TileDrawCmd>,
    pub polygons: Vec<PolygonDrawCmd>,
    pub pins: Vec<PinDrawCmd>,
}

impl SceneFrame {
    pub fn empty(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            clear_rgba: [229, 237, 245, 255],
            tiles: Vec::new(),
            polygons: Vec::new(),
            pins: Vec::new(),
        }
    }
}
