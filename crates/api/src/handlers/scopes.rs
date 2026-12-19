//! Scope management API handlers

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use aidb_memory::{scope_type_level, ScopeStore, StoredScope, GLOBAL_SCOPE_KEY, SCOPE_TYPES};

use crate::error::ApiError;
use crate::middleware::AdminAgent;
use crate::state::AppState;

// ============ Request/Response Types ============

#[derive(Debug, Serialize)]
pub struct ScopeResponse {
    pub id: String,
    pub name: String,
    pub scope_type: String, // "global", "org", "team", "agent"
    pub parent_id: Option<String>,
    pub description: String,
    pub created_at: String,
    /// Agents whose scope chain includes this scope (all agents, for Global)
    pub agent_count: usize,
    /// Live memories stored in this scope
    pub memory_count: usize,
}

impl From<StoredScope> for ScopeResponse {
    fn from(stored: StoredScope) -> Self {
        Self {
            id: stored.id,
            name: stored.name,
            scope_type: stored.scope_type,
            parent_id: stored.parent_id,
            description: stored.description,
            created_at: stored.created_at,
            agent_count: 0,
            memory_count: 0,
        }
    }
}

/// Agent and memory counts per stored scope id
struct ScopeCounts {
    agents: HashMap<String, usize>,
    memories: HashMap<String, usize>,
}

impl ScopeCounts {
    fn load(state: &AppState) -> Result<Self, ApiError> {
        let mut agents: HashMap<String, usize> = HashMap::new();
        for agent in state
            .agent_store
            .list()
            .map_err(|e| ApiError::internal(format!("Failed to list agents: {}", e)))?
        {
            let chain = crate::middleware::resolve_scope_chain(state, &agent);
            let mut scopes = chain.readable_scopes();
            scopes.dedup();
            for scope in scopes {
                *agents.entry(ScopeStore::key_for(scope)).or_default() += 1;
            }
        }
        let memories = state
            .memory
            .store()
            .scope_counts()
            .into_iter()
            .map(|(scope, count)| (ScopeStore::key_for(scope), count))
            .collect();
        Ok(Self { agents, memories })
    }

    fn response(&self, stored: StoredScope) -> ScopeResponse {
        let agent_count = self.agents.get(&stored.id).copied().unwrap_or(0);
        let memory_count = self.memories.get(&stored.id).copied().unwrap_or(0);
        ScopeResponse {
            agent_count,
            memory_count,
            ..stored.into()
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ListScopesResponse {
    pub scopes: Vec<ScopeResponse>,
}

#[derive(Debug, Deserialize)]
pub struct CreateScopeRequest {
    pub name: String,
    pub scope_type: String,
    pub parent_id: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateScopeRequest {
    pub name: Option<String>,
    pub description: Option<String>,
}

// ============ Handlers ============

/// List all scopes
pub async fn list_scopes(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
) -> Result<Json<ListScopesResponse>, ApiError> {
    let scopes = state
        .scope_store
        .list()
        .map_err(|e| ApiError::internal(format!("Failed to list scopes: {}", e)))?;

    let counts = ScopeCounts::load(&state)?;
    let scopes: Vec<ScopeResponse> = scopes.into_iter().map(|s| counts.response(s)).collect();
    Ok(Json(ListScopesResponse { scopes }))
}

/// Get a single scope by ID
pub async fn get_scope(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Path(id): Path<String>,
) -> Result<Json<ScopeResponse>, ApiError> {
    let id = ScopeStore::normalize_id(&id);
    let stored = state
        .scope_store
        .get(&id)
        .map_err(|e| ApiError::internal(format!("Failed to get scope: {}", e)))?
        .ok_or_else(|| ApiError::not_found(format!("Scope {} not found", id)))?;

    Ok(Json(ScopeCounts::load(&state)?.response(stored)))
}

/// Create a new scope
pub async fn create_scope(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Json(req): Json<CreateScopeRequest>,
) -> Result<(StatusCode, Json<ScopeResponse>), ApiError> {
    // Validate scope_type. There is exactly one global scope, created at startup.
    let child_level = scope_type_level(&req.scope_type).ok_or_else(|| {
        ApiError::bad_request(format!(
            "Invalid scope_type: {}. Must be one of: {}",
            req.scope_type,
            SCOPE_TYPES[1..].join(", ")
        ))
    })?;
    if req.scope_type == "global" {
        return Err(ApiError::bad_request(
            "There is only one global scope (id \"global\"); create an org, team or agent scope",
        ));
    }

    // The parent must exist and sit higher in the hierarchy: an org under global, a team
    // under an org or global, an agent scope under a team, an org or global
    let parent_id = ScopeStore::normalize_id(
        req.parent_id
            .as_deref()
            .ok_or_else(|| ApiError::bad_request("Non-global scopes must have a parent_id"))?,
    );
    let parent = state
        .scope_store
        .get(&parent_id)
        .map_err(|e| ApiError::internal(format!("Failed to get parent scope: {}", e)))?
        .ok_or_else(|| ApiError::bad_request(format!("Parent scope {} not found", parent_id)))?;
    let parent_level = scope_type_level(&parent.scope_type).unwrap_or(usize::MAX);
    if parent_level >= child_level {
        return Err(ApiError::bad_request(format!(
            "A {} scope cannot sit under a {} scope: its parent must be higher in the \
             hierarchy (global > org > team > agent)",
            req.scope_type, parent.scope_type
        )));
    }

    let scope = StoredScope::new(
        req.name,
        req.scope_type,
        Some(parent.id),
        req.description.unwrap_or_default(),
    );

    state
        .scope_store
        .store(&scope)
        .map_err(|e| ApiError::internal(format!("Failed to store scope: {}", e)))?;

    Ok((StatusCode::CREATED, Json(scope.into())))
}

/// Update a scope
pub async fn update_scope(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Path(id): Path<String>,
    Json(req): Json<UpdateScopeRequest>,
) -> Result<Json<ScopeResponse>, ApiError> {
    let id = ScopeStore::normalize_id(&id);
    let mut stored = state
        .scope_store
        .get(&id)
        .map_err(|e| ApiError::internal(format!("Failed to get scope: {}", e)))?
        .ok_or_else(|| ApiError::not_found(format!("Scope {} not found", id)))?;

    // Apply updates
    if let Some(name) = req.name {
        stored.name = name;
    }
    if let Some(description) = req.description {
        stored.description = description;
    }

    // Update timestamp
    stored.updated_at = chrono::Utc::now().to_rfc3339();

    // Save updates
    state
        .scope_store
        .update(&stored)
        .map_err(|e| ApiError::internal(format!("Failed to update scope: {}", e)))?;

    Ok(Json(ScopeCounts::load(&state)?.response(stored)))
}

/// Delete a scope
pub async fn delete_scope(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = ScopeStore::normalize_id(&id);
    // Don't allow deleting global scope
    if id == GLOBAL_SCOPE_KEY {
        return Err(ApiError::bad_request(
            "Cannot delete global scope".to_string(),
        ));
    }

    // Don't orphan child scopes: they would keep pointing at a parent that no longer exists
    let children: Vec<String> = state
        .scope_store
        .list()
        .map_err(|e| ApiError::internal(format!("Failed to list scopes: {}", e)))?
        .into_iter()
        .filter(|scope| scope.parent_id.as_deref() == Some(id.as_str()))
        .map(|scope| format!("{} ({})", scope.name, scope.id))
        .collect();
    if !children.is_empty() {
        return Err(ApiError::Conflict(format!(
            "Scope {} still has {} child scope(s): {}. Delete them first",
            id,
            children.len(),
            children.join(", ")
        )));
    }

    // Don't strand an agent: its private scope is where it writes
    let owners: Vec<String> = state
        .agent_store
        .list()
        .map_err(|e| ApiError::internal(format!("Failed to list agents: {}", e)))?
        .into_iter()
        .filter(|agent| agent.private_scope_id == id)
        .map(|agent| format!("{} ({})", agent.name, agent.id))
        .collect();
    if !owners.is_empty() {
        return Err(ApiError::Conflict(format!(
            "Scope {} is the private scope of agent {}. Delete the agent first",
            id,
            owners.join(", ")
        )));
    }

    // Don't orphan memories: nobody could read them by scope afterwards
    if let Some(scope_id) = ScopeStore::scope_id_for(&id) {
        let memories = state.memory.store().get_by_scope(scope_id).await?;
        if !memories.is_empty() {
            return Err(ApiError::Conflict(format!(
                "Scope {} still holds {} memory(ies). Delete or move them first",
                id,
                memories.len()
            )));
        }
    }

    // Delete is idempotent - don't error if not found
    let _ = state.scope_store.delete(&id);

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestApp;
    use serde_json::json;

    #[tokio::test]
    async fn test_delete_scope_with_children_is_refused() {
        let t = TestApp::new().await;

        let org = json!({"name": "Org", "scope_type": "org", "parent_id": "global"});
        let (status, org) = t.send("POST", "/api/v1/scopes", Some(org)).await;
        assert_eq!(status, StatusCode::CREATED);
        let org_uri = format!("/api/v1/scopes/{}", org["id"].as_str().unwrap());

        let team = json!({"name": "Team", "scope_type": "team", "parent_id": org["id"]});
        let (status, team) = t.send("POST", "/api/v1/scopes", Some(team)).await;
        assert_eq!(status, StatusCode::CREATED);
        let team_id = team["id"].as_str().unwrap();
        let team_uri = format!("/api/v1/scopes/{}", team_id);

        // Deleting the org would leave the team pointing at a parent that no longer exists
        let (status, body) = t.send("DELETE", &org_uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body["error"].as_str().unwrap().contains(team_id));
        let (status, _) = t.send("GET", &org_uri, None).await;
        assert_eq!(status, StatusCode::OK);

        // Once the child is gone, the parent can be deleted
        let (status, _) = t.send("DELETE", &team_uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = t.send("DELETE", &org_uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = t.send("GET", &org_uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_create_scope_checks_the_parent_type() {
        let t = TestApp::new().await;
        let create = |name: &str, scope_type: &str, parent: &str| json!({"name": name, "scope_type": scope_type, "parent_id": parent});
        let (status, org) = t
            .send(
                "POST",
                "/api/v1/scopes",
                Some(create("org", "org", "global")),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let org_id = org["id"].as_str().unwrap();
        let (status, team) = t
            .send(
                "POST",
                "/api/v1/scopes",
                Some(create("team", "team", org_id)),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let team_id = team["id"].as_str().unwrap();

        // Parents must sit higher in the hierarchy
        for (scope_type, parent) in [("org", org_id), ("org", team_id), ("team", team_id)] {
            let (status, body) = t
                .send(
                    "POST",
                    "/api/v1/scopes",
                    Some(create("bad", scope_type, parent)),
                )
                .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{} under {}: {}",
                scope_type,
                parent,
                body
            );
        }
        // Only one global scope, every other scope needs an existing parent
        let (status, _) = t
            .send(
                "POST",
                "/api/v1/scopes",
                Some(json!({"name": "g2", "scope_type": "global"})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = t
            .send(
                "POST",
                "/api/v1/scopes",
                Some(json!({"name": "o", "scope_type": "org"})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let missing = uuid::Uuid::new_v4().to_string();
        let (status, _) = t
            .send(
                "POST",
                "/api/v1/scopes",
                Some(create("t", "team", &missing)),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // A team straight under global is fine, and the global scope's UUID is accepted
        let global_uuid = aidb_core::ScopeId::global().to_string();
        let (status, team) = t
            .send(
                "POST",
                "/api/v1/scopes",
                Some(create("t", "team", &global_uuid)),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(team["parent_id"], "global");

        // Agents cannot be placed inside another agent's scope
        let (_, agents) = t.send("GET", "/api/v1/agents", None).await;
        let admin_scope = agents["agents"][0]["scope_id"]
            .as_str()
            .unwrap()
            .to_string();
        let body = json!({"name": "nested", "scope_id": admin_scope});
        let (status, _) = t.send("POST", "/api/v1/agents", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_scopes_report_agent_and_memory_counts() {
        let t = TestApp::new().await;
        let team = json!({"name": "Ops", "scope_type": "team", "parent_id": "global"});
        let (_, team) = t.send("POST", "/api/v1/scopes", Some(team)).await;
        let team_id = team["id"].as_str().unwrap();
        t.create_agent("a", Some(team_id), &["read", "write"]).await;
        let (_, b) = t.create_agent("b", Some(team_id), &["read", "write"]).await;
        for content in ["one", "two"] {
            let memory = json!({"scope_id": team_id, "content": content});
            let (status, _) = t
                .send_as(Some(&b), "POST", "/api/v1/memories", Some(memory))
                .await;
            assert_eq!(status, StatusCode::OK);
        }
        let (_, deleted) = t
            .send(
                "POST",
                "/api/v1/memories",
                Some(json!({"scope_id": team_id, "content": "x"})),
            )
            .await;
        let uri = format!("/api/v1/memories/{}", deleted["id"].as_str().unwrap());
        t.send("DELETE", &uri, None).await;

        let (_, list) = t.send("GET", "/api/v1/scopes", None).await;
        let scope = |id: &str| {
            list["scopes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(scope(team_id)["agent_count"], 2);
        assert_eq!(scope(team_id)["memory_count"], 2);
        // Every agent (the two members and the admin) reads Global
        assert_eq!(scope("global")["agent_count"], 3);
        assert_eq!(scope("global")["memory_count"], 0);

        let (_, one) = t
            .send("GET", &format!("/api/v1/scopes/{}", team_id), None)
            .await;
        assert_eq!(one["memory_count"], 2);
    }

    #[tokio::test]
    async fn test_agents_get_a_private_scope_in_the_store() {
        let t = TestApp::new().await;
        let team = json!({"name": "Ops", "scope_type": "team", "parent_id": "global"});
        let (_, team) = t.send("POST", "/api/v1/scopes", Some(team)).await;
        let body = json!({"name": "worker", "scope_id": team["id"]});
        let (status, agent) = t.send("POST", "/api/v1/agents", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{}", agent);

        let scope_uri = format!("/api/v1/scopes/{}", agent["scope_id"].as_str().unwrap());
        let (status, scope) = t.send("GET", &scope_uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(scope["scope_type"], "agent");
        assert_eq!(scope["parent_id"], team["id"]);
        let agent_uri = format!("/api/v1/agents/{}", agent["id"].as_str().unwrap());
        let (_, stored) = t.send("GET", &agent_uri, None).await;
        assert_eq!(stored["team_id"], team["id"]);
        assert_eq!(stored["scope_id"], agent["scope_id"]);

        // The private scope cannot be deleted while the agent exists...
        let (status, _) = t.send("DELETE", &scope_uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT);

        // ...and a scope holding memories cannot be deleted either
        let memory = json!({"scope_id": team["id"], "content": "kept"});
        let (status, _) = t.send("POST", "/api/v1/memories", Some(memory)).await;
        assert_eq!(status, StatusCode::OK);
        t.send("DELETE", &agent_uri, None).await;
        t.send("DELETE", &scope_uri, None).await;
        let team_uri = format!("/api/v1/scopes/{}", team["id"].as_str().unwrap());
        let (status, body) = t.send("DELETE", &team_uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{}", body);
    }

    #[test]
    fn test_scope_response_serializes() {
        let response = ScopeResponse {
            id: "scope-1".to_string(),
            name: "Test Scope".to_string(),
            scope_type: "team".to_string(),
            parent_id: Some("org-1".to_string()),
            description: "A test scope".to_string(),
            created_at: "2025-01-01T00:00:00Z".to_string(),
            agent_count: 0,
            memory_count: 0,
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("Test Scope"));
        assert!(json.contains("team"));
    }

    #[test]
    fn test_create_scope_request_deserializes() {
        let json = r#"{
            "name": "New Scope",
            "scope_type": "team"
        }"#;
        let req: CreateScopeRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.name, "New Scope");
        assert_eq!(req.scope_type, "team");
    }

    #[test]
    fn test_list_scopes_response_serializes() {
        let response = ListScopesResponse { scopes: vec![] };
        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("scopes"));
    }
}
