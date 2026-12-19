//! API router configuration

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Request, State},
    http::{header, HeaderName, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, post, put},
    Router,
};
use tower::limit::ConcurrencyLimitLayer;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;

use crate::audit_log::record_audit;
use crate::handlers;
use crate::state::AppState;

/// Content-Security-Policy sent with every response
///
/// The admin UI loads only its own scripts; its fonts come from Google Fonts, and React sets
/// inline styles. No page may frame it.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; \
    style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
    font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self'; \
    object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// Default for [`RouterOptions::request_timeout`]
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Default for [`RouterOptions::max_concurrent_requests`]
pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 256;

/// Options for [`create_router_with_options`]
#[derive(Debug, Clone)]
pub struct RouterOptions {
    /// Directory holding the built web UI, served at `/`
    pub ui_dir: Option<PathBuf>,
    /// Origins a browser may call the API from, besides the server's own origin.
    ///
    /// Empty (the default) sends no CORS headers, so only pages served from the same origin
    /// can call the API. A single `*` allows any origin.
    pub cors_origins: Vec<HeaderValue>,
    /// A request that takes longer than this, reading its body included, is answered with
    /// 408 Request Timeout, so a slow or stalled client cannot hold a request open
    pub request_timeout: Duration,
    /// Requests handled at once; more wait for a free slot. Bounds memory and CPU under load.
    pub max_concurrent_requests: usize,
}

impl Default for RouterOptions {
    fn default() -> Self {
        Self {
            ui_dir: None,
            cors_origins: Vec::new(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
        }
    }
}

/// Parse a comma-separated origin list, such as the value of `AIDB_CORS_ORIGINS`
///
/// Each origin is a scheme, host and optional port, such as `http://localhost:5173`.
pub fn parse_cors_origins(raw: &str) -> Result<Vec<HeaderValue>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
        .map(|origin| {
            let valid = origin == "*"
                || ((origin.starts_with("http://") || origin.starts_with("https://"))
                    && !origin.ends_with('/'));
            if !valid {
                return Err(format!(
                    "Invalid CORS origin {:?}: expected * or an origin such as \
                     http://localhost:5173 (scheme and host, no path or trailing slash)",
                    origin
                ));
            }
            HeaderValue::from_str(origin).map_err(|_| format!("Invalid CORS origin {:?}", origin))
        })
        .collect()
}

/// Build the CORS layer for the configured origins, or None for same-origin only
fn cors_layer(origins: &[HeaderValue]) -> Option<CorsLayer> {
    if origins.is_empty() {
        return None;
    }
    let allow_origin = if origins.iter().any(|o| o == "*") {
        AllowOrigin::any()
    } else {
        AllowOrigin::list(origins.iter().cloned())
    };
    Some(
        CorsLayer::new()
            .allow_origin(allow_origin)
            .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]),
    )
}

/// Create the API router: no UI, same-origin only
pub fn create_router(state: Arc<AppState>) -> Router {
    create_router_with_options(state, RouterOptions::default())
}

/// Create the API router, serving the UI from `ui_dir` if given (same-origin only)
pub fn create_router_with_ui(state: Arc<AppState>, ui_dir: Option<PathBuf>) -> Router {
    create_router_with_options(
        state,
        RouterOptions {
            ui_dir,
            ..RouterOptions::default()
        },
    )
}

/// Create the API router
///
/// `/api/health`, `/api/ready` and the metrics endpoints are open. Every `/api/v1` route needs
/// an agent's bearer token, and the agent, policy, scope and audit routes also need an admin
/// capability (the audit log also accepts the `audit` capability; any agent may rotate its
/// own token).
///
/// Every response carries security headers (CSP, X-Frame-Options, X-Content-Type-Options,
/// Referrer-Policy); requests are bounded in time and in number (see [`RouterOptions`]).
pub fn create_router_with_options(state: Arc<AppState>, options: RouterOptions) -> Router {
    let RouterOptions {
        ui_dir,
        cors_origins,
        request_timeout,
        max_concurrent_requests,
    } = options;

    // API routes under /api prefix
    let api_routes = Router::new()
        // Health endpoints
        .route("/health", get(handlers::health))
        .route("/ready", get(handlers::ready))
        // Prometheus metrics endpoint
        .route("/metrics", get(handlers::metrics))
        // Memory CRUD endpoints
        .route("/v1/memories", post(handlers::create_memory))
        .route("/v1/memories/:id", get(handlers::get_memory))
        .route("/v1/memories/:id", put(handlers::update_memory))
        .route("/v1/memories/:id", delete(handlers::delete_memory))
        .route("/v1/memories/list", post(handlers::list_memories))
        .route("/v1/memories/recall", post(handlers::recall_memories))
        .route("/v1/memories/search", post(handlers::search_memories))
        .route(
            "/v1/memories/:id/relations",
            get(handlers::list_relations).post(handlers::add_relation),
        )
        .route(
            "/v1/memories/:id/relations/:target_id",
            delete(handlers::remove_relation),
        )
        .route("/v1/memories/:id/promote", post(handlers::promote_memory))
        .route("/v1/memories/:id/ttl", put(handlers::set_ttl))
        // Query endpoint
        .route("/v1/query", post(handlers::execute_query))
        // The caller's own identity, for clients checking a token
        .route("/v1/whoami", get(handlers::whoami))
        // Access Control - Agents
        .route(
            "/v1/agents",
            get(handlers::list_agents).post(handlers::create_agent),
        )
        .route(
            "/v1/agents/:id",
            get(handlers::get_agent)
                .put(handlers::update_agent)
                .delete(handlers::delete_agent),
        )
        .route("/v1/agents/:id/token", post(handlers::rotate_agent_token))
        // Access Control - Policies
        .route(
            "/v1/policies",
            get(handlers::list_policies).post(handlers::create_policy),
        )
        .route(
            "/v1/policies/:id",
            get(handlers::get_policy)
                .put(handlers::update_policy)
                .delete(handlers::delete_policy),
        )
        // Access Control - Scopes
        .route(
            "/v1/scopes",
            get(handlers::list_scopes).post(handlers::create_scope),
        )
        .route(
            "/v1/scopes/:id",
            get(handlers::get_scope)
                .put(handlers::update_scope)
                .delete(handlers::delete_scope),
        )
        // Access Control - Audit
        .route("/v1/audit", get(handlers::list_audit_logs))
        .with_state(Arc::clone(&state));

    // Base router with API routes
    let mut router = Router::new()
        .nest("/api", api_routes)
        // The same probes at the root, where load balancers and Prometheus look for them
        .merge(
            Router::new()
                .route("/health", get(handlers::health))
                .route("/ready", get(handlers::ready))
                .route("/metrics", get(handlers::metrics))
                .with_state(Arc::clone(&state)),
        );
    if let Some(cors) = cors_layer(&cors_origins) {
        router = router.layer(cors);
    }

    // Optionally serve static UI files
    if let Some(ui_path) = ui_dir {
        if ui_path.exists() {
            let index_path = ui_path.join("index.html");
            // `fallback` (unlike `not_found_service`) keeps the 200 status, so deep links such
            // as /access-control load the app instead of a 404
            let serve_dir = ServeDir::new(&ui_path).fallback(ServeFile::new(&index_path));

            // Serve UI at root, fallback to index.html for SPA routing
            router = router.fallback_service(serve_dir);
            tracing::info!("Serving UI from {:?}", ui_path);
        } else {
            tracing::warn!(
                "UI directory {:?} does not exist, UI will not be served",
                ui_path
            );
        }
    }

    // Record /api/v1 changes and denials (sees full paths, so it wraps the nested routes)
    router = router.layer(middleware::from_fn_with_state(
        Arc::clone(&state),
        record_audit,
    ));

    // Added after the routes so it also sees UI files and unknown paths
    router = router.layer(middleware::from_fn_with_state(state, count_requests));

    // Outermost: bound each request in time and the number in flight, and set the security
    // headers on every response, the 408s from the timeout included
    router
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            request_timeout,
        ))
        .layer(ConcurrencyLimitLayer::new(max_concurrent_requests.max(1)))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        ))
}

/// Count every request for the aidb_requests_total metric
async fn count_requests(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    state.inc_requests();
    next.run(request).await
}
