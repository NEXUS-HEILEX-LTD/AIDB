//! Memory CRUD handlers

use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use aidb_core::{MemoryBuilder, MemoryContent, MemoryId, MemoryObject, ScopeId};
use aidb_memory::MemoryQuery;

use aidb_policy::Action;

use crate::enforce::Enforcer;
use crate::error::{ApiError, ApiResult};
use crate::middleware::AuthenticatedAgent;
use crate::state::AppState;

/// Request to create a memory
#[derive(Deserialize)]
pub struct CreateMemoryRequest {
    /// Scope ID: a scope UUID, or "global" (the id the scopes API lists it under)
    pub scope_id: String,
    /// Content: text, or a JSON document when `modality` is "structured"
    pub content: String,
    /// "text" (the default) or "structured" (content must be JSON). Images, audio and video
    /// need blob storage, which the REST API does not offer yet.
    #[serde(default)]
    pub modality: Option<String>,
    /// Metadata
    #[serde(default)]
    pub metadata: serde_json::Map<String, serde_json::Value>,
    /// Seconds until the memory expires and the expiry cleanup purges it (none: never)
    #[serde(default)]
    pub ttl_seconds: Option<i64>,
}

/// A TTL from a request: positive seconds
pub(crate) fn parse_ttl(ttl_seconds: i64) -> ApiResult<chrono::Duration> {
    if ttl_seconds <= 0 {
        return Err(ApiError::bad_request("ttl_seconds must be positive"));
    }
    chrono::Duration::try_seconds(ttl_seconds)
        .ok_or_else(|| ApiError::bad_request("ttl_seconds is too large"))
}

/// Response for a memory
#[derive(Debug, Serialize)]
pub struct MemoryResponse {
    pub id: MemoryId,
    pub scope_id: ScopeId,
    /// The agent that created the memory
    pub agent_id: String,
    pub modality: String,
    pub content: Option<String>,
    pub metadata: serde_json::Map<String, serde_json::Value>,
    pub version: u64,
    pub deleted: bool,
    pub created_at: i64,
    pub updated_at: i64,
    /// When the memory expires (Unix seconds), if it has a TTL
    pub expires_at: Option<i64>,
    /// How often the memory has been read
    pub access_count: u64,
    /// Relevance from 0 to 1, decaying with time since the last access
    pub decay_score: f32,
    /// Whether the memory has an embedding, so vector search can find it
    pub embedded: bool,
}

impl From<MemoryObject> for MemoryResponse {
    fn from(m: MemoryObject) -> Self {
        Self {
            id: m.id,
            scope_id: m.scope_id,
            agent_id: m.created_by.to_string(),
            modality: format!("{:?}", m.modality),
            // Structured memories carry their JSON document as a string
            content: m
                .as_text()
                .map(|s| s.to_string())
                .or_else(|| m.as_structured().map(|v| v.to_string())),
            metadata: m.metadata.as_object().cloned().unwrap_or_default(),
            version: m.version,
            deleted: m.deleted,
            created_at: m.created_at.timestamp(),
            updated_at: m.updated_at.timestamp(),
            expires_at: m.expires_at.map(|t| t.timestamp()),
            access_count: m.access_count,
            decay_score: m.decay_score,
            embedded: !m.embeddings.is_empty(),
        }
    }
}

/// Request to update a memory
#[derive(Deserialize)]
pub struct UpdateMemoryRequest {
    /// New content
    pub content: Option<String>,
    /// New metadata
    pub metadata: Option<serde_json::Map<String, serde_json::Value>>,
    /// The version the client last read. If given and the memory has changed since, the
    /// update is refused with 409 Conflict instead of overwriting the other change.
    #[serde(default)]
    pub version: Option<u64>,
}

/// Request to list memories
#[derive(Deserialize)]
pub struct ListMemoriesRequest {
    /// Only this scope: a scope id or "global"
    pub scope_id: Option<String>,
    /// Text search
    pub text: Option<String>,
    /// Limit
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Number of matching memories to skip, for pagination
    #[serde(default)]
    pub offset: usize,
}

fn default_limit() -> usize {
    100
}

/// List response
#[derive(Serialize)]
pub struct ListMemoriesResponse {
    pub memories: Vec<MemoryResponse>,
    /// Number of memories matching the request, across all pages
    pub total: usize,
}

/// Parse a scope id from a request: a scope UUID, or "global" for the global scope
/// Give a text memory its embedding, when an embedding provider is configured
///
/// A provider failure keeps the memory without an embedding (the response says
/// `"embedded": false`) rather than failing the write; an old embedding is dropped, as it
/// no longer matches the text.
pub(crate) async fn embed_memory(state: &AppState, memory: &mut MemoryObject) {
    let (Some(embedder), Some(text)) = (state.embedder.as_ref(), memory.as_text()) else {
        return;
    };
    match embedder.embed(text).await {
        Ok(vector) => memory.embeddings = vec![aidb_core::Vector::new(vector)],
        Err(e) => {
            tracing::warn!("Could not embed memory {}: {}", memory.id, e);
            memory.embeddings.clear();
        }
    }
}

pub(crate) fn parse_scope_id(raw: &str) -> ApiResult<ScopeId> {
    if raw == "global" {
        return Ok(ScopeId::global());
    }
    raw.parse::<uuid::Uuid>().map(ScopeId).map_err(|_| {
        ApiError::bad_request(format!(
            "Invalid scope_id {:?}: expected a scope UUID or \"global\"",
            raw
        ))
    })
}

/// Create a new memory
pub async fn create_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Json(req): Json<CreateMemoryRequest>,
) -> ApiResult<Json<MemoryResponse>> {
    let token = auth.to_capability_token();
    let agent_id = token.agent_id;

    // Only scopes the scope store knows can be managed and listed, so refuse any other
    // instead of storing a memory nobody could find by its scope
    let scope_id = parse_scope_id(&req.scope_id)?;
    if state.scope_store.get_by_scope_id(scope_id)?.is_none() {
        return Err(ApiError::not_found(format!(
            "Scope {} not found. Create it under /api/v1/scopes first, or use \"global\"",
            req.scope_id
        )));
    }

    // Build memory object using the builder
    let builder = MemoryBuilder::new(scope_id, agent_id);
    let builder = match req.modality.as_deref().map(str::to_lowercase).as_deref() {
        None | Some("text") => builder.text(req.content),
        Some("structured") => {
            let data: serde_json::Value = serde_json::from_str(&req.content).map_err(|e| {
                ApiError::bad_request(format!("Structured content must be JSON: {}", e))
            })?;
            builder.structured(data)
        }
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "Unsupported modality {:?}: the REST API stores \"text\" and \"structured\"",
                other
            )))
        }
    };
    let builder = match req.ttl_seconds {
        Some(ttl) => builder.ttl(parse_ttl(ttl)?),
        None => builder,
    };
    let mut memory = builder
        .metadata(serde_json::Value::Object(req.metadata))
        .build();
    embed_memory(&state, &mut memory).await;

    // Store it if the caller may write to the scope (its own scopes, or any with admin
    // rights) and no policy denies it
    Enforcer::load(&state, &auth)?.check(Action::Write, scope_id)?;
    let memory_id = state.memory.remember_as(&token, memory).await?;

    // Return the stored memory (read without an access check: the caller just wrote it)
    let stored = state
        .memory
        .store()
        .get(memory_id)
        .await?
        .ok_or_else(|| ApiError::internal("Failed to retrieve stored memory".to_string()))?;

    Ok(Json(stored.into()))
}

/// Get a memory by ID
pub async fn get_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path(id): Path<MemoryId>,
) -> ApiResult<Json<MemoryResponse>> {
    let token = auth.to_capability_token();

    let memory = state
        .memory
        .get(&token, id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Memory {} not found", id)))?;
    Enforcer::load(&state, &auth)?.check(Action::Read, memory.scope_id)?;

    Ok(Json(memory.into()))
}

/// Update a memory
pub async fn update_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path(id): Path<MemoryId>,
    Json(req): Json<UpdateMemoryRequest>,
) -> ApiResult<Json<MemoryResponse>> {
    let token = auth.to_capability_token();

    // Get existing
    let mut memory = state
        .memory
        .get(&token, id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Memory {} not found", id)))?;
    Enforcer::load(&state, &auth)?.check(Action::Update, memory.scope_id)?;
    if let Some(expected) = req.version {
        if expected != memory.version {
            return Err(ApiError::Conflict(format!(
                "Memory {} is at version {}, not {}: read it again and retry",
                id, memory.version, expected
            )));
        }
    }

    // Update fields
    let content_changed = req.content.is_some();
    if let Some(content) = req.content {
        memory.content = if memory.modality == aidb_core::Modality::Structured {
            MemoryContent::Structured(serde_json::from_str(&content).map_err(|e| {
                ApiError::bad_request(format!("Structured content must be JSON: {}", e))
            })?)
        } else {
            MemoryContent::Text(content)
        };
    }
    if let Some(metadata) = req.metadata {
        memory.metadata = serde_json::Value::Object(metadata);
    }
    if content_changed {
        embed_memory(&state, &mut memory).await;
    }
    memory.updated_at = chrono::Utc::now();
    memory.version += 1;

    // Store updated
    state.memory.update(&token, memory.clone()).await?;

    Ok(Json(memory.into()))
}

/// Delete a memory
pub async fn delete_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path(id): Path<MemoryId>,
) -> ApiResult<Json<serde_json::Value>> {
    let token = auth.to_capability_token();

    // Check the policies for the memory's scope, then soft-delete it (the memory layer
    // checks the caller's scopes and capabilities)
    let memory = state
        .memory
        .store()
        .get(id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Memory {} not found", id)))?;
    Enforcer::load(&state, &auth)?.check(Action::Delete, memory.scope_id)?;
    state.memory.forget(&token, id).await?;

    Ok(Json(
        serde_json::json!({"deleted": true, "id": id.to_string()}),
    ))
}

/// List memories
pub async fn list_memories(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Json(req): Json<ListMemoriesRequest>,
) -> ApiResult<Json<ListMemoriesResponse>> {
    let token = auth.to_capability_token();

    // Build query
    let mut query = if let Some(text) = req.text {
        MemoryQuery::text(&text)
    } else {
        MemoryQuery::all()
    };

    if let Some(scope_id) = req.scope_id {
        query = query.with_scopes(vec![parse_scope_id(&scope_id)?]);
    }

    // Fetch every match so `total` can count them all, then cut out the requested page.
    // The store loads and sorts all matches before it paginates anyway, so this adds no reads.
    query = query.with_limit(usize::MAX);

    // Execute, keeping only memories the policies let this caller read and query
    let enforcer = Enforcer::load(&state, &auth)?;
    let matches: Vec<MemoryObject> = state
        .memory
        .recall(&token, query)
        .await?
        .into_iter()
        .filter(|m| enforcer.can_list(m))
        .collect();
    let total = matches.len();
    let memories = matches
        .into_iter()
        .skip(req.offset)
        .take(req.limit)
        .map(Into::into)
        .collect();

    Ok(Json(ListMemoriesResponse { memories, total }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestApp;
    use aidb_core::{AgentId, MemoryObject};
    use axum::http::StatusCode;
    use serde_json::{json, Value};
    use std::collections::HashSet;

    #[tokio::test]
    async fn test_create_memory_accepts_global_alias() {
        let t = TestApp::new().await;

        let body = json!({"scope_id": "global", "content": "stored in the global scope"});
        let (status, memory) = t.send("POST", "/api/v1/memories", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{}", memory);
        assert_eq!(memory["scope_id"], ScopeId::global().to_string());

        // The new memory can be read back and listed
        let uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());
        let (status, _) = t.send("GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, list) = t
            .send("POST", "/api/v1/memories/list", Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["total"], 1);
    }

    #[tokio::test]
    async fn test_update_with_a_stale_version_is_refused() {
        let t = TestApp::new().await;
        let body = json!({"scope_id": "global", "content": "v1"});
        let (_, memory) = t.send("POST", "/api/v1/memories", Some(body)).await;
        let uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());

        // Two clients read version 1; the first update wins...
        let first = json!({"content": "first", "version": 1});
        let (status, updated) = t.send("PUT", &uri, Some(first)).await;
        assert_eq!(status, StatusCode::OK, "{}", updated);
        assert_eq!(updated["version"], 2);

        // ...and the second is told to re-read rather than overwrite it
        let second = json!({"content": "second", "version": 1});
        let (status, body) = t.send("PUT", &uri, Some(second)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{}", body);
        let (_, current) = t.send("GET", &uri, None).await;
        assert_eq!(current["content"], "first");

        // Without a version the update applies to whatever is current
        let (status, _) = t.send("PUT", &uri, Some(json!({"content": "third"}))).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_create_memory_in_unknown_scope_writes_nothing() {
        let t = TestApp::new().await;
        let state = Arc::clone(&t.state);

        // A well-formed scope id the scope store does not know, even for the admin
        let body = json!({"scope_id": ScopeId::new(), "content": "would be orphaned"});
        let (status, body) = t.send("POST", "/api/v1/memories", Some(body)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}", body);

        // Not a scope id at all
        let body = json!({"scope_id": "default", "content": "not a scope"});
        let (status, body) = t.send("POST", "/api/v1/memories", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}", body);

        // No orphaned row that never lists and fails GET and DELETE with 500
        let store = state.memory.store();
        let stored = store.query(MemoryQuery::all()).await.unwrap();
        assert!(stored.is_empty(), "orphaned memories: {}", stored.len());
    }

    #[tokio::test]
    async fn test_list_memories_filters_by_scope() {
        let t = TestApp::new().await;
        let elsewhere = ScopeId::new();
        for (scope, text) in [(ScopeId::global(), "shared"), (elsewhere, "other")] {
            let memory = MemoryObject::text(scope, AgentId::new(), text);
            t.state.memory.remember(memory).await.unwrap();
        }

        let list_uri = "/api/v1/memories/list";
        let global_id = ScopeId::global().0.to_string();
        for (scope, expected) in [
            ("global".to_string(), "shared"),
            (global_id, "shared"),
            (elsewhere.0.to_string(), "other"),
        ] {
            let (status, body) = t
                .send("POST", list_uri, Some(json!({"scope_id": scope})))
                .await;
            assert_eq!(status, StatusCode::OK, "{}", scope);
            assert_eq!(body["total"], 1, "{}", scope);
            assert_eq!(body["memories"][0]["content"], expected);
        }

        let (status, body) = t
            .send("POST", list_uri, Some(json!({"scope_id": "nowhere"})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "BAD_REQUEST");
    }

    #[tokio::test]
    async fn test_list_memories_applies_offset_and_reports_total() {
        let t = TestApp::new().await;
        let state = Arc::clone(&t.state);
        for i in 0..106 {
            let memory =
                MemoryObject::text(ScopeId::global(), AgentId::new(), format!("memory {}", i));
            state.memory.remember(memory).await.unwrap();
        }

        let list_uri = "/api/v1/memories/list";
        let (status, first) = t.send("POST", list_uri, Some(json!({"limit": 100}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["memories"].as_array().unwrap().len(), 100);
        // total counts every match, not just this page
        assert_eq!(first["total"], 106);

        let page_two = json!({"limit": 100, "offset": 100});
        let (status, second) = t.send("POST", list_uri, Some(page_two)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(second["memories"].as_array().unwrap().len(), 6);
        assert_eq!(second["total"], 106);

        // The two pages together hold every memory exactly once
        let ids: HashSet<&str> = first["memories"]
            .as_array()
            .unwrap()
            .iter()
            .chain(second["memories"].as_array().unwrap())
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 106);
    }

    /// Create a memory as `token` and return the response
    async fn create_as(
        t: &TestApp,
        token: &str,
        scope: &str,
        content: &str,
    ) -> (StatusCode, Value) {
        let body = json!({"scope_id": scope, "content": content});
        t.send_as(Some(token), "POST", "/api/v1/memories", Some(body))
            .await
    }

    #[tokio::test]
    async fn test_agents_reach_only_their_own_scopes() {
        let t = TestApp::new().await;
        let (_, alice) = t.create_agent("alice", None, &["read", "write"]).await;
        let (_, bob) = t.create_agent("bob", None, &["read", "write"]).await;
        let (_, me) = t.send_as(Some(&alice), "GET", "/api/v1/whoami", None).await;
        assert_eq!(me["name"], "alice");
        let alice_scope = agent_scope(&t, "alice").await;

        // Alice writes her private scope, but not Global (admin only)
        let (status, memory) = create_as(&t, &alice, &alice_scope, "alice's secret").await;
        assert_eq!(status, StatusCode::OK, "{}", memory);
        let uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());
        let (status, body) = create_as(&t, &alice, "global", "graffiti").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", body);

        // Bob can neither read, change nor delete her memory by id, nor list it
        let (status, _) = t.send_as(Some(&bob), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let update = json!({"content": "defaced"});
        let (status, _) = t.send_as(Some(&bob), "PUT", &uri, Some(update)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = t.send_as(Some(&bob), "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, list) = t
            .send_as(Some(&bob), "POST", "/api/v1/memories/list", Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["total"], 0, "{}", list);
        // Nor can he write into her scope
        let (status, _) = create_as(&t, &bob, &alice_scope, "planted").await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Alice still has her memory, and the admin sees every scope
        let (status, _) = t.send_as(Some(&alice), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = t.send("GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = t.send_as(Some(&alice), "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_team_members_share_the_team_scope() {
        let t = TestApp::new().await;
        let org = json!({"name": "Acme", "scope_type": "org", "parent_id": "global"});
        let (_, org) = t.send("POST", "/api/v1/scopes", Some(org)).await;
        let team = json!({"name": "Ops", "scope_type": "team", "parent_id": org["id"]});
        let (_, team) = t.send("POST", "/api/v1/scopes", Some(team)).await;
        let team_id = team["id"].as_str().unwrap();
        let org_id = org["id"].as_str().unwrap();

        let (_, member) = t
            .create_agent("member", Some(team_id), &["read", "write"])
            .await;
        let (_, other) = t.create_agent("other", Some(team_id), &["read"]).await;
        let (_, outsider) = t.create_agent("outsider", None, &["read", "write"]).await;

        // A member writes the team scope; another member reads it; an outsider cannot
        let (status, memory) = create_as(&t, &member, team_id, "team runbook").await;
        assert_eq!(status, StatusCode::OK, "{}", memory);
        let uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());
        let (status, _) = t.send_as(Some(&other), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = t.send_as(Some(&outsider), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // The org above the team is the member's too; a read-only member cannot write
        let (status, _) = create_as(&t, &member, org_id, "org note").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = create_as(&t, &other, team_id, "read only").await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Deleting another member's memory needs the delete capability
        let (status, _) = t.send_as(Some(&other), "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// The private scope id of the agent called `name`
    async fn agent_scope(t: &TestApp, name: &str) -> String {
        let (_, agents) = t.send("GET", "/api/v1/agents", None).await;
        agents["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == name)
            .map(|a| a["scope_id"].as_str().unwrap().to_string())
            .unwrap()
    }

    /// Test MemoryResponse conversion from MemoryObject
    /// This tests that the From trait implementation works correctly
    #[test]
    fn test_memory_response_from_memory_object() {
        let scope_id = ScopeId::new();
        let agent_id = AgentId::new();

        let memory = MemoryObject::text(scope_id, agent_id, "Test content")
            .with_metadata(serde_json::json!({"key": "value"}));

        let response: MemoryResponse = memory.clone().into();

        assert_eq!(response.id, memory.id);
        assert_eq!(response.scope_id, memory.scope_id);
        assert_eq!(response.modality, "Text");
        assert_eq!(response.content, Some("Test content".to_string()));
        assert_eq!(response.version, 1);
        assert!(!response.deleted);
        assert_eq!(
            response.metadata.get("key").and_then(|v| v.as_str()),
            Some("value")
        );
    }

    /// Test MemoryResponse handles different modalities
    #[test]
    fn test_memory_response_modality_formatting() {
        let scope_id = ScopeId::new();
        let agent_id = AgentId::new();

        // Text modality
        let text_mem = MemoryObject::text(scope_id, agent_id, "Hello");
        let text_resp: MemoryResponse = text_mem.into();
        assert_eq!(text_resp.modality, "Text");

        // Structured modality
        let struct_mem =
            MemoryObject::structured(scope_id, agent_id, serde_json::json!({"data": 123}));
        let struct_resp: MemoryResponse = struct_mem.into();
        assert_eq!(struct_resp.modality, "Structured");
    }

    /// Test MemoryResponse handles empty metadata
    #[test]
    fn test_memory_response_empty_metadata() {
        let scope_id = ScopeId::new();
        let agent_id = AgentId::new();

        let memory = MemoryObject::text(scope_id, agent_id, "Test");
        let response: MemoryResponse = memory.into();

        // Metadata should be an empty map, not null
        assert!(response.metadata.is_empty());
    }

    /// Test MemoryResponse preserves timestamps
    #[test]
    fn test_memory_response_timestamps() {
        let scope_id = ScopeId::new();
        let agent_id = AgentId::new();

        let memory = MemoryObject::text(scope_id, agent_id, "Test");
        let response: MemoryResponse = memory.clone().into();

        // Timestamps should be converted to Unix timestamps
        assert_eq!(response.created_at, memory.created_at.timestamp());
        assert_eq!(response.updated_at, memory.updated_at.timestamp());
    }

    /// Test MemoryId Display trait works in delete response
    #[test]
    fn test_memory_id_in_delete_response() {
        let memory_id = MemoryId::new();

        // This is the pattern used in delete_memory handler
        let response = serde_json::json!({"deleted": true, "id": memory_id.to_string()});

        // Verify the ID is properly formatted as a string
        assert!(response["id"].is_string());
        let id_str = response["id"].as_str().unwrap();

        // UUID format: 8-4-4-4-12 (36 chars)
        assert_eq!(id_str.len(), 36);
    }

    /// Test ScopeId Display trait works in error messages
    #[test]
    fn test_scope_id_in_format_strings() {
        let scope_id = ScopeId::new();

        // This pattern is used in handler error messages
        let message = format!("Scope {} not found", scope_id);
        assert!(message.contains(&scope_id.to_string()));
    }

    /// Test MemoryId Display trait works in not_found errors
    #[test]
    fn test_memory_id_in_not_found_error() {
        let memory_id = MemoryId::new();

        // This is the pattern used in get_memory and update_memory handlers
        let error_msg = format!("Memory {} not found", memory_id);

        assert!(error_msg.starts_with("Memory "));
        assert!(error_msg.ends_with(" not found"));
        assert!(error_msg.contains(&memory_id.to_string()));
    }
}
