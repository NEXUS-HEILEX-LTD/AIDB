//! AIDB Memory Layer - Hierarchical scope-based memory management
//!
//! This crate implements the memory layer for AIDB, providing:
//! - Scope hierarchy management (Global > Org > Team > Agent)
//! - Memory store operations (remember, recall, promote, forget)
//! - Routing of operations to correct scopes
//! - Thread-safe concurrent access
//!
//! # Architecture
//!
//! The memory layer sits between the query layer and the storage and vector layers:
//!
//! ```text
//! Query Layer
//!     ↓
//! Memory Layer (this crate)
//!     ├── Scope Management
//!     ├── Memory Store
//!     └── Router
//!         ↓
//! Storage + Vector Layers
//! ```
//!
//! # Core Operations
//!
//! - `remember(scope, data)` - Store memory to a specific scope
//! - `recall(scopes[], query)` - Query across multiple scopes with hierarchy
//! - `promote(data, target_scope)` - Move data up the hierarchy
//! - `forget(data)` - Soft delete with TTL
//!
//! # Example
//!
//! ```no_run
//! use aidb_memory::{MemoryLayer, MemoryQuery};
//! use aidb_core::{MemoryObject, ScopeId, AgentId, CapabilityToken};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Create memory layer
//! let memory = MemoryLayer::new().await?;
//!
//! // Remember something in agent's private scope
//! let scope = ScopeId::new();
//! let agent = AgentId::new();
//! let obj = MemoryObject::text(scope, agent, "Important fact");
//! memory.remember(obj).await?;
//!
//! // Recall across accessible scopes
//! let token = create_token(); // CapabilityToken with scope chain
//! let query = MemoryQuery::text("Important");
//! let results = memory.recall(&token, query).await?;
//! # Ok(())
//! # }
//! # fn create_token() -> CapabilityToken { unimplemented!() }
//! ```

mod agent_store;
pub mod archive;
mod audit_store;
pub mod decay;
mod error;
mod policy_store;
mod router;
mod scope;
mod scope_store;
mod store;

pub use agent_store::{AgentStore, StoredAgent};
pub use archive::{ArchiveManager, ArchiveStats, ArchivedMemory};
pub use audit_store::{AuditQuery, AuditStore, StoredAuditEntry};
pub use decay::{calculate_decay_score, determine_tier, DecayConfig};
pub use error::{MemoryError, MemoryResult};
pub use policy_store::{PolicyStore, StoredCondition, StoredPolicy};
pub use router::{MemoryRouter, QueryFilter, RouterStats};
pub use scope::{ScopeManager, ScopeStats};
pub use scope_store::{scope_type_level, ScopeStore, StoredScope, GLOBAL_SCOPE_KEY, SCOPE_TYPES};
pub use store::{
    MemoryQuery, MemoryStore, MemoryStoreConfig, StoreHealth, StoreStats, TierCounts, WalCheckpoint,
};

use aidb_core::{CapabilityToken, MemoryId, MemoryObject, ScopeId};
use std::path::Path;
use std::sync::Arc;

/// The main memory layer interface
///
/// This is the primary entry point for interacting with the memory system.
/// It coordinates between scope management, storage, and routing.
#[derive(Clone)]
pub struct MemoryLayer {
    scope_manager: Arc<ScopeManager>,
    store: Arc<MemoryStore>,
    router: Arc<MemoryRouter>,
}

impl MemoryLayer {
    /// Create a throwaway memory layer, stored in a temporary directory that is deleted when
    /// the layer is dropped
    pub async fn new() -> MemoryResult<Self> {
        let scope_manager = Arc::new(ScopeManager::new());
        let store = Arc::new(MemoryStore::new().await?);
        let router = Arc::new(MemoryRouter::new(
            Arc::clone(&scope_manager),
            Arc::clone(&store),
        ));

        Ok(Self {
            scope_manager,
            store,
            router,
        })
    }

    /// Create a new memory layer with custom configuration
    ///
    /// # Arguments
    /// * `data_dir` - Directory for persistent storage (KV store, WAL, indexes)
    ///
    /// # Example
    /// ```no_run
    /// use aidb_memory::MemoryLayer;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let memory = MemoryLayer::with_data_dir("./my-data").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn with_data_dir(data_dir: impl AsRef<Path>) -> MemoryResult<Self> {
        let config = MemoryStoreConfig::new(data_dir);
        Self::with_config(config).await
    }

    /// Create a new memory layer with full configuration control
    ///
    /// # Arguments
    /// * `config` - Complete store configuration including vector dimensions,
    ///   HNSW parameters, WAL settings, etc.
    pub async fn with_config(config: MemoryStoreConfig) -> MemoryResult<Self> {
        let scope_manager = Arc::new(ScopeManager::new());
        let store = Arc::new(MemoryStore::with_config(config).await?);
        let router = Arc::new(MemoryRouter::new(
            Arc::clone(&scope_manager),
            Arc::clone(&store),
        ));

        Ok(Self {
            scope_manager,
            store,
            router,
        })
    }

    /// Store a memory object to its designated scope, without an access check
    ///
    /// The object's `scope_id` determines where it will be stored. This is for trusted
    /// callers that do their own checks (the MCP server, imports); use [`Self::remember_as`]
    /// to store on behalf of an agent.
    pub async fn remember(&self, memory: MemoryObject) -> MemoryResult<MemoryId> {
        self.store.store(memory).await
    }

    /// Store a memory object on behalf of the token's agent
    ///
    /// Fails with an access error unless the token may write to the memory's scope: one of
    /// its own agent, team or org scopes, or any scope with an admin capability.
    pub async fn remember_as(
        &self,
        token: &CapabilityToken,
        memory: MemoryObject,
    ) -> MemoryResult<MemoryId> {
        self.router.remember(token, memory).await
    }

    /// Recall memories across accessible scopes
    ///
    /// The capability token determines which scopes can be searched.
    /// Results are returned in order of relevance.
    pub async fn recall(
        &self,
        token: &CapabilityToken,
        query: MemoryQuery,
    ) -> MemoryResult<Vec<MemoryObject>> {
        self.router.query(token, query).await
    }

    /// Promote a memory to a higher scope in the hierarchy
    ///
    /// Copies the memory from a more private scope (e.g., Agent) to an ancestor scope (e.g.,
    /// Team or Org) and returns the copy's id. The token must be able to read the memory,
    /// hold the promote capability (or an admin one) and be able to write the target.
    pub async fn promote(
        &self,
        token: &CapabilityToken,
        memory_id: MemoryId,
        target_scope: ScopeId,
    ) -> MemoryResult<MemoryId> {
        self.router.promote(token, memory_id, target_scope).await
    }

    /// Soft-delete a memory with TTL
    ///
    /// The memory is marked as deleted and will be permanently removed
    /// after the TTL expires (default: 30 days).
    pub async fn forget(&self, token: &CapabilityToken, memory_id: MemoryId) -> MemoryResult<()> {
        self.router.forget(token, memory_id).await
    }

    /// Get a specific memory by ID
    pub async fn get(
        &self,
        token: &CapabilityToken,
        memory_id: MemoryId,
    ) -> MemoryResult<Option<MemoryObject>> {
        self.router.get(token, memory_id).await
    }

    /// Update an existing memory
    pub async fn update(&self, token: &CapabilityToken, memory: MemoryObject) -> MemoryResult<()> {
        self.router.update(token, memory).await
    }

    /// Access the scope manager for administrative operations
    pub fn scope_manager(&self) -> &ScopeManager {
        &self.scope_manager
    }

    /// Access the underlying store (for advanced operations)
    pub fn store(&self) -> &MemoryStore {
        &self.store
    }

    /// Access the router (for advanced query operations)
    pub fn router(&self) -> &MemoryRouter {
        &self.router
    }

    /// Sync all pending writes to disk for durability
    ///
    /// This ensures all data written via `remember()` or `update()` is
    /// durable and will survive a crash.
    pub fn sync(&self) -> MemoryResult<()> {
        self.store.sync()
    }

    /// Clean up expired memories
    ///
    /// Permanently removes memories that have passed their TTL, including soft-deleted ones
    /// whose retention ran out. Each removal is logged to the WAL first, so it survives a
    /// restart. [`spawn_cleanup`] runs this periodically.
    pub async fn cleanup(&self) -> usize {
        self.store.cleanup_expired().await
    }
}

/// Run [`MemoryLayer::cleanup`] and a decay refresh ([`MemoryStore::refresh_decay`]) every
/// `interval` in a background task
///
/// The first run happens one interval after the call. Abort the returned handle to stop it.
pub fn spawn_cleanup(
    memory: Arc<MemoryLayer>,
    interval: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick completes immediately
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let purged = memory.cleanup().await;
            if purged > 0 {
                tracing::info!("Expiry cleanup purged {} memories", purged);
            }
            // Scores decay with time: move memories between Hot, Warm and Cold
            match memory.store().refresh_decay(&DecayConfig::default()) {
                Ok(counts) if counts.updated > 0 => tracing::info!(
                    "Decay refresh: {} hot, {} warm, {} cold ({} updated)",
                    counts.hot,
                    counts.warm,
                    counts.cold,
                    counts.updated
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!("Decay refresh failed: {}", e),
            }
        }
    })
}

/// Checkpoint the WAL every `interval` in a background task, deleting sealed segments older
/// than `retention` (see [`MemoryStore::checkpoint_wal`])
///
/// The first run happens one interval after the call. Abort the returned handle to stop it.
pub fn spawn_wal_checkpoints(
    memory: Arc<MemoryLayer>,
    interval: std::time::Duration,
    retention: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let store = Arc::clone(&memory);
            // Checkpointing syncs files: keep it off the async worker threads
            let result =
                tokio::task::spawn_blocking(move || store.store().checkpoint_wal(retention)).await;
            match result {
                Ok(Ok(done)) if done.sequence.is_some() || done.removed_segments > 0 => {
                    tracing::info!(
                        "WAL checkpoint {:?}, {} old segment(s) removed",
                        done.sequence,
                        done.removed_segments
                    )
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!("WAL checkpoint failed: {}", e),
                Err(e) => tracing::warn!("WAL checkpoint task failed: {}", e),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::{Agent, AgentId, OrgId, Scope, TeamId};

    async fn setup_test_environment() -> (MemoryLayer, CapabilityToken, ScopeId) {
        let memory = MemoryLayer::new().await.unwrap();

        // Create scope hierarchy
        let org = Scope::new_org(OrgId::new().0, "Test Org");
        let team = Scope::new_team(&org, TeamId::new().0, "Test Team");
        let agent_scope = Scope::new_agent(&team, AgentId::new().0);

        // Note: global scope is pre-registered by ScopeManager::new()
        memory
            .scope_manager
            .register_scope(org.clone())
            .await
            .unwrap();
        memory
            .scope_manager
            .register_scope(team.clone())
            .await
            .unwrap();
        memory
            .scope_manager
            .register_scope(agent_scope.clone())
            .await
            .unwrap();

        // Create capability token
        let agent = Agent::new(OrgId::new(), TeamId::new(), "Test Agent", agent_scope.id);
        let token = CapabilityToken::new(&agent, team.id, org.id);

        (memory, token, agent_scope.id)
    }

    #[tokio::test]
    async fn test_remember_and_recall() {
        let (memory, token, scope_id) = setup_test_environment().await;

        // Remember a fact
        let obj = MemoryObject::text(scope_id, token.agent_id, "The sky is blue");
        let id = memory.remember(obj).await.unwrap();

        // Recall it
        let query = MemoryQuery::text("sky");
        let results = memory.recall(&token, query).await.unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, id);
        assert_eq!(results[0].as_text(), Some("The sky is blue"));
    }

    #[tokio::test]
    async fn test_spawned_cleanup_purges_expired_memories() {
        let dir = tempfile::TempDir::new().unwrap();
        let memory = Arc::new(MemoryLayer::with_data_dir(dir.path()).await.unwrap());
        let mut expired = MemoryObject::text(ScopeId::global(), AgentId::new(), "stale");
        expired.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        let id = memory.remember(expired).await.unwrap();

        let task = spawn_cleanup(Arc::clone(&memory), std::time::Duration::from_millis(20));
        let mut gone = false;
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            if memory.store().get(id).await.unwrap().is_none() {
                gone = true;
                break;
            }
        }
        task.abort();
        assert!(
            gone,
            "the scheduled cleanup never purged the expired memory"
        );
    }

    #[tokio::test]
    async fn test_forget() {
        let (memory, token, scope_id) = setup_test_environment().await;

        // Remember and then forget
        let obj = MemoryObject::text(scope_id, token.agent_id, "Temporary");
        let id = memory.remember(obj).await.unwrap();

        memory.forget(&token, id).await.unwrap();

        // Should not be retrievable
        let result = memory.get(&token, id).await.unwrap();
        assert!(result.is_none() || result.unwrap().deleted);
    }
}
