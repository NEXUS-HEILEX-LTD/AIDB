//! Persistent storage for Scope entities
//!
//! Stores scopes in RocksDB using the scopes column family.

use aidb_core::{ScopeChain, ScopeId};
use aidb_storage::{cf, KvStore};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use crate::error::MemoryResult;
use crate::MemoryError;

/// Stored scope record with all fields for serialization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredScope {
    pub id: String,
    pub name: String,
    pub scope_type: String, // "global", "org", "team", "agent"
    pub parent_id: Option<String>,
    pub description: String,
    pub created_at: String,
    pub updated_at: String,
}

impl StoredScope {
    /// Create a new stored scope with a generated ID
    pub fn new(
        name: String,
        scope_type: String,
        parent_id: Option<String>,
        description: String,
    ) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            scope_type,
            parent_id,
            description,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// Create a new stored scope with a specific ID (for global scope)
    pub fn with_id(
        id: String,
        name: String,
        scope_type: String,
        parent_id: Option<String>,
        description: String,
    ) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id,
            name,
            scope_type,
            parent_id,
            description,
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

/// Id the scopes API uses for the global scope (memories use [`ScopeId::global`])
pub const GLOBAL_SCOPE_KEY: &str = "global";

/// Scope types, from the most public (Global) to the most private (Agent)
pub const SCOPE_TYPES: [&str; 4] = ["global", "org", "team", "agent"];

/// Level of a scope type in the hierarchy: global 0, org 1, team 2, agent 3
///
/// A scope's parent must have a lower level, so an org sits under Global, a team under an
/// org or Global, and an agent scope under a team, an org or Global.
pub fn scope_type_level(scope_type: &str) -> Option<usize> {
    SCOPE_TYPES.iter().position(|t| *t == scope_type)
}

/// Deepest a parent chain can be: one scope per level
const MAX_SCOPE_DEPTH: usize = SCOPE_TYPES.len();

/// Persistent storage for scopes
pub struct ScopeStore {
    kv: Arc<KvStore>,
}

impl ScopeStore {
    /// Create a new scope store backed by the given KvStore
    pub fn new(kv: Arc<KvStore>) -> Self {
        Self { kv }
    }

    /// Store a scope
    pub fn store(&self, scope: &StoredScope) -> MemoryResult<()> {
        let key = &scope.id;
        let value = serde_json::to_vec(scope)
            .map_err(|e| MemoryError::Internal(format!("Failed to serialize scope: {}", e)))?;

        self.kv.put(cf::SCOPES, key.as_bytes(), &value)?;
        Ok(())
    }

    /// Get a scope by ID
    pub fn get(&self, id: &str) -> MemoryResult<Option<StoredScope>> {
        let value = self.kv.get(cf::SCOPES, id.as_bytes())?;

        match value {
            Some(bytes) => {
                let stored: StoredScope = serde_json::from_slice(&bytes).map_err(|e| {
                    MemoryError::Internal(format!("Failed to deserialize scope: {}", e))
                })?;
                Ok(Some(stored))
            }
            None => Ok(None),
        }
    }

    /// List all scopes
    pub fn list(&self) -> MemoryResult<Vec<StoredScope>> {
        let entries = self.kv.scan_prefix(cf::SCOPES, b"")?;

        let mut scopes = Vec::new();
        for (_key, value) in entries {
            let stored: StoredScope = serde_json::from_slice(&value).map_err(|e| {
                MemoryError::Internal(format!("Failed to deserialize scope: {}", e))
            })?;
            scopes.push(stored);
        }

        Ok(scopes)
    }

    /// Delete a scope by ID
    pub fn delete(&self, id: &str) -> MemoryResult<()> {
        self.kv.delete(cf::SCOPES, id.as_bytes())?;
        Ok(())
    }

    /// Update a scope
    pub fn update(&self, stored: &StoredScope) -> MemoryResult<()> {
        let value = serde_json::to_vec(stored)
            .map_err(|e| MemoryError::Internal(format!("Failed to serialize scope: {}", e)))?;

        self.kv.put(cf::SCOPES, stored.id.as_bytes(), &value)?;
        Ok(())
    }

    /// The stored id of a scope: "global" for [`ScopeId::global`], otherwise the UUID
    pub fn key_for(scope: ScopeId) -> String {
        if scope == ScopeId::global() {
            GLOBAL_SCOPE_KEY.to_string()
        } else {
            scope.0.to_string()
        }
    }

    /// The [`ScopeId`] memories use for a stored scope id ("global" or a UUID)
    pub fn scope_id_for(id: &str) -> Option<ScopeId> {
        if id == GLOBAL_SCOPE_KEY {
            return Some(ScopeId::global());
        }
        id.parse::<Uuid>().ok().map(ScopeId)
    }

    /// Normalize a scope id from a request: the global scope's UUID becomes "global"
    pub fn normalize_id(id: &str) -> String {
        match Self::scope_id_for(id) {
            Some(scope) => Self::key_for(scope),
            None => id.to_string(),
        }
    }

    /// Get the stored scope for a [`ScopeId`]
    pub fn get_by_scope_id(&self, scope: ScopeId) -> MemoryResult<Option<StoredScope>> {
        self.get(&Self::key_for(scope))
    }

    /// The ancestors of a scope, nearest first
    ///
    /// Stops at a missing parent; a cycle or a chain deeper than the hierarchy is an error.
    pub fn ancestors(&self, id: &str) -> MemoryResult<Vec<StoredScope>> {
        let mut ancestors: Vec<StoredScope> = Vec::new();
        let mut parent = match self.get(id)? {
            Some(scope) => scope.parent_id,
            None => return Ok(ancestors),
        };
        while let Some(parent_id) = parent {
            if parent_id == id || ancestors.iter().any(|a| a.id == parent_id) {
                return Err(MemoryError::invalid_hierarchy(format!(
                    "Scope {} has a parent cycle",
                    id
                )));
            }
            if ancestors.len() >= MAX_SCOPE_DEPTH {
                return Err(MemoryError::invalid_hierarchy(format!(
                    "Scope {} is nested deeper than the scope hierarchy allows",
                    id
                )));
            }
            match self.get(&parent_id)? {
                Some(scope) => {
                    parent = scope.parent_id.clone();
                    ancestors.push(scope);
                }
                None => break,
            }
        }
        Ok(ancestors)
    }

    /// The scope chain of an agent whose private scope is `private_scope`
    ///
    /// The private scope's team and org ancestors fill the chain's team and org slots, so an
    /// agent reads its own scope, its team's, its org's and Global, and writes all but Global.
    /// A private scope that is not stored gives a chain of just that scope and Global.
    pub fn resolve_chain(&self, private_scope: ScopeId) -> MemoryResult<ScopeChain> {
        let mut chain = ScopeChain::new(Some(private_scope), None, None);
        for ancestor in self.ancestors(&Self::key_for(private_scope))? {
            let scope_id = Self::scope_id_for(&ancestor.id);
            match ancestor.scope_type.as_str() {
                "team" if chain.team_scope.is_none() => chain.team_scope = scope_id,
                "org" if chain.org_scope.is_none() => chain.org_scope = scope_id,
                _ => {}
            }
        }
        Ok(chain)
    }

    /// Initialize default scopes if they don't exist
    pub fn init_defaults(&self) -> MemoryResult<()> {
        // Check if global scope exists
        if self.get("global")?.is_none() {
            let global = StoredScope::with_id(
                "global".to_string(),
                "Global".to_string(),
                "global".to_string(),
                None,
                "Shared knowledge accessible to all agents".to_string(),
            );
            self.store(&global)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn scoped(
        store: &ScopeStore,
        name: &str,
        scope_type: &str,
        parent: Option<&StoredScope>,
    ) -> StoredScope {
        let scope = StoredScope::new(
            name.to_string(),
            scope_type.to_string(),
            parent.map(|p| p.id.clone()),
            String::new(),
        );
        store.store(&scope).unwrap();
        scope
    }

    #[test]
    fn test_resolve_chain_follows_parents() {
        let dir = TempDir::new().unwrap();
        let store = ScopeStore::new(Arc::new(KvStore::open(dir.path()).unwrap()));
        store.init_defaults().unwrap();
        let global = store.get(GLOBAL_SCOPE_KEY).unwrap().unwrap();
        let org = scoped(&store, "org", "org", Some(&global));
        let team = scoped(&store, "team", "team", Some(&org));
        let private = scoped(&store, "agent", "agent", Some(&team));

        let private_id = ScopeStore::scope_id_for(&private.id).unwrap();
        let chain = store.resolve_chain(private_id).unwrap();
        assert_eq!(chain.agent_scope, Some(private_id));
        assert_eq!(chain.team_scope, ScopeStore::scope_id_for(&team.id));
        assert_eq!(chain.org_scope, ScopeStore::scope_id_for(&org.id));

        // An agent placed straight under Global has no team or org
        let solo = scoped(&store, "solo", "agent", Some(&global));
        let solo_id = ScopeStore::scope_id_for(&solo.id).unwrap();
        let chain = store.resolve_chain(solo_id).unwrap();
        assert_eq!(chain.own_scopes(), vec![solo_id]);

        // A private scope that was never stored still gives the agent its own scope
        let missing = ScopeId::new();
        let chain = store.resolve_chain(missing).unwrap();
        assert_eq!(chain.own_scopes(), vec![missing]);
    }

    #[test]
    fn test_global_scope_id_mapping() {
        assert_eq!(ScopeStore::key_for(ScopeId::global()), "global");
        assert_eq!(ScopeStore::scope_id_for("global"), Some(ScopeId::global()));
        assert_eq!(
            ScopeStore::normalize_id(&ScopeId::global().to_string()),
            "global"
        );
        assert_eq!(ScopeStore::scope_id_for("default"), None);
        assert_eq!(scope_type_level("org"), Some(1));
        assert_eq!(scope_type_level("planet"), None);
    }

    fn create_test_scope() -> StoredScope {
        StoredScope::new(
            "Test Scope".to_string(),
            "team".to_string(),
            Some("org-123".to_string()),
            "A test scope".to_string(),
        )
    }

    #[test]
    fn test_scope_store_persists_scope() {
        // Create a temp directory for the KV store
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = ScopeStore::new(kv);

        // Create and store a scope
        let scope = create_test_scope();
        let scope_id = scope.id.clone();
        store.store(&scope).unwrap();

        // Retrieve it and verify
        let retrieved = store.get(&scope_id).unwrap();
        assert!(retrieved.is_some());

        let stored = retrieved.unwrap();
        assert_eq!(stored.name, "Test Scope");
        assert_eq!(stored.scope_type, "team");
        assert_eq!(stored.parent_id, Some("org-123".to_string()));
        assert_eq!(stored.description, "A test scope");
    }

    #[test]
    fn test_scope_store_lists_scopes() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = ScopeStore::new(kv);

        // Create multiple scopes
        let scope1 = create_test_scope();
        let scope2 = create_test_scope();

        store.store(&scope1).unwrap();
        store.store(&scope2).unwrap();

        // List all scopes
        let scopes = store.list().unwrap();
        assert_eq!(scopes.len(), 2);
    }

    #[test]
    fn test_scope_store_deletes_scope() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = ScopeStore::new(kv);

        let scope = create_test_scope();
        let scope_id = scope.id.clone();
        store.store(&scope).unwrap();

        // Verify it exists
        assert!(store.get(&scope_id).unwrap().is_some());

        // Delete it
        store.delete(&scope_id).unwrap();

        // Verify it's gone
        assert!(store.get(&scope_id).unwrap().is_none());
    }

    #[test]
    fn test_scope_store_updates_scope() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = ScopeStore::new(kv);

        let scope = create_test_scope();
        let scope_id = scope.id.clone();
        store.store(&scope).unwrap();

        // Get and update
        let mut stored = store.get(&scope_id).unwrap().unwrap();
        stored.name = "Updated Scope".to_string();
        stored.description = "Updated description".to_string();

        store.update(&stored).unwrap();

        // Verify the update
        let retrieved = store.get(&scope_id).unwrap().unwrap();
        assert_eq!(retrieved.name, "Updated Scope");
        assert_eq!(retrieved.description, "Updated description");
    }

    #[test]
    fn test_scope_store_persists_across_reopen() {
        let dir = TempDir::new().unwrap();
        let scope_id: String;

        // First: create and store
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = ScopeStore::new(kv);
            let scope = create_test_scope();
            scope_id = scope.id.clone();
            store.store(&scope).unwrap();
        }

        // Second: reopen and verify persistence
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = ScopeStore::new(kv);

            let retrieved = store.get(&scope_id).unwrap();
            assert!(
                retrieved.is_some(),
                "Scope should persist after reopening KvStore"
            );

            let stored = retrieved.unwrap();
            assert_eq!(stored.name, "Test Scope");
            assert_eq!(stored.scope_type, "team");
        }
    }

    #[test]
    fn test_scope_store_init_defaults() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = ScopeStore::new(kv);

        // Initialize defaults
        store.init_defaults().unwrap();

        // Verify global scope was created
        let global = store.get("global").unwrap();
        assert!(global.is_some());

        let scope = global.unwrap();
        assert_eq!(scope.id, "global");
        assert_eq!(scope.name, "Global");
        assert_eq!(scope.scope_type, "global");
        assert!(scope.parent_id.is_none());
    }
}
