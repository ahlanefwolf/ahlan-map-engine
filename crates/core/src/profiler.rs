use serde::{Deserialize, Serialize};

const DEFAULT_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FrameMetricsSnapshot {
    pub sample_count: usize,
    pub avg_frame_ms: f64,
    pub p50_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    pub estimated_fps: f64,
}

/// Fixed-capacity ring buffer for allocation-free frame time recording.
pub struct FrameProfiler {
    samples_ms: Vec<f64>,
    scratch: Vec<f64>,
    cursor: usize,
    count: usize,
}

impl Default for FrameProfiler {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }
}

impl FrameProfiler {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(8);
        Self {
            samples_ms: vec![0.0; cap],
            scratch: Vec::with_capacity(cap),
            cursor: 0,
            count: 0,
        }
    }

    /// Records a single frame duration in milliseconds without heap allocation.
    #[inline]
    pub fn record_frame_ms(&mut self, duration_ms: f64) {
        self.samples_ms[self.cursor] = duration_ms.max(0.0);
        self.cursor = (self.cursor + 1) % self.samples_ms.len();
        if self.count < self.samples_ms.len() {
            self.count += 1;
        }
    }

    pub fn snapshot(&mut self) -> FrameMetricsSnapshot {
        if self.count == 0 {
            return FrameMetricsSnapshot {
                sample_count: 0,
                avg_frame_ms: 0.0,
                p50_frame_ms: 0.0,
                p95_frame_ms: 0.0,
                p99_frame_ms: 0.0,
                estimated_fps: 0.0,
            };
        }
        self.scratch.clear();
        let mut sum = 0.0;
        for i in 0..self.count {
            let v = self.samples_ms[i];
            sum += v;
            self.scratch.push(v);
        }
        self.scratch.sort_by(|a, b| a.total_cmp(b));

        let avg = sum / (self.count as f64);
        let pct = |p: f64| -> f64 {
            let idx = ((self.count as f64 - 1.0) * p).round() as usize;
            self.scratch[idx.min(self.count - 1)]
        };

        FrameMetricsSnapshot {
            sample_count: self.count,
            avg_frame_ms: avg,
            p50_frame_ms: pct(0.50),
            p95_frame_ms: pct(0.95),
            p99_frame_ms: pct(0.99),
            estimated_fps: if avg > 0.0 { 1000.0 / avg } else { 0.0 },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiler_computes_percentiles() {
        let mut p = FrameProfiler::with_capacity(100);
        for ms in 1..=100 {
            p.record_frame_ms(ms as f64);
        }
        let s = p.snapshot();
        assert_eq!(s.sample_count, 100);
        assert!((s.p50_frame_ms - 50.0).abs() <= 1.0);
        assert!((s.p95_frame_ms - 95.0).abs() <= 1.0);
        assert!((s.p99_frame_ms - 99.0).abs() <= 1.0);
    }
}
