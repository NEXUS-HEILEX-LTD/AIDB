//! Agent management API handlers
//!
//! The agent routes need an admin capability. Delegation is bounded: a caller may only grant
//! capabilities it holds itself, and may only change, delete or re-key agents whose
//! capabilities it holds, so no admin can mint or take over a more powerful agent.
//! Any agent may rotate its own token.

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use aidb_core::AgentId;
use aidb_memory::{
    scope_type_level, MemoryError, ScopeStore, StoredAgent, StoredScope, GLOBAL_SCOPE_KEY,
};

use crate::auth::{self, generate_token, hash_token, normalize_capabilities};
use crate::error::ApiError;
use crate::middleware::{AdminAgent, AuthenticatedAgent};
use crate::state::AppState;

// ============ Request/Response Types ============

#[derive(Debug, Serialize)]
pub struct AgentResponse {
    pub id: String,
    pub name: String,
    /// The agent's private scope (an "agent" scope in the scope store)
    pub scope_id: String,
    /// The org scope above the agent's private scope, or "" if none
    pub org_id: String,
    /// The team scope above the agent's private scope, or "" if none
    pub team_id: String,
    pub status: String,
    pub capabilities: Vec<String>,
    pub created_at: String,
    pub last_active_at: String,
    /// When the agent's token stops working (RFC 3339), or null if it does not expire
    pub token_expires_at: Option<String>,
}

impl From<StoredAgent> for AgentResponse {
    fn from(stored: StoredAgent) -> Self {
        Self {
            id: stored.id,
            name: stored.name,
            scope_id: stored.private_scope_id,
            org_id: stored.org_id,
            team_id: stored.team_id,
            status: stored.status,
            capabilities: stored.capabilities,
            created_at: stored.created_at,
            last_active_at: stored.last_active_at,
            token_expires_at: stored.token_expires_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ListAgentsResponse {
    pub agents: Vec<AgentResponse>,
}

#[derive(Debug, Deserialize)]
pub struct CreateAgentRequest {
    pub name: String,
    /// Scope to place the agent in: a team, an org or "global" (the default). The agent gets
    /// a new private scope under it, and can read that scope's chain and write all of it
    /// except Global.
    pub scope_id: Option<String>,
    /// Capabilities to grant (default: read and write). The caller must hold every one.
    pub capabilities: Option<Vec<String>>,
    /// Token lifetime in days, 1 to 3650 (default: the token does not expire)
    #[serde(default)]
    pub token_ttl_days: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct CreateAgentResponse {
    pub id: String,
    pub name: String,
    /// The agent's new private scope
    pub scope_id: String,
    pub token: String,
    /// When the token stops working (RFC 3339), or null if it does not expire
    pub token_expires_at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateAgentRequest {
    pub name: Option<String>,
    pub status: Option<String>,
    pub capabilities: Option<Vec<String>>,
}

/// Body of `POST /api/v1/agents/:id/token` (optional)
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotateTokenRequest {
    /// Lifetime of the new token in days, 1 to 3650 (default: it does not expire)
    #[serde(default)]
    pub ttl_days: Option<u32>,
}

/// Response of `POST /api/v1/agents/:id/token`: the new token, shown only now
#[derive(Debug, Serialize)]
pub struct RotateTokenResponse {
    pub id: String,
    pub token: String,
    /// When the new token stops working (RFC 3339), or null if it does not expire
    pub token_expires_at: Option<String>,
}

/// Agent statuses the API accepts
const AGENT_STATUSES: [&str; 3] = ["active", "suspended", "archived"];

/// Longest agent name the API accepts
const MAX_NAME_LEN: usize = 256;

/// The caller's own identity, as `GET /api/v1/whoami` returns it
#[derive(Debug, Serialize)]
pub struct WhoAmIResponse {
    pub id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub is_admin: bool,
    /// When the caller's token stops working (RFC 3339), or null if it does not expire
    pub token_expires_at: Option<String>,
}

/// Refuse a change that would leave no active admin, which would lock everyone out of the
/// management routes until the server restarts and creates a new bootstrap admin
fn ensure_other_active_admin(state: &AppState, agent_id: &str) -> Result<(), ApiError> {
    let agents = state
        .agent_store
        .list()
        .map_err(|e| ApiError::internal(format!("Failed to list agents: {}", e)))?;
    let target_is_admin = agents
        .iter()
        .any(|a| a.id == agent_id && auth::is_active_admin(a));
    let others = agents
        .iter()
        .filter(|a| a.id != agent_id && auth::is_active_admin(a))
        .count();
    if target_is_admin && others == 0 {
        return Err(ApiError::Conflict(
            "This is the last active admin agent: create or reactivate another admin first"
                .to_string(),
        ));
    }
    Ok(())
}

/// Refuse to grant capabilities the caller does not hold itself
fn ensure_can_grant(caller: &AuthenticatedAgent, capabilities: &[String]) -> Result<(), ApiError> {
    let missing = auth::missing_capabilities(&caller.capabilities(), capabilities);
    if !missing.is_empty() {
        return Err(ApiError::forbidden(format!(
            "Cannot grant capabilities you do not hold yourself: {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

/// Refuse to manage an agent that holds capabilities the caller lacks
fn ensure_may_manage(caller: &AuthenticatedAgent, target: &StoredAgent) -> Result<(), ApiError> {
    if caller.id() == target.id {
        return Ok(());
    }
    let missing = auth::missing_capabilities(
        &caller.capabilities(),
        &auth::effective_capabilities(target),
    );
    if !missing.is_empty() {
        return Err(ApiError::forbidden(format!(
            "Cannot manage an agent that holds capabilities you do not have: {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_LEN {
        return Err(ApiError::bad_request(format!(
            "An agent name must be 1 to {} characters",
            MAX_NAME_LEN
        )));
    }
    Ok(name.to_string())
}

fn parse_agent_id(id: &str) -> Result<AgentId, ApiError> {
    id.parse::<Uuid>()
        .map(AgentId)
        .map_err(|_| ApiError::bad_request(format!("Invalid agent ID: {}", id)))
}

fn get_stored(state: &AppState, agent_id: &AgentId) -> Result<Option<StoredAgent>, ApiError> {
    state
        .agent_store
        .get(agent_id)
        .map_err(|e| ApiError::internal(format!("Failed to get agent: {}", e)))
}

// ============ Handlers ============

/// List all agents
pub async fn list_agents(
    State(state): State<Arc<AppState>>,
    _admin: AdminAgent,
) -> Result<Json<ListAgentsResponse>, ApiError> {
    let agents = state
        .agent_store
        .list()
        .map_err(|e| ApiError::internal(format!("Failed to list agents: {}", e)))?;

    let agents: Vec<AgentResponse> = agents.into_iter().map(Into::into).collect();
    Ok(Json(ListAgentsResponse { agents }))
}

/// Get a single agent by ID
pub async fn get_agent(
    State(state): State<Arc<AppState>>,
    _admin: AdminAgent,
    Path(id): Path<String>,
) -> Result<Json<AgentResponse>, ApiError> {
    let agent_id = parse_agent_id(&id)?;
    let stored = get_stored(&state, &agent_id)?
        .ok_or_else(|| ApiError::not_found(format!("Agent {} not found", id)))?;

    Ok(Json(stored.into()))
}

/// Create a new agent
pub async fn create_agent(
    State(state): State<Arc<AppState>>,
    AdminAgent(caller): AdminAgent,
    Json(req): Json<CreateAgentRequest>,
) -> Result<(StatusCode, Json<CreateAgentResponse>), ApiError> {
    let name = validate_name(&req.name)?;
    // No capabilities means the default read and write, stored explicitly and checked
    // against the caller like any other grant
    let mut capabilities = normalize_capabilities(&req.capabilities.unwrap_or_default())?;
    if capabilities.is_empty() {
        capabilities = auth::DEFAULT_CAPABILITIES
            .iter()
            .map(|c| c.to_string())
            .collect();
    }
    ensure_can_grant(&caller, &capabilities)?;
    let token_expires_at = auth::token_expiry(req.token_ttl_days)?;

    // Generate token: only its hash is stored, so this response is the only copy
    let token = generate_token();
    let home_scope = req.scope_id.as_deref().unwrap_or(GLOBAL_SCOPE_KEY);
    let stored = create_agent_record(
        &state,
        AgentId::new(),
        &name,
        home_scope,
        &hash_token(&token),
        capabilities,
        token_expires_at,
    )?;

    Ok((
        StatusCode::CREATED,
        Json(CreateAgentResponse {
            id: stored.id,
            name: stored.name,
            scope_id: stored.private_scope_id,
            token,
            token_expires_at: stored.token_expires_at,
        }),
    ))
}

/// Create an agent's private scope under `home_scope` (a team, an org or Global)
pub(crate) fn create_private_scope(
    state: &AppState,
    agent_name: &str,
    home_scope: &str,
) -> Result<StoredScope, ApiError> {
    let home_key = ScopeStore::normalize_id(home_scope);
    let home = state
        .scope_store
        .get(&home_key)
        .map_err(|e| ApiError::internal(format!("Failed to get scope: {}", e)))?
        .ok_or_else(|| ApiError::bad_request(format!("Scope {} not found", home_scope)))?;
    let home_level = scope_type_level(&home.scope_type);
    if home_level.is_none() || home_level >= scope_type_level("agent") {
        return Err(ApiError::bad_request(format!(
            "An agent must be placed in a team, an org or global, not in {} scope {}",
            home.scope_type, home_scope
        )));
    }

    let scope = StoredScope::new(
        format!("agent:{}", agent_name),
        "agent".to_string(),
        Some(home.id),
        format!("Private scope of agent {}", agent_name),
    );
    state
        .scope_store
        .store(&scope)
        .map_err(|e| ApiError::internal(format!("Failed to store scope: {}", e)))?;
    Ok(scope)
}

/// Store a new agent with a new private scope under `home_scope`
pub(crate) fn create_agent_record(
    state: &AppState,
    id: AgentId,
    name: &str,
    home_scope: &str,
    token_hash: &str,
    capabilities: Vec<String>,
    token_expires_at: Option<String>,
) -> Result<StoredAgent, ApiError> {
    let private = create_private_scope(state, name, home_scope)?;
    let stored = match agent_with_scope(
        state,
        id,
        name,
        &private,
        token_hash,
        capabilities,
        token_expires_at,
    ) {
        Ok(stored) => stored,
        Err(e) => {
            // Don't leave a private scope without its agent
            let _ = state.scope_store.delete(&private.id);
            return Err(e);
        }
    };
    Ok(stored)
}

/// Build and store the agent record for a private scope that was just created
fn agent_with_scope(
    state: &AppState,
    id: AgentId,
    name: &str,
    private: &StoredScope,
    token_hash: &str,
    capabilities: Vec<String>,
    token_expires_at: Option<String>,
) -> Result<StoredAgent, ApiError> {
    let private_id = ScopeStore::scope_id_for(&private.id)
        .ok_or_else(|| ApiError::internal("New scope has no UUID id"))?;
    let chain = state
        .scope_store
        .resolve_chain(private_id)
        .map_err(|e| ApiError::internal(format!("Failed to resolve scopes: {}", e)))?;
    let now = chrono::Utc::now().to_rfc3339();
    let stored = StoredAgent {
        id: id.to_string(),
        name: name.to_string(),
        org_id: chain.org_scope.map(|s| s.to_string()).unwrap_or_default(),
        team_id: chain.team_scope.map(|s| s.to_string()).unwrap_or_default(),
        private_scope_id: private.id.clone(),
        status: "active".to_string(),
        capabilities,
        token_hash: token_hash.to_string(),
        created_at: now.clone(),
        last_active_at: now,
        token_expires_at,
    };
    state
        .agent_store
        .put(&stored)
        .map_err(|e| ApiError::internal(format!("Failed to store agent: {}", e)))?;
    Ok(stored)
}

/// Update an agent
pub async fn update_agent(
    State(state): State<Arc<AppState>>,
    AdminAgent(caller): AdminAgent,
    Path(id): Path<String>,
    Json(req): Json<UpdateAgentRequest>,
) -> Result<Json<AgentResponse>, ApiError> {
    let agent_id = parse_agent_id(&id)?;
    let mut stored = get_stored(&state, &agent_id)?
        .ok_or_else(|| ApiError::not_found(format!("Agent {} not found", id)))?;
    ensure_may_manage(&caller, &stored)?;

    // Validate before changing anything
    let name = req.name.as_deref().map(validate_name).transpose()?;
    let status = match req.status {
        Some(status) => {
            let status = status.trim().to_lowercase();
            if !AGENT_STATUSES.contains(&status.as_str()) {
                return Err(ApiError::bad_request(format!(
                    "Invalid status {:?}. Must be one of: {}",
                    status,
                    AGENT_STATUSES.join(", ")
                )));
            }
            Some(status)
        }
        None => None,
    };
    let capabilities = match req.capabilities {
        Some(capabilities) => {
            let capabilities = normalize_capabilities(&capabilities)?;
            // An empty list would fall back to the read/write default: refuse rather than
            // grant what the caller may not hold
            if capabilities.is_empty() {
                return Err(ApiError::bad_request(
                    "An agent needs at least one capability; set its status to \"suspended\" \
                     to disable it",
                ));
            }
            ensure_can_grant(&caller, &capabilities)?;
            Some(capabilities)
        }
        None => None,
    };
    let loses_admin = status.as_deref().is_some_and(|s| s != "active")
        || capabilities.as_deref().is_some_and(|c| !auth::is_admin(c));
    if loses_admin {
        ensure_other_active_admin(&state, &stored.id)?;
    }

    // Apply updates
    if let Some(name) = name {
        stored.name = name;
    }
    if let Some(status) = status {
        stored.status = status;
    }
    if let Some(capabilities) = capabilities {
        stored.capabilities = capabilities;
    }

    // Update last_active_at
    stored.last_active_at = chrono::Utc::now().to_rfc3339();

    // Save updates. The store keeps the agent's current token and expiry, and refuses to
    // write back an agent deleted in the meantime.
    state.agent_store.update(&stored).map_err(|e| match e {
        MemoryError::NotFound { .. } => ApiError::not_found(format!("Agent {} not found", id)),
        e => ApiError::internal(format!("Failed to update agent: {}", e)),
    })?;
    let stored = get_stored(&state, &agent_id)?
        .ok_or_else(|| ApiError::not_found(format!("Agent {} not found", id)))?;

    Ok(Json(stored.into()))
}

/// Delete an agent; its token stops working at once
pub async fn delete_agent(
    State(state): State<Arc<AppState>>,
    AdminAgent(caller): AdminAgent,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let agent_id = parse_agent_id(&id)?;

    // Delete is idempotent - don't error if not found
    if let Some(existing) = get_stored(&state, &agent_id)? {
        ensure_may_manage(&caller, &existing)?;
        ensure_other_active_admin(&state, &existing.id)?;
        state
            .agent_store
            .delete(&agent_id)
            .map_err(|e| ApiError::internal(format!("Failed to delete agent: {}", e)))?;
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Issue a new token for an agent and revoke the old one in the same write
///
/// An agent may rotate its own token. Rotating another agent's token needs an admin
/// capability and, like any change to an agent, every capability that agent holds. The
/// optional body `{"ttl_days": n}` gives the new token a lifetime of 1 to 3650 days; without
/// it the token does not expire.
pub async fn rotate_agent_token(
    State(state): State<Arc<AppState>>,
    caller: AuthenticatedAgent,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<RotateTokenResponse>, ApiError> {
    let agent_id = parse_agent_id(&id)?;
    let is_self = caller.id() == agent_id.to_string();
    if !is_self && !caller.is_admin() {
        return Err(ApiError::forbidden(format!(
            "Rotating another agent's token needs an admin capability ({})",
            auth::ADMIN_CAPABILITIES.join(", ")
        )));
    }

    // The body is optional, but a body that is there must be valid
    let req = if body.iter().all(u8::is_ascii_whitespace) {
        RotateTokenRequest::default()
    } else {
        serde_json::from_slice::<RotateTokenRequest>(&body)
            .map_err(|e| ApiError::bad_request(format!("Invalid request body: {}", e)))?
    };
    let token_expires_at = auth::token_expiry(req.ttl_days)?;

    let stored = get_stored(&state, &agent_id)?
        .ok_or_else(|| ApiError::not_found(format!("Agent {} not found", id)))?;
    ensure_may_manage(&caller, &stored)?;

    // Without an admin capability, rotating your own token cannot outlive the token it
    // replaces: an agent given a 90-day token must not turn it into one that never expires
    let token_expires_at = if is_self && !caller.is_admin() {
        earlier_expiry(token_expires_at, stored.token_expires_at.as_deref())
    } else {
        token_expires_at
    };

    let token = generate_token();
    let rotated = state
        .agent_store
        .rotate_token(&agent_id, &hash_token(&token), token_expires_at)
        .map_err(|e| ApiError::internal(format!("Failed to rotate token: {}", e)))?
        .ok_or_else(|| ApiError::not_found(format!("Agent {} not found", id)))?;

    Ok(Json(RotateTokenResponse {
        id: rotated.id,
        token,
        token_expires_at: rotated.token_expires_at,
    }))
}

/// The earlier of a requested token expiry and the current one, where `None` means never
fn earlier_expiry(requested: Option<String>, current: Option<&str>) -> Option<String> {
    let Some(current) = current else {
        return requested;
    };
    let parse = |t: &str| chrono::DateTime::parse_from_rfc3339(t).ok();
    match (requested.as_deref().and_then(parse), parse(current)) {
        (Some(new), Some(cur)) if new < cur => requested,
        _ => Some(current.to_string()),
    }
}

/// Describe the agent whose token signed the request
pub async fn whoami(auth: AuthenticatedAgent) -> Json<WhoAmIResponse> {
    let is_admin = auth.is_admin();
    let capabilities = auth.capabilities();
    let agent = auth.agent;
    Json(WhoAmIResponse {
        id: agent.id,
        name: agent.name,
        capabilities,
        is_admin,
        token_expires_at: agent.token_expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agent_response_serializes() {
        let response = AgentResponse {
            id: "test-id".to_string(),
            name: "Test Agent".to_string(),
            scope_id: "scope-1".to_string(),
            org_id: "org-1".to_string(),
            team_id: "team-1".to_string(),
            status: "active".to_string(),
            capabilities: vec!["read".to_string(), "write".to_string()],
            created_at: "2025-01-01T00:00:00Z".to_string(),
            last_active_at: "2025-01-01T00:00:00Z".to_string(),
            token_expires_at: None,
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("test-id"));
        assert!(json.contains("Test Agent"));
        assert!(json.contains("\"token_expires_at\":null"));
    }

    #[test]
    fn test_create_agent_request_deserializes() {
        let json = r#"{"name": "New Agent"}"#;
        let req: CreateAgentRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.name, "New Agent");
        assert!(req.scope_id.is_none());
        assert!(req.token_ttl_days.is_none());
    }

    #[test]
    fn test_list_agents_response_serializes_empty() {
        let response = ListAgentsResponse { agents: vec![] };
        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("agents"));
        assert!(json.contains("[]"));
    }

    #[test]
    fn test_create_agent_response_serializes() {
        let response = CreateAgentResponse {
            id: "agent-123".to_string(),
            scope_id: "scope-123".to_string(),
            name: "My Agent".to_string(),
            token: "tok_abc123".to_string(),
            token_expires_at: Some("2030-01-01T00:00:00+00:00".to_string()),
        };
        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("agent-123"));
        assert!(json.contains("tok_abc123"));
        assert!(json.contains("2030-01-01"));
    }

    #[test]
    fn test_validate_name() {
        assert_eq!(validate_name("  worker ").unwrap(), "worker");
        assert!(validate_name("   ").is_err());
        assert!(validate_name(&"x".repeat(MAX_NAME_LEN + 1)).is_err());
    }
}

#[cfg(test)]
mod route_tests {
    use crate::test_util::TestApp;
    use axum::http::StatusCode;
    use serde_json::json;

    const ALL: [&str; 8] = crate::auth::CAPABILITIES;

    #[tokio::test]
    async fn test_admins_cannot_grant_capabilities_they_lack() {
        let t = TestApp::new().await;
        let (manager_id, manager) = t
            .create_agent("manager", None, &["read", "manage_agents"])
            .await;

        // A subset of its own capabilities is fine
        let body = json!({"name": "helper", "capabilities": ["read"]});
        let (status, _) = t
            .send_as(Some(&manager), "POST", "/api/v1/agents", Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED);

        // More is not, in any spelling
        for caps in [json!(["read", "manage_org"]), json!(["Audit"]), json!([])] {
            let body = json!({"name": "rogue", "capabilities": caps.clone()});
            let (status, body) = t
                .send_as(Some(&manager), "POST", "/api/v1/agents", Some(body))
                .await;
            // An empty list means the read/write default, and the manager lacks write
            assert_eq!(status, StatusCode::FORBIDDEN, "{} {}", caps, body);
        }

        // Nor can it upgrade itself
        let uri = format!("/api/v1/agents/{}", manager_id);
        let body = json!({"capabilities": ["read", "manage_agents", "manage_org"]});
        let (status, _) = t.send_as(Some(&manager), "PUT", &uri, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_admins_cannot_manage_more_powerful_agents() {
        let t = TestApp::new().await;
        let (_, manager) = t
            .create_agent("manager", None, &["read", "write", "manage_agents"])
            .await;
        let (org_admin_id, _) = t
            .create_agent("org-admin", None, &["read", "manage_org"])
            .await;
        let (peer_id, _) = t.create_agent("peer", None, &["read", "write"]).await;

        let org_admin = format!("/api/v1/agents/{}", org_admin_id);
        for (method, uri, body) in [
            (
                "PUT",
                org_admin.clone(),
                Some(json!({"status": "suspended"})),
            ),
            ("DELETE", org_admin.clone(), None),
            ("POST", format!("{}/token", org_admin), None),
        ] {
            let (status, body) = t.send_as(Some(&manager), method, &uri, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{} {}: {}",
                method,
                uri,
                body
            );
        }

        // An agent within its own powers is fair game
        let peer = format!("/api/v1/agents/{}", peer_id);
        let body = Some(json!({"name": "renamed"}));
        let (status, _) = t.send_as(Some(&manager), "PUT", &peer, body).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = t.send_as(Some(&manager), "DELETE", &peer, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn test_empty_capability_update_is_refused() {
        let t = TestApp::new().await;
        let (id, _) = t.create_agent("worker", None, &["read"]).await;
        let uri = format!("/api/v1/agents/{}", id);
        let (status, _) = t.send("PUT", &uri, Some(json!({"capabilities": []}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, agent) = t.send("GET", &uri, None).await;
        assert_eq!(agent["capabilities"], json!(["read"]));
    }

    #[tokio::test]
    async fn test_token_rotation_revokes_the_old_token() {
        let t = TestApp::new().await;
        let (id, old) = t.create_agent("rotator", None, &["read"]).await;
        let uri = format!("/api/v1/agents/{}/token", id);

        // An agent rotates its own token, here with a lifetime
        let (status, rotated) = t
            .send_as(Some(&old), "POST", &uri, Some(json!({"ttl_days": 30})))
            .await;
        assert_eq!(status, StatusCode::OK, "{}", rotated);
        assert_eq!(rotated["id"], id);
        let new = rotated["token"].as_str().unwrap().to_string();
        assert_ne!(new, old);
        let expires = rotated["token_expires_at"].as_str().unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(expires).is_ok());

        let list = Some(json!({}));
        let (status, _) = t
            .send_as(Some(&old), "POST", "/api/v1/memories/list", list.clone())
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the old token is revoked");
        let (status, me) = t.send_as(Some(&new), "GET", "/api/v1/whoami", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["token_expires_at"], expires);

        // The admin can rotate it too, and without a body the token does not expire
        let (status, by_admin) = t.send("POST", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(by_admin["token_expires_at"].is_null());
        let (status, _) = t
            .send_as(Some(&new), "POST", "/api/v1/memories/list", list)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Bad lifetimes and bodies are refused, and nothing changes
        for body in [
            json!({"ttl_days": 0}),
            json!({"ttl_days": 3651}),
            json!({"ttl": 5}),
        ] {
            let (status, _) = t.send("POST", &uri, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{}", body);
        }
        let token = by_admin["token"].as_str().unwrap();
        let (status, _) = t.send_as(Some(token), "GET", "/api/v1/whoami", None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_only_admins_rotate_other_agents_tokens() {
        let t = TestApp::new().await;
        let (id, _) = t.create_agent("target", None, &["read"]).await;
        let (_, other) = t.create_agent("other", None, &["read", "write"]).await;
        let uri = format!("/api/v1/agents/{}/token", id);
        let (status, _) = t.send_as(Some(&other), "POST", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Unknown agents are 404 for an admin
        let missing = format!("/api/v1/agents/{}/token", uuid::Uuid::new_v4());
        let (status, _) = t.send("POST", &missing, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_created_tokens_can_expire() {
        let t = TestApp::new().await;
        let body = json!({"name": "temp", "capabilities": ["read"], "token_ttl_days": 1});
        let (status, created) = t.send("POST", "/api/v1/agents", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{}", created);
        assert!(created["token_expires_at"].is_string());
        let id = created["id"].as_str().unwrap();
        let token = created["token"].as_str().unwrap();
        let (_, agent) = t.send("GET", &format!("/api/v1/agents/{}", id), None).await;
        assert_eq!(agent["token_expires_at"], created["token_expires_at"]);

        // Out-of-range lifetimes are refused
        let body = json!({"name": "forever", "token_ttl_days": 0});
        let (status, _) = t.send("POST", "/api/v1/agents", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Once the lifetime has passed, the token is refused with 401
        let past = (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
        t.state
            .agent_store
            .set_token_expiry(&aidb_core::AgentId(id.parse().unwrap()), Some(past))
            .unwrap();
        let (status, body) = t.send_as(Some(token), "GET", "/api/v1/whoami", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{}", body);
        assert!(body["error"].as_str().unwrap().contains("expired"));
    }

    #[tokio::test]
    async fn test_full_admin_can_manage_anyone() {
        let t = TestApp::new().await;
        let (_, second) = t.create_agent("second-admin", None, &ALL).await;
        let (id, _) = t
            .create_agent("org-admin", None, &["read", "manage_org"])
            .await;
        let uri = format!("/api/v1/agents/{}", id);
        let (status, _) = t
            .send_as(
                Some(&second),
                "PUT",
                &uri,
                Some(json!({"status": "suspended"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
}
