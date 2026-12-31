use crate::cache::{ByteBudgetTileCache, CacheStats, DecodedTile, ParentFallback};
use crate::decode::{decode_tile_bytes, tile_key};
use crate::disk::DiskTileCache;
use ahlan_map_core::TileCoord;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct TileProviderConfig {
    /// Tile URL template containing `{z}`, `{x}`, `{y}`.
    pub url_template: String,
    /// Mandatory descriptive User-Agent per OSM Tile Usage Policy.
    pub user_agent: String,
    /// Optional local filesystem cache directory.
    pub disk_cache_dir: Option<PathBuf>,
    /// Memory cache byte budget (typically from `HardwareCapabilities::recommended_tile_cache_bytes`).
    pub max_memory_bytes: usize,
    /// Bounded worker threads (typically from `HardwareCapabilities::recommended_decode_threads`).
    pub worker_threads: usize,
    /// HTTP timeout per request in milliseconds.
    pub timeout_ms: u64,
    /// Allow network fetch when missing from disk cache (set `false` for pure-offline mode).
    pub allow_network: bool,
}

impl Default for TileProviderConfig {
    fn default() -> Self {
        Self {
            url_template: "https://tile.openstreetmap.org/{z}/{x}/{y}.png".to_string(),
            user_agent: "ahlan-map-engine/0.1.0 (+https://github.com/ahlanefwolf/ahlan-map-engine)".to_string(),
            disk_cache_dir: None,
            max_memory_bytes: 48 * 1024 * 1024,
            worker_threads: 3,
            timeout_ms: 10_000,
            allow_network: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PipelineStats {
    pub cache: CacheStats,
    pub in_flight: usize,
    pub decoded_count: u64,
    pub failed_count: u64,
    pub avg_decode_ms: f64,
}

struct WorkerResult {
    key: u64,
    tile: Option<DecodedTile>,
    decode_ms: f64,
}

/// Non-blocking asynchronous OSM raster tile pipeline.
/// Render thread never blocks on HTTP or PNG/JPEG/WebP decoding.
pub struct TilePipeline {
    cache: ByteBudgetTileCache,
    in_flight: HashSet<u64>,
    job_tx: Option<Sender<TileCoord>>,
    res_rx: Receiver<WorkerResult>,
    workers: Vec<JoinHandle<()>>,
    decoded_count: u64,
    failed_count: u64,
    total_decode_ms: f64,
}

impl TilePipeline {
    pub fn new(config: TileProviderConfig) -> Self {
        let cache = ByteBudgetTileCache::new(config.max_memory_bytes);
        let (job_tx, job_rx) = mpsc::channel::<TileCoord>();
        let (res_tx, res_rx) = mpsc::channel::<WorkerResult>();
        let shared_rx = Arc::new(Mutex::new(job_rx));
        let disk_cache = config.disk_cache_dir.clone().map(DiskTileCache::new);

        let worker_count = config.worker_threads.max(1);
        let mut workers = Vec::with_capacity(worker_count);

        for _ in 0..worker_count {
            let rx = Arc::clone(&shared_rx);
            let tx = res_tx.clone();
            let cfg = config.clone();
            let disk = disk_cache.clone();

            let handle = thread::spawn(move || {
                let agent = ureq::AgentBuilder::new()
                    .timeout(Duration::from_millis(cfg.timeout_ms.max(1000)))
                    .user_agent(&cfg.user_agent)
                    .build();

                loop {
                    let coord = {
                        let Ok(guard) = rx.lock() else {
                            break;
                        };
                        match guard.recv() {
                            Ok(c) => c,
                            Err(_) => break,
                        }
                    };

                    let key = tile_key(coord);
                    let raw_bytes = disk
                        .as_ref()
                        .and_then(|d| d.read(coord))
                        .or_else(|| {
                            if !cfg.allow_network {
                                return None;
                            }
                            let url = cfg
                                .url_template
                                .replace("{z}", &coord.z.to_string())
                                .replace("{x}", &coord.x.to_string())
                                .replace("{y}", &coord.y.to_string());
                            let resp = agent.get(&url).call().ok()?;
                            let mut buf = Vec::new();
                            use std::io::Read;
                            resp.into_reader().read_to_end(&mut buf).ok()?;
                            if !buf.is_empty() {
                                if let Some(d) = &disk {
                                    let _ = d.write(coord, &buf);
                                }
                                Some(buf)
                            } else {
                                None
                            }
                        });

                    let Some(bytes) = raw_bytes else {
                        let _ = tx.send(WorkerResult {
                            key,
                            tile: None,
                            decode_ms: 0.0,
                        });
                        continue;
                    };

                    let t_dec = Instant::now();
                    let decoded = decode_tile_bytes(&bytes).ok().map(|px| DecodedTile {
                        coord,
                        key,
                        width: px.width,
                        height: px.height,
                        rgba: Arc::new(px.rgba),
                    });
                    let decode_ms = t_dec.elapsed().as_secs_f64() * 1000.0;

                    let _ = tx.send(WorkerResult {
                        key,
                        tile: decoded,
                        decode_ms,
                    });
                }
            });
            workers.push(handle);
        }

        Self {
            cache,
            in_flight: HashSet::new(),
            job_tx: Some(job_tx),
            res_rx,
            workers,
            decoded_count: 0,
            failed_count: 0,
            total_decode_ms: 0.0,
        }
    }

    /// Returns cached tile immediately if resident; otherwise queues async fetch/decode (deduplicated).
    pub fn request_tile(&mut self, coord: TileCoord) -> Option<DecodedTile> {
        let key = tile_key(coord);
        if let Some(hit) = self.cache.get(key) {
            return Some(hit);
        }
        if self.in_flight.insert(key) {
            if let Some(tx) = &self.job_tx {
                if tx.send(coord).is_err() {
                    self.in_flight.remove(&key);
                }
            }
        }
        None
    }

    pub fn find_parent_fallback(&self, coord: TileCoord, max_levels: u8) -> Option<ParentFallback> {
        self.cache.find_parent_fallback(coord, max_levels)
    }

    /// Non-blocking drain of completed worker tiles into the LRU cache.
    /// Returns `(newly_ready_tiles, evicted_keys_to_drop_from_gpu)`.
    pub fn drain_completed(&mut self) -> (Vec<DecodedTile>, Vec<u64>) {
        let mut ready = Vec::new();
        let mut evicted = Vec::new();
        while let Ok(res) = self.res_rx.try_recv() {
            self.in_flight.remove(&res.key);
            match res.tile {
                Some(tile) => {
                    self.decoded_count += 1;
                    self.total_decode_ms += res.decode_ms;
                    ready.push(tile.clone());
                    evicted.extend(self.cache.insert(tile));
                }
                None => {
                    self.failed_count += 1;
                }
            }
        }
        (ready, evicted)
    }

    pub fn set_memory_budget(&mut self, max_bytes: usize) -> Vec<u64> {
        self.cache.set_max_bytes(max_bytes)
    }

    pub fn stats(&self) -> PipelineStats {
        PipelineStats {
            cache: self.cache.stats(),
            in_flight: self.in_flight.len(),
            decoded_count: self.decoded_count,
            failed_count: self.failed_count,
            avg_decode_ms: if self.decoded_count > 0 {
                self.total_decode_ms / self.decoded_count as f64
            } else {
                0.0
            },
        }
    }
}

impl Drop for TilePipeline {
    fn drop(&mut self) {
        // Close sender so worker threads wake up and exit cleanly.
        self.job_tx.take();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::fs;
    use std::io::Cursor;

    #[test]
    fn offline_pipeline_loads_and_caches_from_disk_without_network() {
        let dir = std::env::temp_dir().join(format!("ahlan_pipeline_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let coord = TileCoord { z: 8, x: 211, y: 129 };

        let mut img = RgbaImage::new(16, 16);
        for p in img.pixels_mut() {
            *p = Rgba([40, 120, 220, 255]);
        }
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .expect("encode png");
        DiskTileCache::new(&dir).write(coord, &png_bytes).expect("seed disk");

        let mut pipeline = TilePipeline::new(TileProviderConfig {
            disk_cache_dir: Some(dir.clone()),
            allow_network: false,
            worker_threads: 2,
            ..TileProviderConfig::default()
        });

        // First request misses memory & enqueues disk decode
        assert!(pipeline.request_tile(coord).is_none());
        // Duplicate request is deduplicated
        assert!(pipeline.request_tile(coord).is_none());
        assert_eq!(pipeline.stats().in_flight, 1);

        let mut got = false;
        for _ in 0..50 {
            let (ready, _) = pipeline.drain_completed();
            if !ready.is_empty() {
                assert_eq!(ready[0].width, 16);
                assert_eq!(&ready[0].rgba[0..4], &[40, 120, 220, 255]);
                got = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(got, "expected offline tile decode result");

        // Second request hits memory immediately
        assert!(pipeline.request_tile(coord).is_some());
        assert!(pipeline.stats().cache.hit_ratio > 0.0);

        drop(pipeline);
        let _ = fs::remove_dir_all(&dir);
    }
}
