use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

pub const TILE_SIZE: f64 = 256.0;
pub const MIN_ZOOM: f64 = 0.0;
pub const MAX_ZOOM: f64 = 19.0;
const MAX_MERCATOR_LAT: f64 = 85.05112878;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TileCoord {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibleTileRange {
    pub z: u8,
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct MapCamera {
    pub center_lat: f64,
    pub center_lng: f64,
    pub zoom: f64,
    pub rotation_rad: f64,
    pub dpi_scale: f64,
}

impl Default for MapCamera {
    fn default() -> Self {
        Self {
            center_lat: -3.0926,
            center_lng: 115.2838,
            zoom: 8.0,
            rotation_rad: 0.0,
            dpi_scale: 1.0,
        }
    }
}

impl MapCamera {
    pub fn lng_to_norm_x(lng: f64) -> f64 {
        (lng + 180.0) / 360.0
    }

    pub fn lat_to_norm_y(lat: f64) -> f64 {
        let clamped = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
        let rad = clamped.to_radians();
        (1.0 - (rad.tan() + 1.0 / rad.cos()).ln() / PI) / 2.0
    }

    pub fn norm_x_to_lng(nx: f64) -> f64 {
        nx * 360.0 - 180.0
    }

    pub fn norm_y_to_lat(ny: f64) -> f64 {
        let n = PI - 2.0 * PI * ny;
        (n.sinh().atan() * 180.0 / PI).clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT)
    }

    pub fn visible_tiles(&self, viewport_w: f64, viewport_h: f64) -> VisibleTileRange {
        let z = self.zoom.round().clamp(MIN_ZOOM, MAX_ZOOM) as u8;
        let max_tile = 1i32 << z;
        let world_px = TILE_SIZE * f64::from(max_tile);
        let cx = Self::lng_to_norm_x(self.center_lng) * world_px;
        let cy = Self::lat_to_norm_y(self.center_lat) * world_px;
        let half_w = viewport_w * 0.5;
        let half_h = viewport_h * 0.5;

        VisibleTileRange {
            z,
            min_x: ((cx - half_w) / TILE_SIZE).floor() as i32,
            max_x: ((cx + half_w) / TILE_SIZE).ceil() as i32,
            min_y: (((cy - half_h) / TILE_SIZE).floor() as i32).max(0),
            max_y: (((cy + half_h) / TILE_SIZE).ceil() as i32).min(max_tile - 1),
        }
    }

    pub fn wrap_tile_x(x: i32, z: u8) -> u32 {
        let max_tile = 1i32 << z;
        (((x % max_tile) + max_tile) % max_tile) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mercator_roundtrip_is_accurate() {
        let lat = -3.0926;
        let lng = 115.2838;
        let back_lat = MapCamera::norm_y_to_lat(MapCamera::lat_to_norm_y(lat));
        let back_lng = MapCamera::norm_x_to_lng(MapCamera::lng_to_norm_x(lng));
        assert!((back_lat - lat).abs() < 1e-6);
        assert!((back_lng - lng).abs() < 1e-6);
    }

    #[test]
    fn visible_tiles_handles_viewport_bounds() {
        let cam = MapCamera::default();
        let range = cam.visible_tiles(1280.0, 720.0);
        assert_eq!(range.z, 8);
        assert!(range.max_x >= range.min_x);
        assert!(range.max_y >= range.min_y);
        assert!(range.min_y >= 0);
    }
}
