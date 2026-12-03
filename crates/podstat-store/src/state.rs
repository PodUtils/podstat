// SPDX-License-Identifier: 0BSD
//! Kernel watchdog, canary baseline, canary history, and alert state persistence.

use crate::error::StoreError;
use crate::query::collect_rows;
use crate::rollup::{Store, sanitize_f64, sanitize_opt_f64};
use crate::time::{i64_to_u64, u64_to_i64};
use podstat_schema::bench::CanarySummary;
use podstat_schema::prober::{AlertSeverity, AlertState};
use podstat_schema::telemetry::{KmsgEvent, KmsgKind};
use rusqlite::{OptionalExtension, Statement, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const UPSERT_ALERT_SQL: &str = "\
INSERT INTO alerts (
    key, severity, active, consecutive_failures, consecutive_ok, opened_at_s,
    last_change_s, message, external_ref
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
ON CONFLICT(key) DO UPDATE SET
    severity = excluded.severity,
    active = excluded.active,
    consecutive_failures = excluded.consecutive_failures,
    consecutive_ok = excluded.consecutive_ok,
    opened_at_s = excluded.opened_at_s,
    last_change_s = excluded.last_change_s,
    message = excluded.message,
    external_ref = excluded.external_ref";

/// Persisted single-row noisy-neighbor canary baseline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredBaseline {
    pub ts_s: i64,
    pub ops_per_sec: f64,
    pub mem_p50_ns: Option<f64>,
    pub fsync_p50_ms: Option<f64>,
}

/// Per-kind kernel event counts and latest timestamps.
pub type KmsgCounts = (BTreeMap<String, u64>, BTreeMap<String, i64>);

impl Store {
    /// Appends one kernel watchdog event to `kmsg_events`.
    pub fn record_kmsg_event(&mut self, ev: &KmsgEvent) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        let duration_ns = ev.duration_ns.map(u64_to_i64);
        self.conn.execute(
            "INSERT INTO kmsg_events (kind, severity, seq, ts_s, duration_ns, message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                ev.kind.as_str(),
                i64::from(ev.severity),
                u64_to_i64(ev.seq),
                ev.ts_unix_s,
                duration_ns,
                ev.message
            ],
        )?;
        Ok(())
    }

    /// Returns the most recent kernel watchdog events, newest first.
    pub fn query_kmsg_events(&self, limit: usize) -> Result<Vec<KmsgEvent>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT kind, severity, seq, ts_s, duration_ns, message
             FROM kmsg_events
             ORDER BY ts_s DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([lim], |row| {
            Ok(RawKmsgRow {
                kind: row.get(0)?,
                severity: row.get(1)?,
                seq: row.get(2)?,
                ts_unix_s: row.get(3)?,
                duration_ns: row.get(4)?,
                message: row.get(5)?,
            })
        })?;
        let mut events = Vec::new();
        for item in rows {
            let raw = item?;
            events.push(KmsgEvent {
                kind: parse_kmsg_kind(&raw.kind)?,
                severity: u8::try_from(raw.severity).unwrap_or(0),
                seq: i64_to_u64(raw.seq),
                ts_unix_s: raw.ts_unix_s,
                duration_ns: raw.duration_ns.map(i64_to_u64),
                message: raw.message,
            });
        }
        Ok(events)
    }

    /// Returns per-kind event counts and latest timestamps across `kmsg_events`.
    pub fn query_kmsg_counts(&self) -> Result<KmsgCounts, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, COUNT(*), MAX(ts_s)
             FROM kmsg_events
             GROUP BY kind
             ORDER BY kind ASC",
        )?;
        let rows =
            stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)))?;
        let mut counts = BTreeMap::new();
        let mut last_ts = BTreeMap::new();
        for item in rows {
            let (kind, count, ts_s) = item?;
            counts.insert(kind.clone(), i64_to_u64(count));
            last_ts.insert(kind, ts_s);
        }
        Ok((counts, last_ts))
    }

    /// Upserts the single noisy-neighbor canary baseline row (`id = 1`).
    pub fn save_baseline(
        &mut self,
        ts_s: i64,
        ops: f64,
        mem_p50_ns: Option<f64>,
        fsync_p50_ms: Option<f64>,
    ) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO canary_baseline (id, ts_s, ops_per_sec, mem_p50_ns, fsync_p50_ms)
             VALUES (1, ?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                 ts_s = excluded.ts_s,
                 ops_per_sec = excluded.ops_per_sec,
                 mem_p50_ns = excluded.mem_p50_ns,
                 fsync_p50_ms = excluded.fsync_p50_ms",
            params![ts_s, sanitize_f64(ops), sanitize_opt_f64(mem_p50_ns), sanitize_opt_f64(fsync_p50_ms)],
        )?;
        Ok(())
    }

    /// Loads the stored canary baseline, if initialized.
    pub fn load_baseline(&self) -> Result<Option<StoredBaseline>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT ts_s, ops_per_sec, mem_p50_ns, fsync_p50_ms
                 FROM canary_baseline
                 WHERE id = 1",
                [],
                |r| {
                    Ok(StoredBaseline {
                        ts_s: r.get(0)?,
                        ops_per_sec: r.get(1)?,
                        mem_p50_ns: r.get(2)?,
                        fsync_p50_ms: r.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Upserts one noisy-neighbor canary summary into `canary_history`.
    pub fn record_canary(&mut self, summary: &CanarySummary) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        let ts_s = summary.ts_ms.div_euclid(1_000);
        self.conn.execute(
            "INSERT INTO canary_history (
                 ts_s, ops_per_sec, canary_ratio, cpu_wall_ratio, regime,
                 mem_p50_ns, mem_spread, fsync_p50_ms, degraded
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(ts_s) DO UPDATE SET
                 ops_per_sec = excluded.ops_per_sec,
                 canary_ratio = excluded.canary_ratio,
                 cpu_wall_ratio = excluded.cpu_wall_ratio,
                 regime = excluded.regime,
                 mem_p50_ns = excluded.mem_p50_ns,
                 mem_spread = excluded.mem_spread,
                 fsync_p50_ms = excluded.fsync_p50_ms,
                 degraded = excluded.degraded",
            params![
                ts_s,
                sanitize_f64(summary.ops_per_sec),
                sanitize_f64(summary.canary_ratio),
                sanitize_f64(summary.cpu_wall_ratio),
                summary.regime,
                sanitize_opt_f64(summary.mem_p50_ns),
                sanitize_opt_f64(summary.mem_spread),
                sanitize_opt_f64(summary.fsync_p50_ms),
                i64::from(summary.degraded)
            ],
        )?;
        Ok(())
    }

    /// Returns recent canary summaries ordered newest first.
    pub fn query_canary_history(&self, limit: usize) -> Result<Vec<CanarySummary>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT ts_s, ops_per_sec, canary_ratio, cpu_wall_ratio, regime,
                    mem_p50_ns, mem_spread, fsync_p50_ms, degraded
             FROM canary_history
             ORDER BY ts_s DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([lim], |row| {
            let ts_s: i64 = row.get(0)?;
            Ok(CanarySummary {
                ts_ms: ts_s.saturating_mul(1_000),
                ops_per_sec: row.get(1)?,
                canary_ratio: row.get(2)?,
                cpu_wall_ratio: row.get(3)?,
                regime: row.get(4)?,
                mem_p50_ns: row.get(5)?,
                mem_spread: row.get(6)?,
                fsync_p50_ms: row.get(7)?,
                degraded: row.get::<_, i64>(8)? != 0,
            })
        })?;
        collect_rows(rows)
    }

    /// Upserts one persisted alert state into `alerts`.
    pub fn save_alert(&mut self, state: &AlertState) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        let mut stmt = self.conn.prepare(UPSERT_ALERT_SQL)?;
        exec_upsert_alert(&mut stmt, state)?;
        Ok(())
    }

    /// Upserts multiple persisted alert states inside one SQLite transaction.
    pub fn save_alerts_batch(&mut self, states: &[&AlertState]) -> Result<(), StoreError> {
        if self.writes_paused || states.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(UPSERT_ALERT_SQL)?;
            for state in states {
                exec_upsert_alert(&mut stmt, state)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Returns all persisted alert states ordered by key.
    pub fn query_alerts(&self) -> Result<Vec<AlertState>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT key, severity, active, consecutive_failures, consecutive_ok,
                    opened_at_s, last_change_s, message, external_ref
             FROM alerts
             ORDER BY key ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(RawAlertRow {
                key: row.get(0)?,
                severity: row.get(1)?,
                active: row.get(2)?,
                consecutive_failures: row.get(3)?,
                consecutive_ok: row.get(4)?,
                opened_at_s: row.get(5)?,
                last_change_s: row.get(6)?,
                message: row.get(7)?,
                external_ref: row.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            let raw = item?;
            out.push(AlertState {
                key: raw.key,
                severity: parse_alert_severity(&raw.severity)?,
                active: raw.active != 0,
                consecutive_failures: u32::try_from(raw.consecutive_failures).unwrap_or(0),
                consecutive_ok: u32::try_from(raw.consecutive_ok).unwrap_or(0),
                opened_at_s: raw.opened_at_s,
                last_change_s: raw.last_change_s,
                message: raw.message,
                external_ref: raw.external_ref,
            });
        }
        Ok(out)
    }
}

fn exec_upsert_alert(stmt: &mut Statement<'_>, state: &AlertState) -> Result<(), StoreError> {
    stmt.execute(params![
        state.key,
        alert_severity_as_str(state.severity),
        i64::from(state.active),
        i64::from(state.consecutive_failures),
        i64::from(state.consecutive_ok),
        state.opened_at_s,
        state.last_change_s,
        state.message,
        state.external_ref
    ])?;
    Ok(())
}

struct RawKmsgRow {
    kind: String,
    severity: i64,
    seq: i64,
    ts_unix_s: i64,
    duration_ns: Option<i64>,
    message: String,
}

struct RawAlertRow {
    key: String,
    severity: String,
    active: i64,
    consecutive_failures: i64,
    consecutive_ok: i64,
    opened_at_s: Option<i64>,
    last_change_s: i64,
    message: String,
    external_ref: Option<String>,
}

fn parse_kmsg_kind(raw: &str) -> Result<KmsgKind, StoreError> {
    match raw {
        "soft_lockup" => Ok(KmsgKind::SoftLockup),
        "hrtimer_stall" => Ok(KmsgKind::HrtimerStall),
        "rcu_stall" => Ok(KmsgKind::RcuStall),
        "oom_kill" => Ok(KmsgKind::OomKill),
        "storage_error" => Ok(KmsgKind::StorageError),
        other => Err(StoreError::InvalidData(format!("unknown kmsg kind: {other}"))),
    }
}

const fn alert_severity_as_str(severity: AlertSeverity) -> &'static str {
    match severity {
        AlertSeverity::Warn => "warn",
        AlertSeverity::Critical => "critical",
    }
}

fn parse_alert_severity(raw: &str) -> Result<AlertSeverity, StoreError> {
    match raw {
        "warn" => Ok(AlertSeverity::Warn),
        "critical" => Ok(AlertSeverity::Critical),
        other => Err(StoreError::InvalidData(format!("unknown alert severity: {other}"))),
    }
}
