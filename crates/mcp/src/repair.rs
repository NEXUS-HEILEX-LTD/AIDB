//! One-off repair of an MCP store written by early versions
//!
//! `KnowledgeGraphManager` stores every entity under one scope id, kept in the store's
//! metadata. Early versions made a new random scope id in every process, so each entity
//! kept the per-session scope of the process that saved it. Text search only looks in the
//! current default scope, so those entities dropped out of `search_nodes`' text fallback.
//!
//! [`repair_mcp_store`] reports the entities outside the default scope and, with `apply`,
//! moves them into it (creating the default scope id if the store has none yet). Entity
//! content, owners and entity scopes are unchanged. The aidb-mcp server must not be running:
//! RocksDB lets only one process open the store.

use std::collections::BTreeMap;
use std::path::Path;

use aidb_core::ScopeId;
use aidb_memory::{MemoryLayer, MemoryQuery, MemoryStoreConfig};
use aidb_storage::kv::cf;
use uuid::Uuid;

use crate::error::{McpError, McpResult};
use crate::graph_manager::{
    load_or_create_default_scope, DEFAULT_EMBEDDING_DIMENSIONS, DEFAULT_SCOPE_KEY,
};

/// What [`repair_mcp_store`] found, and changed when applied
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpRepairReport {
    /// Whether the changes were made (false for a dry run)
    pub applied: bool,
    /// The store's default scope id; None in a dry run of a store that has none yet
    pub default_scope: Option<ScopeId>,
    /// Entities stored in total, soft-deleted ones included
    pub entities: usize,
    /// Entities outside the default scope, per old scope id
    pub stale_scopes: BTreeMap<String, usize>,
}

impl McpRepairReport {
    /// Entities outside the default scope
    pub fn stale_entities(&self) -> usize {
        self.stale_scopes.values().sum()
    }
}

/// Find, and with `apply` move, entities stored outside the default scope (see the module docs)
pub async fn repair_mcp_store(data_dir: &Path, apply: bool) -> McpResult<McpRepairReport> {
    let config = MemoryStoreConfig::new(data_dir)
        .with_dimensions(DEFAULT_EMBEDDING_DIMENSIONS)
        .with_wal(true);
    let memory = MemoryLayer::with_config(config).await?;

    let default_scope = if apply {
        Some(load_or_create_default_scope(&memory)?)
    } else {
        memory
            .store()
            .kv()
            .get(cf::METADATA, DEFAULT_SCOPE_KEY)
            .map_err(|e| McpError::Storage(format!("Failed to read default scope id: {}", e)))?
            .and_then(|bytes| {
                std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|s| Uuid::parse_str(s).ok())
            })
            .map(ScopeId)
    };

    let all = memory
        .store()
        .query(MemoryQuery::all().with_deleted(true).with_limit(usize::MAX))
        .await?;
    let mut report = McpRepairReport {
        applied: apply,
        default_scope,
        entities: all.len(),
        ..McpRepairReport::default()
    };

    for mut entity in all {
        if Some(entity.scope_id) == default_scope {
            continue;
        }
        *report
            .stale_scopes
            .entry(entity.scope_id.to_string())
            .or_default() += 1;
        if let (true, Some(target)) = (apply, default_scope) {
            entity.scope_id = target;
            entity.version += 1;
            entity.updated_at = chrono::Utc::now();
            memory.store().update(entity).await?;
        }
    }
    memory.sync()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph_manager::KnowledgeGraphManager;
    use crate::types::{AgentContext, GraphEntity};
    use tempfile::TempDir;

    fn entity(name: &str, observation: &str) -> GraphEntity {
        GraphEntity {
            name: name.to_string(),
            entity_type: "Entity".to_string(),
            observations: vec![observation.to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        }
    }

    #[tokio::test]
    async fn test_entities_from_old_session_scopes_are_moved_back() {
        let dir = TempDir::new().unwrap();
        let ctx = AgentContext::admin();

        // Save two entities, then put one back in a per-session scope, as older versions left it
        {
            let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
                .await
                .unwrap();
            manager
                .create_entities(
                    vec![
                        entity("Entity_Old", "mentions the quokka protocol"),
                        entity("Entity_New", "current"),
                    ],
                    &ctx,
                )
                .await
                .unwrap();
            let store = manager.memory().store();
            let id = manager.entity_id("Entity_Old").unwrap();
            let mut memory = store.get(id).await.unwrap().unwrap();
            memory.scope_id = ScopeId::new();
            memory.version += 1;
            store.update(memory).await.unwrap();

            // The text-search fallback cannot see it
            let found = manager.search_nodes("quokka", &ctx).await.unwrap();
            assert!(found.entities.is_empty());
        }

        // Dry run: reported, not moved
        let report = repair_mcp_store(dir.path(), false).await.unwrap();
        assert_eq!(report.entities, 2);
        assert_eq!(report.stale_entities(), 1);
        let again = repair_mcp_store(dir.path(), false).await.unwrap();
        assert_eq!(again.stale_entities(), 1);

        // Apply, then a new session finds it by text again
        let report = repair_mcp_store(dir.path(), true).await.unwrap();
        assert!(report.applied);
        assert_eq!(report.stale_entities(), 1);
        assert_eq!(
            repair_mcp_store(dir.path(), false)
                .await
                .unwrap()
                .stale_entities(),
            0
        );

        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();
        let found = manager.search_nodes("quokka", &ctx).await.unwrap();
        assert_eq!(found.entities.len(), 1);
        assert_eq!(found.entities[0].name, "Entity_Old");
    }
}
