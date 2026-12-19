//! AIDB REST API
//!
//! HTTP API for memory operations, queries, and administration.

pub mod audit_log;
pub mod auth;
pub mod embedding;
pub mod enforce;
pub mod error;
pub mod handlers;
pub mod middleware;
pub mod repair;
pub mod router;
pub mod state;

#[cfg(test)]
mod test_util;

pub use auth::{bootstrap_admin, AdminBootstrap};
pub use error::{ApiError, ApiResult, ErrorResponse};
pub use middleware::{AdminAgent, AuditReader, AuthError, AuthenticatedAgent, OptionalAuth};
pub use router::{
    create_router, create_router_with_options, create_router_with_ui, parse_cors_origins,
    RouterOptions,
};
pub use state::AppState;

/// The Rust examples in the README and the developer guide, run as tests so they stay correct
#[cfg(doctest)]
mod guides {
    #[doc = include_str!("../../../README.md")]
    struct Readme;

    #[doc = include_str!("../../../docs/DEVELOPER_GUIDE.md")]
    struct DeveloperGuide;
}
