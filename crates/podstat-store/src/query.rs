// SPDX-License-Identifier: 0BSD
//! Time-series network, interface, metric, and file-size queries for `Store`.

use crate::error::StoreError;
use crate::rollup::Store;
use crate::time::{floor_5m, floor_day, floor_hour, floor_month, i64_to_u64};
use podstat_schema::prober::{MetricRollupRow, NetRollupRow};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub use crate::state::StoredBaseline;

/// Time-series rollup horizon supported by `podstat-store`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollupPeriod {
    FiveMin,
    Hour,
    Day,
    Month,
    Year,
    Top,
}

/// Persisted interface metadata and cumulative byte counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterfaceSummary {
    pub id: i64,
    pub name: String,
    pub alias: Option<String>,
    pub active: bool,
    pub created_s: i64,
    pub updated_s: i64,
    pub rx_total: u64,
    pub tx_total: u64,
}

impl Store {
    /// Lists all tracked network interfaces ordered by name.
    pub fn query_interfaces(&self) -> Result<Vec<InterfaceSummary>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, alias, active, created_s, updated_s, rx_total, tx_total
             FROM interfaces
             ORDER BY name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(InterfaceSummary {
                id: row.get(0)?,
                name: row.get(1)?,
                alias: row.get(2)?,
                active: row.get::<_, i64>(3)? != 0,
                created_s: row.get(4)?,
                updated_s: row.get(5)?,
                rx_total: i64_to_u64(row.get(6)?),
                tx_total: i64_to_u64(row.get(7)?),
            })
        })?;
        collect_rows(rows)
    }

    /// Queries network rollup rows for one period, optionally filtered by interface name.
    pub fn query_net(
        &self,
        period: RollupPeriod,
        iface: Option<&str>,
        limit: usize,
    ) -> Result<Vec<NetRollupRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        if period == RollupPeriod::Top {
            return self.query_net_top(iface, lim);
        }
        let table = match period {
            RollupPeriod::FiveMin => "net_5m",
            RollupPeriod::Hour => "net_hour",
            RollupPeriod::Day => "net_day",
            RollupPeriod::Month => "net_month",
            RollupPeriod::Year => "net_year",
            RollupPeriod::Top => unreachable!(),
        };
        if let Some(name) = iface {
            let sql = format!(
                "SELECT i.name, n.ts_s, n.rx_bytes, n.tx_bytes, n.rx_packets, n.tx_packets,
                        n.rx_drops, n.tx_drops, n.rx_p95_bps, n.tx_p95_bps,
                        n.rx_max_bps, n.tx_max_bps
                 FROM {table} n
                 JOIN interfaces i ON i.id = n.iface_id
                 WHERE i.name = ?1
                 ORDER BY n.ts_s DESC
                 LIMIT ?2"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params![name, lim], map_net_row)?;
            collect_rows(rows)
        } else {
            let sql = format!(
                "SELECT i.name, n.ts_s, n.rx_bytes, n.tx_bytes, n.rx_packets, n.tx_packets,
                        n.rx_drops, n.tx_drops, n.rx_p95_bps, n.tx_p95_bps,
                        n.rx_max_bps, n.tx_max_bps
                 FROM {table} n
                 JOIN interfaces i ON i.id = n.iface_id
                 ORDER BY n.ts_s DESC, i.name ASC
                 LIMIT ?1"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map([lim], map_net_row)?;
            collect_rows(rows)
        }
    }

    fn query_net_top(&self, iface: Option<&str>, lim: i64) -> Result<Vec<NetRollupRow>, StoreError> {
        if let Some(name) = iface {
            let mut stmt = self.conn.prepare(
                "SELECT i.name, t.day_ts_s, t.rx_bytes, t.tx_bytes
                 FROM net_top t
                 JOIN interfaces i ON i.id = t.iface_id
                 WHERE i.name = ?1
                 ORDER BY (t.rx_bytes + t.tx_bytes) DESC, t.day_ts_s DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![name, lim], map_net_top_row)?;
            collect_rows(rows)
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT i.name, t.day_ts_s, t.rx_bytes, t.tx_bytes
                 FROM net_top t
                 JOIN interfaces i ON i.id = t.iface_id
                 ORDER BY (t.rx_bytes + t.tx_bytes) DESC, t.day_ts_s DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map([lim], map_net_top_row)?;
            collect_rows(rows)
        }
    }

    /// Returns `(rx_bytes, tx_bytes)` for `iface` during the UTC month containing `month_ts_s`.
    pub fn query_monthly_bytes(&self, iface: &str, month_ts_s: i64) -> Result<(u64, u64), StoreError> {
        let bucket_ts = floor_month(month_ts_s);
        let row: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT m.rx_bytes, m.tx_bytes
                 FROM net_month m
                 JOIN interfaces i ON i.id = m.iface_id
                 WHERE i.name = ?1 AND m.ts_s = ?2",
                params![iface, bucket_ts],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map_or((0, 0), |(rx, tx)| (i64_to_u64(rx), i64_to_u64(tx))))
    }

    /// Queries metric rollup rows for `series` in `period`, newest first.
    pub fn query_metric(
        &self,
        period: RollupPeriod,
        series: &str,
        limit: usize,
    ) -> Result<Vec<MetricRollupRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let table = metric_table_name(period)?;
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let sql = format!(
            "SELECT s.name, m.ts_s, m.count, m.sum, m.min, m.p50, m.p95, m.p99, m.max
             FROM {table} m
             JOIN series s ON s.id = m.series_id
             WHERE s.name = ?1
             ORDER BY m.ts_s DESC
             LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![series, lim], map_metric_row)?;
        collect_rows(rows)
    }

    /// Loads the serialized sketch BLOB for one metric bucket, if stored.
    pub fn query_metric_sketch(
        &self,
        period: RollupPeriod,
        series: &str,
        ts_s: i64,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let table = metric_table_name(period)?;
        let bucket_ts = match period {
            RollupPeriod::FiveMin => floor_5m(ts_s),
            RollupPeriod::Hour => floor_hour(ts_s),
            RollupPeriod::Day => floor_day(ts_s),
            RollupPeriod::Month => floor_month(ts_s),
            RollupPeriod::Year | RollupPeriod::Top => unreachable!(),
        };
        let sql = format!(
            "SELECT m.sketch
             FROM {table} m
             JOIN series s ON s.id = m.series_id
             WHERE s.name = ?1 AND m.ts_s = ?2"
        );
        let sketch: Option<Option<Vec<u8>>> =
            self.conn.query_row(&sql, params![series, bucket_ts], |row| row.get(0)).optional()?;
        Ok(sketch.flatten())
    }

    /// Returns the newest `metric_5m` row for each series whose name starts with `prefix`.
    pub fn query_latest_metrics(&self, prefix: &str) -> Result<Vec<MetricRollupRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT s.name, m.ts_s, m.count, m.sum, m.min, m.p50, m.p95, m.p99, m.max
             FROM series s
             JOIN metric_5m m ON m.series_id = s.id
             WHERE (?1 = '' OR substr(s.name, 1, length(?1)) = ?1)
               AND m.ts_s = (SELECT MAX(m2.ts_s) FROM metric_5m m2 WHERE m2.series_id = s.id)
             ORDER BY s.name ASC",
        )?;
        let rows = stmt.query_map([prefix], map_metric_row)?;
        collect_rows(rows)
    }

    /// Returns the combined on-disk byte size of the main database and WAL file.
    pub fn db_file_bytes(&self) -> u64 {
        if self.path.as_os_str().is_empty() {
            return 0;
        }
        let main = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let mut wal_os = self.path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal = std::fs::metadata(Path::new(&wal_os)).map(|m| m.len()).unwrap_or(0);
        main.saturating_add(wal)
    }
}

pub(crate) fn collect_rows<T>(rows: impl Iterator<Item = rusqlite::Result<T>>) -> Result<Vec<T>, StoreError> {
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn metric_table_name(period: RollupPeriod) -> Result<&'static str, StoreError> {
    match period {
        RollupPeriod::FiveMin => Ok("metric_5m"),
        RollupPeriod::Hour => Ok("metric_hour"),
        RollupPeriod::Day => Ok("metric_day"),
        RollupPeriod::Month => Ok("metric_month"),
        RollupPeriod::Year | RollupPeriod::Top => {
            Err(StoreError::InvalidData("metric rollups only support 5m, hour, day, and month periods".into()))
        }
    }
}

fn map_net_row(row: &Row<'_>) -> rusqlite::Result<NetRollupRow> {
    Ok(NetRollupRow {
        iface: row.get(0)?,
        ts_s: row.get(1)?,
        rx_bytes: i64_to_u64(row.get(2)?),
        tx_bytes: i64_to_u64(row.get(3)?),
        rx_packets: i64_to_u64(row.get(4)?),
        tx_packets: i64_to_u64(row.get(5)?),
        rx_drops: i64_to_u64(row.get(6)?),
        tx_drops: i64_to_u64(row.get(7)?),
        rx_p95_bps: i64_to_u64(row.get(8)?),
        tx_p95_bps: i64_to_u64(row.get(9)?),
        rx_max_bps: i64_to_u64(row.get(10)?),
        tx_max_bps: i64_to_u64(row.get(11)?),
    })
}

fn map_net_top_row(row: &Row<'_>) -> rusqlite::Result<NetRollupRow> {
    Ok(NetRollupRow {
        iface: row.get(0)?,
        ts_s: row.get(1)?,
        rx_bytes: i64_to_u64(row.get(2)?),
        tx_bytes: i64_to_u64(row.get(3)?),
        rx_packets: 0,
        tx_packets: 0,
        rx_drops: 0,
        tx_drops: 0,
        rx_p95_bps: 0,
        tx_p95_bps: 0,
        rx_max_bps: 0,
        tx_max_bps: 0,
    })
}

fn map_metric_row(row: &Row<'_>) -> rusqlite::Result<MetricRollupRow> {
    let count = i64_to_u64(row.get(2)?);
    let sum: f64 = row.get(3)?;
    let mean = if count > 0 { sum / (count as f64) } else { 0.0 };
    Ok(MetricRollupRow {
        series: row.get(0)?,
        ts_s: row.get(1)?,
        count,
        mean,
        min: row.get(4)?,
        p50: row.get(5)?,
        p95: row.get(6)?,
        p99: row.get(7)?,
        max: row.get(8)?,
    })
}
