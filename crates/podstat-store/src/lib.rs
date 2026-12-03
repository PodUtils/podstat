// SPDX-License-Identifier: 0BSD
//! Bounded SQLite WAL time-series rollup store and `vnstat` database importer.

pub mod error;
pub mod query;
pub mod retention;
pub mod rollup;
pub mod schema;
pub mod state;
pub mod time;
pub mod vnstat_import;

pub use error::StoreError;
pub use query::{InterfaceSummary, RollupPeriod};
pub use retention::RetentionPolicy;
pub use rollup::{
    DEFAULT_MIN_FREE_BYTES, DEFAULT_NET_TOP_ROWS, FreeSpaceFn, MetricBucketUpdate, NetBucketUpdate, Store,
};
pub use state::StoredBaseline;
pub use time::{
    civil_from_days, days_from_civil, floor_5m, floor_day, floor_hour, floor_month, floor_year, parse_sqlite_datetime,
};
pub use vnstat_import::{ImportReport, import_vnstat_db};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_state;
