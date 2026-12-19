//! MCP Server error types

use thiserror::Error;

/// MCP Server errors
#[derive(Debug, Error)]
pub enum McpError {
    #[error("Entity not found: {0}")]
    NotFound(String),

    #[error("Permission denied: {0}")]
    PermissionDenied(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("Memory error: {0}")]
    Memory(#[from] aidb_memory::MemoryError),

    #[error("Storage error: {0}")]
    Storage(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("Internal error: {0}")]
    Internal(String),
}

/// Result type for MCP operations
pub type McpResult<T> = Result<T, McpError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        let err = McpError::NotFound("test_entity".to_string());
        assert!(err.to_string().contains("test_entity"));
    }

    #[test]
    fn test_permission_denied() {
        let err = McpError::PermissionDenied("cannot write".to_string());
        assert!(err.to_string().contains("cannot write"));
    }
}
