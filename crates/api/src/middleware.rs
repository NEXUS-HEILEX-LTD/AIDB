//! Authentication middleware for API routes
//!
//! Validates Bearer tokens in the Authorization header and extracts
//! the authenticated agent for use in request handlers.

use axum::{
    async_trait,
    extract::FromRequestParts,
    http::{header::AUTHORIZATION, request::Parts, StatusCode},
};
use std::sync::Arc;
use uuid::Uuid;

use aidb_core::{AgentId, Capability, CapabilityToken, OrgId, ScopeChain, ScopeId, TeamId};
use aidb_memory::StoredAgent;

use crate::auth::{self, hash_token};
use crate::state::AppState;

/// Authenticated agent extracted from a valid Bearer token
#[derive(Debug, Clone)]
pub struct AuthenticatedAgent {
    pub agent: StoredAgent,
    /// The agent's scopes, resolved from the scope store when the request arrived: its
    /// private scope, the team and org scopes above it, and Global
    pub scope_chain: ScopeChain,
}

impl AuthenticatedAgent {
    /// Wrap a stored agent and its resolved scope chain
    pub fn new(agent: StoredAgent, scope_chain: ScopeChain) -> Self {
        Self { agent, scope_chain }
    }

    /// Get the agent ID
    pub fn id(&self) -> &str {
        &self.agent.id
    }

    /// Get the agent name
    pub fn name(&self) -> &str {
        &self.agent.name
    }

    /// The capabilities the agent holds (see [`auth::effective_capabilities`])
    pub fn capabilities(&self) -> Vec<String> {
        auth::effective_capabilities(&self.agent)
    }

    /// Check if agent has a specific capability
    pub fn has_capability(&self, cap: &str) -> bool {
        self.capabilities().iter().any(|c| c == cap)
    }

    /// Whether the agent holds every capability in `wanted`
    ///
    /// The rule behind delegation: an agent may only grant capabilities it holds, and only
    /// manage agents whose capabilities it holds.
    pub fn holds_all(&self, wanted: &[String]) -> bool {
        auth::missing_capabilities(&self.capabilities(), wanted).is_empty()
    }

    /// Whether the agent holds an admin capability (manage_agents, manage_team or manage_org)
    pub fn is_admin(&self) -> bool {
        auth::is_admin(&self.capabilities())
    }

    /// Create a CapabilityToken for this authenticated agent
    ///
    /// The token carries the agent's capabilities and its resolved scope chain, so the memory
    /// layer lets it read its own scopes and their ancestors and write its own scopes. It
    /// expires when the agent's token does (or in 24 hours, for tokens without an expiry):
    /// it only lives for one request.
    pub fn to_capability_token(&self) -> CapabilityToken {
        let agent_id = self
            .agent
            .id
            .parse::<Uuid>()
            .map(AgentId::from_uuid)
            .unwrap_or_else(|_| AgentId(Uuid::nil()));
        let org_id = OrgId(self.scope_chain.org_scope.map_or(Uuid::nil(), |s| s.0));
        let team_id = TeamId(self.scope_chain.team_scope.map_or(Uuid::nil(), |s| s.0));

        // Map capability names to typed capabilities
        let capabilities: Vec<Capability> = self
            .capabilities()
            .iter()
            .filter_map(|c| match c.as_str() {
                "read" => Some(Capability::Read),
                "write" => Some(Capability::Write),
                "promote" => Some(Capability::Promote),
                "delete" => Some(Capability::Delete),
                "manage_agents" => Some(Capability::ManageAgents),
                "manage_team" => Some(Capability::ManageTeam),
                "manage_org" => Some(Capability::ManageOrg),
                "audit" => Some(Capability::Audit),
                _ => None,
            })
            .collect();

        let one_request = chrono::Utc::now() + chrono::Duration::hours(24);
        let expires_at = match &self.agent.token_expires_at {
            Some(ts) => chrono::DateTime::parse_from_rfc3339(ts)
                .map(|t| t.with_timezone(&chrono::Utc).min(one_request))
                // Unparseable: already expired (the extractor refuses such tokens anyway)
                .unwrap_or_else(|_| chrono::Utc::now() - chrono::Duration::seconds(1)),
            None => one_request,
        };

        CapabilityToken {
            agent_id,
            org_id,
            team_id,
            scope_chain: self.scope_chain.clone(),
            capabilities,
            expires_at,
        }
    }
}

/// Resolve an agent's scope chain from the scope store
///
/// The store is the source of truth: the private scope's team and org ancestors fill the
/// chain. If the chain cannot be resolved, the agent keeps only its private scope and Global.
pub(crate) fn resolve_scope_chain(state: &AppState, agent: &StoredAgent) -> ScopeChain {
    match agent.private_scope_id.parse::<Uuid>().map(ScopeId) {
        Ok(private) => state
            .scope_store
            .resolve_chain(private)
            .unwrap_or_else(|_| ScopeChain::new(Some(private), None, None)),
        Err(_) => ScopeChain::new(None, None, None),
    }
}

/// Error returned when authentication fails
#[derive(Debug)]
pub enum AuthError {
    /// No Authorization header present
    MissingHeader,
    /// Authorization header is not in Bearer format
    InvalidFormat,
    /// Token is invalid or agent not found
    InvalidToken,
    /// The token's lifetime has passed: rotate it, or ask an admin to
    TokenExpired,
    /// Agent is not active
    AgentInactive,
    /// The agent is signed in but lacks a capability the route needs
    Forbidden(String),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::MissingHeader => write!(f, "Missing Authorization header"),
            AuthError::InvalidFormat => write!(
                f,
                "Invalid Authorization header format, expected 'Bearer <token>'"
            ),
            AuthError::InvalidToken => write!(f, "Invalid or expired token"),
            AuthError::TokenExpired => write!(f, "Token expired: ask an admin for a new one"),
            AuthError::AgentInactive => write!(f, "Agent is not active"),
            AuthError::Forbidden(reason) => write!(f, "{}", reason),
        }
    }
}

impl AuthError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            AuthError::MissingHeader
            | AuthError::InvalidFormat
            | AuthError::InvalidToken
            | AuthError::TokenExpired => StatusCode::UNAUTHORIZED,
            AuthError::AgentInactive | AuthError::Forbidden(_) => StatusCode::FORBIDDEN,
        }
    }
}

impl axum::response::IntoResponse for AuthError {
    fn into_response(self) -> axum::response::Response {
        let code = match self.status_code() {
            StatusCode::FORBIDDEN => "FORBIDDEN",
            _ => "UNAUTHORIZED",
        };
        let body = serde_json::json!({
            "error": self.to_string(),
            "code": code
        });
        (self.status_code(), axum::Json(body)).into_response()
    }
}

#[async_trait]
impl FromRequestParts<Arc<AppState>> for AuthenticatedAgent {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        // Extract Authorization header
        let auth_header = parts
            .headers
            .get(AUTHORIZATION)
            .ok_or(AuthError::MissingHeader)?
            .to_str()
            .map_err(|_| AuthError::InvalidFormat)?;

        // Parse Bearer token
        let token = auth_header
            .strip_prefix("Bearer ")
            .ok_or(AuthError::InvalidFormat)?;

        if token.is_empty() {
            return Err(AuthError::InvalidFormat);
        }

        // Hash the token and look up the agent (an index lookup)
        let token_hash = hash_token(token);
        let agent = state
            .agent_store
            .find_by_token_hash(&token_hash)
            .map_err(|_| AuthError::InvalidToken)?
            .ok_or(AuthError::InvalidToken)?;

        // An expired token is refused like an unknown one (401), before the status check
        if agent.token_expired() {
            return Err(AuthError::TokenExpired);
        }

        // Check if agent is active
        if agent.status != "active" {
            return Err(AuthError::AgentInactive);
        }

        let scope_chain = resolve_scope_chain(state, &agent);
        Ok(AuthenticatedAgent { agent, scope_chain })
    }
}

/// An authenticated agent with an admin capability
///
/// Guards the agent, policy and scope management routes.
#[derive(Debug, Clone)]
pub struct AdminAgent(pub AuthenticatedAgent);

#[async_trait]
impl FromRequestParts<Arc<AppState>> for AdminAgent {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let agent = AuthenticatedAgent::from_request_parts(parts, state).await?;
        if !agent.is_admin() {
            return Err(AuthError::Forbidden(format!(
                "This route needs an admin capability ({})",
                auth::ADMIN_CAPABILITIES.join(", ")
            )));
        }
        Ok(AdminAgent(agent))
    }
}

/// An authenticated agent allowed to read the audit log: an admin, or an agent with `audit`
#[derive(Debug, Clone)]
pub struct AuditReader(pub AuthenticatedAgent);

#[async_trait]
impl FromRequestParts<Arc<AppState>> for AuditReader {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let agent = AuthenticatedAgent::from_request_parts(parts, state).await?;
        if !agent.is_admin() && !agent.has_capability("audit") {
            return Err(AuthError::Forbidden(
                "Reading the audit log needs the audit capability or an admin capability"
                    .to_string(),
            ));
        }
        Ok(AuditReader(agent))
    }
}

/// Optional authentication - returns None if no auth header present
#[derive(Debug, Clone)]
pub struct OptionalAuth(pub Option<AuthenticatedAgent>);

#[async_trait]
impl FromRequestParts<Arc<AppState>> for OptionalAuth {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        // If no auth header, return None (optional auth allows anonymous)
        if parts.headers.get(AUTHORIZATION).is_none() {
            return Ok(OptionalAuth(None));
        }

        // If header present, it must be valid
        match AuthenticatedAgent::from_request_parts(parts, state).await {
            Ok(agent) => Ok(OptionalAuth(Some(agent))),
            Err(AuthError::MissingHeader) => Ok(OptionalAuth(None)),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_token_produces_consistent_hash() {
        let token = "my_secret_token_123";
        let hash1 = hash_token(token);
        let hash2 = hash_token(token);
        assert_eq!(hash1, hash2, "Same token should produce same hash");
    }

    #[test]
    fn test_hash_token_produces_different_hashes_for_different_tokens() {
        let hash1 = hash_token("token1");
        let hash2 = hash_token("token2");
        assert_ne!(
            hash1, hash2,
            "Different tokens should produce different hashes"
        );
    }

    #[test]
    fn test_hash_token_is_sha256_hex() {
        let hash = hash_token("test");
        // SHA-256 produces 64 hex characters
        assert_eq!(hash.len(), 64);
        // All characters should be lowercase hex
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn test_auth_error_status_codes() {
        assert_eq!(
            AuthError::MissingHeader.status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AuthError::InvalidFormat.status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AuthError::InvalidToken.status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AuthError::TokenExpired.status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AuthError::AgentInactive.status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AuthError::Forbidden("no".to_string()).status_code(),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn test_authenticated_agent_has_capability() {
        let agent = StoredAgent {
            id: "agent-1".to_string(),
            name: "Test Agent".to_string(),
            org_id: "org-1".to_string(),
            team_id: "team-1".to_string(),
            private_scope_id: "scope-1".to_string(),
            status: "active".to_string(),
            capabilities: vec!["read".to_string(), "write".to_string()],
            token_hash: "hash".to_string(),
            created_at: "2025-01-01T00:00:00Z".to_string(),
            last_active_at: "2025-01-01T00:00:00Z".to_string(),
            token_expires_at: None,
        };

        let auth = AuthenticatedAgent::new(agent, ScopeChain::new(None, None, None));

        assert!(auth.has_capability("read"));
        assert!(auth.has_capability("write"));
        assert!(!auth.has_capability("delete"));
    }

    #[test]
    fn test_to_capability_token_with_valid_uuids() {
        let agent_uuid = Uuid::new_v4();
        let org_uuid = Uuid::new_v4();
        let team_uuid = Uuid::new_v4();
        let scope_uuid = Uuid::new_v4();

        let agent = StoredAgent {
            id: agent_uuid.to_string(),
            name: "Test Agent".to_string(),
            org_id: org_uuid.to_string(),
            team_id: team_uuid.to_string(),
            private_scope_id: scope_uuid.to_string(),
            status: "active".to_string(),
            capabilities: vec![
                "read".to_string(),
                "write".to_string(),
                "delete".to_string(),
            ],
            token_hash: "hash".to_string(),
            created_at: "2025-01-01T00:00:00Z".to_string(),
            last_active_at: "2025-01-01T00:00:00Z".to_string(),
            token_expires_at: None,
        };

        let chain = ScopeChain::new(
            Some(ScopeId(scope_uuid)),
            Some(ScopeId(team_uuid)),
            Some(ScopeId(org_uuid)),
        );
        let auth = AuthenticatedAgent::new(agent, chain);
        let token = auth.to_capability_token();

        // Verify IDs are parsed correctly, and the team and org come from the scope chain
        assert_eq!(token.agent_id.0, agent_uuid);
        assert_eq!(token.org_id.0, org_uuid);
        assert_eq!(token.team_id.0, team_uuid);
        assert_eq!(token.scope_chain.agent_scope, Some(ScopeId(scope_uuid)));
        assert!(token.can_write(ScopeId(team_uuid)));
        assert!(!token.can_write(ScopeId::global()));

        // Verify capabilities are mapped correctly
        assert!(token.has_capability(Capability::Read));
        assert!(token.has_capability(Capability::Write));
        assert!(token.has_capability(Capability::Delete));
        assert!(!token.has_capability(Capability::Promote));

        // Token should not be expired
        assert!(!token.is_expired());
    }

    #[test]
    fn test_to_capability_token_defaults_to_read_write() {
        let agent = StoredAgent {
            id: Uuid::new_v4().to_string(),
            name: "Test Agent".to_string(),
            org_id: Uuid::new_v4().to_string(),
            team_id: Uuid::new_v4().to_string(),
            private_scope_id: Uuid::new_v4().to_string(),
            status: "active".to_string(),
            capabilities: vec![], // Empty capabilities
            token_hash: "hash".to_string(),
            created_at: "2025-01-01T00:00:00Z".to_string(),
            last_active_at: "2025-01-01T00:00:00Z".to_string(),
            token_expires_at: None,
        };

        let auth = AuthenticatedAgent::new(agent, ScopeChain::new(None, None, None));
        let token = auth.to_capability_token();

        // Should default to read/write when no capabilities specified
        assert!(token.has_capability(Capability::Read));
        assert!(token.has_capability(Capability::Write));
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    use crate::router::{create_router_with_options, parse_cors_origins, RouterOptions};
    use crate::test_util::{send, TestApp};
    use aidb_core::ScopeId;
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::json;
    use tempfile::TempDir;
    use tower::ServiceExt;

    #[tokio::test]
    async fn test_v1_routes_need_a_valid_token() {
        let t = TestApp::new().await;
        let list = Some(json!({}));

        let (status, body) = send(&t.app, "POST", "/api/v1/memories/list", list.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{}", body);
        assert_eq!(body["code"], "UNAUTHORIZED");

        let (status, _) = t
            .send_as(
                Some("tok_not_issued"),
                "POST",
                "/api/v1/memories/list",
                list,
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        for uri in ["/api/v1/agents", "/api/v1/scopes", "/api/v1/audit"] {
            let (status, _) = send(&t.app, "GET", uri, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{}", uri);
        }
        let (status, _) = send(&t.app, "GET", "/api/v1/memories/{}", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn test_health_ready_and_metrics_stay_open() {
        let t = TestApp::new().await;
        for uri in [
            "/api/health",
            "/api/ready",
            "/api/metrics",
            "/health",
            "/ready",
            "/metrics",
        ] {
            let (status, _) = send(&t.app, "GET", uri, None).await;
            assert_eq!(status, StatusCode::OK, "{}", uri);
        }
    }

    #[tokio::test]
    async fn test_agent_token_reaches_memories_but_not_admin_routes() {
        let t = TestApp::new().await;
        let (_, token) = t.create_agent("worker", None, &["read", "write"]).await;

        // Admin stores a global memory; the agent can list and read it
        let memory = json!({"scope_id": "global", "content": "shared fact"});
        let (status, memory) = t.send("POST", "/api/v1/memories", Some(memory)).await;
        assert_eq!(status, StatusCode::OK, "{}", memory);
        let uri = format!("/api/v1/memories/{}", memory["id"].as_str().unwrap());
        let (status, _) = t.send_as(Some(&token), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, list) = t
            .send_as(
                Some(&token),
                "POST",
                "/api/v1/memories/list",
                Some(json!({})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["total"], 1);

        // Management routes need an admin capability
        for (method, uri, body) in [
            ("GET", "/api/v1/agents", None),
            ("POST", "/api/v1/agents", Some(json!({"name": "sneaky"}))),
            ("GET", "/api/v1/policies", None),
            ("GET", "/api/v1/scopes", None),
            (
                "POST",
                "/api/v1/scopes",
                Some(json!({"name": "x", "scope_type": "org", "parent_id": "global"})),
            ),
            ("GET", "/api/v1/audit", None),
        ] {
            let (status, body) = t.send_as(Some(&token), method, uri, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{} {}: {}",
                method,
                uri,
                body
            );
            assert_eq!(body["code"], "FORBIDDEN");
        }
    }

    #[tokio::test]
    async fn test_audit_capability_reads_the_audit_log_only() {
        let t = TestApp::new().await;
        let (_, token) = t.create_agent("auditor", None, &["read", "audit"]).await;

        let (status, _) = t.send_as(Some(&token), "GET", "/api/v1/audit", None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = t.send_as(Some(&token), "GET", "/api/v1/agents", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_suspended_agent_is_refused() {
        let t = TestApp::new().await;
        let (id, token) = t.create_agent("worker", None, &["read"]).await;
        let uri = format!("/api/v1/agents/{}", id);
        let (status, _) = t
            .send("PUT", &uri, Some(json!({"status": "suspended"})))
            .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = t
            .send_as(
                Some(&token),
                "POST",
                "/api/v1/memories/list",
                Some(json!({})),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", body);

        // Unknown statuses are rejected instead of locking the agent out by accident
        let (status, _) = t.send("PUT", &uri, Some(json!({"status": "paused"}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_capability_names_are_normalized() {
        let t = TestApp::new().await;
        let body = json!({"name": "ui-agent", "capabilities": ["Read", "Write"]});
        let (status, created) = t.send("POST", "/api/v1/agents", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        let uri = format!("/api/v1/agents/{}", created["id"].as_str().unwrap());
        let (_, agent) = t.send("GET", &uri, None).await;
        assert_eq!(agent["capabilities"], json!(["read", "write"]));

        let body = json!({"name": "bad", "capabilities": ["Fly"]});
        let (status, _) = t.send("POST", "/api/v1/agents", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // No capabilities means the default read and write, stored explicitly
        let (status, created) = t
            .send("POST", "/api/v1/agents", Some(json!({"name": "plain"})))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let uri = format!("/api/v1/agents/{}", created["id"].as_str().unwrap());
        let (_, agent) = t.send("GET", &uri, None).await;
        assert_eq!(agent["capabilities"], json!(["read", "write"]));
    }

    #[tokio::test]
    async fn test_last_admin_cannot_be_removed() {
        let t = TestApp::new().await;
        let admin_uri = format!("/api/v1/agents/{}", crate::auth::BUILTIN_ADMIN_ID);

        let (status, _) = t.send("DELETE", &admin_uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = t
            .send("PUT", &admin_uri, Some(json!({"status": "suspended"})))
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = t
            .send("PUT", &admin_uri, Some(json!({"capabilities": ["read"]})))
            .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // An admin holding fewer capabilities may not remove the built-in admin...
        let (_, lesser) = t.create_agent("helper", None, &["manage_agents"]).await;
        let (status, _) = t.send_as(Some(&lesser), "DELETE", &admin_uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // ...but with a second admin holding as much, the built-in one can go
        let all = crate::auth::CAPABILITIES;
        let (_, second) = t.create_agent("ops", None, &all).await;
        let (status, _) = t.send_as(Some(&second), "DELETE", &admin_uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = t
            .send_as(Some(&t.admin), "GET", "/api/v1/whoami", None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn test_whoami_describes_the_caller() {
        let t = TestApp::new().await;
        let (status, me) = t.send("GET", "/api/v1/whoami", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["name"], "admin");
        assert_eq!(me["is_admin"], true);

        let (id, token) = t.create_agent("worker", None, &["read"]).await;
        let (status, me) = t.send_as(Some(&token), "GET", "/api/v1/whoami", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["id"], id);
        assert_eq!(me["is_admin"], false);
    }

    /// Send a cross-origin request and return its Access-Control-Allow-Origin header
    async fn allow_origin(app: &axum::Router, method: &str, origin: &str) -> Option<String> {
        let mut request = Request::builder()
            .method(method)
            .uri("/api/v1/memories/list")
            .header("origin", origin);
        if method == "OPTIONS" {
            request = request
                .header("access-control-request-method", "POST")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type",
                );
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        response
            .headers()
            .get("access-control-allow-origin")
            .map(|v| v.to_str().unwrap().to_string())
    }

    #[tokio::test]
    async fn test_cors_is_same_origin_unless_configured() {
        let t = TestApp::new().await;
        // Default: no CORS headers, so browsers keep other origins out
        assert_eq!(
            allow_origin(&t.app, "OPTIONS", "http://evil.example").await,
            None
        );
        assert_eq!(
            allow_origin(&t.app, "POST", "http://evil.example").await,
            None
        );

        let options = RouterOptions {
            cors_origins: parse_cors_origins("http://localhost:5173").unwrap(),
            ..RouterOptions::default()
        };
        let app = create_router_with_options(Arc::clone(&t.state), options);
        assert_eq!(
            allow_origin(&app, "OPTIONS", "http://localhost:5173").await,
            Some("http://localhost:5173".to_string())
        );
        assert_eq!(
            allow_origin(&app, "OPTIONS", "http://evil.example").await,
            None
        );
    }

    #[tokio::test]
    async fn test_ui_deep_links_serve_the_app() {
        let t = TestApp::new().await;
        let ui = TempDir::new().unwrap();
        std::fs::write(ui.path().join("index.html"), "<html>aidb</html>").unwrap();
        let options = RouterOptions {
            ui_dir: Some(ui.path().to_path_buf()),
            ..RouterOptions::default()
        };
        let app = create_router_with_options(Arc::clone(&t.state), options);
        for uri in ["/", "/access-control", "/memories"] {
            let (status, body) = send(&app, "GET", uri, None).await;
            assert_eq!(status, StatusCode::OK, "{}", uri);
            assert_eq!(body, "<html>aidb</html>");
        }
    }

    #[test]
    fn test_parse_cors_origins() {
        let origins = parse_cors_origins(" http://a.example , https://b.example:8443,").unwrap();
        assert_eq!(origins.len(), 2);
        assert!(parse_cors_origins("*").is_ok());
        assert!(parse_cors_origins("a.example").is_err());
        assert!(parse_cors_origins("http://a.example/").is_err());
        assert!(parse_cors_origins("").unwrap().is_empty());
    }

    #[test]
    fn test_scope_id_global_is_well_known() {
        // The memory routes accept "global" as an alias for this id
        assert_eq!(
            ScopeId::global().to_string(),
            "00000000-0000-0000-0000-000000000001"
        );
    }
}
