// SPDX-License-Identifier: 0BSD
//! Tests for `SmallRing` exact quantiles and bounded `DdSketch` accuracy and encoding.

use super::*;

#[test]
fn small_ring_exact_quantiles_and_reset() {
    let mut ring = SmallRing::new();
    assert!(ring.is_empty());
    for i in 1..=21 {
        ring.push(f64::from(i));
    }
    let s = ring.summary();
    assert_eq!(s.count, 21);
    assert!((s.mean - 11.0).abs() < 1e-6);
    assert!((s.min - 1.0).abs() < 1e-6);
    assert!((s.p50 - 11.0).abs() < 1e-6);
    assert!((s.p95 - 20.0).abs() < 1e-6);
    assert!((s.p99 - 20.8).abs() < 1e-5);
    assert!((s.max - 21.0).abs() < 1e-6);

    let sketch = ring.to_ddsketch();
    assert_eq!(sketch.count, 21);
    assert!((sketch.quantile(0.50) - 11.0).abs() / 11.0 <= 0.03);

    ring.reset();
    assert!(ring.is_empty());
    assert_eq!(ring.summary().count, 0);
}

#[test]
fn ddsketch_relative_accuracy_across_wide_ranges() {
    for &scale in &[0.01_f64, 1.0, 100.0, 10_000.0, 1_000_000.0] {
        let mut sketch = DdSketch::new();
        let n = 1_000usize;
        for i in 1..=n {
            let v = scale * (0.5 + (i as f64 / n as f64));
            sketch.add(v);
        }
        for &(q, expected_factor) in &[(0.50, 1.0), (0.95, 1.45), (0.99, 1.49)] {
            let expected = scale * expected_factor;
            let got = sketch.quantile(q);
            let rel_err = (got - expected).abs() / expected;
            assert!(rel_err <= 0.03, "scale={scale} q={q} expected={expected} got={got} rel_err={rel_err}");
        }
    }
}

#[test]
fn ddsketch_associative_merge_and_bin_cap() {
    let mut a = DdSketch::new();
    let mut b = DdSketch::new();
    let mut c = DdSketch::new();

    for i in 0..100 {
        a.add(0.01 * 1.15_f64.powi(i));
        b.add(1.0 * 1.15_f64.powi(i));
        c.add(100.0 * 1.15_f64.powi(i));
    }

    let mut ab_c = a.clone();
    ab_c.merge(&b);
    ab_c.merge(&c);

    let mut bc = b.clone();
    bc.merge(&c);
    let mut a_bc = a.clone();
    a_bc.merge(&bc);

    assert_eq!(ab_c.count, a_bc.count);
    assert_eq!(ab_c.bins, a_bc.bins);
    assert!(ab_c.bins.len() <= MAX_BINS);
    assert!((ab_c.quantile(0.95) - a_bc.quantile(0.95)).abs() < 1e-9);
}

#[test]
fn ddsketch_encode_decode_roundtrip_and_errors() {
    let mut sketch = DdSketch::new();
    sketch.add(0.0);
    for i in 1..=200 {
        sketch.add(f64::from(i) * 0.25);
    }
    let encoded = sketch.encode();
    let decoded = DdSketch::decode(&encoded).expect("decode valid sketch");
    assert_eq!(decoded.count, sketch.count);
    assert_eq!(decoded.zero_count, sketch.zero_count);
    assert_eq!(decoded.bins, sketch.bins);
    assert!((decoded.quantile(0.95) - sketch.quantile(0.95)).abs() < 1e-12);

    assert!(DdSketch::decode(&encoded[..10]).is_err());
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'X';
    assert!(DdSketch::decode(&bad_magic).is_err());

    let empty = DdSketch::new();
    let empty_rt = DdSketch::decode(&empty.encode()).expect("decode empty sketch");
    assert!(empty_rt.is_empty());
}

#[test]
fn small_ring_spills_cleanly_past_32_samples_without_mean_corruption() {
    let mut ring = SmallRing::new();
    for i in 1..=100 {
        ring.push(f64::from(i));
    }

    assert_eq!(ring.count(), 100);
    assert!((ring.sum() - 5_050.0).abs() < 1e-9);

    let s = ring.summary();
    assert_eq!(s.count, 100);
    assert!((s.mean - 50.5).abs() < 1e-9);
    assert!((s.min - 1.0).abs() < 1e-9);
    assert!((s.max - 100.0).abs() < 1e-9);
    assert!((s.p50 - 50.5).abs() / 50.5 <= 0.04, "unexpected p50: {}", s.p50);
    assert!((s.p95 - 95.0).abs() / 95.0 <= 0.04, "unexpected p95: {}", s.p95);
    assert!((s.p99 - 99.0).abs() / 99.0 <= 0.04, "unexpected p99: {}", s.p99);

    let sketch = ring.to_ddsketch();
    assert_eq!(sketch.count, 100);
    assert!((sketch.sum - 5_050.0).abs() < 1e-9);
    assert!((sketch.min - 1.0).abs() < 1e-9);
    assert!((sketch.max - 100.0).abs() < 1e-9);
    assert!((sketch.quantile(0.50) - 50.5).abs() / 50.5 <= 0.04);
    assert!((sketch.quantile(0.95) - 95.0).abs() / 95.0 <= 0.04);
    assert!((sketch.quantile(0.99) - 99.0).abs() / 99.0 <= 0.04);

    for i in 101..=300 {
        ring.push(f64::from(i));
    }
    let s300 = ring.summary();
    assert_eq!(s300.count, 300);
    assert!((ring.sum() - 45_150.0).abs() < 1e-9);
    assert!((s300.mean - 150.5).abs() < 1e-9);
    assert!((s300.min - 1.0).abs() < 1e-9);
    assert!((s300.max - 300.0).abs() < 1e-9);
}

#[test]
fn ddsketch_decode_rejects_min_greater_than_max() {
    let mut sketch = DdSketch::new();
    sketch.add(10.0);
    sketch.add(20.0);
    let mut corrupt = sketch.encode();
    // Overwrite encoded min (bytes 28..36) and max (bytes 36..44) so min > max.
    corrupt[28..36].copy_from_slice(&50.0_f64.to_le_bytes());
    corrupt[36..44].copy_from_slice(&5.0_f64.to_le_bytes());
    let err = DdSketch::decode(&corrupt).expect_err("must reject min > max");
    assert!(err.contains("min exceeds max"), "unexpected error: {err}");
}
