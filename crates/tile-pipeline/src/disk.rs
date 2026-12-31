use ahlan_map_core::TileCoord;
use std::fs;
use std::path::{Path, PathBuf};

/// Atomic filesystem tile cache (`{root}/{z}/{x}/{y}.tile`).
/// Writes to a temporary file and renames so interrupted writes never corrupt cached tiles.
#[derive(Debug, Clone)]
pub struct DiskTileCache {
    root: PathBuf,
}

impl DiskTileCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, coord: TileCoord) -> PathBuf {
        self.root
            .join(coord.z.to_string())
            .join(coord.x.to_string())
            .join(format!("{}.tile", coord.y))
    }

    pub fn read(&self, coord: TileCoord) -> Option<Vec<u8>> {
        let p = self.path_for(coord);
        fs::read(p).ok().filter(|b| !b.is_empty())
    }

    pub fn write(&self, coord: TileCoord, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let target = self.path_for(coord);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = target.with_extension("tile.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, target)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_disk_cache_roundtrip() {
        let dir = std::env::temp_dir().join(format!("ahlan_tile_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = DiskTileCache::new(&dir);
        let coord = TileCoord { z: 8, x: 210, y: 130 };
        let payload = b"synthetic-tile-bytes";
        cache.write(coord, payload).expect("write");
        assert_eq!(cache.read(coord).as_deref(), Some(&payload[..]));
        let _ = fs::remove_dir_all(&dir);
    }
}
