// SPDX-License-Identifier: 0BSD
//! Stateful alert hysteresis engine and multi-vantage disagreement detection.

mod host_rules;
#[cfg(test)]
mod tests;

pub use host_rules::{HostThresholdConfig, evaluate_host_alerts};

use podstat_schema::prober::{AlertSeverity, AlertState, AlertTransition, TargetProbeResult, VantageDisagreement};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Consecutive failure and recovery counts required to change alert state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertPolicy {
    pub open_after_failures: u32,
    pub close_after_ok: u32,
}

impl Default for AlertPolicy {
    fn default() -> Self {
        Self { open_after_failures: 3, close_after_ok: 1 }
    }
}

/// Stateful alert deduplication engine with open-once and close-on-recovery hysteresis.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AlertEngine {
    states: BTreeMap<String, AlertState>,
}

impl AlertEngine {
    /// Creates an empty alert engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Restores an alert engine from persisted alert states.
    pub fn from_states(states: BTreeMap<String, AlertState>) -> Self {
        Self { states }
    }

    /// Returns all tracked alert states keyed by alert key.
    pub fn states(&self) -> &BTreeMap<String, AlertState> {
        &self.states
    }

    /// Consumes the engine and returns its persisted state map.
    pub fn into_states(self) -> BTreeMap<String, AlertState> {
        self.states
    }

    /// Returns all currently active alerts in deterministic key order.
    pub fn active_alerts(&self) -> Vec<AlertState> {
        self.states.values().filter(|s| s.active).cloned().collect()
    }

    /// Removes inactive alert states whose key starts with `prefix` and is absent from `keep_keys`.
    pub fn prune_inactive_prefix(&mut self, prefix: &str, keep_keys: &BTreeSet<String>) {
        self.states.retain(|key, state| !key.starts_with(prefix) || state.active || keep_keys.contains(key));
    }

    /// Records one check observation and returns a transition only when state flips.
    ///
    /// Opens once when `consecutive_failures >= open_after_failures` while inactive.
    /// Closes once when `ok` meets `close_after_ok` while active, preserving `external_ref`.
    pub fn record(
        &mut self,
        key: &str,
        ok: bool,
        severity: AlertSeverity,
        message: &str,
        now_s: i64,
        policy: &AlertPolicy,
    ) -> Option<AlertTransition> {
        let open_after = policy.open_after_failures.max(1);
        let close_after = policy.close_after_ok.max(1);

        let state = self.states.entry(key.to_string()).or_insert_with(|| AlertState {
            key: key.to_string(),
            severity,
            active: false,
            consecutive_failures: 0,
            consecutive_ok: 0,
            opened_at_s: None,
            last_change_s: now_s,
            message: message.to_string(),
            external_ref: None,
        });

        if !ok {
            state.consecutive_ok = 0;
            state.consecutive_failures = state.consecutive_failures.saturating_add(1);
            state.severity = severity;
            state.message = message.to_string();

            if !state.active && state.consecutive_failures >= open_after {
                state.active = true;
                state.opened_at_s = Some(now_s);
                state.last_change_s = now_s;
                return Some(AlertTransition {
                    key: state.key.clone(),
                    opened: true,
                    severity: state.severity,
                    ts_s: now_s,
                    summary: format!("[OPEN] {}: {message}", state.key),
                    detail: message.to_string(),
                    external_ref: state.external_ref.clone(),
                });
            }
            return None;
        }

        state.consecutive_failures = 0;
        state.consecutive_ok = state.consecutive_ok.saturating_add(1);

        if state.active && state.consecutive_ok >= close_after {
            state.active = false;
            state.opened_at_s = None;
            state.last_change_s = now_s;
            state.message = message.to_string();
            return Some(AlertTransition {
                key: state.key.clone(),
                opened: false,
                severity: state.severity,
                ts_s: now_s,
                summary: format!("[RESOLVED] {}: {message}", state.key),
                detail: message.to_string(),
                external_ref: state.external_ref.clone(),
            });
        }

        if !state.active {
            state.message = message.to_string();
        }
        None
    }

    /// Stores or clears an external sink reference (such as a GitHub issue number) for `key`.
    pub fn set_external_ref(&mut self, key: &str, ext_ref: Option<String>) {
        if let Some(state) = self.states.get_mut(key) {
            state.external_ref = ext_ref;
        }
    }
}

/// Groups probe results by target across distinct vantages and returns any disagreements.
pub fn detect_vantage_disagreements(results: &[TargetProbeResult]) -> Vec<VantageDisagreement> {
    let mut per_target: BTreeMap<&str, BTreeMap<&str, (i64, bool)>> = BTreeMap::new();
    for res in results {
        let vantage_map = per_target.entry(res.target.as_str()).or_default();
        vantage_map
            .entry(res.vantage.as_str())
            .and_modify(|cur| {
                if res.ts_s >= cur.0 {
                    *cur = (res.ts_s, res.ok);
                }
            })
            .or_insert((res.ts_s, res.ok));
    }

    let mut disagreements = Vec::new();
    for (target, vantage_map) in per_target {
        let mut ok_vantages = Vec::new();
        let mut failed_vantages = Vec::new();
        for (vantage, &(_, ok)) in &vantage_map {
            if ok {
                ok_vantages.push((*vantage).to_string());
            } else {
                failed_vantages.push((*vantage).to_string());
            }
        }
        if !ok_vantages.is_empty() && !failed_vantages.is_empty() {
            disagreements.push(VantageDisagreement { target: target.to_string(), ok_vantages, failed_vantages });
        }
    }
    disagreements
}
