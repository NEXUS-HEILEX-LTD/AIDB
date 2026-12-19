//! Storage error types

use thiserror::Error;

#[derive(Error, Debug)]
pub enum StorageError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("Corruption detected: {reason}")]
    Corruption { reason: String },

    #[error("Entry not found: {key}")]
    NotFound { key: String },

    #[error("WAL error: {0}")]
    Wal(String),

    #[error("Blob error: {0}")]
    Blob(String),

    #[error("RocksDB error: {0}")]
    RocksDb(String),

    #[error("Checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("Transaction not found: {id}")]
    TransactionNotFound { id: String },

    #[error("Transaction not active: {id}")]
    TransactionNotActive { id: String },
}

impl From<bincode::Error> for StorageError {
    fn from(e: bincode::Error) -> Self {
        StorageError::Serialization(e.to_string())
    }
}

pub type StorageResult<T> = Result<T, StorageError>;
