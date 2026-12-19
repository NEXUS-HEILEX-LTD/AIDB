//! Query handlers

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use aidb_core::{MemoryId, ScopeId};

use crate::enforce::Enforcer;
use crate::error::ApiResult;
use crate::middleware::AuthenticatedAgent;
use crate::state::AppState;

/// Query request
#[derive(Deserialize)]
pub struct QueryRequest {
    /// SQL-like query string
    pub query: String,
}

/// Query result item
#[derive(Serialize)]
pub struct QueryResultItem {
    pub id: MemoryId,
    pub scope_id: ScopeId,
    /// The agent that created the memory
    pub agent_id: String,
    pub modality: String,
    pub content: Option<String>,
    pub metadata: serde_json::Value,
    pub score: Option<f32>,
}

/// Query response
#[derive(Serialize)]
pub struct QueryResponse {
    pub results: Vec<QueryResultItem>,
    pub count: usize,
}

/// Execute a query
pub async fn execute_query(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Json(req): Json<QueryRequest>,
) -> ApiResult<Json<QueryResponse>> {
    let token = auth.to_capability_token();

    state.inc_queries();
    let memories = state.query_executor.execute(&req.query, &token).await?;

    // Keep only memories the policies let this caller read and query
    let enforcer = Enforcer::load(&state, &auth)?;
    let results: Vec<QueryResultItem> = memories
        .into_iter()
        .filter(|m| enforcer.can_list(m))
        .map(|m| QueryResultItem {
            id: m.id,
            scope_id: m.scope_id,
            agent_id: m.created_by.to_string(),
            modality: format!("{:?}", m.modality),
            content: m.as_text().map(|s| s.to_string()),
            metadata: m.metadata.clone(),
            score: None, // Would come from vector search
        })
        .collect();

    let count = results.len();

    Ok(Json(QueryResponse { results, count }))
}
