// SPDX-License-Identifier: 0BSD
//! Read-only importer for `vnstat` v2 (`dbversion = 1`) SQLite databases.

use crate::error::StoreError;
use crate::rollup::Store;
use crate::time::{floor_5m, floor_day, floor_hour, floor_month, floor_year, parse_sqlite_datetime};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Row counts imported from a `vnstat` v2 SQLite database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub interfaces: usize,
    pub fiveminute: usize,
    pub hour: usize,
    pub day: usize,
    pub month: usize,
    pub year: usize,
    pub top: usize,
}

struct VnstatInterface {
    src_id: i64,
    name: String,
    alias: Option<String>,
    active: i64,
    created_s: i64,
    updated_s: i64,
    rx_total: i64,
    tx_total: i64,
}

struct VnstatRow {
    src_iface_id: i64,
    ts_s: i64,
    rx_bytes: i64,
    tx_bytes: i64,
}

/// Imports interfaces and traffic rollups from a `vnstat` v2 SQLite database.
///
/// Opens `vnstat_path` read-only, checks `info.dbversion = '1'`, and inserts
/// missing buckets in one transaction without duplicating existing rows.
pub fn import_vnstat_db(dest: &mut Store, vnstat_path: &Path) -> Result<ImportReport, StoreError> {
    if dest.writes_paused() {
        return Err(StoreError::InvalidData("cannot import vnstat db while store writes are paused".into()));
    }

    let src = Connection::open_with_flags(vnstat_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    src.execute_batch("PRAGMA busy_timeout = 5000;")?;
    verify_vnstat_version(&src)?;

    let src_interfaces = read_vnstat_interfaces(&src)?;
    let rows_5m = read_vnstat_traffic(&src, "fiveminute", floor_5m)?;
    let rows_hour = read_vnstat_traffic(&src, "hour", floor_hour)?;
    let rows_day = read_vnstat_traffic(&src, "day", floor_day)?;
    let rows_month = read_vnstat_traffic(&src, "month", floor_month)?;
    let rows_year = read_vnstat_traffic(&src, "year", floor_year)?;
    let rows_top = read_vnstat_traffic(&src, "top", floor_day)?;

    let tx = dest.conn.transaction()?;
    let mut report = ImportReport::default();
    let mut iface_map = HashMap::with_capacity(src_interfaces.len());

    for iface in &src_interfaces {
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO interfaces (
                 name, alias, active, created_s, updated_s, rx_total, tx_total
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                iface.name,
                iface.alias,
                iface.active,
                iface.created_s,
                iface.updated_s,
                iface.rx_total,
                iface.tx_total
            ],
        )?;
        report.interfaces += inserted;
        let dest_id: i64 = tx.query_row("SELECT id FROM interfaces WHERE name = ?1", [&iface.name], |r| r.get(0))?;
        iface_map.insert(iface.src_id, dest_id);
    }

    report.fiveminute = insert_net_rows(&tx, "net_5m", &iface_map, &rows_5m)?;
    report.hour = insert_net_rows(&tx, "net_hour", &iface_map, &rows_hour)?;
    report.day = insert_net_rows(&tx, "net_day", &iface_map, &rows_day)?;
    report.month = insert_net_rows(&tx, "net_month", &iface_map, &rows_month)?;
    report.year = insert_net_rows(&tx, "net_year", &iface_map, &rows_year)?;
    report.top = insert_top_rows(&tx, &iface_map, &rows_top)?;

    tx.commit()?;
    Ok(report)
}

fn verify_vnstat_version(src: &Connection) -> Result<(), StoreError> {
    if !table_exists(src, "info")? {
        return Err(StoreError::UnsupportedVnstatVersion("missing info table".into()));
    }
    let version: Option<String> =
        src.query_row("SELECT value FROM info WHERE name = 'dbversion'", [], |row| row.get(0)).optional()?;
    match version.as_deref() {
        Some("1") => Ok(()),
        Some(other) => Err(StoreError::UnsupportedVnstatVersion(other.to_string())),
        None => Err(StoreError::UnsupportedVnstatVersion("missing dbversion".into())),
    }
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool, StoreError> {
    let found: Option<i64> = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |row| row.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn read_vnstat_interfaces(src: &Connection) -> Result<Vec<VnstatInterface>, StoreError> {
    if !table_exists(src, "interface")? {
        return Ok(Vec::new());
    }
    let mut stmt = src.prepare(
        "SELECT id, name, alias, active, created, updated, rxtotal, txtotal
         FROM interface
         ORDER BY id ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let alias: Option<String> = row.get(2)?;
        let clean_alias = alias.filter(|s| !s.is_empty());
        out.push(VnstatInterface {
            src_id: row.get(0)?,
            name: row.get(1)?,
            alias: clean_alias,
            active: row.get::<_, Option<i64>>(3)?.unwrap_or(1),
            created_s: parse_row_ts(row, 4, true)?,
            updated_s: parse_row_ts(row, 5, true)?,
            rx_total: row.get::<_, Option<i64>>(6)?.unwrap_or(0).max(0),
            tx_total: row.get::<_, Option<i64>>(7)?.unwrap_or(0).max(0),
        });
    }
    Ok(out)
}

fn read_vnstat_traffic(src: &Connection, table: &str, floor_fn: fn(i64) -> i64) -> Result<Vec<VnstatRow>, StoreError> {
    if !table_exists(src, table)? {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT interface, date, rx, tx FROM {table} ORDER BY id ASC");
    let mut stmt = src.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let raw_ts = parse_row_ts(row, 1, false)?;
        out.push(VnstatRow {
            src_iface_id: row.get(0)?,
            ts_s: floor_fn(raw_ts),
            rx_bytes: row.get::<_, i64>(2)?.max(0),
            tx_bytes: row.get::<_, i64>(3)?.max(0),
        });
    }
    Ok(out)
}

fn parse_row_ts(row: &Row<'_>, idx: usize, allow_null: bool) -> Result<i64, StoreError> {
    match row.get_ref(idx)? {
        ValueRef::Integer(ts) => Ok(ts),
        ValueRef::Text(bytes) => {
            let text =
                std::str::from_utf8(bytes).map_err(|_| StoreError::InvalidData("non-utf8 vnstat date".into()))?;
            parse_sqlite_datetime(text)
        }
        ValueRef::Null if allow_null => Ok(0),
        _ => Err(StoreError::InvalidData("invalid vnstat date column value".into())),
    }
}

fn insert_net_rows(
    tx: &Transaction<'_>,
    dest_table: &str,
    iface_map: &HashMap<i64, i64>,
    rows: &[VnstatRow],
) -> Result<usize, StoreError> {
    if rows.is_empty() {
        return Ok(0);
    }
    let sql = format!(
        "INSERT OR IGNORE INTO {dest_table} (
             iface_id, ts_s, rx_bytes, tx_bytes, rx_packets, tx_packets,
             rx_drops, tx_drops, rx_p95_bps, tx_p95_bps, rx_max_bps, tx_max_bps
         ) VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 0, 0, 0, 0, 0)"
    );
    let mut stmt = tx.prepare(&sql)?;
    let mut inserted = 0usize;
    for row in rows {
        if let Some(&dest_iface_id) = iface_map.get(&row.src_iface_id) {
            inserted += stmt.execute(params![dest_iface_id, row.ts_s, row.rx_bytes, row.tx_bytes])?;
        }
    }
    Ok(inserted)
}

fn insert_top_rows(
    tx: &Transaction<'_>,
    iface_map: &HashMap<i64, i64>,
    rows: &[VnstatRow],
) -> Result<usize, StoreError> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut stmt = tx.prepare(
        "INSERT OR IGNORE INTO net_top (iface_id, day_ts_s, rx_bytes, tx_bytes)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let mut inserted = 0usize;
    for row in rows {
        if let Some(&dest_iface_id) = iface_map.get(&row.src_iface_id) {
            inserted += stmt.execute(params![dest_iface_id, row.ts_s, row.rx_bytes, row.tx_bytes])?;
        }
    }
    Ok(inserted)
}
