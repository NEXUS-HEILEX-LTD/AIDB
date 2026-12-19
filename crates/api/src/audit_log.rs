//! Audit trail for the REST API
//!
//! A middleware records, in the audit store that `GET /api/v1/audit` lists:
//! - every successful change: creating, updating or deleting a memory, scope, agent or
//!   policy (and any other mutating `/api/v1` route), with result "allowed";
//! - every denial: any `/api/v1` request answered 401 or 403, with result "denied" and the
//!   server's reason.
//!
//! Reads that succeed are not recorded. Request and response bodies are never stored; only
//! the resource id is taken from a create response (an agent's new token is not recorded).

use std::sync::Arc;

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header::AUTHORIZATION, Method, StatusCode},
    middleware::Next,
    response::Response,
};

use aidb_memory::StoredAuditEntry;

use crate::auth::hash_token;
use crate::state::AppState;

/// Largest response body the middleware reads to find an id or an error message
const MAX_BODY: usize = 1 << 20;

/// What an `/api/v1` request does, for the audit log
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditedAction {
    /// "create", "read", "list", "update", "delete", "query", "promote", ...
    pub action: String,
    /// "memory", "agent", "scope", "policy", "audit", "query", ...
    pub resource_type: String,
    /// The id in the path, if any
    pub resource_id: Option<String>,
}

impl AuditedAction {
    /// Whether a successful request of this kind changes data and must be recorded
    pub fn is_mutation(&self) -> bool {
        !matches!(
            self.action.as_str(),
            "read" | "list" | "query" | "search" | "recall"
        )
    }
}

/// Classify an `/api/v1` request by its method and path
///
/// `POST /api/v1/memories` is a memory create, `PUT /api/v1/agents/<id>` an agent update,
/// `POST /api/v1/memories/list` a list, `POST /api/v1/memories/<id>/promote` a promote.
pub fn classify(method: &Method, path: &str) -> Option<AuditedAction> {
    let rest = path.strip_prefix("/api/v1/")?;
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let collection = *segments.first()?;
    let resource_type = match collection {
        "memories" => "memory",
        "agents" | "whoami" => "agent",
        "scopes" => "scope",
        "policies" => "policy",
        "relations" => "relation",
        other => other,
    }
    .to_string();

    let named = |name: &str| ["list", "search", "recall", "query"].contains(&name);
    // A sub-resource of one item: /memories/:id/relations, /memories/:id/promote, …
    let sub_resource_action = |sub: &str| -> String {
        match (sub, method) {
            ("relations", &Method::POST) => "relate".to_string(),
            ("relations", &Method::DELETE) => "unrelate".to_string(),
            ("ttl", _) => "update".to_string(),
            ("token", &Method::POST) => "rotate_token".to_string(),
            (_, &Method::GET) => "read".to_string(),
            (other, _) => other.to_string(),
        }
    };
    let (resource_id, sub_action) = match segments.get(1) {
        Some(second) if named(second) => (None, Some(second.to_string())),
        Some(id) => (
            Some(id.to_string()),
            segments.get(2).map(|s| sub_resource_action(s)),
        ),
        None => (None, None),
    };

    let action = match (sub_action, method) {
        (Some(sub), _) => sub,
        (None, _) if collection == "query" => "query".to_string(),
        (None, &Method::GET) if resource_id.is_some() || collection == "whoami" => {
            "read".to_string()
        }
        (None, &Method::GET) => "list".to_string(),
        (None, &Method::POST) => "create".to_string(),
        (None, &Method::PUT) | (None, &Method::PATCH) => "update".to_string(),
        (None, &Method::DELETE) => "delete".to_string(),
        (None, other) => other.as_str().to_lowercase(),
    };

    Some(AuditedAction {
        action,
        resource_type,
        resource_id,
    })
}

/// Middleware that records `/api/v1` changes and denials in the audit store
pub async fn record_audit(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let Some(audited) = classify(&method, &path) else {
        return next.run(request).await;
    };
    let token = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    // Identify the caller of a change before it runs: the change may revoke the token that
    // signed it (an agent rotating its own token or deleting itself), and the entry must
    // still name the agent
    let caller = audited
        .is_mutation()
        .then(|| identify(&state, token.as_deref()));

    let response = next.run(request).await;
    let status = response.status();
    let denied = status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN;
    if !denied && !(status.is_success() && audited.is_mutation()) {
        return response;
    }

    // Read the (small, JSON) body for the new resource's id or the denial reason
    let (parts, body) = response.into_parts();
    let bytes = match to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => {
            log_entry(
                &state,
                caller,
                token.as_deref(),
                &audited,
                &method,
                &path,
                denied,
                None,
            );
            return Response::from_parts(parts, Body::empty());
        }
    };
    let json: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
    let detail = json.as_ref().and_then(|body| {
        if denied {
            body.get("error")
                .and_then(|e| e.as_str())
                .map(str::to_string)
        } else {
            None
        }
    });
    let mut audited = audited;
    if audited.resource_id.is_none() && !denied {
        audited.resource_id = json
            .as_ref()
            .and_then(|body| body.get("id"))
            .and_then(|id| id.as_str())
            .map(str::to_string);
    }
    log_entry(
        &state,
        caller,
        token.as_deref(),
        &audited,
        &method,
        &path,
        denied,
        detail,
    );
    Response::from_parts(parts, Body::from(bytes))
}

/// The (id, name) the audit log records for a request's bearer token
fn identify(state: &AppState, token: Option<&str>) -> (String, String) {
    let agent = token.and_then(|token| {
        state
            .agent_store
            .find_by_token_hash(&hash_token(token))
            .ok()
            .flatten()
    });
    match agent {
        Some(agent) => (agent.id, agent.name),
        None if token.is_some() => ("unknown".to_string(), "invalid token".to_string()),
        None => ("anonymous".to_string(), "anonymous".to_string()),
    }
}

/// Write one audit entry; a failure to write is logged, never returned to the client
///
/// `caller` is the identity resolved before the request ran, if it was; otherwise the token
/// is looked up now.
#[allow(clippy::too_many_arguments)]
fn log_entry(
    state: &AppState,
    caller: Option<(String, String)>,
    token: Option<&str>,
    audited: &AuditedAction,
    method: &Method,
    path: &str,
    denied: bool,
    reason: Option<String>,
) {
    let (agent_id, agent_name) = caller.unwrap_or_else(|| identify(state, token));
    let details = match reason {
        Some(reason) => format!("{} {}: {}", method, path, reason),
        None => format!("{} {}", method, path),
    };
    let entry = StoredAuditEntry::new(
        agent_id,
        agent_name,
        audited.action.clone(),
        audited.resource_type.clone(),
        audited.resource_id.clone().unwrap_or_default(),
        if denied { "denied" } else { "allowed" }.to_string(),
        Some(details),
    );
    if let Err(e) = state.audit_store.log(&entry) {
        tracing::warn!("Failed to write audit entry: {}", e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{send, TestApp};
    use serde_json::{json, Value};

    fn action(method: Method, path: &str) -> (String, String, Option<String>) {
        let a = classify(&method, path).unwrap();
        (a.action, a.resource_type, a.resource_id)
    }

    #[test]
    fn test_classify_routes() {
        let id = Some("abc".to_string());
        let s = |v: &str| v.to_string();
        assert_eq!(
            action(Method::POST, "/api/v1/memories"),
            (s("create"), s("memory"), None)
        );
        assert_eq!(
            action(Method::POST, "/api/v1/memories/list"),
            (s("list"), s("memory"), None)
        );
        assert_eq!(
            action(Method::GET, "/api/v1/memories/abc"),
            (s("read"), s("memory"), id.clone())
        );
        assert_eq!(
            action(Method::PUT, "/api/v1/policies/abc"),
            (s("update"), s("policy"), id.clone())
        );
        assert_eq!(
            action(Method::DELETE, "/api/v1/scopes/abc"),
            (s("delete"), s("scope"), id.clone())
        );
        assert_eq!(
            action(Method::POST, "/api/v1/memories/abc/promote"),
            (s("promote"), s("memory"), id)
        );
        assert_eq!(
            action(Method::POST, "/api/v1/query"),
            (s("query"), s("query"), None)
        );
        let id = Some("abc".to_string());
        assert_eq!(
            action(Method::POST, "/api/v1/memories/abc/relations"),
            (s("relate"), s("memory"), id.clone())
        );
        assert_eq!(
            action(Method::GET, "/api/v1/memories/abc/relations"),
            (s("read"), s("memory"), id.clone())
        );
        assert_eq!(
            action(Method::DELETE, "/api/v1/memories/abc/relations/def"),
            (s("unrelate"), s("memory"), id.clone())
        );
        assert_eq!(
            action(Method::PUT, "/api/v1/memories/abc/ttl"),
            (s("update"), s("memory"), id.clone())
        );
        assert_eq!(
            action(Method::POST, "/api/v1/agents/abc/token"),
            (s("rotate_token"), s("agent"), id)
        );
        assert!(!classify(&Method::POST, "/api/v1/memories/recall")
            .unwrap()
            .is_mutation());
        assert!(classify(&Method::GET, "/api/health").is_none());
        assert!(!classify(&Method::POST, "/api/v1/query")
            .unwrap()
            .is_mutation());
        assert!(classify(&Method::POST, "/api/v1/agents")
            .unwrap()
            .is_mutation());
    }

    async fn audit_entries(t: &TestApp) -> Vec<Value> {
        let (status, body) = t.send("GET", "/api/v1/audit?per_page=100", None).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        body["entries"].as_array().unwrap().clone()
    }

    /// The allowed entry for an action on a resource type
    fn find<'a>(entries: &'a [Value], action: &str, resource: &str) -> Option<&'a Value> {
        entries.iter().find(|e| {
            e["action"] == action && e["resource_type"] == resource && e["result"] == "allowed"
        })
    }

    #[tokio::test]
    async fn test_changes_and_denials_are_audited() {
        let t = TestApp::new().await;

        // Agent, scope, policy and memory changes
        let (agent_id, token) = t.create_agent("worker", None, &["read", "write"]).await;
        let scope = json!({"name": "org", "scope_type": "org", "parent_id": "global"});
        let (_, scope) = t.send("POST", "/api/v1/scopes", Some(scope)).await;
        let policy = json!({"name": "p", "effect": "deny", "conditions": [
            {"condition_type": "action", "value": "delete"}]});
        let (_, policy) = t.send("POST", "/api/v1/policies", Some(policy)).await;
        let memory = json!({"scope_id": "global", "content": "audited"});
        let (_, memory) = t.send("POST", "/api/v1/memories", Some(memory)).await;
        let memory_uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());
        t.send("PUT", &memory_uri, Some(json!({"content": "changed"})))
            .await;
        let policy_uri = format!("/api/v1/policies/{}", policy["id"].as_str().unwrap());
        t.send("DELETE", &policy_uri, None).await;
        let (status, _) = t.send("DELETE", &memory_uri, None).await;
        assert_eq!(status, StatusCode::OK);

        // Denials: no token, and a plain agent on an admin route and on Global
        send(&t.app, "POST", "/api/v1/memories/list", Some(json!({}))).await;
        t.send_as(Some(&token), "GET", "/api/v1/agents", None).await;
        let graffiti = json!({"scope_id": "global", "content": "graffiti"});
        t.send_as(Some(&token), "POST", "/api/v1/memories", Some(graffiti))
            .await;

        // Reads are not recorded
        t.send("POST", "/api/v1/memories/list", Some(json!({})))
            .await;

        let entries = audit_entries(&t).await;
        let created_agent = find(&entries, "create", "agent").unwrap();
        assert_eq!(created_agent["resource_id"], agent_id);
        assert_eq!(created_agent["agent_name"], "admin");
        assert_eq!(created_agent["result"], "allowed");
        // The new agent's token is not recorded anywhere
        assert!(!serde_json::to_string(&entries).unwrap().contains(&token));
        assert_eq!(
            find(&entries, "create", "scope").unwrap()["resource_id"],
            scope["id"]
        );
        assert!(find(&entries, "create", "policy").is_some());
        assert!(find(&entries, "delete", "policy").is_some());
        assert_eq!(
            find(&entries, "create", "memory").unwrap()["resource_id"],
            memory["id"]
        );
        assert!(find(&entries, "update", "memory").is_some());
        assert!(find(&entries, "delete", "memory").is_some());

        let denials: Vec<&Value> = entries.iter().filter(|e| e["result"] == "denied").collect();
        assert_eq!(denials.len(), 3, "{:#?}", denials);
        assert!(denials
            .iter()
            .any(|e| e["agent_id"] == "anonymous" && e["action"] == "list"));
        assert!(denials
            .iter()
            .any(|e| e["agent_name"] == "worker" && e["resource_type"] == "agent"));
        let global_write = denials
            .iter()
            .find(|e| e["action"] == "create" && e["resource_type"] == "memory")
            .unwrap();
        assert!(global_write["details"].as_str().unwrap().contains("global"));
        // The admin's successful list was not recorded
        assert!(find(&entries, "list", "memory").is_none());
    }

    #[tokio::test]
    async fn test_token_rotation_is_audited_under_the_caller() {
        let t = TestApp::new().await;
        let (agent_id, token) = t.create_agent("rotator", None, &["read"]).await;
        let uri = format!("/api/v1/agents/{}/token", agent_id);

        // The rotation revokes the token that signed it; the entry still names the agent
        let (status, rotated) = t.send_as(Some(&token), "POST", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        // A denied rotation is recorded too
        let (_, other) = t.create_agent("other", None, &["read"]).await;
        let (status, _) = t.send_as(Some(&other), "POST", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let entries = audit_entries(&t).await;
        let rotation = find(&entries, "rotate_token", "agent").unwrap();
        assert_eq!(rotation["agent_id"], agent_id);
        assert_eq!(rotation["agent_name"], "rotator");
        assert_eq!(rotation["resource_id"], agent_id);
        assert!(entries.iter().any(|e| e["action"] == "rotate_token"
            && e["result"] == "denied"
            && e["agent_name"] == "other"));
        // Neither token is written to the log
        let log = serde_json::to_string(&entries).unwrap();
        assert!(!log.contains(&token));
        assert!(!log.contains(rotated["token"].as_str().unwrap()));
    }
}
