//! Core error types for AIDB

use thiserror::Error;
use uuid::Uuid;

/// Core errors that can occur across the database
#[derive(Error, Debug)]
pub enum CoreError {
    #[error("Entity not found: {entity_type} with id {id}")]
    NotFound { entity_type: String, id: Uuid },

    #[error("Access denied: {reason}")]
    AccessDenied { reason: String },

    #[error("Invalid scope hierarchy: {reason}")]
    InvalidScopeHierarchy { reason: String },

    #[error("Invalid modality: {modality}")]
    InvalidModality { modality: String },

    #[error("Version conflict: expected {expected}, got {actual}")]
    VersionConflict { expected: u64, actual: u64 },

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("Invalid capability token: {reason}")]
    InvalidToken { reason: String },

    #[error("Scope not accessible: {scope_id}")]
    ScopeNotAccessible { scope_id: Uuid },

    #[error("Internal error: {0}")]
    Internal(String),
}

impl CoreError {
    pub fn not_found(entity_type: impl Into<String>, id: Uuid) -> Self {
        Self::NotFound {
            entity_type: entity_type.into(),
            id,
        }
    }

    pub fn access_denied(reason: impl Into<String>) -> Self {
        Self::AccessDenied {
            reason: reason.into(),
        }
    }

    pub fn version_conflict(expected: u64, actual: u64) -> Self {
        Self::VersionConflict { expected, actual }
    }
}

pub type CoreResult<T> = Result<T, CoreError>;
