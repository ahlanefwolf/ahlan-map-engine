use ahlan_map_core::TileCoord;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct DecodedTile {
    pub coord: TileCoord,
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

impl DecodedTile {
    #[inline]
    pub fn byte_size(&self) -> usize {
        self.rgba.len()
    }
}

#[derive(Debug, Clone)]
pub struct ParentFallback {
    pub tile: DecodedTile,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CacheStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub hit_ratio: f64,
}

/// Adaptive byte-budget LRU cache for decoded raster tiles.
/// Uses `u64` packed keys and tracks exact byte usage, hits, misses, and evictions.
pub struct ByteBudgetTileCache {
    max_bytes: usize,
    used_bytes: usize,
    entries: HashMap<u64, DecodedTile>,
    lru_order: VecDeque<u64>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl ByteBudgetTileCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(64 * 1024),
            used_bytes: 0,
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn set_max_bytes(&mut self, max_bytes: usize) -> Vec<u64> {
        self.max_bytes = max_bytes.max(64 * 1024);
        self.evict_over_budget()
    }

    #[inline]
    fn touch(&mut self, key: u64) {
        if let Some(pos) = self.lru_order.iter().position(|&k| k == key) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(key);
    }

    pub fn get(&mut self, key: u64) -> Option<DecodedTile> {
        if let Some(tile) = self.entries.get(&key).cloned() {
            self.hits += 1;
            self.touch(key);
            Some(tile)
        } else {
            self.misses += 1;
            None
        }
    }

    pub fn peek(&self, key: u64) -> Option<&DecodedTile> {
        self.entries.get(&key)
    }

    /// Inserts a tile and returns keys evicted to respect the byte budget.
    pub fn insert(&mut self, tile: DecodedTile) -> Vec<u64> {
        let key = tile.key;
        let new_bytes = tile.byte_size();
        if let Some(old) = self.entries.insert(key, tile) {
            self.used_bytes = self.used_bytes.saturating_sub(old.byte_size());
            if let Some(pos) = self.lru_order.iter().position(|&k| k == key) {
                self.lru_order.remove(pos);
            }
        }
        self.used_bytes = self.used_bytes.saturating_add(new_bytes);
        self.lru_order.push_back(key);
        self.evict_over_budget()
    }

    fn evict_over_budget(&mut self) -> Vec<u64> {
        let mut evicted = Vec::new();
        while self.used_bytes > self.max_bytes && self.entries.len() > 1 {
            let Some(oldest) = self.lru_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_size());
                self.evictions += 1;
                evicted.push(oldest);
            }
        }
        evicted
    }

    /// Finds the nearest cached parent tile and returns the exact normalized UV sub-rect.
    pub fn find_parent_fallback(&self, coord: TileCoord, max_levels: u8) -> Option<ParentFallback> {
        for d in 1..=max_levels {
            if coord.z < d {
                break;
            }
            let pz = coord.z - d;
            let factor = 1u32 << d;
            let px = coord.x >> d;
            let py = coord.y >> d;
            let pkey = crate::decode::tile_key(TileCoord { z: pz, x: px, y: py });
            if let Some(parent) = self.entries.get(&pkey) {
                let sub_x = coord.x % factor;
                let sub_y = coord.y % factor;
                let step = 1.0 / (factor as f32);
                return Some(ParentFallback {
                    tile: parent.clone(),
                    u0: sub_x as f32 * step,
                    v0: sub_y as f32 * step,
                    u1: (sub_x + 1) as f32 * step,
                    v1: (sub_y + 1) as f32 * step,
                });
            }
        }
        None
    }

    pub fn stats(&self) -> CacheStats {
        let total = self.hits + self.misses;
        CacheStats {
            entries: self.entries.len(),
            used_bytes: self.used_bytes,
            max_bytes: self.max_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            hit_ratio: if total > 0 {
                self.hits as f64 / total as f64
            } else {
                0.0
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tile_key;

    fn make_tile(z: u8, x: u32, y: u32, bytes: usize) -> DecodedTile {
        let coord = TileCoord { z, x, y };
        DecodedTile {
            coord,
            key: tile_key(coord),
            width: 16,
            height: 16,
            rgba: Arc::new(vec![0u8; bytes]),
        }
    }

    #[test]
    fn evicts_least_recently_used_when_over_budget() {
        let mut cache = ByteBudgetTileCache::new(64 * 1024);
        let t1 = make_tile(5, 1, 1, 30 * 1024);
        let t2 = make_tile(5, 2, 1, 30 * 1024);
        let t3 = make_tile(5, 3, 1, 30 * 1024);
        cache.insert(t1.clone());
        cache.insert(t2.clone());
        // Touch t1 so t2 becomes oldest
        assert!(cache.get(t1.key).is_some());
        let evicted = cache.insert(t3.clone());
        assert_eq!(evicted, vec![t2.key]);
        assert!(cache.get(t2.key).is_none());
        assert!(cache.peek(t1.key).is_some());
        assert!(cache.peek(t3.key).is_some());
        assert_eq!(cache.stats().evictions, 1);
    }

    #[test]
    fn computes_exact_parent_fallback_uv() {
        let mut cache = ByteBudgetTileCache::new(1024 * 1024);
        let parent = make_tile(8, 10, 20, 1024);
        cache.insert(parent);
        let child = TileCoord { z: 9, x: 21, y: 40 };
        let fb = cache.find_parent_fallback(child, 2).expect("parent fallback");
        assert!((fb.u0 - 0.5).abs() < 1e-6);
        assert!((fb.u1 - 1.0).abs() < 1e-6);
        assert!((fb.v0 - 0.0).abs() < 1e-6);
        assert!((fb.v1 - 0.5).abs() < 1e-6);
    }
}
