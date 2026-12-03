// SPDX-License-Identifier: 0BSD
//! SQLite WAL PRAGMAs and bounded `STRICT` schema DDL for `podstat-store`.

use crate::error::StoreError;
use rusqlite::{Connection, OptionalExtension};

/// Current SQLite schema version recorded in `meta`.
pub const SCHEMA_VERSION: &str = "1";

/// Database creation and migration PRAGMAs applied before table creation.
pub const CREATION_PRAGMAS: &str = "\
PRAGMA page_size = 4096;
PRAGMA auto_vacuum = INCREMENTAL;
";

/// Low-RSS WAL PRAGMAs applied on every writable connection open.
pub const OPEN_PRAGMAS: &str = "\
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA cache_size = -512;
PRAGMA mmap_size = 0;
PRAGMA temp_store = MEMORY;
PRAGMA wal_autocheckpoint = 64;
PRAGMA journal_size_limit = 524288;
";

/// Low-RSS PRAGMAs applied on every read-only connection open.
pub const READ_ONLY_PRAGMAS: &str = "\
PRAGMA busy_timeout = 5000;
PRAGMA query_only = ON;
PRAGMA cache_size = -512;
PRAGMA mmap_size = 0;
PRAGMA temp_store = MEMORY;
";

/// Full `STRICT` schema DDL for all rollup, watchdog, canary, and alert tables.
pub const SCHEMA_DDL: &str = "\
CREATE TABLE IF NOT EXISTS meta (
    k TEXT PRIMARY KEY,
    v TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS interfaces (
    id INTEGER PRIMARY KEY,
    name TEXT UNIQUE NOT NULL,
    alias TEXT,
    active INTEGER NOT NULL DEFAULT 1,
    created_s INTEGER NOT NULL,
    updated_s INTEGER NOT NULL,
    rx_total INTEGER NOT NULL DEFAULT 0,
    tx_total INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE IF NOT EXISTS net_5m (
    iface_id INTEGER NOT NULL REFERENCES interfaces(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    rx_bytes INTEGER NOT NULL,
    tx_bytes INTEGER NOT NULL,
    rx_packets INTEGER NOT NULL,
    tx_packets INTEGER NOT NULL,
    rx_drops INTEGER NOT NULL,
    tx_drops INTEGER NOT NULL,
    rx_p95_bps INTEGER NOT NULL,
    tx_p95_bps INTEGER NOT NULL,
    rx_max_bps INTEGER NOT NULL,
    tx_max_bps INTEGER NOT NULL,
    PRIMARY KEY (iface_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS net_hour (
    iface_id INTEGER NOT NULL REFERENCES interfaces(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    rx_bytes INTEGER NOT NULL,
    tx_bytes INTEGER NOT NULL,
    rx_packets INTEGER NOT NULL,
    tx_packets INTEGER NOT NULL,
    rx_drops INTEGER NOT NULL,
    tx_drops INTEGER NOT NULL,
    rx_p95_bps INTEGER NOT NULL,
    tx_p95_bps INTEGER NOT NULL,
    rx_max_bps INTEGER NOT NULL,
    tx_max_bps INTEGER NOT NULL,
    PRIMARY KEY (iface_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS net_day (
    iface_id INTEGER NOT NULL REFERENCES interfaces(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    rx_bytes INTEGER NOT NULL,
    tx_bytes INTEGER NOT NULL,
    rx_packets INTEGER NOT NULL,
    tx_packets INTEGER NOT NULL,
    rx_drops INTEGER NOT NULL,
    tx_drops INTEGER NOT NULL,
    rx_p95_bps INTEGER NOT NULL,
    tx_p95_bps INTEGER NOT NULL,
    rx_max_bps INTEGER NOT NULL,
    tx_max_bps INTEGER NOT NULL,
    PRIMARY KEY (iface_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS net_month (
    iface_id INTEGER NOT NULL REFERENCES interfaces(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    rx_bytes INTEGER NOT NULL,
    tx_bytes INTEGER NOT NULL,
    rx_packets INTEGER NOT NULL,
    tx_packets INTEGER NOT NULL,
    rx_drops INTEGER NOT NULL,
    tx_drops INTEGER NOT NULL,
    rx_p95_bps INTEGER NOT NULL,
    tx_p95_bps INTEGER NOT NULL,
    rx_max_bps INTEGER NOT NULL,
    tx_max_bps INTEGER NOT NULL,
    PRIMARY KEY (iface_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS net_year (
    iface_id INTEGER NOT NULL REFERENCES interfaces(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    rx_bytes INTEGER NOT NULL,
    tx_bytes INTEGER NOT NULL,
    rx_packets INTEGER NOT NULL,
    tx_packets INTEGER NOT NULL,
    rx_drops INTEGER NOT NULL,
    tx_drops INTEGER NOT NULL,
    rx_p95_bps INTEGER NOT NULL,
    tx_p95_bps INTEGER NOT NULL,
    rx_max_bps INTEGER NOT NULL,
    tx_max_bps INTEGER NOT NULL,
    PRIMARY KEY (iface_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS net_top (
    iface_id INTEGER NOT NULL REFERENCES interfaces(id) ON DELETE CASCADE,
    day_ts_s INTEGER NOT NULL,
    rx_bytes INTEGER NOT NULL,
    tx_bytes INTEGER NOT NULL,
    PRIMARY KEY (iface_id, day_ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS series (
    id INTEGER PRIMARY KEY,
    name TEXT UNIQUE NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS metric_5m (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    count INTEGER NOT NULL,
    sum REAL NOT NULL,
    min REAL NOT NULL,
    p50 REAL NOT NULL,
    p95 REAL NOT NULL,
    p99 REAL NOT NULL,
    max REAL NOT NULL,
    sketch BLOB,
    PRIMARY KEY (series_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metric_hour (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    count INTEGER NOT NULL,
    sum REAL NOT NULL,
    min REAL NOT NULL,
    p50 REAL NOT NULL,
    p95 REAL NOT NULL,
    p99 REAL NOT NULL,
    max REAL NOT NULL,
    sketch BLOB,
    PRIMARY KEY (series_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metric_day (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    count INTEGER NOT NULL,
    sum REAL NOT NULL,
    min REAL NOT NULL,
    p50 REAL NOT NULL,
    p95 REAL NOT NULL,
    p99 REAL NOT NULL,
    max REAL NOT NULL,
    sketch BLOB,
    PRIMARY KEY (series_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metric_month (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    ts_s INTEGER NOT NULL,
    count INTEGER NOT NULL,
    sum REAL NOT NULL,
    min REAL NOT NULL,
    p50 REAL NOT NULL,
    p95 REAL NOT NULL,
    p99 REAL NOT NULL,
    max REAL NOT NULL,
    sketch BLOB,
    PRIMARY KEY (series_id, ts_s)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS kmsg_events (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    severity INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    ts_s INTEGER NOT NULL,
    duration_ns INTEGER,
    message TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS canary_baseline (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    ts_s INTEGER NOT NULL,
    ops_per_sec REAL NOT NULL,
    mem_p50_ns REAL,
    fsync_p50_ms REAL
) STRICT;

CREATE TABLE IF NOT EXISTS canary_history (
    ts_s INTEGER PRIMARY KEY,
    ops_per_sec REAL NOT NULL,
    canary_ratio REAL NOT NULL,
    cpu_wall_ratio REAL NOT NULL,
    regime TEXT NOT NULL,
    mem_p50_ns REAL,
    mem_spread REAL,
    fsync_p50_ms REAL,
    degraded INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS alerts (
    key TEXT PRIMARY KEY,
    severity TEXT NOT NULL,
    active INTEGER NOT NULL,
    consecutive_failures INTEGER NOT NULL,
    consecutive_ok INTEGER NOT NULL DEFAULT 0,
    opened_at_s INTEGER,
    last_change_s INTEGER NOT NULL,
    message TEXT NOT NULL,
    external_ref TEXT
) STRICT, WITHOUT ROWID;
";

/// Applies PRAGMAs, creates missing tables, migrates `alerts`, and records schema version.
pub fn initialize(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    if has_current_schema(conn)? {
        conn.execute_batch(OPEN_PRAGMAS)?;
        ensure_alerts_consecutive_ok(conn)?;
        return Ok(());
    }
    conn.execute_batch(CREATION_PRAGMAS)?;
    conn.execute_batch(OPEN_PRAGMAS)?;
    conn.execute_batch(SCHEMA_DDL)?;
    ensure_alerts_consecutive_ok(conn)?;
    conn.execute("INSERT OR IGNORE INTO meta (k, v) VALUES ('schema_version', ?1)", [SCHEMA_VERSION])?;
    Ok(())
}

fn has_current_schema(conn: &Connection) -> Result<bool, StoreError> {
    let has_meta: Option<i64> = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta'", [], |row| row.get(0))
        .optional()?;
    if has_meta.is_none() {
        return Ok(false);
    }
    let version: Option<String> =
        conn.query_row("SELECT v FROM meta WHERE k = 'schema_version'", [], |row| row.get(0)).optional()?;
    Ok(version.as_deref() == Some(SCHEMA_VERSION))
}

fn ensure_alerts_consecutive_ok(conn: &Connection) -> Result<(), StoreError> {
    let mut stmt = conn.prepare("PRAGMA table_info(alerts)")?;
    let mut rows = stmt.query([])?;
    let mut has_table = false;
    let mut has_col = false;
    while let Some(row) = rows.next()? {
        has_table = true;
        let name: String = row.get(1)?;
        if name == "consecutive_ok" {
            has_col = true;
            break;
        }
    }
    drop(rows);
    drop(stmt);
    if has_table && !has_col {
        conn.execute_batch("ALTER TABLE alerts ADD COLUMN consecutive_ok INTEGER NOT NULL DEFAULT 0;")?;
    }
    Ok(())
}
