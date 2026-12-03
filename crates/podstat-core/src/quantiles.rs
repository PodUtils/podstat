// SPDX-License-Identifier: 0BSD
//! Bounded DDSketch and fixed-memory ring streaming quantile estimators.

mod ring;
#[cfg(test)]
mod tests;

pub use ring::SmallRing;

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Relative accuracy parameter for `DdSketch` (2%).
pub const DDSKETCH_ALPHA: f64 = 0.02;
/// Logarithmic base `(1 + alpha) / (1 - alpha)`.
pub const DDSKETCH_GAMMA: f64 = (1.0 + DDSKETCH_ALPHA) / (1.0 - DDSKETCH_ALPHA);
/// Maximum number of non-zero bins retained by `DdSketch`.
pub const MAX_BINS: usize = 128;

const ZERO_THRESHOLD: f64 = 1e-9;
const ENCODE_MAGIC: [u8; 4] = *b"PDS1";
const HEADER_LEN: usize = 46;

/// Summary statistics emitted by `SmallRing` and `DdSketch`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct QuantileSummary {
    pub count: u64,
    pub mean: f64,
    pub min: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

/// Bounded logarithmic-bin DDSketch supporting associative merges and compact encoding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DdSketch {
    pub count: u64,
    pub zero_count: u64,
    pub sum: f64,
    pub min: f64,
    pub max: f64,
    pub bins: Vec<(i16, u32)>,
}

impl Default for DdSketch {
    fn default() -> Self {
        Self::new()
    }
}

impl DdSketch {
    /// Creates an empty `DdSketch`.
    pub fn new() -> Self {
        Self { count: 0, zero_count: 0, sum: 0.0, min: f64::INFINITY, max: f64::NEG_INFINITY, bins: Vec::new() }
    }

    /// Returns `true` when no samples have been recorded.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Adds one finite sample to the sketch. Ignores non-finite values.
    pub fn add(&mut self, v: f64) {
        if !v.is_finite() {
            return;
        }
        self.count = self.count.saturating_add(1);
        self.sum += v;
        if v < self.min {
            self.min = v;
        }
        if v > self.max {
            self.max = v;
        }
        if v <= ZERO_THRESHOLD {
            self.zero_count = self.zero_count.saturating_add(1);
            return;
        }
        let key = value_to_key(v);
        match self.bins.binary_search_by_key(&key, |&(k, _)| k) {
            Ok(idx) => {
                self.bins[idx].1 = self.bins[idx].1.saturating_add(1);
            }
            Err(idx) => {
                self.bins.insert(idx, (key, 1));
                self.collapse_to_cap();
            }
        }
    }

    /// Merges `other` into `self` associatively while preserving the bin cap.
    pub fn merge(&mut self, other: &Self) {
        if other.count == 0 {
            return;
        }
        if self.count == 0 {
            *self = other.clone();
            return;
        }
        self.count = self.count.saturating_add(other.count);
        self.zero_count = self.zero_count.saturating_add(other.zero_count);
        self.sum += other.sum;
        if other.min < self.min {
            self.min = other.min;
        }
        if other.max > self.max {
            self.max = other.max;
        }

        let mut merged = Vec::with_capacity(self.bins.len() + other.bins.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.bins.len() && j < other.bins.len() {
            let (ka, ca) = self.bins[i];
            let (kb, cb) = other.bins[j];
            match ka.cmp(&kb) {
                Ordering::Less => {
                    merged.push((ka, ca));
                    i += 1;
                }
                Ordering::Greater => {
                    merged.push((kb, cb));
                    j += 1;
                }
                Ordering::Equal => {
                    merged.push((ka, ca.saturating_add(cb)));
                    i += 1;
                    j += 1;
                }
            }
        }
        merged.extend_from_slice(&self.bins[i..]);
        merged.extend_from_slice(&other.bins[j..]);
        self.bins = merged;
        self.collapse_to_cap();
    }

    /// Estimates the quantile `q` in `[0.0, 1.0]`.
    pub fn quantile(&self, q: f64) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        let q = q.clamp(0.0, 1.0);
        if q <= 0.0 {
            return self.min;
        }
        if q >= 1.0 {
            return self.max;
        }
        let rank = (q * (self.count - 1) as f64).round() as u64;
        if rank < self.zero_count {
            return 0.0_f64.clamp(self.min, self.max);
        }
        let mut acc = self.zero_count;
        for &(key, bin_count) in &self.bins {
            acc = acc.saturating_add(u64::from(bin_count));
            if acc > rank {
                return key_to_value(key).clamp(self.min, self.max);
            }
        }
        self.max
    }

    /// Computes summary statistics from the sketch.
    pub fn summary(&self) -> QuantileSummary {
        if self.count == 0 {
            return QuantileSummary::default();
        }
        QuantileSummary {
            count: self.count,
            mean: self.sum / self.count as f64,
            min: self.min,
            p50: self.quantile(0.50),
            p95: self.quantile(0.95),
            p99: self.quantile(0.99),
            max: self.max,
        }
    }

    /// Serializes the sketch into a compact little-endian byte vector.
    pub fn encode(&self) -> Vec<u8> {
        let num_bins = self.bins.len().min(MAX_BINS);
        let mut out = Vec::with_capacity(HEADER_LEN + num_bins * 6);
        out.extend_from_slice(&ENCODE_MAGIC);
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.zero_count.to_le_bytes());
        out.extend_from_slice(&self.sum.to_le_bytes());
        out.extend_from_slice(&self.min.to_le_bytes());
        out.extend_from_slice(&self.max.to_le_bytes());
        out.extend_from_slice(&(num_bins as u16).to_le_bytes());
        for &(key, bin_count) in &self.bins[..num_bins] {
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&bin_count.to_le_bytes());
        }
        out
    }

    /// Deserializes a sketch produced by `encode`.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < HEADER_LEN {
            return Err(format!("ddsketch payload too short: {} bytes", bytes.len()));
        }
        if bytes[0..4] != ENCODE_MAGIC {
            return Err("invalid ddsketch magic header".to_string());
        }
        let count = read_u64(bytes, 4)?;
        let zero_count = read_u64(bytes, 12)?;
        let sum = read_f64(bytes, 20)?;
        let min = read_f64(bytes, 28)?;
        let max = read_f64(bytes, 36)?;
        let num_bins = usize::from(read_u16(bytes, 44)?);

        if num_bins > MAX_BINS {
            return Err(format!("ddsketch bin count {num_bins} exceeds cap {MAX_BINS}"));
        }
        let expected_len = HEADER_LEN + num_bins * 6;
        if bytes.len() != expected_len {
            return Err(format!("ddsketch payload length mismatch: expected {expected_len}, got {}", bytes.len()));
        }
        if sum.is_nan()
            || min.is_nan()
            || max.is_nan()
            || (count > 0 && (!sum.is_finite() || !min.is_finite() || !max.is_finite()))
        {
            return Err("ddsketch contains invalid summary floats".to_string());
        }
        if count > 0 && min > max {
            return Err("ddsketch min exceeds max".to_string());
        }

        let mut bins = Vec::with_capacity(num_bins);
        let mut prev_key: Option<i16> = None;
        for idx in 0..num_bins {
            let off = HEADER_LEN + idx * 6;
            let key = read_i16(bytes, off)?;
            let bin_count = read_u32(bytes, off + 2)?;
            if let Some(prev) = prev_key
                && key <= prev
            {
                return Err("ddsketch bin keys are not strictly ascending".to_string());
            }
            prev_key = Some(key);
            bins.push((key, bin_count));
        }

        Ok(Self { count, zero_count, sum, min, max, bins })
    }

    /// Collapses lowest keys into the `MAX_BINS`-th highest key to stay bounded and associative.
    fn collapse_to_cap(&mut self) {
        if self.bins.len() <= MAX_BINS {
            return;
        }
        let drop_count = self.bins.len() - MAX_BINS;
        let mut folded: u32 = 0;
        for &(_, c) in &self.bins[..drop_count] {
            folded = folded.saturating_add(c);
        }
        self.bins[drop_count].1 = self.bins[drop_count].1.saturating_add(folded);
        self.bins.drain(..drop_count);
    }
}

fn value_to_key(v: f64) -> i16 {
    let raw = (v.ln() / DDSKETCH_GAMMA.ln()).ceil();
    let clamped = raw.clamp(f64::from(i16::MIN), f64::from(i16::MAX));
    clamped as i16
}

fn key_to_value(key: i16) -> f64 {
    2.0 * DDSKETCH_GAMMA.powi(i32::from(key)) / (DDSKETCH_GAMMA + 1.0)
}

fn read_u16(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice = buf.get(off..off + 2).ok_or_else(|| "truncated u16".to_string())?;
    let arr: [u8; 2] = slice.try_into().map_err(|_| "truncated u16".to_string())?;
    Ok(u16::from_le_bytes(arr))
}

fn read_i16(buf: &[u8], off: usize) -> Result<i16, String> {
    let slice = buf.get(off..off + 2).ok_or_else(|| "truncated i16".to_string())?;
    let arr: [u8; 2] = slice.try_into().map_err(|_| "truncated i16".to_string())?;
    Ok(i16::from_le_bytes(arr))
}

fn read_u32(buf: &[u8], off: usize) -> Result<u32, String> {
    let slice = buf.get(off..off + 4).ok_or_else(|| "truncated u32".to_string())?;
    let arr: [u8; 4] = slice.try_into().map_err(|_| "truncated u32".to_string())?;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64(buf: &[u8], off: usize) -> Result<u64, String> {
    let slice = buf.get(off..off + 8).ok_or_else(|| "truncated u64".to_string())?;
    let arr: [u8; 8] = slice.try_into().map_err(|_| "truncated u64".to_string())?;
    Ok(u64::from_le_bytes(arr))
}

fn read_f64(buf: &[u8], off: usize) -> Result<f64, String> {
    let slice = buf.get(off..off + 8).ok_or_else(|| "truncated f64".to_string())?;
    let arr: [u8; 8] = slice.try_into().map_err(|_| "truncated f64".to_string())?;
    Ok(f64::from_le_bytes(arr))
}
