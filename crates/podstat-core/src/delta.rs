// SPDX-License-Identifier: 0BSD
//! Interval-keyed monotonic counter delta tracker with wrap, reset, and rename handling.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default maximum plausible counter rate ceiling: 400 Gbps in bytes per second.
pub const DEFAULT_MAX_RATE_BPS: u64 = 50_000_000_000;

/// Raw cumulative network interface counters sampled from the kernel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetRawCounters {
    pub ifindex: u32,
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

/// Computed per-interval counter deltas and derived rates for one interface.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetDeltaSample {
    pub ifindex: u32,
    pub name: String,
    pub dt_s: f64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_pps: f64,
    pub tx_pps: f64,
    pub counter_reset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    pub recreated: bool,
}

/// Computes a safe delta between two monotonic counter readings.
///
/// Returns `(delta, reset_detected)`. Handles host reboots, 32-bit wraps, 64-bit wraps,
/// and implausible driver counter resets above `max_rate_bps` (default 400 Gbps).
pub fn counter_delta(old: u64, new: u64, dt_s: f64, max_rate_bps: Option<u64>, rebooted: bool) -> (u64, bool) {
    if rebooted {
        return (new, true);
    }
    if new >= old {
        return (new - old, false);
    }

    let u32_max = u64::from(u32::MAX);
    let candidate = if old <= u32_max && new <= u32_max { (u32_max - old) + 1 + new } else { new.wrapping_sub(old) };

    let ceiling = max_rate_bps.unwrap_or(DEFAULT_MAX_RATE_BPS);
    let plausible =
        if dt_s > 0.0 && dt_s.is_finite() { (candidate as f64 / dt_s) <= ceiling as f64 } else { candidate <= ceiling };

    if plausible { (candidate, false) } else { (0, true) }
}

#[derive(Debug, Clone)]
struct StoredIface {
    ts_ms: i64,
    last_seen_s: f64,
    boot_time_s: Option<i64>,
    counters: NetRawCounters,
}

#[derive(Debug, Clone, Default)]
struct ConsumerState {
    by_ifindex: BTreeMap<u32, StoredIface>,
    name_to_ifindex: BTreeMap<String, u32>,
}

/// Multi-consumer monotonic counter delta tracker keyed by consumer ID.
///
/// Separate consumers (such as the 5-minute daemon and interactive `-l` live view)
/// keep independent baselines so live polling never steals daemon deltas.
#[derive(Debug, Clone, Default)]
pub struct CounterDeltaTracker {
    consumers: BTreeMap<String, ConsumerState>,
}

impl CounterDeltaTracker {
    /// Creates an empty tracker with no registered consumers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of active consumer namespaces.
    pub fn consumer_count(&self) -> usize {
        self.consumers.len()
    }

    /// Removes all stored baselines for one consumer.
    pub fn reset_consumer(&mut self, consumer: &str) {
        self.consumers.remove(consumer);
    }

    /// Evicts tracked interface entries unseen for more than `max_age_s` seconds at `now_s`.
    pub fn prune_stale(&mut self, max_age_s: f64, now_s: f64) {
        if !max_age_s.is_finite() || max_age_s < 0.0 || !now_s.is_finite() {
            return;
        }
        self.consumers.retain(|_, state| {
            state.by_ifindex.retain(|_, stored| (now_s - stored.last_seen_s) <= max_age_s);
            state.name_to_ifindex.retain(|_, ifindex| state.by_ifindex.contains_key(ifindex));
            !state.by_ifindex.is_empty()
        });
    }

    /// Records a raw counter sample for `consumer` and returns a delta when a baseline exists.
    ///
    /// - Same `ifindex` with a new name preserves continuity (interface rename).
    /// - Same `name` with a new `ifindex` resets the baseline (interface recreated).
    /// - Changed `boot_time_s` marks a host reboot and counts post-boot totals cleanly.
    pub fn update(
        &mut self,
        consumer: &str,
        ts_ms: i64,
        boot_time_s: Option<i64>,
        raw: &NetRawCounters,
        max_rate_bps: Option<u64>,
    ) -> Option<NetDeltaSample> {
        let state = self.consumers.entry(consumer.to_string()).or_default();

        if let Some(prev) = state.by_ifindex.get(&raw.ifindex).cloned() {
            let renamed_from = if prev.counters.name != raw.name {
                if state.name_to_ifindex.get(&prev.counters.name) == Some(&raw.ifindex) {
                    state.name_to_ifindex.remove(&prev.counters.name);
                }
                state.name_to_ifindex.insert(raw.name.clone(), raw.ifindex);
                Some(prev.counters.name.clone())
            } else {
                None
            };

            let rebooted = matches!(
                (prev.boot_time_s, boot_time_s),
                (Some(old_b), Some(new_b)) if old_b != new_b
            );
            let dt_ms = ts_ms.saturating_sub(prev.ts_ms).max(0);
            let dt_s = dt_ms as f64 / 1_000.0;

            let (rx_bytes, r1) = counter_delta(prev.counters.rx_bytes, raw.rx_bytes, dt_s, max_rate_bps, rebooted);
            let (tx_bytes, r2) = counter_delta(prev.counters.tx_bytes, raw.tx_bytes, dt_s, max_rate_bps, rebooted);
            let (rx_packets, r3) =
                counter_delta(prev.counters.rx_packets, raw.rx_packets, dt_s, max_rate_bps, rebooted);
            let (tx_packets, r4) =
                counter_delta(prev.counters.tx_packets, raw.tx_packets, dt_s, max_rate_bps, rebooted);
            let (rx_drops, r5) = counter_delta(prev.counters.rx_drops, raw.rx_drops, dt_s, max_rate_bps, rebooted);
            let (tx_drops, r6) = counter_delta(prev.counters.tx_drops, raw.tx_drops, dt_s, max_rate_bps, rebooted);
            let (rx_errors, r7) = counter_delta(prev.counters.rx_errors, raw.rx_errors, dt_s, max_rate_bps, rebooted);
            let (tx_errors, r8) = counter_delta(prev.counters.tx_errors, raw.tx_errors, dt_s, max_rate_bps, rebooted);

            let last_seen_s = ts_ms as f64 / 1_000.0;
            state
                .by_ifindex
                .insert(raw.ifindex, StoredIface { ts_ms, last_seen_s, boot_time_s, counters: raw.clone() });

            let (rx_bps, tx_bps, rx_pps, tx_pps) = if dt_s > 0.0 {
                (rx_bytes as f64 / dt_s, tx_bytes as f64 / dt_s, rx_packets as f64 / dt_s, tx_packets as f64 / dt_s)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };

            return Some(NetDeltaSample {
                ifindex: raw.ifindex,
                name: raw.name.clone(),
                dt_s,
                rx_bytes,
                tx_bytes,
                rx_packets,
                tx_packets,
                rx_drops,
                tx_drops,
                rx_errors,
                tx_errors,
                rx_bps,
                tx_bps,
                rx_pps,
                tx_pps,
                counter_reset: r1 || r2 || r3 || r4 || r5 || r6 || r7 || r8,
                renamed_from,
                recreated: false,
            });
        }

        // Same name under a new ifindex indicates a recreated interface: reset baseline.
        let recreated = if let Some(&old_ifindex) = state.name_to_ifindex.get(&raw.name) {
            state.by_ifindex.remove(&old_ifindex);
            true
        } else {
            false
        };

        let last_seen_s = ts_ms as f64 / 1_000.0;
        state.by_ifindex.insert(raw.ifindex, StoredIface { ts_ms, last_seen_s, boot_time_s, counters: raw.clone() });
        state.name_to_ifindex.insert(raw.name.clone(), raw.ifindex);

        if recreated {
            Some(NetDeltaSample {
                ifindex: raw.ifindex,
                name: raw.name.clone(),
                counter_reset: true,
                recreated: true,
                ..NetDeltaSample::default()
            })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ifindex: u32, name: &str, rx: u64, tx: u64) -> NetRawCounters {
        NetRawCounters {
            ifindex,
            name: name.to_string(),
            rx_bytes: rx,
            tx_bytes: tx,
            rx_packets: rx / 100,
            tx_packets: tx / 100,
            ..NetRawCounters::default()
        }
    }

    #[test]
    fn counter_delta_table_cases() {
        struct Case {
            name: &'static str,
            old: u64,
            new: u64,
            dt_s: f64,
            max_rate: Option<u64>,
            rebooted: bool,
            expected: (u64, bool),
        }
        let u32_max = u64::from(u32::MAX);
        let cases = [
            Case {
                name: "normal_increment",
                old: 1_000,
                new: 3_500,
                dt_s: 10.0,
                max_rate: None,
                rebooted: false,
                expected: (2_500, false),
            },
            Case {
                name: "reboot_returns_new_and_reset",
                old: 9_000,
                new: 1_200,
                dt_s: 10.0,
                max_rate: None,
                rebooted: true,
                expected: (1_200, true),
            },
            Case {
                name: "wrap_32bit_valid",
                old: u32_max - 500,
                new: 700,
                dt_s: 10.0,
                max_rate: None,
                rebooted: false,
                expected: (1_201, false),
            },
            Case {
                name: "wrap_32bit_exceeds_rate_ceiling_treated_as_reset",
                old: 100_000_000,
                new: 1_000,
                dt_s: 1.0,
                max_rate: Some(125_000_000),
                rebooted: false,
                expected: (0, true),
            },
            Case {
                name: "wrap_64bit_valid",
                old: u64::MAX - 1_000,
                new: 500,
                dt_s: 10.0,
                max_rate: None,
                rebooted: false,
                expected: (1_501, false),
            },
            Case {
                name: "driver_reset_64bit_blocked_by_400gbps_ceiling",
                old: 50_000_000_000,
                new: 256,
                dt_s: 10.0,
                max_rate: None,
                rebooted: false,
                expected: (0, true),
            },
        ];

        for c in cases {
            let got = counter_delta(c.old, c.new, c.dt_s, c.max_rate, c.rebooted);
            assert_eq!(got, c.expected, "case: {}", c.name);
        }
    }

    #[test]
    fn tracker_handles_rename_recreate_reboot_and_multi_consumer() {
        let mut tracker = CounterDeltaTracker::new();

        // First sample establishes baseline for daemon and live consumers independently.
        assert!(tracker.update("daemon-5m", 1_000, Some(100), &sample(2, "eth0", 1_000, 500), None).is_none());
        assert!(tracker.update("live-tui", 1_000, Some(100), &sample(2, "eth0", 1_000, 500), None).is_none());

        // Live consumer polls at t=2s without stealing daemon-5m's baseline.
        let live_d =
            tracker.update("live-tui", 2_000, Some(100), &sample(2, "eth0", 2_000, 900), None).expect("live delta");
        assert_eq!(live_d.rx_bytes, 1_000);
        assert!((live_d.rx_bps - 1_000.0).abs() < 1e-6);

        // Interface renamed (same ifindex 2, eth0 -> ens3) at t=11s: continuity preserved.
        let daemon_d = tracker
            .update("daemon-5m", 11_000, Some(100), &sample(2, "ens3", 11_000, 5_500), None)
            .expect("daemon rename delta");
        assert_eq!(daemon_d.rx_bytes, 10_000);
        assert_eq!(daemon_d.tx_bytes, 5_000);
        assert_eq!(daemon_d.renamed_from.as_deref(), Some("eth0"));
        assert!(!daemon_d.recreated);
        assert!(!daemon_d.counter_reset);

        // Interface recreated (same name ens3, new ifindex 9): baseline resets cleanly.
        let recreated = tracker
            .update("daemon-5m", 21_000, Some(100), &sample(9, "ens3", 400, 200), None)
            .expect("recreated marker");
        assert!(recreated.recreated);
        assert!(recreated.counter_reset);
        assert_eq!(recreated.rx_bytes, 0);

        // Next sample on new ifindex 9 computes normal delta.
        let after_recreate = tracker
            .update("daemon-5m", 31_000, Some(100), &sample(9, "ens3", 1_400, 700), None)
            .expect("post-recreate delta");
        assert_eq!(after_recreate.rx_bytes, 1_000);
        assert!(!after_recreate.counter_reset);

        // Host reboot (boot_time_s changes 100 -> 200): counts post-boot totals with reset flag.
        let reboot =
            tracker.update("daemon-5m", 41_000, Some(200), &sample(9, "ens3", 300, 100), None).expect("reboot delta");
        assert!(reboot.counter_reset);
        assert_eq!(reboot.rx_bytes, 300);
        assert_eq!(reboot.tx_bytes, 100);
    }

    #[test]
    fn tracker_prunes_stale_interfaces_and_name_index() {
        let mut tracker = CounterDeltaTracker::new();
        assert!(tracker.update("daemon-5m", 10_000, Some(100), &sample(2, "eth0", 1_000, 500), None).is_none());
        assert!(tracker.update("daemon-5m", 10_000, Some(100), &sample(50, "veth1a2b", 200, 100), None).is_none());
        assert!(tracker.update("ephemeral", 10_000, Some(100), &sample(51, "veth3c4d", 200, 100), None).is_none());

        // Refresh eth0 at t=100s while veth interfaces remain unseen since t=10s.
        let eth_delta =
            tracker.update("daemon-5m", 100_000, Some(100), &sample(2, "eth0", 2_000, 900), None).expect("eth0 delta");
        assert_eq!(eth_delta.rx_bytes, 1_000);

        // Non-finite or negative arguments fail safe without deleting state.
        tracker.prune_stale(-1.0, 100.0);
        tracker.prune_stale(f64::NAN, 100.0);
        assert_eq!(tracker.consumer_count(), 2);

        // Evict entries older than 60s at t=100s (veth age 90s > 60s; eth0 age 0s <= 60s).
        tracker.prune_stale(60.0, 100.0);
        assert_eq!(tracker.consumer_count(), 1);
        let state = &tracker.consumers["daemon-5m"];
        assert_eq!(state.by_ifindex.len(), 1);
        assert_eq!(state.name_to_ifindex.len(), 1);
        assert!(state.by_ifindex.contains_key(&2));
        assert!(!state.by_ifindex.contains_key(&50));
        assert!(!state.name_to_ifindex.contains_key("veth1a2b"));

        // Re-adding a previously pruned name starts a fresh baseline (not a recreate marker).
        assert!(tracker.update("daemon-5m", 110_000, Some(100), &sample(60, "veth1a2b", 10, 5), None).is_none());
    }
}
