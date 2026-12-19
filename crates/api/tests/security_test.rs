//! End-to-end security tests of the REST API: authentication, isolation between agents,
//! bounded delegation, token rotation and expiry, request limits, response headers and
//! error reporting. Every request goes through the full router, as a client's would.

use std::sync::Arc;
use std::time::Duration;

use aidb_api::{
    bootstrap_admin, create_router, create_router_with_options, ApiError, AppState, RouterOptions,
};
use aidb_memory::MemoryLayer;
use axum::body::Body;
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const ADMIN_TOKEN: &str = "adm_test_token_that_is_long_enough_0123456789";

/// A router over a fresh store whose built-in admin signs in with `ADMIN_TOKEN`
async fn setup_with(options: RouterOptions) -> (Router, Arc<AppState>, TempDir) {
    let dir = TempDir::new().unwrap();
    let memory = Arc::new(MemoryLayer::with_data_dir(dir.path()).await.unwrap());
    let state = Arc::new(AppState::new(memory));
    bootstrap_admin(&state, Some(ADMIN_TOKEN)).unwrap();
    (
        create_router_with_options(Arc::clone(&state), options),
        state,
        dir,
    )
}

async fn setup() -> (Router, Arc<AppState>, TempDir) {
    setup_with(RouterOptions::default()).await
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {}", token));
    }
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// An agent created by the admin: (id, token, private scope id)
struct Agent {
    id: String,
    token: String,
    scope: String,
}

async fn create_agent(app: &Router, name: &str, home: Option<&str>, caps: &[&str]) -> Agent {
    let mut body = json!({"name": name, "capabilities": caps});
    if let Some(home) = home {
        body["scope_id"] = json!(home);
    }
    let (status, created) = call(
        app,
        Method::POST,
        "/api/v1/agents",
        Some(ADMIN_TOKEN),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{}", created);
    Agent {
        id: created["id"].as_str().unwrap().to_string(),
        token: created["token"].as_str().unwrap().to_string(),
        scope: created["scope_id"].as_str().unwrap().to_string(),
    }
}

async fn create_scope(app: &Router, scope_type: &str, name: &str, parent: &str) -> String {
    let body = json!({"name": name, "scope_type": scope_type, "parent_id": parent});
    let (status, created) = call(
        app,
        Method::POST,
        "/api/v1/scopes",
        Some(ADMIN_TOKEN),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{}", created);
    created["id"].as_str().unwrap().to_string()
}

async fn remember(app: &Router, token: &str, scope: &str, content: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        "/api/v1/memories",
        Some(token),
        Some(json!({"scope_id": scope, "content": content})),
    )
    .await
}

#[tokio::test]
async fn unauthenticated_requests_are_rejected() {
    let (app, _, _dir) = setup().await;

    for (method, uri, body) in [
        (Method::GET, "/api/v1/agents", None),
        (
            Method::POST,
            "/api/v1/agents",
            Some(json!({"name": "x", "capabilities": ["manage_org"]})),
        ),
        (
            Method::POST,
            "/api/v1/memories",
            Some(json!({"scope_id": "global", "content": "x"})),
        ),
        (Method::POST, "/api/v1/memories/list", Some(json!({}))),
        (
            Method::POST,
            "/api/v1/query",
            Some(json!({"query": "SELECT * FROM memories"})),
        ),
        (Method::GET, "/api/v1/policies", None),
        (Method::GET, "/api/v1/scopes", None),
        (Method::GET, "/api/v1/audit", None),
        (
            Method::POST,
            "/api/v1/agents/00000000-0000-0000-0000-0000000000ad/token",
            None,
        ),
    ] {
        let (status, _) = call(&app, method.clone(), uri, None, body.clone()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{} {} needs auth",
            method,
            uri
        );

        let (status, _) = call(&app, method.clone(), uri, Some("tok_bogus"), body).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{} {}: bad token",
            method,
            uri
        );
    }

    // Health stays public
    let (status, _) = call(&app, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn agents_cannot_reach_each_others_private_memories() {
    let (app, _, _dir) = setup().await;
    let alice = create_agent(&app, "alice", None, &["read", "write"]).await;
    let bob = create_agent(&app, "bob", None, &["read", "write", "delete"]).await;

    let (status, secret) = remember(&app, &alice.token, &alice.scope, "alice secret").await;
    assert_eq!(status, StatusCode::OK, "{}", secret);
    let uri = format!("/api/v1/memories/{}", secret["id"].as_str().unwrap());

    let (status, _) = call(&app, Method::GET, &uri, Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let pwned = Some(json!({"content": "pwned"}));
    let (status, _) = call(&app, Method::PUT, &uri, Some(&bob.token), pwned).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, Method::DELETE, &uri, Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Bob's listings and queries never include it
    let search = Some(json!({"text": "secret"}));
    let (_, listed) = call(
        &app,
        Method::POST,
        "/api/v1/memories/list",
        Some(&bob.token),
        search,
    )
    .await;
    assert_eq!(listed["total"], 0);
    let query = json!({"query": "SELECT * FROM memories WHERE CONTAINS(content, 'secret')"});
    let (status, queried) = call(
        &app,
        Method::POST,
        "/api/v1/query",
        Some(&bob.token),
        Some(query),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", queried);
    assert_eq!(queried["count"], 0);

    // Writing into alice's scope by its id is refused too
    let (status, _) = remember(&app, &bob.token, &alice.scope, "planted").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Alice still sees her untouched memory
    let (status, mine) = call(&app, Method::GET, &uri, Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mine["content"], "alice secret");
}

#[tokio::test]
async fn capability_grants_cannot_escalate() {
    let (app, _, _dir) = setup().await;
    let manager = create_agent(&app, "manager", None, &["read", "manage_agents"]).await;
    let create = |name: &str, caps: Value| {
        let app = app.clone();
        let token = manager.token.clone();
        let body = json!({"name": name, "capabilities": caps});
        async move {
            call(
                &app,
                Method::POST,
                "/api/v1/agents",
                Some(&token),
                Some(body),
            )
            .await
            .0
        }
    };

    // A subset of its own capabilities is fine
    assert_eq!(create("helper", json!(["read"])).await, StatusCode::CREATED);
    // More is not: admin powers, other capabilities, or the read/write default
    assert_eq!(
        create("rogue", json!(["read", "manage_org"])).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        create("rogue", json!(["audit"])).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(create("defaulted", json!([])).await, StatusCode::FORBIDDEN);
    // Unknown capability names are rejected outright
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some(ADMIN_TOKEN),
        Some(json!({"name": "odd", "capabilities": ["superuser"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // It may not upgrade itself...
    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/api/v1/agents/{}", manager.id),
        Some(&manager.token),
        Some(json!({"capabilities": ["read", "manage_agents", "manage_org"]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // ...or touch an agent holding capabilities it lacks, the built-in admin included
    let org_admin = create_agent(&app, "org-admin", None, &["manage_org"]).await;
    for uri in [
        format!("/api/v1/agents/{}", org_admin.id),
        "/api/v1/agents/00000000-0000-0000-0000-0000000000ad".to_string(),
    ] {
        let (status, _) = call(&app, Method::DELETE, &uri, Some(&manager.token), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", uri);
        let token_uri = format!("{}/token", uri);
        let (status, _) = call(&app, Method::POST, &token_uri, Some(&manager.token), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", token_uri);
    }
}

#[tokio::test]
async fn suspended_and_deleted_agents_lose_access() {
    let (app, _, _dir) = setup().await;
    let temp = create_agent(&app, "temp", None, &["read"]).await;
    let list = || Some(json!({}));
    let agent_uri = format!("/api/v1/agents/{}", temp.id);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/memories/list",
        Some(&temp.token),
        list(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let suspend = Some(json!({"status": "suspended"}));
    let (status, _) = call(&app, Method::PUT, &agent_uri, Some(ADMIN_TOKEN), suspend).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/memories/list",
        Some(&temp.token),
        list(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = call(&app, Method::DELETE, &agent_uri, Some(ADMIN_TOKEN), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/memories/list",
        Some(&temp.token),
        list(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn token_rotation_and_expiry() {
    let (app, state, _dir) = setup().await;
    let rotator = create_agent(&app, "rotator", None, &["read"]).await;
    let rotate_uri = format!("/api/v1/agents/{}/token", rotator.id);
    let list = || Some(json!({}));

    // An agent rotates its own token, here with a 30-day lifetime
    let (status, rotated) = call(
        &app,
        Method::POST,
        &rotate_uri,
        Some(&rotator.token),
        Some(json!({"ttl_days": 30})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", rotated);
    assert_eq!(rotated["id"], rotator.id.as_str());
    assert!(rotated["token_expires_at"].is_string());
    let new = rotated["token"].as_str().unwrap().to_string();

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/memories/list",
        Some(&rotator.token),
        list(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the old token is revoked");
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/memories/list",
        Some(&new),
        list(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Another agent without an admin capability cannot rotate it
    let other = create_agent(&app, "other", None, &["read"]).await;
    let (status, _) = call(&app, Method::POST, &rotate_uri, Some(&other.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Out-of-range lifetimes are refused
    for ttl in [0, 3651] {
        let (status, _) = call(
            &app,
            Method::POST,
            &rotate_uri,
            Some(ADMIN_TOKEN),
            Some(json!({"ttl_days": ttl})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "ttl {}", ttl);
    }

    // Once its lifetime has passed, the token is refused like an unknown one
    let agent_id = aidb_core::AgentId(rotator.id.parse().unwrap());
    let past = (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
    state
        .agent_store
        .set_token_expiry(&agent_id, Some(past))
        .unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/memories/list",
        Some(&new),
        list(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn self_rotation_cannot_extend_a_token_lifetime() {
    let (app, _state, _dir) = setup().await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some(ADMIN_TOKEN),
        Some(json!({"name": "short-lived", "capabilities": ["read"], "token_ttl_days": 30})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{}", created);
    let id = created["id"].as_str().unwrap().to_string();
    let original = created["token_expires_at"].as_str().unwrap().to_string();
    let rotate_uri = format!("/api/v1/agents/{}/token", id);
    let mut token = created["token"].as_str().unwrap().to_string();

    // Asking for no expiry, or a longer one, keeps the current expiry
    for body in [None, Some(json!({"ttl_days": 3650}))] {
        let (status, rotated) = call(&app, Method::POST, &rotate_uri, Some(&token), body).await;
        assert_eq!(status, StatusCode::OK, "{}", rotated);
        assert_eq!(rotated["token_expires_at"], original.as_str());
        token = rotated["token"].as_str().unwrap().to_string();
    }

    // A shorter lifetime is allowed
    let (status, rotated) = call(
        &app,
        Method::POST,
        &rotate_uri,
        Some(&token),
        Some(json!({"ttl_days": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", rotated);
    let shorter = rotated["token_expires_at"].as_str().unwrap();
    let parse = |t: &str| chrono::DateTime::parse_from_rfc3339(t).unwrap();
    assert!(parse(shorter) < parse(&original));

    // An admin may still issue a token that never expires
    let (status, rotated) = call(&app, Method::POST, &rotate_uri, Some(ADMIN_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{}", rotated);
    assert!(rotated["token_expires_at"].is_null());
}

#[tokio::test]
async fn audit_log_records_changes_and_denials() {
    let (app, _, _dir) = setup().await;
    let worker = create_agent(&app, "worker", None, &["read", "write"]).await;

    // A denied attempt is recorded too
    let sneaky = Some(json!({"name": "sneaky", "capabilities": ["read"]}));
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some(&worker.token),
        sneaky,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/v1/audit",
        Some(&worker.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, log) = call(
        &app,
        Method::GET,
        "/api/v1/audit?per_page=100000",
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(log["per_page"], 500, "page sizes are capped");
    let entries = log["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["action"] == "create"
        && e["resource_type"] == "agent"
        && e["result"] == "allowed"));
    assert!(entries
        .iter()
        .any(|e| e["agent_name"] == "worker" && e["result"] == "denied"));
    // Tokens never reach the log
    assert!(!log.to_string().contains(&worker.token));
}

#[tokio::test]
async fn optimistic_concurrency_and_error_codes() {
    let (app, _, _dir) = setup().await;
    let (_, created) = remember(&app, ADMIN_TOKEN, "global", "v1").await;
    let uri = format!("/api/v1/memories/{}", created["id"].as_str().unwrap());

    let (status, updated) = call(
        &app,
        Method::PUT,
        &uri,
        Some(ADMIN_TOKEN),
        Some(json!({"content": "v2", "version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", updated);
    assert_eq!(updated["version"], 2);

    let (status, conflict) = call(
        &app,
        Method::PUT,
        &uri,
        Some(ADMIN_TOKEN),
        Some(json!({"content": "stale", "version": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["code"], "CONFLICT");

    let missing = format!("/api/v1/memories/{}", uuid::Uuid::new_v4());
    let (status, _) = call(&app, Method::GET, &missing, Some(ADMIN_TOKEN), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, bad) = call(
        &app,
        Method::POST,
        "/api/v1/query",
        Some(ADMIN_TOKEN),
        Some(json!({"query": "SELECT * FROM"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad["code"], "QUERY_ERROR");
}

#[tokio::test]
async fn server_errors_do_not_leak_internals() {
    // Storage errors carry file paths; clients get a generic message (the detail is logged)
    let err = ApiError::internal("IO error: /home/user/.aidb/server/kv/000042.sst: corrupted");
    let response = err.into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"], "Internal server error");
    assert!(!body.to_string().contains(".aidb"));
}

#[tokio::test]
async fn responses_carry_security_headers_and_cors_is_opt_in() {
    let (app, _, _dir) = setup().await;
    for (uri, token) in [("/api/health", None), ("/api/v1/agents", Some(ADMIN_TOKEN))] {
        let mut request = Request::builder()
            .uri(uri)
            .header(header::ORIGIN, "https://evil.example");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {}", token));
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let headers = response.headers();
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert!(headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'"));
        assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    }

    let (app, _, _dir) = setup_with(RouterOptions {
        cors_origins: vec![HeaderValue::from_static("http://localhost:5173")],
        ..RouterOptions::default()
    })
    .await;
    for (origin, allowed) in [
        ("http://localhost:5173", true),
        ("https://evil.example", false),
    ] {
        let request = Request::builder()
            .uri("/api/health")
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_some(),
            allowed,
            "{}",
            origin
        );
    }
}

#[tokio::test]
async fn slow_request_bodies_time_out() {
    let (app, _, _dir) = setup_with(RouterOptions {
        request_timeout: Duration::from_millis(200),
        ..RouterOptions::default()
    })
    .await;

    // A body that starts but never finishes (a slowloris-style upload)
    let stream = futures_util::stream::once(async {
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"{\"content\": \""))
    })
    .chain(futures_util::stream::pending());
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/memories")
        .header(header::AUTHORIZATION, format!("Bearer {}", ADMIN_TOKEN))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(stream))
        .unwrap();

    let response = tokio::time::timeout(Duration::from_secs(5), app.oneshot(request))
        .await
        .expect("the server must give up on the request")
        .unwrap();
    assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
    // The timeout response carries the security headers too
    assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
}

#[tokio::test]
async fn team_members_share_team_memories_and_nobody_else_does() {
    let (app, _, _dir) = setup().await;
    let org = create_scope(&app, "org", "Acme", "global").await;
    let team_a = create_scope(&app, "team", "Team A", &org).await;
    let team_b = create_scope(&app, "team", "Team B", &org).await;
    let alice = create_agent(&app, "alice", Some(&team_a), &["read", "write"]).await;
    let carol = create_agent(&app, "carol", Some(&team_a), &["read", "write"]).await;
    let bob = create_agent(&app, "bob", Some(&team_b), &["read", "write"]).await;

    let (status, plan) = remember(&app, &alice.token, &team_a, "team A plan").await;
    assert_eq!(status, StatusCode::OK, "{}", plan);
    let uri = format!("/api/v1/memories/{}", plan["id"].as_str().unwrap());
    let (status, _) = call(&app, Method::GET, &uri, Some(&carol.token), None).await;
    assert_eq!(status, StatusCode::OK, "teammates share the team scope");
    let (status, _) = call(&app, Method::GET, &uri, Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "other teams do not");

    // Org memories are shared across the org's teams
    let (status, note) = remember(&app, &bob.token, &org, "org-wide note").await;
    assert_eq!(status, StatusCode::OK, "{}", note);
    let note_uri = format!("/api/v1/memories/{}", note["id"].as_str().unwrap());
    let (status, _) = call(&app, Method::GET, &note_uri, Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK);

    // A teammate's private scope stays private
    let (_, private) = remember(&app, &alice.token, &alice.scope, "alice only").await;
    let private_uri = format!("/api/v1/memories/{}", private["id"].as_str().unwrap());
    let (status, _) = call(&app, Method::GET, &private_uri, Some(&carol.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A team with members cannot be deleted from under them
    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/v1/scopes/{}", team_b),
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn promotion_shares_only_what_the_caller_can_read() {
    let (app, _, _dir) = setup().await;
    let org = create_scope(&app, "org", "Acme", "global").await;
    let team = create_scope(&app, "team", "Core", &org).await;
    let alice = create_agent(&app, "alice", Some(&team), &["read", "write", "promote"]).await;
    let carol = create_agent(&app, "carol", Some(&team), &["read", "write", "promote"]).await;

    let (_, draft) = remember(&app, &alice.token, &alice.scope, "draft design").await;
    let promote_uri = format!("/api/v1/memories/{}/promote", draft["id"].as_str().unwrap());
    let to_team = || Some(json!({"target_scope_id": team.clone()}));

    // Carol could write the team scope, but cannot publish alice's private memory to it
    let (status, _) = call(
        &app,
        Method::POST,
        &promote_uri,
        Some(&carol.token),
        to_team(),
    )
    .await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
        "{}",
        status
    );

    // Alice can, and then carol reads the copy
    let (status, promoted) = call(
        &app,
        Method::POST,
        &promote_uri,
        Some(&alice.token),
        to_team(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{}", promoted);
    assert_eq!(promoted["scope_id"], team.as_str());
    let copy = format!("/api/v1/memories/{}", promoted["id"].as_str().unwrap());
    let (status, seen) = call(&app, Method::GET, &copy, Some(&carol.token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(seen["content"], "draft design");

    // Only an admin may promote to Global
    let promote_copy = format!("{}/promote", copy);
    let to_global = Some(json!({"target_scope_id": "global"}));
    let (status, _) = call(
        &app,
        Method::POST,
        &promote_copy,
        Some(&alice.token),
        to_global,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn capability_names_are_case_insensitive() {
    let (app, _, _dir) = setup().await;
    let agent = create_agent(&app, "mixed", None, &["Read", " WRITE "]).await;
    let (_, stored) = call(
        &app,
        Method::GET,
        &format!("/api/v1/agents/{}", agent.id),
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!(stored["capabilities"], json!(["read", "write"]));
}

#[tokio::test]
async fn plain_router_has_the_default_limits() {
    let options = RouterOptions::default();
    assert_eq!(options.request_timeout, Duration::from_secs(30));
    assert_eq!(options.max_concurrent_requests, 256);
    assert!(options.cors_origins.is_empty());

    // create_router uses them
    let dir = TempDir::new().unwrap();
    let memory = Arc::new(MemoryLayer::with_data_dir(dir.path()).await.unwrap());
    let app = create_router(Arc::new(AppState::new(memory)));
    let (status, _) = call(&app, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
}
