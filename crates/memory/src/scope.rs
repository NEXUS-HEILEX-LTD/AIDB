//! Scope management for the memory layer
//!
//! The ScopeManager maintains the hierarchy of scopes and provides
//! operations for registering, looking up, and validating scopes.

use std::collections::HashMap;

use parking_lot::RwLock;
use tracing::debug;

use aidb_core::{CapabilityToken, Scope, ScopeChain, ScopeId, ScopeType};

use crate::error::{MemoryError, MemoryResult};

/// Manages the scope hierarchy
///
/// The ScopeManager provides:
/// - Registration of new scopes
/// - Lookup of scopes by ID
/// - Validation of scope hierarchies
/// - Access control checking
pub struct ScopeManager {
    /// All registered scopes
    scopes: RwLock<HashMap<ScopeId, Scope>>,
    /// Parent-child relationships for fast traversal
    children: RwLock<HashMap<ScopeId, Vec<ScopeId>>>,
}

impl ScopeManager {
    /// Create a new scope manager with the global scope pre-registered
    pub fn new() -> Self {
        let manager = Self {
            scopes: RwLock::new(HashMap::new()),
            children: RwLock::new(HashMap::new()),
        };

        // Pre-register global scope
        let global = Scope::new_global();
        manager.scopes.write().insert(global.id, global);

        manager
    }

    /// Register a new scope
    pub async fn register_scope(&self, scope: Scope) -> MemoryResult<()> {
        // Validate hierarchy
        if let Some(parent_id) = scope.parent_id {
            let scopes = self.scopes.read();
            let parent = scopes
                .get(&parent_id)
                .ok_or_else(|| MemoryError::scope_not_found(parent_id.0))?;

            // Validate parent type matches expected hierarchy
            let expected_parent = scope.scope_type.parent().ok_or_else(|| {
                MemoryError::invalid_hierarchy("Global scope cannot have a parent")
            })?;

            if parent.scope_type != expected_parent {
                return Err(MemoryError::invalid_hierarchy(format!(
                    "{:?} scope must have {:?} parent, got {:?}",
                    scope.scope_type, expected_parent, parent.scope_type
                )));
            }
        } else if scope.scope_type != ScopeType::Global {
            return Err(MemoryError::invalid_hierarchy(
                "Non-global scopes must have a parent",
            ));
        }

        // Check for duplicate
        if self.scopes.read().contains_key(&scope.id) {
            return Err(MemoryError::ScopeExists { id: scope.id.0 });
        }

        // Register scope
        let scope_id = scope.id;
        let parent_id = scope.parent_id;

        self.scopes.write().insert(scope_id, scope);

        // Update parent-child relationship
        if let Some(parent_id) = parent_id {
            self.children
                .write()
                .entry(parent_id)
                .or_default()
                .push(scope_id);
        }

        debug!("Registered scope {:?}", scope_id);
        Ok(())
    }

    /// Get a scope by ID
    pub fn get_scope(&self, id: ScopeId) -> Option<Scope> {
        self.scopes.read().get(&id).cloned()
    }

    /// Get all children of a scope
    pub fn get_children(&self, id: ScopeId) -> Vec<ScopeId> {
        self.children.read().get(&id).cloned().unwrap_or_default()
    }

    /// Get the full ancestor chain for a scope
    pub fn get_ancestors(&self, id: ScopeId) -> Vec<Scope> {
        let mut ancestors = Vec::new();
        let scopes = self.scopes.read();

        let mut current_id = Some(id);
        while let Some(sid) = current_id {
            if let Some(scope) = scopes.get(&sid) {
                if sid != id {
                    // Don't include self
                    ancestors.push(scope.clone());
                }
                current_id = scope.parent_id;
            } else {
                break;
            }
        }

        ancestors
    }

    /// Build a scope chain from a token
    pub fn build_scope_chain(&self, token: &CapabilityToken) -> ScopeChain {
        token.scope_chain.clone()
    }

    /// Check if a token can read a specific scope
    ///
    /// Reads are limited to the token's own scopes and their ancestors, which is its scope
    /// chain (agent, team, org and Global). Descendants of those scopes are not readable: a
    /// team member cannot read another member's private scope. Admins can read every scope.
    pub fn can_access(&self, token: &CapabilityToken, target_scope: ScopeId) -> bool {
        token.can_read(target_scope)
    }

    /// Check if a token can write to a specific scope
    ///
    /// Writes are limited to the token's own agent, team and org scopes. Global, and any
    /// other scope, needs an admin capability.
    pub fn can_write(&self, token: &CapabilityToken, target_scope: ScopeId) -> bool {
        token.can_write(target_scope)
    }

    /// Validate that a promotion from one scope to another is allowed
    pub fn validate_promotion(
        &self,
        token: &CapabilityToken,
        from_scope: ScopeId,
        to_scope: ScopeId,
    ) -> MemoryResult<()> {
        let scopes = self.scopes.read();

        let from = scopes
            .get(&from_scope)
            .ok_or_else(|| MemoryError::scope_not_found(from_scope.0))?;

        let to = scopes
            .get(&to_scope)
            .ok_or_else(|| MemoryError::scope_not_found(to_scope.0))?;

        // Can only promote up the hierarchy (Agent -> Team -> Org -> Global)
        let from_level = scope_level(from.scope_type);
        let to_level = scope_level(to.scope_type);

        if to_level >= from_level {
            return Err(MemoryError::promotion_not_allowed(
                format!("{:?}", from.scope_type),
                format!("{:?}", to.scope_type),
            ));
        }

        // Verify the target scope is in the ancestor chain
        let ancestors = self.get_ancestors(from_scope);
        if !ancestors.iter().any(|s| s.id == to_scope) {
            return Err(MemoryError::promotion_not_allowed(
                format!("{:?}", from.scope_type),
                format!("{:?} (not an ancestor)", to.scope_type),
            ));
        }

        // Promotion needs the Promote capability (or an admin one) and write access to the
        // target scope
        if !token.has_capability(aidb_core::Capability::Promote) && !token.has_admin_capability() {
            return Err(MemoryError::access_denied(
                "Promoting a memory needs the promote capability",
            ));
        }
        if !token.can_write(to_scope) {
            return Err(MemoryError::access_denied(format!(
                "No write access to target scope {:?}",
                to_scope
            )));
        }

        Ok(())
    }

    /// Get all scopes visible to a token
    pub fn visible_scopes(&self, token: &CapabilityToken) -> Vec<Scope> {
        let readable = token.scope_chain.readable_scopes();
        let scopes = self.scopes.read();

        readable
            .iter()
            .filter_map(|id| scopes.get(id).cloned())
            .collect()
    }

    /// Delete a scope and all its children
    pub async fn delete_scope(&self, id: ScopeId) -> MemoryResult<()> {
        // Don't allow deleting global scope
        if id == ScopeId::global() {
            return Err(MemoryError::access_denied("Cannot delete global scope"));
        }

        // Get all descendants first
        let descendants = self.get_all_descendants(id);

        // Remove from parent's children list
        if let Some(scope) = self.scopes.read().get(&id) {
            if let Some(parent_id) = scope.parent_id {
                if let Some(siblings) = self.children.write().get_mut(&parent_id) {
                    siblings.retain(|s| *s != id);
                }
            }
        }

        // Remove scope and all descendants
        let mut scopes = self.scopes.write();
        let mut children = self.children.write();

        scopes.remove(&id);
        children.remove(&id);

        for desc_id in descendants {
            scopes.remove(&desc_id);
            children.remove(&desc_id);
        }

        debug!("Deleted scope {:?} and descendants", id);
        Ok(())
    }

    /// Get all descendant scope IDs
    fn get_all_descendants(&self, id: ScopeId) -> Vec<ScopeId> {
        let mut descendants = Vec::new();
        let mut stack = vec![id];
        let children = self.children.read();

        while let Some(current) = stack.pop() {
            if current != id {
                descendants.push(current);
            }
            if let Some(child_ids) = children.get(&current) {
                stack.extend(child_ids.iter().cloned());
            }
        }

        descendants
    }

    /// Get statistics about the scope hierarchy
    pub fn stats(&self) -> ScopeStats {
        let scopes = self.scopes.read();
        let mut stats = ScopeStats::default();

        for scope in scopes.values() {
            stats.total += 1;
            match scope.scope_type {
                ScopeType::Global => stats.global += 1,
                ScopeType::Org => stats.org += 1,
                ScopeType::Team => stats.team += 1,
                ScopeType::Agent => stats.agent += 1,
            }
        }

        stats
    }
}

impl Default for ScopeManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Statistics about the scope hierarchy
#[derive(Debug, Default, Clone)]
pub struct ScopeStats {
    pub total: usize,
    pub global: usize,
    pub org: usize,
    pub team: usize,
    pub agent: usize,
}

/// Get numeric level for scope type (lower = more public)
fn scope_level(scope_type: ScopeType) -> u8 {
    match scope_type {
        ScopeType::Global => 0,
        ScopeType::Org => 1,
        ScopeType::Team => 2,
        ScopeType::Agent => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::{Agent, AgentId, OrgId, TeamId};

    #[tokio::test]
    async fn test_scope_registration() {
        let manager = ScopeManager::new();

        // Global should be pre-registered
        assert!(manager.get_scope(ScopeId::global()).is_some());

        // Register org
        let org = Scope::new_org(OrgId::new().0, "Test Org");
        let org_id = org.id;
        manager.register_scope(org).await.unwrap();

        // Register team under org
        let org_scope = manager.get_scope(org_id).unwrap();
        let team = Scope::new_team(&org_scope, TeamId::new().0, "Test Team");
        manager.register_scope(team).await.unwrap();
    }

    #[tokio::test]
    async fn test_invalid_hierarchy() {
        let manager = ScopeManager::new();

        // Try to register team without org (should fail)
        let org = Scope::new_org(OrgId::new().0, "Fake Org");
        let team = Scope::new_team(&org, TeamId::new().0, "Test Team");

        let result = manager.register_scope(team).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_can_access_does_not_reach_other_scopes_below_the_chain() {
        let manager = ScopeManager::new();

        let org = Scope::new_org(OrgId::new().0, "Org");
        manager.register_scope(org.clone()).await.unwrap();
        let team = Scope::new_team(&org, TeamId::new().0, "Team");
        manager.register_scope(team.clone()).await.unwrap();
        let alice_scope = Scope::new_agent(&team, AgentId::new().0);
        manager.register_scope(alice_scope.clone()).await.unwrap();
        let bob_scope = Scope::new_agent(&team, AgentId::new().0);
        manager.register_scope(bob_scope.clone()).await.unwrap();

        let alice = Agent::new(OrgId::new(), TeamId::new(), "alice", alice_scope.id);
        let token = CapabilityToken::new(&alice, team.id, org.id);

        // Alice reads her own scope and its ancestors...
        for scope in [alice_scope.id, team.id, org.id, ScopeId::global()] {
            assert!(manager.can_access(&token, scope));
        }
        // ...but not Bob's private scope, although it descends from her team (and Global)
        assert!(!manager.can_access(&token, bob_scope.id));

        // She writes her own scopes, but not Global or Bob's scope
        assert!(manager.can_write(&token, alice_scope.id));
        assert!(manager.can_write(&token, team.id));
        assert!(!manager.can_write(&token, ScopeId::global()));
        assert!(!manager.can_write(&token, bob_scope.id));

        // A token with an admin capability reaches every scope
        assert!(manager.can_access(&CapabilityToken::root(), bob_scope.id));
    }

    #[tokio::test]
    async fn test_ancestors() {
        let manager = ScopeManager::new();

        let org = Scope::new_org(OrgId::new().0, "Test Org");
        let org_id = org.id;
        manager.register_scope(org).await.unwrap();

        let org_scope = manager.get_scope(org_id).unwrap();
        let team = Scope::new_team(&org_scope, TeamId::new().0, "Test Team");
        let team_id = team.id;
        manager.register_scope(team).await.unwrap();

        let ancestors = manager.get_ancestors(team_id);
        assert_eq!(ancestors.len(), 2); // org and global
    }
}
