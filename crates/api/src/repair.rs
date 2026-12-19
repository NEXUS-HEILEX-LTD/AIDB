//! One-off repair of a server store written by early versions
//!
//! Older versions left rows the current access model cannot place:
//! - agents whose private scope was never created in the scope store (and whose team and org
//!   ids were random values that are not scopes);
//! - memories stored in scope ids the scope store does not know, which no agent can reach and
//!   no scope listing shows.
//!
//! [`repair_store`] reports these, and with `apply` fixes them without touching any memory:
//! the missing private scopes are created (agent scopes under Global), the agents' team and
//! org ids are recomputed from their scope chain, and every unknown scope id that holds
//! memories is registered as an org scope named `recovered-<id prefix>` under Global, so
//! admins can find, read and clean up those memories. Running it again finds nothing to do.

use std::collections::{BTreeMap, HashSet};

use aidb_core::ScopeId;
use aidb_memory::{MemoryQuery, ScopeStore, StoredScope, GLOBAL_SCOPE_KEY};

use crate::error::{ApiError, ApiResult};
use crate::middleware::resolve_scope_chain;
use crate::state::AppState;

/// An agent whose private scope is missing from the scope store
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentWithoutScope {
    pub agent_id: String,
    pub agent_name: String,
    pub scope_id: String,
}

/// An agent whose stored team or org id does not match its scope chain
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentWithStaleIds {
    pub agent_id: String,
    pub agent_name: String,
    pub team_id: String,
    pub org_id: String,
}

/// A scope id that holds memories but is not in the scope store
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownScope {
    pub scope_id: ScopeId,
    /// Memories in it, soft-deleted ones included
    pub memories: usize,
    /// Name of the org scope `apply` creates for it
    pub recovered_name: String,
}

/// What [`repair_store`] found, and changed when applied
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairReport {
    /// Whether the changes were made (false for a dry run)
    pub applied: bool,
    pub agents_without_scope: Vec<AgentWithoutScope>,
    pub agents_with_stale_ids: Vec<AgentWithStaleIds>,
    pub unknown_scopes: Vec<UnknownScope>,
}

impl RepairReport {
    /// Whether the store needed (or got) any change
    pub fn is_clean(&self) -> bool {
        self.agents_without_scope.is_empty()
            && self.agents_with_stale_ids.is_empty()
            && self.unknown_scopes.is_empty()
    }
}

/// Find, and with `apply` fix, rows orphaned by older versions (see the module docs)
pub async fn repair_store(state: &AppState, apply: bool) -> ApiResult<RepairReport> {
    let mut report = RepairReport {
        applied: apply,
        ..RepairReport::default()
    };
    let internal = |what: &str, e: aidb_memory::MemoryError| {
        ApiError::internal(format!("Failed to {}: {}", what, e))
    };
    let scopes = &state.scope_store;
    scopes
        .init_defaults()
        .map_err(|e| internal("create the global scope", e))?;

    // 1. Agents whose private scope was never created. A dry run plans the same scopes, so
    //    step 3 does not report their memories as stranded either.
    let mut created: HashSet<String> = HashSet::new();
    let agents = state
        .agent_store
        .list()
        .map_err(|e| internal("list agents", e))?;
    for agent in &agents {
        let known = scopes
            .get(&agent.private_scope_id)
            .map_err(|e| internal("read a scope", e))?
            .is_some();
        if known || ScopeStore::scope_id_for(&agent.private_scope_id).is_none() {
            continue;
        }
        report.agents_without_scope.push(AgentWithoutScope {
            agent_id: agent.id.clone(),
            agent_name: agent.name.clone(),
            scope_id: agent.private_scope_id.clone(),
        });
        created.insert(agent.private_scope_id.clone());
        if apply {
            let scope = StoredScope::with_id(
                agent.private_scope_id.clone(),
                format!("agent:{}", agent.name),
                "agent".to_string(),
                Some(GLOBAL_SCOPE_KEY.to_string()),
                format!(
                    "Private scope of agent {}, recreated by `aidb repair`",
                    agent.name
                ),
            );
            scopes
                .store(&scope)
                .map_err(|e| internal("store a scope", e))?;
        }
    }

    // 2. Agents whose team and org ids are not their chain's (older versions stored random ids)
    for agent in &agents {
        let chain = resolve_scope_chain(state, agent);
        let team_id = chain.team_scope.map(|s| s.to_string()).unwrap_or_default();
        let org_id = chain.org_scope.map(|s| s.to_string()).unwrap_or_default();
        if agent.team_id == team_id && agent.org_id == org_id {
            continue;
        }
        report.agents_with_stale_ids.push(AgentWithStaleIds {
            agent_id: agent.id.clone(),
            agent_name: agent.name.clone(),
            team_id: agent.team_id.clone(),
            org_id: agent.org_id.clone(),
        });
        if apply {
            let mut fixed = agent.clone();
            fixed.team_id = team_id;
            fixed.org_id = org_id;
            state
                .agent_store
                .update(&fixed)
                .map_err(|e| internal("update an agent", e))?;
        }
    }

    // 3. Memories in scope ids the scope store does not know
    let memories = state
        .memory
        .store()
        .query(MemoryQuery::all().with_deleted(true).with_limit(usize::MAX))
        .await?;
    let mut unknown: BTreeMap<String, (ScopeId, usize)> = BTreeMap::new();
    for memory in &memories {
        let key = ScopeStore::key_for(memory.scope_id);
        if let Some(entry) = unknown.get_mut(&key) {
            entry.1 += 1;
            continue;
        }
        if created.contains(&key) {
            continue;
        }
        let known = scopes
            .get(&key)
            .map_err(|e| internal("read a scope", e))?
            .is_some();
        if !known {
            unknown.insert(key, (memory.scope_id, 1));
        }
    }
    for (key, (scope_id, count)) in unknown {
        let recovered_name = format!("recovered-{}", &key[..8.min(key.len())]);
        if apply {
            let scope = StoredScope::with_id(
                key,
                recovered_name.clone(),
                "org".to_string(),
                Some(GLOBAL_SCOPE_KEY.to_string()),
                format!(
                    "Recreated by `aidb repair`: {} memory(ies) were stored in this scope id, \
                     which the scope store did not know",
                    count
                ),
            );
            scopes
                .store(&scope)
                .map_err(|e| internal("store a scope", e))?;
        }
        report.unknown_scopes.push(UnknownScope {
            scope_id,
            memories: count,
            recovered_name,
        });
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestApp;
    use aidb_core::{AgentId, MemoryObject};
    use aidb_memory::StoredAgent;
    use axum::http::StatusCode;

    /// An agent as versions before the access fixes stored it: a private scope that was never
    /// created, and random team and org ids
    fn legacy_agent(state: &AppState) -> StoredAgent {
        let now = chrono::Utc::now().to_rfc3339();
        let agent = StoredAgent {
            id: uuid::Uuid::new_v4().to_string(),
            name: "legacy".to_string(),
            org_id: uuid::Uuid::new_v4().to_string(),
            team_id: uuid::Uuid::new_v4().to_string(),
            private_scope_id: uuid::Uuid::new_v4().to_string(),
            status: "active".to_string(),
            capabilities: vec!["read".to_string(), "write".to_string()],
            token_hash: crate::auth::hash_token("tok_legacy"),
            created_at: now.clone(),
            last_active_at: now,
            token_expires_at: None,
        };
        state.agent_store.put(&agent).unwrap();
        agent
    }

    #[tokio::test]
    async fn test_repair_is_a_dry_run_until_applied_and_then_idempotent() {
        let t = TestApp::new().await;
        let agent = legacy_agent(&t.state);
        // Memories stored in a scope id nobody created, as the REST API once allowed
        let orphan_scope = ScopeId::new();
        for i in 0..3 {
            let memory = MemoryObject::text(orphan_scope, AgentId::new(), format!("orphan {}", i));
            t.state.memory.remember(memory).await.unwrap();
        }
        // ...and one in the legacy agent's own never-created scope
        let private = ScopeStore::scope_id_for(&agent.private_scope_id).unwrap();
        t.state
            .memory
            .remember(MemoryObject::text(private, AgentId::new(), "mine"))
            .await
            .unwrap();

        // Dry run: reported, nothing changed
        let report = repair_store(&t.state, false).await.unwrap();
        assert!(!report.applied);
        assert_eq!(report.agents_without_scope.len(), 1);
        assert_eq!(report.agents_without_scope[0].agent_id, agent.id);
        assert!(report
            .agents_with_stale_ids
            .iter()
            .any(|a| a.agent_id == agent.id));
        assert_eq!(report.unknown_scopes.len(), 1, "{:#?}", report);
        assert_eq!(report.unknown_scopes[0].scope_id, orphan_scope);
        assert_eq!(report.unknown_scopes[0].memories, 3);
        let orphan_uri = format!("/api/v1/scopes/{}", orphan_scope);
        let (status, _) = t.send("GET", &orphan_uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Apply: the scopes exist, with their memories, and the legacy agent reaches its own
        let report = repair_store(&t.state, true).await.unwrap();
        assert!(report.applied);
        let (status, scope) = t.send("GET", &orphan_uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(scope["scope_type"], "org");
        assert_eq!(scope["memory_count"], 3);
        let (status, list) = t
            .send_as(
                Some("tok_legacy"),
                "POST",
                "/api/v1/memories/list",
                Some(serde_json::json!({})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["total"], 1);
        let agent_uri = format!("/api/v1/agents/{}", agent.id);
        let (_, stored) = t.send("GET", &agent_uri, None).await;
        assert_eq!(stored["team_id"], "");
        assert_eq!(stored["org_id"], "");

        // A second run has nothing left to do
        let report = repair_store(&t.state, true).await.unwrap();
        assert!(report.is_clean(), "{:#?}", report);
    }
}
