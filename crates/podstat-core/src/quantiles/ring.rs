// SPDX-License-Identifier: 0BSD
//! Zero-allocation fixed-size sample ring for exact 5-minute bucket quantiles.

use super::{DdSketch, QuantileSummary};

const RING_CAP: usize = 32;

/// Fixed inline ring buffer with automatic `DdSketch` spillover past 32 samples.
#[derive(Debug, Clone, PartialEq)]
pub struct SmallRing {
    values: [f32; RING_CAP],
    len: u8,
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
    overflow: Option<DdSketch>,
}

impl Default for SmallRing {
    fn default() -> Self {
        Self::new()
    }
}

impl SmallRing {
    /// Creates an empty ring buffer.
    pub fn new() -> Self {
        Self {
            values: [0.0; RING_CAP],
            len: 0,
            count: 0,
            sum: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            overflow: None,
        }
    }

    /// Pushes one finite sample into the ring. Ignores non-finite values.
    pub fn push(&mut self, v: f64) {
        if !v.is_finite() {
            return;
        }
        if let Some(sketch) = &mut self.overflow {
            sketch.add(v);
        } else if usize::from(self.len) < RING_CAP {
            let slot = usize::from(self.len);
            self.values[slot] = v as f32;
            self.len += 1;
        } else {
            // Spill inline samples into a bounded sketch without losing exact aggregates.
            let mut sketch = DdSketch::new();
            let n = usize::from(self.len);
            for &prev in &self.values[..n] {
                sketch.add(f64::from(prev));
            }
            sketch.sum = self.sum;
            sketch.min = self.min;
            sketch.max = self.max;
            sketch.add(v);
            self.overflow = Some(sketch);
        }

        self.count = self.count.saturating_add(1);
        self.sum += v;
        if v < self.min {
            self.min = v;
        }
        if v > self.max {
            self.max = v;
        }
    }

    /// Returns `true` when no samples have been recorded.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns the number of samples currently retained in the inline ring slice.
    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    /// Returns the total number of pushed samples.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// Returns the exact sum of all pushed samples.
    pub fn sum(&self) -> f64 {
        self.sum
    }

    /// Computes quantiles over all pushed samples, using `overflow` when spilled.
    pub fn summary(&self) -> QuantileSummary {
        if self.count == 0 {
            return QuantileSummary::default();
        }
        if let Some(sketch) = &self.overflow {
            let mut summary = sketch.summary();
            summary.count = self.count;
            summary.mean = self.sum / self.count as f64;
            summary.min = self.min;
            summary.max = self.max;
            return summary;
        }
        let n = usize::from(self.len);
        let mut buf = [0.0_f32; RING_CAP];
        buf[..n].copy_from_slice(&self.values[..n]);
        let sorted = &mut buf[..n];
        sorted.sort_by(f32::total_cmp);

        QuantileSummary {
            count: self.count,
            mean: self.sum / self.count as f64,
            min: self.min,
            p50: exact_quantile(sorted, 0.50),
            p95: exact_quantile(sorted, 0.95),
            p99: exact_quantile(sorted, 0.99),
            max: self.max,
        }
    }

    /// Converts all pushed samples into a mergeable `DdSketch`.
    pub fn to_ddsketch(&self) -> DdSketch {
        if let Some(sketch) = &self.overflow {
            let mut out = sketch.clone();
            out.count = self.count;
            out.sum = self.sum;
            out.min = self.min;
            out.max = self.max;
            return out;
        }
        let mut sketch = DdSketch::new();
        let n = usize::from(self.len);
        for &v in &self.values[..n] {
            sketch.add(f64::from(v));
        }
        if self.count > 0 {
            sketch.sum = self.sum;
            sketch.min = self.min;
            sketch.max = self.max;
        }
        sketch
    }

    /// Clears all samples and resets aggregate counters.
    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

fn exact_quantile(sorted: &[f32], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let last = sorted.len() - 1;
    let pos = q.clamp(0.0, 1.0) * last as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f64;
    let vlo = f64::from(sorted[lo]);
    let vhi = f64::from(sorted[hi]);
    vlo + frac * (vhi - vlo)
}
