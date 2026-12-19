//! Error types for the query layer

use thiserror::Error;

/// Query layer errors
#[derive(Error, Debug)]
pub enum QueryError {
    /// Parse error
    #[error("Parse error at position {position}: {message}")]
    Parse { position: usize, message: String },

    /// Invalid query syntax
    #[error("Invalid syntax: {0}")]
    Syntax(String),

    /// Unknown function
    #[error("Unknown function: {0}")]
    UnknownFunction(String),

    /// Type mismatch
    #[error("Type mismatch: expected {expected}, got {actual}")]
    TypeMismatch { expected: String, actual: String },

    /// Invalid argument
    #[error("Invalid argument: {0}")]
    InvalidArgument(String),

    /// Execution error
    #[error("Execution error: {0}")]
    Execution(String),

    /// Memory layer error
    #[error("Memory error: {0}")]
    Memory(String),

    /// Access denied
    #[error("Access denied: {0}")]
    AccessDenied(String),

    /// Not found
    #[error("Not found: {0}")]
    NotFound(String),

    /// Internal error
    #[error("Internal error: {0}")]
    Internal(String),
}

impl QueryError {
    pub fn parse(position: usize, message: impl Into<String>) -> Self {
        Self::Parse {
            position,
            message: message.into(),
        }
    }

    pub fn syntax(msg: impl Into<String>) -> Self {
        Self::Syntax(msg.into())
    }

    pub fn unknown_function(name: impl Into<String>) -> Self {
        Self::UnknownFunction(name.into())
    }

    pub fn type_mismatch(expected: impl Into<String>, actual: impl Into<String>) -> Self {
        Self::TypeMismatch {
            expected: expected.into(),
            actual: actual.into(),
        }
    }

    pub fn invalid_argument(msg: impl Into<String>) -> Self {
        Self::InvalidArgument(msg.into())
    }

    pub fn execution(msg: impl Into<String>) -> Self {
        Self::Execution(msg.into())
    }

    pub fn memory(msg: impl Into<String>) -> Self {
        Self::Memory(msg.into())
    }

    pub fn access_denied(msg: impl Into<String>) -> Self {
        Self::AccessDenied(msg.into())
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound(msg.into())
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }
}

/// Result type for query operations
pub type QueryResult<T> = Result<T, QueryError>;

impl From<aidb_memory::MemoryError> for QueryError {
    /// Keep "access denied" and "not found" distinguishable from storage failures, so
    /// callers can map them to the right response
    fn from(err: aidb_memory::MemoryError) -> Self {
        use aidb_memory::MemoryError as M;
        match err {
            M::AccessDenied { reason } => QueryError::AccessDenied(reason),
            M::NotFound { id } => QueryError::NotFound(format!("Memory {}", id)),
            M::ScopeNotFound { id } => QueryError::NotFound(format!("Scope {}", id)),
            other => QueryError::memory(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_memory::MemoryError;

    #[test]
    fn test_memory_errors_keep_their_kind() {
        let id = uuid::Uuid::new_v4();
        assert!(matches!(
            QueryError::from(MemoryError::AccessDenied {
                reason: "no".into()
            }),
            QueryError::AccessDenied(reason) if reason == "no"
        ));
        assert!(matches!(
            QueryError::from(MemoryError::NotFound { id }),
            QueryError::NotFound(msg) if msg.contains(&id.to_string())
        ));
        assert!(matches!(
            QueryError::from(MemoryError::ScopeNotFound { id }),
            QueryError::NotFound(msg) if msg.starts_with("Scope")
        ));
        assert!(matches!(
            QueryError::from(MemoryError::Internal("disk".into())),
            QueryError::Memory(msg) if msg.contains("disk")
        ));
    }
}
