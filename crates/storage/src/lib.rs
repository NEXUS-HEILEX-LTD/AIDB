//! AIDB Storage Layer
//!
//! This crate provides the storage primitives:
//! - Log Engine: Append-only write-ahead log
//! - Blob Storage: Tiered storage for large objects
//! - Key-Value Store: RocksDB-backed storage
//! - Backup/Restore: Database backup and recovery

pub mod backup;
pub mod blob;
pub mod error;
pub mod kv;
pub mod paths;
pub mod transaction;
pub mod wal;

pub use backup::*;
pub use blob::*;
pub use error::*;
pub use kv::*;
pub use paths::{
    default_mcp_data_dir, default_server_data_dir, resolve_data_dir, resolve_data_dir_from_env,
    DataDir, DataDirSource, DATA_DIR_ENV,
};
pub use transaction::*;
pub use wal::*;
