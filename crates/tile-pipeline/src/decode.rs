use ahlan_map_core::TileCoord;
use std::fmt;

#[derive(Debug, Clone)]
pub struct DecodedPixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct TileDecodeError(pub String);

impl fmt::Display for TileDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tile decode failed: {}", self.0)
    }
}

impl std::error::Error for TileDecodeError {}

/// Packs `(z, x, y)` into a collision-free `u64` key (supports up to z=22).
#[inline]
pub fn tile_key(coord: TileCoord) -> u64 {
    ((coord.z as u64) << 44) | (((coord.x as u64) & 0x3F_FFFF) << 22) | ((coord.y as u64) & 0x3F_FFFF)
}

/// Decodes PNG, JPEG, or WebP tile bytes into tightly packed RGBA8 pixels.
pub fn decode_tile_bytes(bytes: &[u8]) -> Result<DecodedPixels, TileDecodeError> {
    let img = image::load_from_memory(bytes).map_err(|e| TileDecodeError(e.to_string()))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(DecodedPixels {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;

    #[test]
    fn decodes_png_and_jpeg_roundtrip() {
        let mut src = RgbaImage::new(8, 8);
        for px in src.pixels_mut() {
            *px = Rgba([183, 17, 24, 255]);
        }

        let mut png_bytes = Vec::new();
        src.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .expect("encode png");
        let decoded_png = decode_tile_bytes(&png_bytes).expect("decode png");
        assert_eq!(decoded_png.width, 8);
        assert_eq!(decoded_png.height, 8);
        assert_eq!(&decoded_png.rgba[0..4], &[183, 17, 24, 255]);

        let mut jpg_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(src)
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut jpg_bytes), ImageFormat::Jpeg)
            .expect("encode jpeg");
        let decoded_jpg = decode_tile_bytes(&jpg_bytes).expect("decode jpeg");
        assert_eq!(decoded_jpg.width, 8);
        assert_eq!(decoded_jpg.height, 8);
        assert_eq!(decoded_jpg.rgba.len(), 8 * 8 * 4);
    }
}
