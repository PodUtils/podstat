// SPDX-License-Identifier: 0BSD
//! SQLite WAL rollup store, atomic bucket upserts, checkpointing, and disk-space guard.

use crate::error::StoreError;
use crate::query::RollupPeriod;
use crate::retention::trim_net_top;
use crate::schema;
use crate::time::{floor_5m, floor_day, floor_hour, floor_month, floor_year, u64_to_i64};
use rusqlite::{Connection, OpenFlags, Transaction, params};
use std::fmt;
use std::path::{Path, PathBuf};

pub use crate::retention::RetentionPolicy;

/// Default free-space floor (32 MiB) below which writes pause cleanly.
pub const DEFAULT_MIN_FREE_BYTES: u64 = 32 * 1024 * 1024;

/// Default number of top traffic days kept per interface in `net_top`.
pub const DEFAULT_NET_TOP_ROWS: usize = 20;

/// Callback returning available filesystem bytes for a path.
pub type FreeSpaceFn = Box<dyn Fn(&Path) -> Option<u64> + Send>;

/// Network traffic increment applied atomically across all rollup horizons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetBucketUpdate {
    pub iface: String,
    pub ts_s: i64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_p95_bps: u64,
    pub tx_p95_bps: u64,
    pub rx_max_bps: u64,
    pub tx_max_bps: u64,
}

/// Aggregated metric bucket written to `metric_5m` or higher rollup tables.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricBucketUpdate {
    pub series: String,
    pub ts_s: i64,
    pub count: u64,
    pub sum: f64,
    pub min: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub sketch_blob: Option<Vec<u8>>,
}

/// Bounded SQLite WAL time-series and state store.
pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) path: PathBuf,
    pub(crate) min_free_bytes: u64,
    pub(crate) writes_paused: bool,
    free_space_fn: FreeSpaceFn,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("min_free_bytes", &self.min_free_bytes)
            .field("writes_paused", &self.writes_paused)
            .finish()
    }
}

impl Store {
    /// Opens or creates a SQLite WAL store at `path`.
    ///
    /// Creates missing parent directories with mode `0750` on Unix.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o750))?;
            }
        }
        let conn = Connection::open(path)?;
        schema::initialize(&conn)?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
            min_free_bytes: DEFAULT_MIN_FREE_BYTES,
            writes_paused: false,
            free_space_fn: Box::new(default_free_space),
        })
    }

    /// Opens an existing SQLite store in read-only mode without DDL or writes.
    pub fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        let conn =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.execute_batch(schema::READ_ONLY_PRAGMAS)?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
            min_free_bytes: DEFAULT_MIN_FREE_BYTES,
            writes_paused: true,
            free_space_fn: Box::new(|_| None),
        })
    }

    /// Opens an ephemeral in-memory store for tests.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        schema::initialize(&conn)?;
        Ok(Self {
            conn,
            path: PathBuf::new(),
            min_free_bytes: DEFAULT_MIN_FREE_BYTES,
            writes_paused: false,
            free_space_fn: Box::new(|_| None),
        })
    }

    /// Returns the database file path, or an empty path for in-memory stores.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the free-space threshold in bytes.
    pub fn min_free_bytes(&self) -> u64 {
        self.min_free_bytes
    }

    /// Updates the free-space threshold in bytes.
    pub fn set_min_free_bytes(&mut self, bytes: u64) {
        self.min_free_bytes = bytes;
    }

    /// Returns `true` when low disk space pauses writes.
    pub fn writes_paused(&self) -> bool {
        self.writes_paused
    }

    /// Installs a custom free-space probe callback.
    pub fn set_free_space_checker<F>(&mut self, checker: F)
    where
        F: Fn(&Path) -> Option<u64> + Send + 'static,
    {
        self.free_space_fn = Box::new(checker);
    }

    /// Checks available filesystem space and updates `writes_paused`.
    ///
    /// Returns available bytes when the checker can measure the store path.
    pub fn check_disk_space(&mut self) -> Option<u64> {
        let avail = (self.free_space_fn)(&self.path)?;
        self.writes_paused = avail < self.min_free_bytes;
        Some(avail)
    }

    /// Applies one network traffic update across `interfaces`, all five rollup tables, and `net_top`.
    pub fn upsert_net(&mut self, update: &NetBucketUpdate) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        upsert_net_in_tx(&tx, update)?;
        tx.commit()?;
        Ok(())
    }

    /// Applies a slice of network traffic updates inside one transaction.
    pub fn upsert_net_batch(&mut self, updates: &[NetBucketUpdate]) -> Result<(), StoreError> {
        if self.writes_paused || updates.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for update in updates {
            upsert_net_in_tx(&tx, update)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Upserts one 5-minute metric rollup row without a sketch BLOB.
    pub fn upsert_metric_5m(&mut self, update: &MetricBucketUpdate) -> Result<(), StoreError> {
        self.upsert_metric_rollup(RollupPeriod::FiveMin, update)
    }

    /// Upserts one metric rollup row into the specified period table.
    ///
    /// Strips `sketch_blob` for `FiveMin` and preserves it for `Hour`, `Day`, and `Month`.
    pub fn upsert_metric_rollup(
        &mut self,
        period: RollupPeriod,
        update: &MetricBucketUpdate,
    ) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        upsert_metric_in_tx(&tx, period, update)?;
        tx.commit()?;
        Ok(())
    }

    /// Upserts a slice of metric rollup rows for one period inside one transaction.
    pub fn upsert_metric_batch(
        &mut self,
        period: RollupPeriod,
        updates: &[MetricBucketUpdate],
    ) -> Result<(), StoreError> {
        if self.writes_paused || updates.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for update in updates {
            upsert_metric_in_tx(&tx, period, update)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Reclaims incremental free pages, updates query planner statistics, and truncates the WAL.
    pub fn checkpoint_and_vacuum(&mut self) -> Result<(), StoreError> {
        if self.writes_paused {
            return Ok(());
        }
        self.conn.execute_batch(
            "PRAGMA incremental_vacuum(32);\n\
             PRAGMA optimize;\n\
             PRAGMA wal_checkpoint(TRUNCATE);",
        )?;
        Ok(())
    }
}

fn upsert_net_in_tx(tx: &Transaction<'_>, update: &NetBucketUpdate) -> Result<(), StoreError> {
    let rx_bytes = u64_to_i64(update.rx_bytes);
    let tx_bytes = u64_to_i64(update.tx_bytes);
    tx.execute(
        "INSERT INTO interfaces (name, active, created_s, updated_s, rx_total, tx_total)
         VALUES (?1, 1, ?2, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET
             active = 1,
             updated_s = MAX(updated_s, excluded.updated_s),
             rx_total = rx_total + excluded.rx_total,
             tx_total = tx_total + excluded.tx_total",
        params![update.iface, update.ts_s, rx_bytes, tx_bytes],
    )?;
    let iface_id: i64 = tx.query_row("SELECT id FROM interfaces WHERE name = ?1", [&update.iface], |row| row.get(0))?;

    let ts_day = floor_day(update.ts_s);
    let buckets = [
        ("net_5m", floor_5m(update.ts_s)),
        ("net_hour", floor_hour(update.ts_s)),
        ("net_day", ts_day),
        ("net_month", floor_month(update.ts_s)),
        ("net_year", floor_year(update.ts_s)),
    ];
    let rx_packets = u64_to_i64(update.rx_packets);
    let tx_packets = u64_to_i64(update.tx_packets);
    let rx_drops = u64_to_i64(update.rx_drops);
    let tx_drops = u64_to_i64(update.tx_drops);
    let rx_p95_bps = u64_to_i64(update.rx_p95_bps);
    let tx_p95_bps = u64_to_i64(update.tx_p95_bps);
    let rx_max_bps = u64_to_i64(update.rx_max_bps);
    let tx_max_bps = u64_to_i64(update.tx_max_bps);

    for (table, bucket_ts) in buckets {
        let sql = format!(
            "INSERT INTO {table} (
                 iface_id, ts_s, rx_bytes, tx_bytes, rx_packets, tx_packets,
                 rx_drops, tx_drops, rx_p95_bps, tx_p95_bps, rx_max_bps, tx_max_bps
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(iface_id, ts_s) DO UPDATE SET
                 rx_bytes = rx_bytes + excluded.rx_bytes,
                 tx_bytes = tx_bytes + excluded.tx_bytes,
                 rx_packets = rx_packets + excluded.rx_packets,
                 tx_packets = tx_packets + excluded.tx_packets,
                 rx_drops = rx_drops + excluded.rx_drops,
                 tx_drops = tx_drops + excluded.tx_drops,
                 rx_p95_bps = MAX(rx_p95_bps, excluded.rx_p95_bps),
                 tx_p95_bps = MAX(tx_p95_bps, excluded.tx_p95_bps),
                 rx_max_bps = MAX(rx_max_bps, excluded.rx_max_bps),
                 tx_max_bps = MAX(tx_max_bps, excluded.tx_max_bps)"
        );
        tx.execute(
            &sql,
            params![
                iface_id, bucket_ts, rx_bytes, tx_bytes, rx_packets, tx_packets, rx_drops, tx_drops, rx_p95_bps,
                tx_p95_bps, rx_max_bps, tx_max_bps
            ],
        )?;
    }

    tx.execute(
        "INSERT INTO net_top (iface_id, day_ts_s, rx_bytes, tx_bytes)
         SELECT iface_id, ts_s, rx_bytes, tx_bytes FROM net_day
         WHERE iface_id = ?1 AND ts_s = ?2
         ON CONFLICT(iface_id, day_ts_s) DO UPDATE SET
             rx_bytes = excluded.rx_bytes,
             tx_bytes = excluded.tx_bytes",
        params![iface_id, ts_day],
    )?;
    trim_net_top(tx, iface_id, DEFAULT_NET_TOP_ROWS)?;
    Ok(())
}

fn upsert_metric_in_tx(
    tx: &Transaction<'_>,
    period: RollupPeriod,
    update: &MetricBucketUpdate,
) -> Result<(), StoreError> {
    let (table, bucket_ts, keep_sketch) = match period {
        RollupPeriod::FiveMin => ("metric_5m", floor_5m(update.ts_s), false),
        RollupPeriod::Hour => ("metric_hour", floor_hour(update.ts_s), true),
        RollupPeriod::Day => ("metric_day", floor_day(update.ts_s), true),
        RollupPeriod::Month => ("metric_month", floor_month(update.ts_s), true),
        RollupPeriod::Year | RollupPeriod::Top => {
            return Err(StoreError::InvalidData("metric rollups only support 5m, hour, day, and month periods".into()));
        }
    };

    tx.execute("INSERT OR IGNORE INTO series (name) VALUES (?1)", [&update.series])?;
    let series_id: i64 = tx.query_row("SELECT id FROM series WHERE name = ?1", [&update.series], |row| row.get(0))?;
    let sketch: Option<&[u8]> = if keep_sketch { update.sketch_blob.as_deref() } else { None };
    let sql = if period == RollupPeriod::FiveMin {
        // Merge partial 5m flushes or mid-bucket restarts without losing counts or sums.
        "INSERT INTO metric_5m (
             series_id, ts_s, count, sum, min, p50, p95, p99, max, sketch
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(series_id, ts_s) DO UPDATE SET
             count = count + excluded.count,
             sum = sum + excluded.sum,
             min = MIN(min, excluded.min),
             p50 = CASE
                 WHEN (count + excluded.count) > 0
                 THEN (p50 * count + excluded.p50 * excluded.count) / CAST(count + excluded.count AS REAL)
                 ELSE excluded.p50
             END,
             p95 = MAX(p95, excluded.p95),
             p99 = MAX(p99, excluded.p99),
             max = MAX(max, excluded.max),
             sketch = NULL"
            .to_string()
    } else {
        format!(
            "INSERT INTO {table} (
                 series_id, ts_s, count, sum, min, p50, p95, p99, max, sketch
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(series_id, ts_s) DO UPDATE SET
                 count = excluded.count,
                 sum = excluded.sum,
                 min = excluded.min,
                 p50 = excluded.p50,
                 p95 = excluded.p95,
                 p99 = excluded.p99,
                 max = excluded.max,
                 sketch = excluded.sketch"
        )
    };
    tx.execute(
        &sql,
        params![
            series_id,
            bucket_ts,
            u64_to_i64(update.count),
            sanitize_f64(update.sum),
            sanitize_f64(update.min),
            sanitize_f64(update.p50),
            sanitize_f64(update.p95),
            sanitize_f64(update.p99),
            sanitize_f64(update.max),
            sketch
        ],
    )?;
    Ok(())
}

/// Replaces non-finite floats (`NaN`, `Inf`) with `0.0` before `STRICT` SQLite writes.
#[inline]
pub(crate) fn sanitize_f64(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Maps non-finite optional floats to `None` before SQLite writes.
#[inline]
pub(crate) fn sanitize_opt_f64(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

#[cfg(unix)]
fn default_free_space(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if path.as_os_str().is_empty() {
        return None;
    }
    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
        if probe.as_os_str().is_empty() {
            probe = Path::new(".");
            break;
        }
    }
    let c_path = CString::new(probe.as_os_str().as_bytes()).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `c_path` is NUL-terminated and `st` provides writable aligned storage.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), st.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `libc::statvfs` initialized `st` when returning zero.
    let st = unsafe { st.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let block_size = if st.f_frsize != 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
    #[allow(clippy::unnecessary_cast)]
    Some((st.f_bavail as u64).saturating_mul(block_size))
}

#[cfg(not(unix))]
fn default_free_space(_path: &Path) -> Option<u64> {
    None
}
