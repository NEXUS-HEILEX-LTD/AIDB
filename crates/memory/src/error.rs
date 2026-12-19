//! Memory layer error types

use aidb_core::CoreError;
use aidb_storage::StorageError;
use thiserror::Error;
use uuid::Uuid;

/// Memory layer errors
#[derive(Error, Debug)]
pub enum MemoryError {
    #[error("Memory not found: {id}")]
    NotFound { id: Uuid },

    #[error("Scope not found: {id}")]
    ScopeNotFound { id: Uuid },

    #[error("Scope already exists: {id}")]
    ScopeExists { id: Uuid },

    #[error("Memory already exists: {id}")]
    MemoryExists { id: Uuid },

    #[error("Access denied: {reason}")]
    AccessDenied { reason: String },

    #[error("Invalid scope hierarchy: {reason}")]
    InvalidHierarchy { reason: String },

    #[error("Promotion not allowed: cannot promote from {from:?} to {to:?}")]
    PromotionNotAllowed { from: String, to: String },

    #[error("Version conflict: expected {expected}, got {actual}")]
    VersionConflict { expected: u64, actual: u64 },

    #[error("Query error: {reason}")]
    QueryError { reason: String },

    #[error("Core error: {0}")]
    Core(#[from] CoreError),

    #[error("Storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("Internal error: {0}")]
    Internal(String),
}

impl MemoryError {
    pub fn not_found(id: Uuid) -> Self {
        Self::NotFound { id }
    }

    pub fn scope_not_found(id: Uuid) -> Self {
        Self::ScopeNotFound { id }
    }

    pub fn access_denied(reason: impl Into<String>) -> Self {
        Self::AccessDenied {
            reason: reason.into(),
        }
    }

    pub fn invalid_hierarchy(reason: impl Into<String>) -> Self {
        Self::InvalidHierarchy {
            reason: reason.into(),
        }
    }

    pub fn promotion_not_allowed(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self::PromotionNotAllowed {
            from: from.into(),
            to: to.into(),
        }
    }

    pub fn version_conflict(expected: u64, actual: u64) -> Self {
        Self::VersionConflict { expected, actual }
    }

    pub fn query_error(reason: impl Into<String>) -> Self {
        Self::QueryError {
            reason: reason.into(),
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }
}

pub type MemoryResult<T> = Result<T, MemoryError>;
