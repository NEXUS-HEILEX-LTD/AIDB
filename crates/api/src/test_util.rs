//! Helpers for tests that drive requests through the full API router

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use aidb_memory::MemoryLayer;

use crate::auth::{bootstrap_admin, AdminBootstrap};
use crate::router::create_router;
use crate::state::AppState;

/// App state backed by a fresh on-disk store. Keep the `TempDir` alive for the whole test.
pub(crate) async fn test_state() -> (Arc<AppState>, TempDir) {
    let dir = TempDir::new().unwrap();
    let memory = MemoryLayer::with_data_dir(dir.path()).await.unwrap();
    (Arc::new(AppState::new(Arc::new(memory))), dir)
}

/// A router over a fresh store, with a bootstrap admin token to call it with
pub(crate) struct TestApp {
    pub app: Router,
    pub state: Arc<AppState>,
    /// Token of the built-in admin agent
    pub admin: String,
    _dir: TempDir,
}

impl TestApp {
    pub async fn new() -> Self {
        let (state, dir) = test_state().await;
        Self::from_state(state, dir)
    }

    /// A test app whose state embeds memories and queries with `embedder` (768 dimensions,
    /// the store's default)
    pub async fn with_embedder(embedder: Arc<dyn aidb_query::TextEmbedder>) -> Self {
        let dir = TempDir::new().unwrap();
        let memory = MemoryLayer::with_data_dir(dir.path()).await.unwrap();
        let state = Arc::new(AppState::with_embedder(Arc::new(memory), embedder));
        Self::from_state(state, dir)
    }

    fn from_state(state: Arc<AppState>, dir: TempDir) -> Self {
        let admin = match bootstrap_admin(&state, None).unwrap() {
            AdminBootstrap::Created { token } => token,
            other => panic!("expected a bootstrap admin, got {:?}", other),
        };
        Self {
            app: create_router(Arc::clone(&state)),
            state,
            admin,
            _dir: dir,
        }
    }

    /// The store's data directory
    pub fn data_dir(&self) -> &std::path::Path {
        self._dir.path()
    }

    /// Send a request as the admin
    pub async fn send(&self, method: &str, uri: &str, json: Option<Value>) -> (StatusCode, Value) {
        send_as(&self.app, Some(&self.admin), method, uri, json).await
    }

    /// Send a request with the given bearer token, or none
    pub async fn send_as(
        &self,
        token: Option<&str>,
        method: &str,
        uri: &str,
        json: Option<Value>,
    ) -> (StatusCode, Value) {
        send_as(&self.app, token, method, uri, json).await
    }

    /// Create an agent through the API and return (id, token)
    pub async fn create_agent(
        &self,
        name: &str,
        scope_id: Option<&str>,
        capabilities: &[&str],
    ) -> (String, String) {
        let mut body = json!({"name": name, "capabilities": capabilities});
        if let Some(scope_id) = scope_id {
            body["scope_id"] = json!(scope_id);
        }
        let (status, agent) = self.send("POST", "/api/v1/agents", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{}", agent);
        (
            agent["id"].as_str().unwrap().to_string(),
            agent["token"].as_str().unwrap().to_string(),
        )
    }
}

/// Send one request through `app` without a token and return the status and body.
///
/// The body is parsed as JSON; a body that is not JSON comes back as a JSON string.
pub(crate) async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    json: Option<Value>,
) -> (StatusCode, Value) {
    send_as(app, None, method, uri, json).await
}

/// Send one request through `app` with an optional bearer token
pub(crate) async fn send_as(
    app: &Router,
    token: Option<&str>,
    method: &str,
    uri: &str,
    json: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {}", token));
    }
    let request = match json {
        Some(json) => request
            .header("content-type", "application/json")
            .body(Body::from(json.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();

    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}
