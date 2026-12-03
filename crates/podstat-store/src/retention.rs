// SPDX-License-Identifier: 0BSD
//! Per-interface, per-series, and global row retention pruning for `Store`.

use crate::error::StoreError;
use crate::rollup::{DEFAULT_NET_TOP_ROWS, Store};
use rusqlite::{OptionalExtension, Transaction, params};

/// Per-interface, per-series, and global row retention bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub net_5m_max_rows: usize,
    pub net_hour_max_rows: usize,
    pub net_day_max_rows: usize,
    pub net_month_max_rows: usize,
    pub net_top_max_rows: usize,
    pub metric_5m_max_rows: usize,
    pub metric_hour_max_rows: usize,
    pub metric_day_max_rows: usize,
    pub metric_month_max_rows: usize,
    pub kmsg_events_max: usize,
    pub canary_history_max: usize,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            net_5m_max_rows: 576,
            net_hour_max_rows: 168,
            net_day_max_rows: 60,
            net_month_max_rows: 60,
            net_top_max_rows: DEFAULT_NET_TOP_ROWS,
            metric_5m_max_rows: 576,
            metric_hour_max_rows: 168,
            metric_day_max_rows: 60,
            metric_month_max_rows: 60,
            kmsg_events_max: 2_000,
            canary_history_max: 1_000,
        }
    }
}

impl Store {
    /// Enforces per-interface, per-series, kmsg, and canary row limits.
    ///
    /// Never prunes `net_year`.
    pub fn prune(&mut self, policy: &RetentionPolicy) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        let iface_ids = collect_ids(&tx, "SELECT id FROM interfaces")?;
        for iface_id in iface_ids {
            prune_bucket_table(&tx, "net_5m", "iface_id", iface_id, policy.net_5m_max_rows)?;
            prune_bucket_table(&tx, "net_hour", "iface_id", iface_id, policy.net_hour_max_rows)?;
            prune_bucket_table(&tx, "net_day", "iface_id", iface_id, policy.net_day_max_rows)?;
            prune_bucket_table(&tx, "net_month", "iface_id", iface_id, policy.net_month_max_rows)?;
            trim_net_top(&tx, iface_id, policy.net_top_max_rows)?;
        }

        let series_ids = collect_ids(&tx, "SELECT id FROM series")?;
        for series_id in series_ids {
            prune_bucket_table(&tx, "metric_5m", "series_id", series_id, policy.metric_5m_max_rows)?;
            prune_bucket_table(&tx, "metric_hour", "series_id", series_id, policy.metric_hour_max_rows)?;
            prune_bucket_table(&tx, "metric_day", "series_id", series_id, policy.metric_day_max_rows)?;
            prune_bucket_table(&tx, "metric_month", "series_id", series_id, policy.metric_month_max_rows)?;
        }

        prune_kmsg_events(&tx, policy.kmsg_events_max)?;
        prune_canary_history(&tx, policy.canary_history_max)?;
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn trim_net_top(tx: &Transaction<'_>, iface_id: i64, max_rows: usize) -> Result<(), StoreError> {
    if max_rows == 0 {
        tx.execute("DELETE FROM net_top WHERE iface_id = ?1", [iface_id])?;
        return Ok(());
    }
    let limit = i64::try_from(max_rows).unwrap_or(i64::MAX);
    tx.execute(
        "DELETE FROM net_top
         WHERE iface_id = ?1
           AND day_ts_s NOT IN (
               SELECT day_ts_s FROM net_top
               WHERE iface_id = ?1
               ORDER BY (rx_bytes + tx_bytes) DESC, day_ts_s DESC
               LIMIT ?2
           )",
        params![iface_id, limit],
    )?;
    Ok(())
}

fn collect_ids(tx: &Transaction<'_>, sql: &str) -> Result<Vec<i64>, StoreError> {
    let mut stmt = tx.prepare(sql)?;
    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
    let mut ids = Vec::new();
    for id in rows {
        ids.push(id?);
    }
    Ok(ids)
}

fn prune_bucket_table(
    tx: &Transaction<'_>,
    table: &str,
    key_col: &str,
    key_id: i64,
    max_rows: usize,
) -> Result<(), StoreError> {
    if max_rows == 0 {
        let sql = format!("DELETE FROM {table} WHERE {key_col} = ?1");
        tx.execute(&sql, [key_id])?;
        return Ok(());
    }
    let offset = i64::try_from(max_rows - 1).unwrap_or(i64::MAX);
    let cutoff_sql = format!("SELECT ts_s FROM {table} WHERE {key_col} = ?1 ORDER BY ts_s DESC LIMIT 1 OFFSET ?2");
    let cutoff: Option<i64> = tx.query_row(&cutoff_sql, params![key_id, offset], |row| row.get(0)).optional()?;
    if let Some(cutoff_ts) = cutoff {
        let del_sql = format!("DELETE FROM {table} WHERE {key_col} = ?1 AND ts_s < ?2");
        tx.execute(&del_sql, params![key_id, cutoff_ts])?;
    }
    Ok(())
}

fn prune_kmsg_events(tx: &Transaction<'_>, max_rows: usize) -> Result<(), StoreError> {
    if max_rows == 0 {
        tx.execute("DELETE FROM kmsg_events", [])?;
        return Ok(());
    }
    let limit = i64::try_from(max_rows).unwrap_or(i64::MAX);
    tx.execute(
        "DELETE FROM kmsg_events
         WHERE id NOT IN (
             SELECT id FROM kmsg_events ORDER BY ts_s DESC, id DESC LIMIT ?1
         )",
        [limit],
    )?;
    Ok(())
}

fn prune_canary_history(tx: &Transaction<'_>, max_rows: usize) -> Result<(), StoreError> {
    if max_rows == 0 {
        tx.execute("DELETE FROM canary_history", [])?;
        return Ok(());
    }
    let offset = i64::try_from(max_rows - 1).unwrap_or(i64::MAX);
    let cutoff: Option<i64> = tx
        .query_row("SELECT ts_s FROM canary_history ORDER BY ts_s DESC LIMIT 1 OFFSET ?1", [offset], |row| row.get(0))
        .optional()?;
    if let Some(cutoff_ts) = cutoff {
        tx.execute("DELETE FROM canary_history WHERE ts_s < ?1", [cutoff_ts])?;
    }
    Ok(())
}
