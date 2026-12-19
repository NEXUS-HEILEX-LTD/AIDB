//! Policy management API handlers

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use aidb_memory::{StoredCondition, StoredPolicy};

use crate::enforce::{normalize_conditions, normalize_effect};
use crate::error::ApiError;
use crate::middleware::AdminAgent;
use crate::state::AppState;

// ============ Request/Response Types ============

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PolicyCondition {
    pub condition_type: String,
    pub value: String,
}

impl From<StoredCondition> for PolicyCondition {
    fn from(stored: StoredCondition) -> Self {
        Self {
            condition_type: stored.condition_type,
            value: stored.value,
        }
    }
}

impl From<PolicyCondition> for StoredCondition {
    fn from(cond: PolicyCondition) -> Self {
        Self {
            condition_type: cond.condition_type,
            value: cond.value,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PolicyResponse {
    pub id: String,
    pub name: String,
    pub description: String,
    pub effect: String,
    pub conditions: Vec<PolicyCondition>,
    pub priority: i32,
    pub enabled: bool,
    pub created_at: String,
}

impl From<StoredPolicy> for PolicyResponse {
    fn from(stored: StoredPolicy) -> Self {
        Self {
            id: stored.id,
            name: stored.name,
            description: stored.description,
            effect: stored.effect,
            conditions: stored.conditions.into_iter().map(Into::into).collect(),
            priority: stored.priority,
            enabled: stored.enabled,
            created_at: stored.created_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ListPoliciesResponse {
    pub policies: Vec<PolicyResponse>,
}

#[derive(Debug, Deserialize)]
pub struct CreatePolicyRequest {
    pub name: String,
    pub description: Option<String>,
    pub effect: String,
    pub conditions: Vec<PolicyCondition>,
    pub priority: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePolicyRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub effect: Option<String>,
    pub conditions: Option<Vec<PolicyCondition>>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
}

// ============ Handlers ============

/// List all policies
pub async fn list_policies(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
) -> Result<Json<ListPoliciesResponse>, ApiError> {
    let policies = state
        .policy_store
        .list()
        .map_err(|e| ApiError::internal(format!("Failed to list policies: {}", e)))?;

    let policies: Vec<PolicyResponse> = policies.into_iter().map(Into::into).collect();
    Ok(Json(ListPoliciesResponse { policies }))
}

/// Get a single policy by ID
pub async fn get_policy(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Path(id): Path<String>,
) -> Result<Json<PolicyResponse>, ApiError> {
    let stored = state
        .policy_store
        .get(&id)
        .map_err(|e| ApiError::internal(format!("Failed to get policy: {}", e)))?
        .ok_or_else(|| ApiError::not_found(format!("Policy {} not found", id)))?;

    Ok(Json(stored.into()))
}

/// Create a new policy
pub async fn create_policy(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Json(req): Json<CreatePolicyRequest>,
) -> Result<(StatusCode, Json<PolicyResponse>), ApiError> {
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("A policy needs a name"));
    }
    let effect = normalize_effect(&req.effect)?;
    let stored_conditions =
        normalize_conditions(req.conditions.into_iter().map(Into::into).collect())?;

    let policy = StoredPolicy::new(
        req.name,
        req.description.unwrap_or_default(),
        effect,
        stored_conditions,
        req.priority.unwrap_or(0),
    );

    state
        .policy_store
        .store(&policy)
        .map_err(|e| ApiError::internal(format!("Failed to store policy: {}", e)))?;

    Ok((StatusCode::CREATED, Json(policy.into())))
}

/// Update a policy
pub async fn update_policy(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Path(id): Path<String>,
    Json(req): Json<UpdatePolicyRequest>,
) -> Result<Json<PolicyResponse>, ApiError> {
    let mut stored = state
        .policy_store
        .get(&id)
        .map_err(|e| ApiError::internal(format!("Failed to get policy: {}", e)))?
        .ok_or_else(|| ApiError::not_found(format!("Policy {} not found", id)))?;

    // Validate before changing anything
    let effect = req.effect.as_deref().map(normalize_effect).transpose()?;
    let conditions = req
        .conditions
        .map(|c| normalize_conditions(c.into_iter().map(Into::into).collect()))
        .transpose()?;
    if req.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        return Err(ApiError::bad_request("A policy needs a name"));
    }

    // Apply updates
    if let Some(name) = req.name {
        stored.name = name;
    }
    if let Some(description) = req.description {
        stored.description = description;
    }
    if let Some(effect) = effect {
        stored.effect = effect;
    }
    if let Some(conditions) = conditions {
        stored.conditions = conditions;
    }
    if let Some(priority) = req.priority {
        stored.priority = priority;
    }
    if let Some(enabled) = req.enabled {
        stored.enabled = enabled;
    }

    // Update timestamp
    stored.updated_at = chrono::Utc::now().to_rfc3339();

    // Save updates
    state
        .policy_store
        .update(&stored)
        .map_err(|e| ApiError::internal(format!("Failed to update policy: {}", e)))?;

    Ok(Json(stored.into()))
}

/// Delete a policy
pub async fn delete_policy(
    State(state): State<Arc<AppState>>,
    _caller: AdminAgent,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // Delete is idempotent - don't error if not found
    let _ = state.policy_store.delete(&id);

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestApp;
    use serde_json::{json, Value};

    async fn create_policy(t: &TestApp, policy: Value) -> (StatusCode, Value) {
        t.send("POST", "/api/v1/policies", Some(policy)).await
    }

    /// Create a memory as `token` in `scope`, returning the status and memory
    async fn remember(t: &TestApp, token: &str, scope: &str, content: &str) -> (StatusCode, Value) {
        let body = json!({"scope_id": scope, "content": content});
        t.send_as(Some(token), "POST", "/api/v1/memories", Some(body))
            .await
    }

    async fn whoami(t: &TestApp, token: &str) -> Value {
        t.send_as(Some(token), "GET", "/api/v1/whoami", None)
            .await
            .1
    }

    async fn scope_of(t: &TestApp, agent_id: &str) -> String {
        let (_, agent) = t
            .send("GET", &format!("/api/v1/agents/{}", agent_id), None)
            .await;
        agent["scope_id"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn test_policies_are_validated() {
        let t = TestApp::new().await;
        for bad in [
            json!({"name": "p", "effect": "maybe", "conditions": []}),
            json!({"name": "p", "effect": "deny", "conditions": [{"condition_type": "colour", "value": "red"}]}),
            json!({"name": "p", "effect": "deny", "conditions": [{"condition_type": "action", "value": "fly"}]}),
            json!({"name": "p", "effect": "deny", "conditions": [{"condition_type": "agent", "value": "bob"}]}),
            json!({"name": " ", "effect": "deny", "conditions": []}),
        ] {
            let (status, body) = create_policy(&t, bad.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{} -> {}", bad, body);
        }

        let good = json!({"name": "p", "effect": "Deny", "conditions": [
            {"condition_type": "Action", "value": "Delete, update"},
            {"condition_type": "scope", "value": aidb_core::ScopeId::global()}
        ]});
        let (status, policy) = create_policy(&t, good).await;
        assert_eq!(status, StatusCode::CREATED, "{}", policy);
        assert_eq!(policy["effect"], "deny");
        assert_eq!(policy["conditions"][0]["condition_type"], "action");
        assert_eq!(policy["conditions"][0]["value"], "delete,update");
        assert_eq!(policy["conditions"][1]["value"], "global");

        let uri = format!("/api/v1/policies/{}", policy["id"].as_str().unwrap());
        let (status, _) = t
            .send("PUT", &uri, Some(json!({"effect": "perhaps"})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, unchanged) = t.send("GET", &uri, None).await;
        assert_eq!(unchanged["effect"], "deny");
    }

    #[tokio::test]
    async fn test_deny_policy_blocks_until_disabled() {
        let t = TestApp::new().await;
        let (alice_id, alice) = t.create_agent("alice", None, &["read", "write"]).await;
        let scope = scope_of(&t, &alice_id).await;
        let (status, memory) = remember(&t, &alice, &scope, "draft").await;
        assert_eq!(status, StatusCode::OK);
        let uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());

        let policy = json!({"name": "keep-agent-memories", "effect": "deny", "conditions": [
            {"condition_type": "action", "value": "delete"},
            {"condition_type": "scope_type", "value": "agent"}
        ]});
        let (_, policy) = create_policy(&t, policy).await;
        let (status, body) = t.send_as(Some(&alice), "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", body);
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("keep-agent-memories"));
        // Reading is not affected
        let (status, _) = t.send_as(Some(&alice), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);

        // Disabled policies are not enforced
        let policy_uri = format!("/api/v1/policies/{}", policy["id"].as_str().unwrap());
        let (status, _) = t
            .send("PUT", &policy_uri, Some(json!({"enabled": false})))
            .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = t.send_as(Some(&alice), "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn test_deny_read_policy_hides_memories_from_one_agent() {
        let t = TestApp::new().await;
        let (_, alice) = t.create_agent("alice", None, &["read"]).await;
        let (_, bob) = t.create_agent("bob", None, &["read"]).await;
        let (status, memory) = remember(&t, &t.admin, "global", "shared fact").await;
        assert_eq!(status, StatusCode::OK);
        let uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());

        let alice_id = whoami(&t, &alice).await["id"].clone();
        let policy = json!({"name": "alice-no-global", "effect": "deny", "conditions": [
            {"condition_type": "agent", "value": alice_id},
            {"condition_type": "scope", "value": "global"},
            {"condition_type": "action", "value": "read"}
        ]});
        let (status, _) = create_policy(&t, policy).await;
        assert_eq!(status, StatusCode::CREATED);

        let list = Some(json!({}));
        let (status, _) = t.send_as(Some(&alice), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (_, listed) = t
            .send_as(Some(&alice), "POST", "/api/v1/memories/list", list.clone())
            .await;
        assert_eq!(listed["total"], 0);
        let query = Some(json!({"query": "SELECT * FROM memories"}));
        let (status, results) = t
            .send_as(Some(&alice), "POST", "/api/v1/query", query.clone())
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(results["count"], 0);

        // Bob is not named by the policy
        let (status, _) = t.send_as(Some(&bob), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let (_, listed) = t
            .send_as(Some(&bob), "POST", "/api/v1/memories/list", list)
            .await;
        assert_eq!(listed["total"], 1);
    }

    #[tokio::test]
    async fn test_allow_policies_never_widen_the_default_rules() {
        let t = TestApp::new().await;
        let (_, alice) = t.create_agent("alice", None, &["read", "write"]).await;
        let allow_all = json!({"name": "allow-everything", "effect": "allow", "conditions": [],
                               "priority": 100});
        let (status, _) = create_policy(&t, allow_all).await;
        assert_eq!(status, StatusCode::CREATED);

        // Global still needs an admin capability
        let (status, _) = remember(&t, &alice, "global", "graffiti").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_allow_policy_is_an_exception_to_a_lower_deny() {
        let t = TestApp::new().await;
        let (alice_id, alice) = t.create_agent("alice", None, &["read", "write"]).await;
        let (bob_id, bob) = t.create_agent("bob", None, &["read", "write"]).await;
        let deny = json!({"name": "no-private-writes", "effect": "deny", "priority": 0,
            "conditions": [{"condition_type": "action", "value": "write"},
                           {"condition_type": "scope_type", "value": "agent"}]});
        let allow = json!({"name": "alice-may-write", "effect": "allow", "priority": 10,
            "conditions": [{"condition_type": "agent", "value": alice_id}]});
        create_policy(&t, deny).await;
        create_policy(&t, allow).await;

        let alice_scope = scope_of(&t, &alice_id).await;
        let bob_scope = scope_of(&t, &bob_id).await;
        let (status, _) = remember(&t, &alice, &alice_scope, "allowed").await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = remember(&t, &bob, &bob_scope, "denied").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", body);
    }

    #[test]
    fn test_policy_response_serializes() {
        let response = PolicyResponse {
            id: "policy-1".to_string(),
            name: "Allow reads".to_string(),
            description: "Allow all read operations".to_string(),
            effect: "allow".to_string(),
            conditions: vec![PolicyCondition {
                condition_type: "action".to_string(),
                value: "read".to_string(),
            }],
            priority: 10,
            enabled: true,
            created_at: "2025-01-01T00:00:00Z".to_string(),
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("Allow reads"));
    }

    #[test]
    fn test_create_policy_request_deserializes() {
        let json = r#"{
            "name": "Test Policy",
            "effect": "allow",
            "conditions": [{"condition_type": "action", "value": "read"}]
        }"#;
        let req: CreatePolicyRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.name, "Test Policy");
        assert_eq!(req.effect, "allow");
        assert_eq!(req.conditions.len(), 1);
    }

    #[test]
    fn test_list_policies_response_serializes() {
        let response = ListPoliciesResponse { policies: vec![] };
        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("policies"));
    }
}
