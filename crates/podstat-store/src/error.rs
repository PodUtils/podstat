// SPDX-License-Identifier: 0BSD
//! Error types for the SQLite rollup store and `vnstat` importer.

use std::fmt;

/// Errors returned by `podstat-store` operations.
#[derive(Debug)]
pub enum StoreError {
    /// Underlying SQLite error.
    Sqlite(rusqlite::Error),
    /// Filesystem I/O error.
    Io(std::io::Error),
    /// Invalid input or corrupted persisted row data.
    InvalidData(String),
    /// Source `vnstat` database uses an unsupported `dbversion`.
    UnsupportedVnstatVersion(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(err) => write!(f, "sqlite error: {err}"),
            Self::Io(err) => write!(f, "io error: {err}"),
            Self::InvalidData(msg) => write!(f, "invalid store data: {msg}"),
            Self::UnsupportedVnstatVersion(ver) => {
                write!(f, "unsupported vnstat dbversion: {ver}")
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(err) => Some(err),
            Self::Io(err) => Some(err),
            Self::InvalidData(_) | Self::UnsupportedVnstatVersion(_) => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}
