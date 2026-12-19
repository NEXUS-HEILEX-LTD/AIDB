//! Memory Router - Routes operations to appropriate scopes
//!
//! The MemoryRouter handles:
//! - Access control enforcement
//! - Query routing across scope hierarchy
//! - Memory promotion between scopes

use std::sync::Arc;

use tracing::{debug, info};

use aidb_core::{CapabilityToken, MemoryId, MemoryObject, ScopeId};

use crate::error::{MemoryError, MemoryResult};
use crate::scope::ScopeManager;
use crate::store::{MemoryQuery, MemoryStore};

/// Filters for memory queries
#[derive(Debug, Clone, Default)]
pub struct QueryFilter {
    /// Filter by modality
    pub modality: Option<aidb_core::Modality>,
    /// Minimum relevance score
    pub min_score: Option<f32>,
    /// Include deleted memories
    pub include_deleted: bool,
    /// Maximum results per scope
    pub limit_per_scope: Option<usize>,
    /// Time range filter (created after)
    pub created_after: Option<chrono::DateTime<chrono::Utc>>,
    /// Time range filter (created before)
    pub created_before: Option<chrono::DateTime<chrono::Utc>>,
}

impl QueryFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_modality(mut self, modality: aidb_core::Modality) -> Self {
        self.modality = Some(modality);
        self
    }

    pub fn with_min_score(mut self, score: f32) -> Self {
        self.min_score = Some(score);
        self
    }

    pub fn with_deleted(mut self, include: bool) -> Self {
        self.include_deleted = include;
        self
    }

    pub fn with_limit_per_scope(mut self, limit: usize) -> Self {
        self.limit_per_scope = Some(limit);
        self
    }

    pub fn created_after(mut self, time: chrono::DateTime<chrono::Utc>) -> Self {
        self.created_after = Some(time);
        self
    }

    pub fn created_before(mut self, time: chrono::DateTime<chrono::Utc>) -> Self {
        self.created_before = Some(time);
        self
    }
}

/// Routes memory operations with access control
pub struct MemoryRouter {
    scope_manager: Arc<ScopeManager>,
    store: Arc<MemoryStore>,
}

impl MemoryRouter {
    /// Create a new memory router
    pub fn new(scope_manager: Arc<ScopeManager>, store: Arc<MemoryStore>) -> Self {
        Self {
            scope_manager,
            store,
        }
    }

    /// Query memories across accessible scopes
    ///
    /// The token's scope chain determines which scopes can be searched.
    /// Results are aggregated across all accessible scopes.
    pub async fn query(
        &self,
        token: &CapabilityToken,
        query: MemoryQuery,
    ) -> MemoryResult<Vec<MemoryObject>> {
        if !token.has_capability(aidb_core::Capability::Read) {
            return Err(MemoryError::access_denied(
                "Token lacks the read capability",
            ));
        }

        // Admins can read every scope: query exactly the scopes asked for, or all of them
        if token.has_admin_capability() {
            return self.store.query(query).await;
        }

        // Get scopes this token can access
        let accessible_scopes = token.scope_chain.readable_scopes();

        debug!(
            "Querying {} accessible scopes for agent {:?}",
            accessible_scopes.len(),
            token.agent_id
        );

        // Build query with accessible scopes
        let scoped_query = if query.scopes.is_empty() {
            query.with_scopes(accessible_scopes)
        } else {
            // Intersect requested scopes with accessible scopes
            let filtered_scopes: Vec<ScopeId> = query
                .scopes
                .iter()
                .filter(|s| accessible_scopes.contains(s))
                .cloned()
                .collect();

            if filtered_scopes.is_empty() {
                return Err(MemoryError::access_denied("No accessible scopes in query"));
            }

            query.with_scopes(filtered_scopes)
        };

        self.store.query(scoped_query).await
    }

    /// Store a new memory after checking the token may write to its scope
    ///
    /// The memory is recorded as created by the token's agent, whatever `created_by` says,
    /// so an agent cannot plant memories in another agent's name.
    pub async fn remember(
        &self,
        token: &CapabilityToken,
        mut memory: MemoryObject,
    ) -> MemoryResult<MemoryId> {
        if !self.scope_manager.can_write(token, memory.scope_id) {
            return Err(MemoryError::access_denied(format!(
                "No write access to scope {:?}",
                memory.scope_id
            )));
        }
        memory.created_by = token.agent_id;
        self.store.store(memory).await
    }

    /// Get a specific memory with access check
    pub async fn get(
        &self,
        token: &CapabilityToken,
        memory_id: MemoryId,
    ) -> MemoryResult<Option<MemoryObject>> {
        let memory = self.store.get(memory_id).await?;

        if let Some(ref mem) = memory {
            // Check access
            if !self.scope_manager.can_access(token, mem.scope_id) {
                return Err(MemoryError::access_denied(format!(
                    "No access to scope {:?}",
                    mem.scope_id
                )));
            }
        }

        Ok(memory)
    }

    /// Update a memory with access check
    ///
    /// The author, creation time and deletion flag are kept from the stored memory: taking
    /// over another agent's memory would let the caller delete it without the delete
    /// capability, and soft-deleting goes through [`Self::forget`].
    pub async fn update(
        &self,
        token: &CapabilityToken,
        mut memory: MemoryObject,
    ) -> MemoryResult<()> {
        // Get existing memory
        let existing = self
            .store
            .get(memory.id)
            .await?
            .ok_or_else(|| MemoryError::not_found(memory.id.0))?;

        // Check write access to the memory's scope, and to the new scope if it moves
        for scope_id in [existing.scope_id, memory.scope_id] {
            if !self.scope_manager.can_write(token, scope_id) {
                return Err(MemoryError::access_denied(format!(
                    "No write access to scope {:?}",
                    scope_id
                )));
            }
        }

        // Check version
        if memory.version != existing.version + 1 {
            return Err(MemoryError::version_conflict(
                existing.version + 1,
                memory.version,
            ));
        }

        // Fields an update may not change
        memory.created_by = existing.created_by;
        memory.created_at = existing.created_at;
        memory.deleted = existing.deleted;

        // Update timestamps
        memory.updated_at = chrono::Utc::now();

        self.store.update(memory).await
    }

    /// Promote a memory to a higher scope
    ///
    /// This copies the memory to a more public scope while preserving the original in the
    /// source scope, and returns the copy's id. The caller must be able to read the source:
    /// otherwise it could publish a teammate's private memory to the team by naming its id.
    /// The copy belongs to the caller and keeps the source's expiry.
    pub async fn promote(
        &self,
        token: &CapabilityToken,
        memory_id: MemoryId,
        target_scope: ScopeId,
    ) -> MemoryResult<MemoryId> {
        // Get source memory; a memory the caller cannot read is reported as missing
        let source = self
            .store
            .get(memory_id)
            .await?
            .filter(|m| !m.deleted && self.scope_manager.can_access(token, m.scope_id))
            .ok_or_else(|| MemoryError::not_found(memory_id.0))?;

        // Validate promotion is allowed
        self.scope_manager
            .validate_promotion(token, source.scope_id, target_scope)?;

        // Create promoted copy
        let now = chrono::Utc::now();
        let mut promoted = source.clone();
        promoted.id = MemoryId::new();
        promoted.scope_id = target_scope;
        promoted.created_by = token.agent_id;
        promoted.created_at = now;
        promoted.updated_at = now;
        promoted.access_count = 0;
        promoted.version = 1;

        // Add relation to original
        promoted
            .relations
            .push(aidb_core::Edge::new("promoted_from", memory_id));

        // Store promoted memory
        let promoted_id = self.store.store(promoted).await?;

        info!(
            "Promoted memory {} to scope {:?} as {}",
            memory_id, target_scope, promoted_id
        );

        Ok(promoted_id)
    }

    /// Soft-delete a memory with access check
    pub async fn forget(&self, token: &CapabilityToken, memory_id: MemoryId) -> MemoryResult<()> {
        // Get memory
        let memory = self
            .store
            .get(memory_id)
            .await?
            .ok_or_else(|| MemoryError::not_found(memory_id.0))?;

        // Check write access to the memory's scope
        if !self.scope_manager.can_write(token, memory.scope_id) {
            return Err(MemoryError::access_denied(format!(
                "No write access to scope {:?}",
                memory.scope_id
            )));
        }

        // Others' memories need the delete capability (or an admin one)
        if memory.created_by != token.agent_id
            && !token.has_admin_capability()
            && !token.has_capability(aidb_core::Capability::Delete)
        {
            return Err(MemoryError::access_denied(
                "Deleting another agent's memory needs the delete capability",
            ));
        }

        self.store.delete(memory_id).await?;

        debug!("Forgot memory {} for agent {:?}", memory_id, token.agent_id);
        Ok(())
    }

    /// Query with additional filters
    pub async fn query_filtered(
        &self,
        token: &CapabilityToken,
        mut query: MemoryQuery,
        filter: QueryFilter,
    ) -> MemoryResult<Vec<MemoryObject>> {
        // Apply filters to query
        if let Some(modality) = filter.modality {
            query = query.with_modality(modality);
        }

        if let Some(min_score) = filter.min_score {
            query = query.with_min_score(min_score);
        }

        if filter.include_deleted {
            query = query.with_deleted(true);
        }

        // Execute query
        let results = self.query(token, query).await?;

        // Apply time filters
        let results: Vec<MemoryObject> = results
            .into_iter()
            .filter(|m| {
                if let Some(after) = filter.created_after {
                    if m.created_at < after {
                        return false;
                    }
                }
                if let Some(before) = filter.created_before {
                    if m.created_at > before {
                        return false;
                    }
                }
                true
            })
            .collect();

        Ok(results)
    }

    /// Get memories by relation
    pub async fn get_related(
        &self,
        token: &CapabilityToken,
        memory_id: MemoryId,
        relation_type: Option<&str>,
    ) -> MemoryResult<Vec<MemoryObject>> {
        // Get source memory
        let source = self
            .get(token, memory_id)
            .await?
            .ok_or_else(|| MemoryError::not_found(memory_id.0))?;

        // Filter relations by type if specified
        let target_ids: Vec<MemoryId> = source
            .relations
            .iter()
            .filter(|r| relation_type.map(|t| r.relation_type == t).unwrap_or(true))
            .map(|r| r.target_id)
            .collect();

        // Fetch related memories, leaving out those the token cannot read: one hidden
        // target must neither fail the whole call nor reveal that it exists
        let mut results = Vec::new();
        for id in target_ids {
            match self.get(token, id).await {
                Ok(Some(memory)) => results.push(memory),
                Ok(None) | Err(MemoryError::AccessDenied { .. }) => {}
                Err(e) => return Err(e),
            }
        }

        Ok(results)
    }

    /// Search for similar memories using vector similarity
    pub async fn find_similar(
        &self,
        token: &CapabilityToken,
        memory_id: MemoryId,
        limit: usize,
    ) -> MemoryResult<Vec<MemoryObject>> {
        // Get source memory
        let source = self
            .get(token, memory_id)
            .await?
            .ok_or_else(|| MemoryError::not_found(memory_id.0))?;

        // Need embeddings to find similar
        if source.embeddings.is_empty() {
            return Ok(Vec::new());
        }

        // Use first embedding for similarity search
        let embedding = source.embeddings[0].clone();

        let query = MemoryQuery::vector(embedding)
            .with_limit(limit + 1) // +1 because source will match itself
            .with_min_score(0.5);

        let results = self.query(token, query).await?;

        // Filter out source memory
        let results: Vec<MemoryObject> = results
            .into_iter()
            .filter(|m| m.id != memory_id)
            .take(limit)
            .collect();

        Ok(results)
    }

    /// Get router statistics
    pub fn stats(&self) -> RouterStats {
        RouterStats {
            scope_stats: self.scope_manager.stats(),
            store_stats: self.store.stats(),
        }
    }
}

/// Combined statistics from router components
#[derive(Debug, Clone)]
pub struct RouterStats {
    pub scope_stats: crate::scope::ScopeStats,
    pub store_stats: crate::store::StoreStats,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::{Agent, AgentId, OrgId, Scope, TeamId};

    async fn setup_test_router() -> (MemoryRouter, CapabilityToken, ScopeId) {
        let scope_manager = Arc::new(ScopeManager::new());
        let store = Arc::new(MemoryStore::new().await.unwrap());
        let router = MemoryRouter::new(Arc::clone(&scope_manager), store);

        // Create scope hierarchy
        let org = Scope::new_org(OrgId::new().0, "Test Org");
        let org_id = org.id;
        scope_manager.register_scope(org.clone()).await.unwrap();

        let team = Scope::new_team(&org, TeamId::new().0, "Test Team");
        let team_id = team.id;
        scope_manager.register_scope(team.clone()).await.unwrap();

        let agent_scope = Scope::new_agent(&team, AgentId::new().0);
        let agent_scope_id = agent_scope.id;
        scope_manager
            .register_scope(agent_scope.clone())
            .await
            .unwrap();

        // Create token
        let agent = Agent::new(OrgId::new(), TeamId::new(), "Test Agent", agent_scope_id);
        let token = CapabilityToken::new(&agent, team_id, org_id);

        (router, token, agent_scope_id)
    }

    #[tokio::test]
    async fn test_query_access_control() {
        let (router, token, scope_id) = setup_test_router().await;

        // Store a memory
        let memory = MemoryObject::text(scope_id, token.agent_id, "Test memory");
        router.store.store(memory).await.unwrap();

        // Should be able to query
        let results = router
            .query(&token, MemoryQuery::text("Test"))
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
    }

    #[tokio::test]
    async fn test_get_access_denied() {
        let (router, token, _) = setup_test_router().await;

        // Create a memory in inaccessible scope
        let other_scope = ScopeId::new();
        let memory = MemoryObject::text(other_scope, AgentId::new(), "Secret");
        let id = router.store.store(memory).await.unwrap();

        // Should be denied
        let result = router.get(&token, id).await;
        assert!(result.is_err());
    }

    /// Two agents with read/write in one team: (router, alice, alice's scope, bob, bob's
    /// scope, team scope)
    async fn setup_team() -> (
        MemoryRouter,
        CapabilityToken,
        ScopeId,
        CapabilityToken,
        ScopeId,
        ScopeId,
    ) {
        let scope_manager = Arc::new(ScopeManager::new());
        let store = Arc::new(MemoryStore::new().await.unwrap());
        let router = MemoryRouter::new(Arc::clone(&scope_manager), store);

        let org = Scope::new_org(OrgId::new().0, "Org");
        scope_manager.register_scope(org.clone()).await.unwrap();
        let team = Scope::new_team(&org, TeamId::new().0, "Team");
        scope_manager.register_scope(team.clone()).await.unwrap();

        let agent_in_team = |name: &str| {
            let scope = Scope::new_agent(&team, AgentId::new().0);
            let agent = Agent::new(OrgId::new(), TeamId::new(), name, scope.id);
            (scope, CapabilityToken::new(&agent, team.id, org.id))
        };
        let (alice_scope, alice) = agent_in_team("alice");
        let (bob_scope, bob) = agent_in_team("bob");
        scope_manager
            .register_scope(alice_scope.clone())
            .await
            .unwrap();
        scope_manager
            .register_scope(bob_scope.clone())
            .await
            .unwrap();

        (router, alice, alice_scope.id, bob, bob_scope.id, team.id)
    }

    #[tokio::test]
    async fn test_remember_records_the_caller_as_author() {
        let (router, alice, alice_scope, _, _, _) = setup_team().await;
        let forged = MemoryObject::text(alice_scope, AgentId::new(), "in someone's name");
        let id = router.remember(&alice, forged).await.unwrap();
        let stored = router.store.get(id).await.unwrap().unwrap();
        assert_eq!(stored.created_by, alice.agent_id);
    }

    #[tokio::test]
    async fn test_update_cannot_take_over_or_delete_a_memory() {
        let (router, alice, _, bob, _, team) = setup_team().await;
        let id = router
            .remember(
                &alice,
                MemoryObject::text(team, alice.agent_id, "team plan"),
            )
            .await
            .unwrap();

        // Bob may edit the team's memory, but not claim it or soft-delete it that way
        let mut edited = router.get(&bob, id).await.unwrap().unwrap();
        edited.created_by = bob.agent_id;
        edited.deleted = true;
        edited.version += 1;
        router.update(&bob, edited).await.unwrap();
        let stored = router.store.get(id).await.unwrap().unwrap();
        assert_eq!(stored.created_by, alice.agent_id);
        assert!(!stored.deleted);
        assert_eq!(stored.version, 2);

        // So deleting it still needs the delete capability
        let err = router.forget(&bob, id).await.unwrap_err();
        assert!(matches!(err, MemoryError::AccessDenied { .. }), "{}", err);
    }

    #[tokio::test]
    async fn test_promote_needs_read_access_to_the_source() {
        let (router, mut alice, alice_scope, mut bob, _, team) = setup_team().await;
        alice.capabilities.push(aidb_core::Capability::Promote);
        bob.capabilities.push(aidb_core::Capability::Promote);
        let private = MemoryObject::text(alice_scope, alice.agent_id, "alice's draft")
            .with_ttl(chrono::Duration::days(7));
        let id = router.remember(&alice, private).await.unwrap();

        // Bob can write the team scope, but cannot publish alice's private memory there
        let err = router.promote(&bob, id, team).await.unwrap_err();
        assert!(matches!(err, MemoryError::NotFound { .. }), "{}", err);

        // Alice can: the copy is hers, in the team scope, and keeps the expiry
        let copy_id = router.promote(&alice, id, team).await.unwrap();
        let copy = router.store.get(copy_id).await.unwrap().unwrap();
        assert_eq!(copy.scope_id, team);
        assert_eq!(copy.created_by, alice.agent_id);
        assert!(copy.expires_at.is_some());
        assert!(router.get(&bob, copy_id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn test_get_related_skips_memories_the_token_cannot_read() {
        let (router, alice, _, bob, bob_scope, team) = setup_team().await;
        let shared = router
            .remember(&alice, MemoryObject::text(team, alice.agent_id, "shared"))
            .await
            .unwrap();
        let hidden = router
            .remember(
                &bob,
                MemoryObject::text(bob_scope, bob.agent_id, "bob only"),
            )
            .await
            .unwrap();
        let mut source = MemoryObject::text(team, alice.agent_id, "links");
        source
            .relations
            .push(aidb_core::Edge::new("related", shared));
        source
            .relations
            .push(aidb_core::Edge::new("related", hidden));
        let source = router.remember(&alice, source).await.unwrap();

        let related = router.get_related(&alice, source, None).await.unwrap();
        let ids: Vec<MemoryId> = related.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![shared]);
    }
}
