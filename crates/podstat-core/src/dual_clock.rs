// SPDX-License-Identifier: 0BSD
//! Dual-clock node evaluator for heartbeat silence and stalled progress age.

use podstat_schema::prober::{DualClockVerdict, HeartbeatV1, NodeEvalReport, StalledKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Configuration for dual-clock liveness and progress evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DualClockConfig {
    pub heartbeat_interval_s: u64,
    pub interval_mult: u64,
    pub min_dead_after_s: u64,
    pub rtt_mult: u64,
    pub stall_thresholds: BTreeMap<String, u64>,
}

impl Default for DualClockConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval_s: 10,
            interval_mult: 3,
            min_dead_after_s: 1,
            rtt_mult: 4,
            stall_thresholds: BTreeMap::new(),
        }
    }
}

/// Computes the donor RTT-based silence floor in milliseconds: `max(1000, 4 * rtt_ms)`.
pub fn donor_dead_after_ms(rtt_ms: u64) -> u64 {
    1_000_u64.max(4_u64.saturating_mul(rtt_ms))
}

/// Computes the silence threshold in seconds from RTT and heartbeat configuration.
pub fn dead_after_s(rtt_ms: u64, cfg: &DualClockConfig) -> u64 {
    let rtt_dead_s = cfg.rtt_mult.saturating_mul(rtt_ms).div_ceil(1_000);
    let interval_floor_s = cfg.interval_mult.saturating_mul(cfg.heartbeat_interval_s);
    cfg.min_dead_after_s.max(rtt_dead_s).max(interval_floor_s)
}

/// Tracked heartbeat timing and latest payload for one node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeClockState {
    pub node: String,
    pub last_heartbeat_seen_s: Option<i64>,
    pub rtt_ms: u64,
    pub last_heartbeat: Option<HeartbeatV1>,
    pub first_expected_s: i64,
}

impl NodeClockState {
    /// Creates an initial state for a node that has not sent a heartbeat yet.
    pub fn new(node: impl Into<String>, first_expected_s: i64) -> Self {
        Self { node: node.into(), last_heartbeat_seen_s: None, rtt_ms: 0, last_heartbeat: None, first_expected_s }
    }

    /// Records a newly observed heartbeat along with receive timestamp and RTT.
    pub fn record_heartbeat(&mut self, hb: HeartbeatV1, seen_at_s: i64, rtt_ms: u64) {
        self.last_heartbeat_seen_s = Some(seen_at_s);
        self.rtt_ms = rtt_ms;
        self.last_heartbeat = Some(hb);
    }
}

/// Evaluates node liveness and forward progress at `now_s`.
///
/// `Silent` takes precedence over `Stalled`. A missing `progress` map sets
/// `progress_unknown = true` and evaluates silence only.
pub fn evaluate(state: &NodeClockState, now_s: i64, cfg: &DualClockConfig, canary_ok: Option<bool>) -> NodeEvalReport {
    let threshold_s = dead_after_s(state.rtt_ms, cfg);
    let reference_s = state.last_heartbeat_seen_s.unwrap_or(state.first_expected_s);
    let silent_s = u64::try_from(now_s.saturating_sub(reference_s)).unwrap_or(0);
    let is_silent = silent_s > threshold_s;

    let (progress_unknown, stalled_keys) = match state.last_heartbeat.as_ref().and_then(|hb| hb.progress.as_ref()) {
        None => (true, Vec::new()),
        Some(progress_map) => {
            let mut stalled = Vec::new();
            for (key, &limit_s) in &cfg.stall_thresholds {
                if let Some(&age_s) = progress_map.get(key)
                    && age_s > limit_s
                {
                    stalled.push(StalledKey { key: key.clone(), age_s, threshold_s: limit_s });
                }
            }
            (false, stalled)
        }
    };

    let verdict = if is_silent {
        DualClockVerdict::Silent { silent_s, dead_after_s: threshold_s }
    } else if let Some(first) = stalled_keys.first() {
        DualClockVerdict::Stalled { key: first.key.clone(), age_s: first.age_s, threshold_s: first.threshold_s }
    } else {
        DualClockVerdict::Ok
    };

    NodeEvalReport {
        node: state.node.clone(),
        verdict,
        progress_unknown,
        silent_s,
        dead_after_s: threshold_s,
        rtt_ms: state.rtt_ms,
        stalled_keys,
        canary_ok,
    }
}

/// Verifies outside canary delivery directly against a sink without trusting agent reports.
pub trait CanaryVerifier {
    fn verify_canary(&self, node: &str, record_id: &str) -> Result<bool, String>;
}

/// Evaluates node state after querying an outside `CanaryVerifier`.
pub fn evaluate_with_canary(
    state: &NodeClockState,
    now_s: i64,
    cfg: &DualClockConfig,
    verifier: &dyn CanaryVerifier,
    record_id: &str,
) -> Result<NodeEvalReport, String> {
    let canary_ok = verifier.verify_canary(&state.node, record_id)?;
    Ok(evaluate(state, now_s, cfg, Some(canary_ok)))
}

/// Deterministic in-memory canary verifier for tests and loopback stands.
#[derive(Debug, Clone, Default)]
pub struct MockCanaryVerifier {
    pub outcomes: BTreeMap<(String, String), Result<bool, String>>,
    pub default_ok: bool,
}

impl MockCanaryVerifier {
    /// Creates a mock verifier with a fallback boolean outcome.
    pub fn new(default_ok: bool) -> Self {
        Self { outcomes: BTreeMap::new(), default_ok }
    }

    /// Registers a specific verification outcome for a `(node, record_id)` pair.
    pub fn set_result(&mut self, node: impl Into<String>, record_id: impl Into<String>, outcome: Result<bool, String>) {
        self.outcomes.insert((node.into(), record_id.into()), outcome);
    }
}

impl CanaryVerifier for MockCanaryVerifier {
    fn verify_canary(&self, node: &str, record_id: &str) -> Result<bool, String> {
        self.outcomes.get(&(node.to_string(), record_id.to_string())).cloned().unwrap_or(Ok(self.default_ok))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use podstat_schema::SCHEMA_HEARTBEAT_V1;

    fn make_hb(node: &str, seq: u64, sent_at_s: i64, progress: Option<BTreeMap<String, u64>>) -> HeartbeatV1 {
        HeartbeatV1 {
            schema: SCHEMA_HEARTBEAT_V1.to_string(),
            node: node.to_string(),
            seq,
            sent_at_s,
            progress,
            health: None,
        }
    }

    fn cfg_with_thresholds() -> DualClockConfig {
        let mut stall_thresholds = BTreeMap::new();
        stall_thresholds.insert("commands_oldest_unacked_s".to_string(), 60);
        stall_thresholds.insert("logs_oldest_unacked_s".to_string(), 120);
        stall_thresholds.insert("snapshot_oldest_unacked_s".to_string(), 300);
        DualClockConfig {
            heartbeat_interval_s: 10,
            interval_mult: 3,
            min_dead_after_s: 1,
            rtt_mult: 4,
            stall_thresholds,
        }
    }

    #[test]
    fn dead_after_table_cases() {
        assert_eq!(donor_dead_after_ms(20), 1_000);
        assert_eq!(donor_dead_after_ms(500), 2_000);
        assert_eq!(donor_dead_after_ms(0), 1_000);

        struct Case {
            name: &'static str,
            rtt_ms: u64,
            interval_s: u64,
            interval_mult: u64,
            expected_s: u64,
        }
        let cases = [
            Case { name: "rtt_20ms_no_interval", rtt_ms: 20, interval_s: 0, interval_mult: 3, expected_s: 1 },
            Case { name: "rtt_500ms_no_interval", rtt_ms: 500, interval_s: 0, interval_mult: 3, expected_s: 2 },
            Case { name: "rtt_251ms_ceils_to_2s", rtt_ms: 251, interval_s: 0, interval_mult: 3, expected_s: 2 },
            Case { name: "floored_by_interval_mult", rtt_ms: 20, interval_s: 10, interval_mult: 3, expected_s: 30 },
            Case {
                name: "rtt_exceeds_interval_floor",
                rtt_ms: 10_000,
                interval_s: 10,
                interval_mult: 3,
                expected_s: 40,
            },
        ];
        for c in cases {
            let cfg = DualClockConfig {
                heartbeat_interval_s: c.interval_s,
                interval_mult: c.interval_mult,
                ..DualClockConfig::default()
            };
            assert_eq!(dead_after_s(c.rtt_ms, &cfg), c.expected_s, "case: {}", c.name);
        }
    }

    #[test]
    fn dual_clock_verdict_table_cases() {
        let cfg = cfg_with_thresholds();

        // 1. Arriving heartbeat with stalled logs yields Stalled, never Ok.
        let mut progress_stalled = BTreeMap::new();
        progress_stalled.insert("logs_oldest_unacked_s".to_string(), 180);
        progress_stalled.insert("snapshot_oldest_unacked_s".to_string(), 10);
        let mut st = NodeClockState::new("node-1", 1_000);
        st.record_heartbeat(make_hb("node-1", 1, 1_000, Some(progress_stalled)), 1_000, 20);
        let r1 = evaluate(&st, 1_010, &cfg, None);
        assert!(!r1.progress_unknown);
        assert_eq!(
            r1.verdict,
            DualClockVerdict::Stalled { key: "logs_oldest_unacked_s".to_string(), age_s: 180, threshold_s: 120 }
        );
        assert_eq!(r1.stalled_keys.len(), 1);

        // 2. Missing heartbeat past dead_after yields Silent regardless of progress.
        let r2 = evaluate(&st, 1_031, &cfg, None);
        assert_eq!(r2.verdict, DualClockVerdict::Silent { silent_s: 31, dead_after_s: 30 });

        // 3. Progress returning to 0 transitions back to Ok on the next heartbeat.
        let mut progress_ok = BTreeMap::new();
        progress_ok.insert("logs_oldest_unacked_s".to_string(), 0);
        progress_ok.insert("snapshot_oldest_unacked_s".to_string(), 0);
        st.record_heartbeat(make_hb("node-1", 2, 1_040, Some(progress_ok)), 1_040, 20);
        let r3 = evaluate(&st, 1_045, &cfg, None);
        assert_eq!(r3.verdict, DualClockVerdict::Ok);
        assert!(r3.stalled_keys.is_empty());
        assert!(!r3.progress_unknown);
    }

    #[test]
    fn omitted_progress_marks_unknown_and_evaluates_silence_only() {
        let cfg = cfg_with_thresholds();
        let mut st = NodeClockState::new("node-2", 2_000);
        st.record_heartbeat(make_hb("node-2", 1, 2_000, None), 2_000, 50);

        let alive = evaluate(&st, 2_020, &cfg, None);
        assert_eq!(alive.verdict, DualClockVerdict::Ok);
        assert!(alive.progress_unknown);
        assert!(alive.stalled_keys.is_empty());

        let silent = evaluate(&st, 2_031, &cfg, None);
        assert_eq!(silent.verdict, DualClockVerdict::Silent { silent_s: 31, dead_after_s: 30 });
        assert!(silent.progress_unknown);
    }

    #[test]
    fn never_pinged_node_alerts_silent_after_dead_after() {
        let cfg = cfg_with_thresholds();
        let st = NodeClockState::new("node-never", 5_000);

        let before = evaluate(&st, 5_030, &cfg, None);
        assert_eq!(before.verdict, DualClockVerdict::Ok);
        assert!(before.progress_unknown);

        let after = evaluate(&st, 5_031, &cfg, None);
        assert_eq!(after.verdict, DualClockVerdict::Silent { silent_s: 31, dead_after_s: 30 });
        assert!(after.progress_unknown);
    }

    #[test]
    fn multiple_stalled_keys_are_sorted_deterministically() {
        let cfg = cfg_with_thresholds();
        let mut progress = BTreeMap::new();
        progress.insert("snapshot_oldest_unacked_s".to_string(), 500);
        progress.insert("commands_oldest_unacked_s".to_string(), 90);
        progress.insert("logs_oldest_unacked_s".to_string(), 200);

        let mut st = NodeClockState::new("node-multi", 100);
        st.record_heartbeat(make_hb("node-multi", 1, 100, Some(progress)), 100, 10);
        let rep = evaluate(&st, 105, &cfg, None);
        let keys: Vec<&str> = rep.stalled_keys.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, vec!["commands_oldest_unacked_s", "logs_oldest_unacked_s", "snapshot_oldest_unacked_s",]);
        assert_eq!(
            rep.verdict,
            DualClockVerdict::Stalled { key: "commands_oldest_unacked_s".to_string(), age_s: 90, threshold_s: 60 }
        );
    }

    #[test]
    fn outside_canary_verifier_integration() {
        let cfg = cfg_with_thresholds();
        let mut st = NodeClockState::new("node-c", 100);
        st.record_heartbeat(make_hb("node-c", 1, 100, Some(BTreeMap::new())), 100, 15);

        let mut verifier = MockCanaryVerifier::new(false);
        verifier.set_result("node-c", "rec-ok", Ok(true));
        verifier.set_result("node-c", "rec-miss", Ok(false));
        verifier.set_result("node-c", "rec-err", Err("sink timeout".to_string()));

        let ok_rep = evaluate_with_canary(&st, 105, &cfg, &verifier, "rec-ok").expect("canary ok");
        assert_eq!(ok_rep.canary_ok, Some(true));
        assert_eq!(ok_rep.verdict, DualClockVerdict::Ok);

        let miss_rep = evaluate_with_canary(&st, 105, &cfg, &verifier, "rec-miss").expect("canary miss");
        assert_eq!(miss_rep.canary_ok, Some(false));

        let err = evaluate_with_canary(&st, 105, &cfg, &verifier, "rec-err").expect_err("canary err");
        assert!(err.contains("sink timeout"));
    }
}
