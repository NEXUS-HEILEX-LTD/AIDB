//! API error types

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use thiserror::Error;

/// API error
#[derive(Error, Debug)]
pub enum ApiError {
    /// Invalid request
    #[error("Bad request: {0}")]
    BadRequest(String),

    /// Resource not found
    #[error("Not found: {0}")]
    NotFound(String),

    /// Unauthorized
    #[error("Unauthorized: {0}")]
    Unauthorized(String),

    /// Forbidden
    #[error("Forbidden: {0}")]
    Forbidden(String),

    /// Conflict
    #[error("Conflict: {0}")]
    Conflict(String),

    /// Query error
    #[error("Query error: {0}")]
    Query(String),

    /// Memory layer error
    #[error("Memory error: {0}")]
    Memory(String),

    /// Internal error
    #[error("Internal error: {0}")]
    Internal(String),
}

impl ApiError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::BadRequest(msg.into())
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound(msg.into())
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::Unauthorized(msg.into())
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::Forbidden(msg.into())
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }
}

/// Error response body
#[derive(Serialize)]
pub struct ErrorResponse {
    pub error: String,
    pub code: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            ApiError::BadRequest(_) => (StatusCode::BAD_REQUEST, "BAD_REQUEST"),
            ApiError::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND"),
            ApiError::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "UNAUTHORIZED"),
            ApiError::Forbidden(_) => (StatusCode::FORBIDDEN, "FORBIDDEN"),
            ApiError::Conflict(_) => (StatusCode::CONFLICT, "CONFLICT"),
            ApiError::Query(_) => (StatusCode::BAD_REQUEST, "QUERY_ERROR"),
            ApiError::Memory(_) => (StatusCode::INTERNAL_SERVER_ERROR, "MEMORY_ERROR"),
            ApiError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR"),
        };

        // Server-side failures are logged in full but reported generically: their messages
        // can carry file paths and storage internals
        let error = if status.is_server_error() {
            tracing::error!("Request failed: {}", self);
            "Internal server error".to_string()
        } else {
            self.to_string()
        };

        let body = ErrorResponse {
            error,
            code: code.to_string(),
        };

        (status, Json(body)).into_response()
    }
}

impl From<aidb_memory::MemoryError> for ApiError {
    fn from(err: aidb_memory::MemoryError) -> Self {
        use aidb_memory::MemoryError as E;
        let message = err.to_string();
        match err {
            E::NotFound { .. } | E::ScopeNotFound { .. } => ApiError::NotFound(message),
            E::AccessDenied { .. } => ApiError::Forbidden(message),
            E::VersionConflict { .. } | E::ScopeExists { .. } | E::MemoryExists { .. } => {
                ApiError::Conflict(message)
            }
            E::InvalidHierarchy { .. } | E::PromotionNotAllowed { .. } | E::QueryError { .. } => {
                ApiError::BadRequest(message)
            }
            E::Core(_) | E::Storage(_) | E::Internal(_) => ApiError::Memory(message),
        }
    }
}

impl From<aidb_query::QueryError> for ApiError {
    fn from(err: aidb_query::QueryError) -> Self {
        use aidb_query::QueryError as Q;
        let message = err.to_string();
        match err {
            Q::AccessDenied(_) => ApiError::Forbidden(message),
            Q::NotFound(_) => ApiError::NotFound(message),
            // Storage and internal failures are the server's, not the query's
            Q::Memory(_) | Q::Internal(_) => ApiError::Internal(message),
            _ => ApiError::Query(message),
        }
    }
}

/// API result type
pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_memory::MemoryError;

    fn status(err: MemoryError) -> StatusCode {
        ApiError::from(err).into_response().status()
    }

    #[test]
    fn test_memory_errors_map_to_http_statuses() {
        let id = uuid::Uuid::new_v4();
        assert_eq!(status(MemoryError::not_found(id)), StatusCode::NOT_FOUND);
        assert_eq!(
            status(MemoryError::scope_not_found(id)),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(MemoryError::access_denied("no")),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(MemoryError::version_conflict(2, 5)),
            StatusCode::CONFLICT
        );
        assert_eq!(
            status(MemoryError::ScopeExists { id }),
            StatusCode::CONFLICT
        );
        assert_eq!(
            status(MemoryError::invalid_hierarchy("bad")),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(MemoryError::internal("disk")),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status(MemoryError::MemoryExists { id }),
            StatusCode::CONFLICT
        );
    }

    async fn body_of(err: ApiError) -> (StatusCode, serde_json::Value) {
        let response = err.into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn test_server_errors_do_not_leak_details() {
        let detail = "IO error: /home/user/.aidb/server/kv/000123.sst: No such file";
        for err in [
            ApiError::internal(detail),
            ApiError::Memory(detail.to_string()),
            ApiError::from(MemoryError::internal(detail)),
            ApiError::from(aidb_query::QueryError::Internal(detail.to_string())),
        ] {
            let (status, body) = body_of(err).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body["error"], "Internal server error");
            assert!(!body.to_string().contains("/home/user"), "{}", body);
        }

        // Client errors keep their explanation
        let (status, body) = body_of(ApiError::bad_request("limit must be positive")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("limit must be positive"));
    }

    #[test]
    fn test_query_errors_map_to_http_statuses() {
        use aidb_query::QueryError as Q;
        let status = |err: Q| ApiError::from(err).into_response().status();
        assert_eq!(status(Q::AccessDenied("no".into())), StatusCode::FORBIDDEN);
        assert_eq!(status(Q::NotFound("x".into())), StatusCode::NOT_FOUND);
        assert_eq!(status(Q::syntax("bad")), StatusCode::BAD_REQUEST);
        assert_eq!(
            status(Q::Execution("no embedder".into())),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(Q::Memory("disk".into())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
