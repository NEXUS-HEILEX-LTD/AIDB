//! Scope hierarchy for agent memory
//!
//! Scopes form a hierarchy:
//! - Global: Shared knowledge graph across all organizations
//! - Org: Organization-wide shared memory
//! - Team: Team-level shared memory
//! - Agent: Private per-agent memory

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Unique identifier for a scope
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScopeId(pub Uuid);

impl ScopeId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn global() -> Self {
        // Well-known UUID for global scope
        Self(Uuid::from_u128(0x00000000_0000_0000_0000_000000000001))
    }
}

impl Default for ScopeId {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Uuid> for ScopeId {
    fn from(id: Uuid) -> Self {
        Self(id)
    }
}

impl std::fmt::Display for ScopeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The type of scope in the hierarchy
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScopeType {
    /// Global shared knowledge - readable by all
    Global,
    /// Organization-level memory
    Org,
    /// Team-level memory
    Team,
    /// Private agent memory
    Agent,
}

impl ScopeType {
    /// Returns the parent scope type in the hierarchy
    pub fn parent(&self) -> Option<ScopeType> {
        match self {
            ScopeType::Agent => Some(ScopeType::Team),
            ScopeType::Team => Some(ScopeType::Org),
            ScopeType::Org => Some(ScopeType::Global),
            ScopeType::Global => None,
        }
    }

    /// Returns all ancestor scope types
    pub fn ancestors(&self) -> Vec<ScopeType> {
        let mut ancestors = Vec::new();
        let mut current = self.parent();
        while let Some(parent) = current {
            ancestors.push(parent);
            current = parent.parent();
        }
        ancestors
    }

    /// Check if this scope type can see data from another scope type
    pub fn can_read(&self, target: ScopeType) -> bool {
        // Can always read own level
        if *self == target {
            return true;
        }
        // Can read from ancestor scopes (higher in hierarchy = more public)
        self.ancestors().contains(&target)
    }
}

/// A scope defines a memory boundary with access controls
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scope {
    /// Unique identifier
    pub id: ScopeId,
    /// Type of scope
    pub scope_type: ScopeType,
    /// Parent scope (None for Global)
    pub parent_id: Option<ScopeId>,
    /// Owner entity (Org ID, Team ID, or Agent ID)
    pub owner_id: Uuid,
    /// Human-readable name
    pub name: String,
    /// Metadata
    pub metadata: serde_json::Value,
    /// Creation timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Scope {
    pub fn new_global() -> Self {
        Self {
            id: ScopeId::global(),
            scope_type: ScopeType::Global,
            parent_id: None,
            owner_id: Uuid::nil(),
            name: "global".to_string(),
            metadata: serde_json::Value::Null,
            created_at: chrono::Utc::now(),
        }
    }

    pub fn new_org(owner_id: Uuid, name: impl Into<String>) -> Self {
        Self {
            id: ScopeId::new(),
            scope_type: ScopeType::Org,
            parent_id: Some(ScopeId::global()),
            owner_id,
            name: name.into(),
            metadata: serde_json::Value::Null,
            created_at: chrono::Utc::now(),
        }
    }

    pub fn new_team(org_scope: &Scope, owner_id: Uuid, name: impl Into<String>) -> Self {
        Self {
            id: ScopeId::new(),
            scope_type: ScopeType::Team,
            parent_id: Some(org_scope.id),
            owner_id,
            name: name.into(),
            metadata: serde_json::Value::Null,
            created_at: chrono::Utc::now(),
        }
    }

    pub fn new_agent(team_scope: &Scope, agent_id: Uuid) -> Self {
        Self {
            id: ScopeId::new(),
            scope_type: ScopeType::Agent,
            parent_id: Some(team_scope.id),
            owner_id: agent_id,
            name: format!("agent-{}", agent_id),
            metadata: serde_json::Value::Null,
            created_at: chrono::Utc::now(),
        }
    }
}

/// Reference to a scope and its ancestors for access checking
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeChain {
    pub agent_scope: Option<ScopeId>,
    pub team_scope: Option<ScopeId>,
    pub org_scope: Option<ScopeId>,
    pub global_scope: ScopeId,
}

impl ScopeChain {
    pub fn new(
        agent_scope: Option<ScopeId>,
        team_scope: Option<ScopeId>,
        org_scope: Option<ScopeId>,
    ) -> Self {
        Self {
            agent_scope,
            team_scope,
            org_scope,
            global_scope: ScopeId::global(),
        }
    }

    /// Get all scopes this chain has access to read
    pub fn readable_scopes(&self) -> Vec<ScopeId> {
        let mut scopes = vec![self.global_scope];
        if let Some(org) = self.org_scope {
            scopes.push(org);
        }
        if let Some(team) = self.team_scope {
            scopes.push(team);
        }
        if let Some(agent) = self.agent_scope {
            scopes.push(agent);
        }
        scopes
    }

    /// Check if this chain can read from a specific scope
    pub fn can_read(&self, scope_id: ScopeId) -> bool {
        self.readable_scopes().contains(&scope_id)
    }

    /// The chain's own scopes: its agent, team and org scopes, without Global
    pub fn own_scopes(&self) -> Vec<ScopeId> {
        [self.agent_scope, self.team_scope, self.org_scope]
            .into_iter()
            .flatten()
            .filter(|scope| *scope != self.global_scope)
            .collect()
    }

    /// Check if a scope is one of the chain's own scopes (agent, team or org; never Global)
    pub fn owns(&self, scope_id: ScopeId) -> bool {
        self.own_scopes().contains(&scope_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scope_hierarchy() {
        assert_eq!(ScopeType::Agent.parent(), Some(ScopeType::Team));
        assert_eq!(ScopeType::Team.parent(), Some(ScopeType::Org));
        assert_eq!(ScopeType::Org.parent(), Some(ScopeType::Global));
        assert_eq!(ScopeType::Global.parent(), None);
    }

    #[test]
    fn test_scope_can_read() {
        // Agent can read all levels
        assert!(ScopeType::Agent.can_read(ScopeType::Agent));
        assert!(ScopeType::Agent.can_read(ScopeType::Team));
        assert!(ScopeType::Agent.can_read(ScopeType::Org));
        assert!(ScopeType::Agent.can_read(ScopeType::Global));

        // Global can only read global
        assert!(ScopeType::Global.can_read(ScopeType::Global));
        assert!(!ScopeType::Global.can_read(ScopeType::Agent));
    }

    #[test]
    fn test_scope_chain() {
        let chain = ScopeChain::new(
            Some(ScopeId::new()),
            Some(ScopeId::new()),
            Some(ScopeId::new()),
        );
        assert_eq!(chain.readable_scopes().len(), 4);
        assert_eq!(chain.own_scopes().len(), 3);
        assert!(!chain.owns(ScopeId::global()));

        // An agent without a team or org owns only its private scope
        let private = ScopeId::new();
        let solo = ScopeChain::new(Some(private), None, None);
        assert_eq!(solo.own_scopes(), vec![private]);
        assert_eq!(solo.readable_scopes(), vec![ScopeId::global(), private]);
    }

    #[test]
    fn test_scope_id_display() {
        let scope_id = ScopeId::new();

        // Test Display trait - should format as UUID string
        let displayed = format!("{}", scope_id);

        // UUID format: 8-4-4-4-12 (32 hex chars + 4 hyphens = 36 chars)
        assert_eq!(displayed.len(), 36);

        // Should contain hyphens in correct positions
        assert_eq!(displayed.chars().nth(8), Some('-'));
        assert_eq!(displayed.chars().nth(13), Some('-'));
        assert_eq!(displayed.chars().nth(18), Some('-'));
        assert_eq!(displayed.chars().nth(23), Some('-'));

        // to_string() should work (uses Display)
        let as_string = scope_id.to_string();
        assert_eq!(as_string, displayed);
    }

    #[test]
    fn test_scope_id_display_global() {
        let global = ScopeId::global();
        let displayed = global.to_string();

        // Global scope has a well-known UUID
        assert_eq!(displayed.len(), 36);

        // Should be consistent
        let global2 = ScopeId::global();
        assert_eq!(global.to_string(), global2.to_string());
    }

    #[test]
    fn test_scope_id_display_in_format_string() {
        let scope_id = ScopeId::new();

        // Test usage in format strings (common API pattern)
        let message = format!("Scope {} not found", scope_id);
        assert!(message.contains(&scope_id.to_string()));

        // Test in error message pattern
        let error_msg = format!("Memory {} not found", scope_id);
        assert!(error_msg.starts_with("Memory "));
        assert!(error_msg.ends_with(" not found"));
    }
}
