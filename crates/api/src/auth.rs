//! Agent tokens, capability names and the built-in admin agent
//!
//! Every `/api/v1` route needs `Authorization: Bearer <token>`, where the token is one the
//! server issued when it created the agent. Only the SHA-256 hash of a token is stored.
//!
//! The admin UI and the first API client need a token before any agent exists, so the server
//! keeps a built-in admin agent (see [`bootstrap_admin`]):
//! - if `AIDB_ADMIN_TOKEN` is set, the built-in admin's token is set to it at every start;
//! - otherwise, the first start that finds no active admin creates one with a random token
//!   and returns it once, for the server to print.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use aidb_core::AgentId;
use aidb_memory::{StoredAgent, GLOBAL_SCOPE_KEY};

use crate::error::{ApiError, ApiResult};
use crate::handlers::agents::{create_agent_record, create_private_scope};
use crate::state::AppState;

/// Every capability name an agent can hold, as stored and as sent over the API
pub const CAPABILITIES: [&str; 8] = [
    "read",
    "write",
    "promote",
    "delete",
    "manage_agents",
    "manage_team",
    "manage_org",
    "audit",
];

/// Capabilities that make an agent an administrator
///
/// Admins may use the agent, policy, scope and audit routes, write to the global scope and
/// reach every scope.
pub const ADMIN_CAPABILITIES: [&str; 3] = ["manage_agents", "manage_team", "manage_org"];

/// Capabilities an agent gets when it is created without any
pub const DEFAULT_CAPABILITIES: [&str; 2] = ["read", "write"];

/// Id of the built-in admin agent (`00000000-0000-0000-0000-0000000000ad`)
pub const BUILTIN_ADMIN_ID: Uuid = Uuid::from_u128(0xad);

/// Name of the built-in admin agent
pub const BUILTIN_ADMIN_NAME: &str = "admin";

/// Shortest `AIDB_ADMIN_TOKEN` the server accepts
pub const MIN_ADMIN_TOKEN_LEN: usize = 16;

/// Hash a token for storage and lookup (SHA-256, lowercase hex)
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Generate a new random agent token
pub fn generate_token() -> String {
    format!("tok_{}", Uuid::new_v4().simple())
}

/// Normalize capability names and reject unknown ones
///
/// Names are matched case-insensitively, and spaces or hyphens count as underscores, so
/// "Read" and "Manage Agents" are accepted as "read" and "manage_agents". Duplicates are dropped.
pub fn normalize_capabilities(raw: &[String]) -> ApiResult<Vec<String>> {
    let mut normalized: Vec<String> = Vec::new();
    for name in raw {
        let name = name.trim().to_lowercase().replace([' ', '-'], "_");
        if name.is_empty() {
            continue;
        }
        if !CAPABILITIES.contains(&name.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown capability {:?}. Valid capabilities: {}",
                name,
                CAPABILITIES.join(", ")
            )));
        }
        if !normalized.contains(&name) {
            normalized.push(name);
        }
    }
    Ok(normalized)
}

/// Whether a list of capability names includes an admin capability
pub fn is_admin(capabilities: &[String]) -> bool {
    capabilities
        .iter()
        .any(|c| ADMIN_CAPABILITIES.contains(&c.as_str()))
}

/// The capabilities an agent holds, normalized
///
/// Agents stored before capabilities were recorded explicitly have none and hold the default
/// read and write. Unknown names in old records are ignored.
pub fn effective_capabilities(agent: &StoredAgent) -> Vec<String> {
    let mut held: Vec<String> = Vec::new();
    for name in &agent.capabilities {
        let name = name.trim().to_lowercase().replace([' ', '-'], "_");
        if CAPABILITIES.contains(&name.as_str()) && !held.contains(&name) {
            held.push(name);
        }
    }
    if held.is_empty() {
        held = DEFAULT_CAPABILITIES.iter().map(|c| c.to_string()).collect();
    }
    held
}

/// The capabilities in `wanted` that `held` lacks
pub fn missing_capabilities(held: &[String], wanted: &[String]) -> Vec<String> {
    wanted
        .iter()
        .filter(|c| !held.contains(c))
        .cloned()
        .collect()
}

/// Whether a stored agent is an active administrator
pub fn is_active_admin(agent: &StoredAgent) -> bool {
    agent.status == "active" && is_admin(&effective_capabilities(agent))
}

/// When a token issued now for `ttl_days` days expires, as RFC 3339; None for no expiry
///
/// Lifetimes from 1 to [`MAX_TOKEN_TTL_DAYS`] days are accepted.
pub fn token_expiry(ttl_days: Option<u32>) -> ApiResult<Option<String>> {
    match ttl_days {
        None => Ok(None),
        Some(days) if (1..=MAX_TOKEN_TTL_DAYS).contains(&days) => Ok(Some(
            (chrono::Utc::now() + chrono::Duration::days(i64::from(days))).to_rfc3339(),
        )),
        Some(days) => Err(ApiError::bad_request(format!(
            "A token lifetime must be between 1 and {} days, not {}",
            MAX_TOKEN_TTL_DAYS, days
        ))),
    }
}

/// Longest token lifetime the API accepts, in days (about ten years)
pub const MAX_TOKEN_TTL_DAYS: u32 = 3650;

/// What [`bootstrap_admin`] did
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminBootstrap {
    /// The built-in admin's token was set from `AIDB_ADMIN_TOKEN`
    FromEnv,
    /// No active admin existed, so the built-in admin was created with this token.
    /// It is not stored anywhere in plain text: print it once.
    Created { token: String },
    /// An active admin already exists; nothing changed
    Existing,
}

/// Make sure an administrator can sign in
///
/// With `env_token` (the value of `AIDB_ADMIN_TOKEN`), the built-in admin agent is created or
/// updated to use that token and reactivated. Without it, the built-in admin is created with a
/// random token only when no active admin exists.
pub fn bootstrap_admin(state: &AppState, env_token: Option<&str>) -> ApiResult<AdminBootstrap> {
    let env_token = env_token.map(str::trim).filter(|t| !t.is_empty());
    if let Some(token) = env_token {
        if token.len() < MIN_ADMIN_TOKEN_LEN {
            return Err(ApiError::bad_request(format!(
                "AIDB_ADMIN_TOKEN must be at least {} characters long",
                MIN_ADMIN_TOKEN_LEN
            )));
        }
        upsert_builtin_admin(state, &hash_token(token))?;
        return Ok(AdminBootstrap::FromEnv);
    }

    let agents = state
        .agent_store
        .list()
        .map_err(|e| ApiError::internal(format!("Failed to list agents: {}", e)))?;
    if agents.iter().any(is_active_admin) {
        return Ok(AdminBootstrap::Existing);
    }

    let token = generate_token();
    upsert_builtin_admin(state, &hash_token(&token))?;
    Ok(AdminBootstrap::Created { token })
}

/// Create the built-in admin agent, or reset its token, capabilities and status
///
/// The bootstrap token never expires.
fn upsert_builtin_admin(state: &AppState, token_hash: &str) -> ApiResult<()> {
    let admin_id = AgentId(BUILTIN_ADMIN_ID);
    let existing = state
        .agent_store
        .get(&admin_id)
        .map_err(|e| ApiError::internal(format!("Failed to get agent: {}", e)))?;
    let capabilities: Vec<String> = CAPABILITIES.iter().map(|c| c.to_string()).collect();

    match existing {
        Some(mut stored) => {
            stored.capabilities = capabilities;
            stored.status = "active".to_string();
            // Give an admin stored without its private scope a new one
            let has_scope = state
                .scope_store
                .get(&stored.private_scope_id)
                .map_err(|e| ApiError::internal(format!("Failed to get scope: {}", e)))?
                .is_some();
            if !has_scope {
                let scope = create_private_scope(state, BUILTIN_ADMIN_NAME, GLOBAL_SCOPE_KEY)?;
                stored.private_scope_id = scope.id;
            }
            state
                .agent_store
                .update(&stored)
                .map_err(|e| ApiError::internal(format!("Failed to update agent: {}", e)))?;
            // update() keeps the stored token; the new one replaces it here, which also
            // revokes the old one
            state
                .agent_store
                .rotate_token(&admin_id, token_hash, None)
                .map_err(|e| ApiError::internal(format!("Failed to set admin token: {}", e)))?;
        }
        None => {
            create_agent_record(
                state,
                admin_id,
                BUILTIN_ADMIN_NAME,
                GLOBAL_SCOPE_KEY,
                token_hash,
                capabilities,
                None,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::test_state;

    #[test]
    fn test_normalize_capabilities_accepts_ui_spellings() {
        let raw: Vec<String> = ["Read", " WRITE ", "Manage Agents", "manage-org", "read"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            normalize_capabilities(&raw).unwrap(),
            vec!["read", "write", "manage_agents", "manage_org"]
        );
    }

    #[test]
    fn test_normalize_capabilities_rejects_unknown_names() {
        let err = normalize_capabilities(&["fly".to_string()]).unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "{}", err);
    }

    #[test]
    fn test_is_admin() {
        assert!(is_admin(&["read".to_string(), "manage_team".to_string()]));
        assert!(!is_admin(&["read".to_string(), "audit".to_string()]));
    }

    fn agent_with(capabilities: &[&str]) -> StoredAgent {
        StoredAgent {
            capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
            status: "active".to_string(),
            ..StoredAgent::default()
        }
    }

    #[test]
    fn test_effective_capabilities() {
        // Records from before capabilities were stored hold the defaults
        assert_eq!(
            effective_capabilities(&agent_with(&[])),
            vec!["read", "write"]
        );
        // Old spellings are normalized; unknown names ignored
        assert_eq!(
            effective_capabilities(&agent_with(&["Read", "Manage Agents", "fly"])),
            vec!["read", "manage_agents"]
        );
        assert!(is_active_admin(&agent_with(&["Manage-Org"])));
    }

    #[test]
    fn test_missing_capabilities() {
        let held: Vec<String> = ["read", "write"].iter().map(|c| c.to_string()).collect();
        let wanted: Vec<String> = ["read", "audit", "manage_org"]
            .iter()
            .map(|c| c.to_string())
            .collect();
        assert_eq!(
            missing_capabilities(&held, &wanted),
            vec!["audit", "manage_org"]
        );
        assert!(missing_capabilities(&held, &held).is_empty());
    }

    #[test]
    fn test_token_expiry_bounds() {
        assert_eq!(token_expiry(None).unwrap(), None);
        let in_a_week = token_expiry(Some(7)).unwrap().unwrap();
        let parsed = chrono::DateTime::parse_from_rfc3339(&in_a_week).unwrap();
        let days = (parsed.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_hours();
        assert!((7 * 24 - 1..=7 * 24).contains(&days), "{}", days);
        assert!(token_expiry(Some(MAX_TOKEN_TTL_DAYS)).is_ok());
        assert!(token_expiry(Some(0)).is_err());
        assert!(token_expiry(Some(MAX_TOKEN_TTL_DAYS + 1)).is_err());
    }

    #[test]
    fn test_generated_tokens_differ() {
        let a = generate_token();
        let b = generate_token();
        assert!(a.starts_with("tok_"));
        assert_ne!(a, b);
    }

    #[tokio::test]
    async fn test_bootstrap_creates_admin_once() {
        let (state, _dir) = test_state().await;

        let token = match bootstrap_admin(&state, None).unwrap() {
            AdminBootstrap::Created { token } => token,
            other => panic!("expected a new admin, got {:?}", other),
        };
        let admin = state
            .agent_store
            .find_by_token_hash(&hash_token(&token))
            .unwrap()
            .expect("the printed token signs in as the admin");
        assert_eq!(admin.id, BUILTIN_ADMIN_ID.to_string());
        assert!(is_active_admin(&admin));

        // A second start does not create another token
        assert_eq!(
            bootstrap_admin(&state, None).unwrap(),
            AdminBootstrap::Existing
        );
    }

    #[tokio::test]
    async fn test_bootstrap_from_env_replaces_the_admin_token() {
        let (state, _dir) = test_state().await;
        let first = match bootstrap_admin(&state, None).unwrap() {
            AdminBootstrap::Created { token } => token,
            other => panic!("expected a new admin, got {:?}", other),
        };

        let env_token = "an-admin-token-from-the-environment";
        assert_eq!(
            bootstrap_admin(&state, Some(env_token)).unwrap(),
            AdminBootstrap::FromEnv
        );
        let store = &state.agent_store;
        assert!(store
            .find_by_token_hash(&hash_token(env_token))
            .unwrap()
            .is_some());
        assert!(store
            .find_by_token_hash(&hash_token(&first))
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn test_bootstrap_from_env_lifts_an_expiry_on_the_admin_token() {
        let (state, _dir) = test_state().await;
        let env_token = "an-admin-token-from-the-environment";
        bootstrap_admin(&state, Some(env_token)).unwrap();
        let admin_id = AgentId(BUILTIN_ADMIN_ID);
        let past = (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
        state
            .agent_store
            .set_token_expiry(&admin_id, Some(past))
            .unwrap();

        // A restart with the same AIDB_ADMIN_TOKEN gives a working, non-expiring token
        bootstrap_admin(&state, Some(env_token)).unwrap();
        let admin = state
            .agent_store
            .find_by_token_hash(&hash_token(env_token))
            .unwrap()
            .unwrap();
        assert!(admin.token_expires_at.is_none());
    }

    #[tokio::test]
    async fn test_bootstrap_rejects_a_short_env_token() {
        let (state, _dir) = test_state().await;
        assert!(bootstrap_admin(&state, Some("short")).is_err());
    }
}
