//! Health check handlers

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, Json};
use serde::Serialize;

use crate::state::AppState;

/// Health check response
#[derive(Serialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

/// Readiness response: whether the store can serve requests, and what was checked
#[derive(Serialize)]
pub struct ReadyResponse {
    /// "ready" or "not_ready"
    pub status: String,
    pub version: String,
    /// "ok", or why the storage engine cannot serve requests
    pub storage: String,
    /// "ok", "disabled", or why the write-ahead log is unusable
    pub wal: String,
    /// Next WAL sequence number, when the WAL is enabled and healthy
    pub wal_sequence: Option<u64>,
}

/// Health check endpoint: the process is up
pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "healthy".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

/// Health check endpoint (no state variant for backward compatibility)
pub async fn health_no_state() -> Json<HealthResponse> {
    health().await
}

/// Readiness check endpoint: the store answers reads and its WAL is in place.
/// Answers 503 when it is not ready.
pub async fn ready(State(state): State<Arc<AppState>>) -> (StatusCode, Json<ReadyResponse>) {
    let store = state.memory.store();
    let (status, storage, wal, wal_sequence) = match store.health_check() {
        Ok(health) => {
            let wal = if health.wal_sequence.is_some() {
                "ok"
            } else {
                "disabled"
            };
            (
                StatusCode::OK,
                "ok".to_string(),
                wal.to_string(),
                health.wal_sequence,
            )
        }
        Err(e) => {
            let reason = e.to_string();
            let (storage, wal) = if reason.contains("WAL") {
                ("ok".to_string(), reason)
            } else {
                (reason, "unknown".to_string())
            };
            (StatusCode::SERVICE_UNAVAILABLE, storage, wal, None)
        }
    };
    let ready = status == StatusCode::OK;
    (
        status,
        Json(ReadyResponse {
            status: if ready { "ready" } else { "not_ready" }.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            storage,
            wal,
            wal_sequence,
        }),
    )
}

#[cfg(test)]
mod tests {
    use crate::test_util::{send, TestApp};
    use axum::http::StatusCode;

    #[tokio::test]
    async fn test_ready_checks_the_store() {
        let t = TestApp::new().await;
        for uri in ["/api/ready", "/ready"] {
            let (status, body) = send(&t.app, "GET", uri, None).await;
            assert_eq!(status, StatusCode::OK, "{}", body);
            assert_eq!(body["status"], "ready");
            assert_eq!(body["storage"], "ok");
            assert_eq!(body["wal"], "ok");
        }

        // Without its WAL directory the store cannot take writes: not ready
        let wal_dir = t.data_dir().join("wal");
        std::fs::rename(&wal_dir, t.data_dir().join("wal-moved")).unwrap();
        let (status, body) = send(&t.app, "GET", "/api/ready", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{}", body);
        assert_eq!(body["status"], "not_ready");
        assert!(body["wal"].as_str().unwrap().contains("WAL"));
    }
}
