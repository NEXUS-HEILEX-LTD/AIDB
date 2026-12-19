//! Agent identity and capabilities
//!
//! An agent is an AI entity with:
//! - Unique identity
//! - Membership in team and organization
//! - Capability token for access control
//! - Persistent memory across sessions

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::scope::{ScopeChain, ScopeId};

/// Unique identifier for an agent
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentId(pub Uuid);

impl AgentId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }
}

impl Default for AgentId {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Uuid> for AgentId {
    fn from(id: Uuid) -> Self {
        Self(id)
    }
}

impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Organization identifier
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OrgId(pub Uuid);

impl OrgId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for OrgId {
    fn default() -> Self {
        Self::new()
    }
}

/// Team identifier
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TeamId(pub Uuid);

impl TeamId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TeamId {
    fn default() -> Self {
        Self::new()
    }
}

/// Agent status
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentStatus {
    /// Agent is active and can read/write
    Active,
    /// Agent is suspended (read-only)
    Suspended,
    /// Agent is archived (no access)
    Archived,
}

/// An AI agent with identity and memory
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    /// Unique agent identifier
    pub id: AgentId,
    /// Organization this agent belongs to
    pub org_id: OrgId,
    /// Team this agent belongs to
    pub team_id: TeamId,
    /// Human-readable name
    pub name: String,
    /// Agent's private memory scope
    pub private_scope_id: ScopeId,
    /// Current status
    pub status: AgentStatus,
    /// Agent metadata (model info, capabilities, etc.)
    pub metadata: serde_json::Value,
    /// Creation timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Last activity timestamp
    pub last_active_at: chrono::DateTime<chrono::Utc>,
}

impl Agent {
    pub fn new(
        org_id: OrgId,
        team_id: TeamId,
        name: impl Into<String>,
        private_scope_id: ScopeId,
    ) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: AgentId::new(),
            org_id,
            team_id,
            name: name.into(),
            private_scope_id,
            status: AgentStatus::Active,
            metadata: serde_json::Value::Null,
            created_at: now,
            last_active_at: now,
        }
    }

    pub fn is_active(&self) -> bool {
        self.status == AgentStatus::Active
    }
}

/// What an agent may do, and in which scopes
///
/// This is an in-process value, not something a client presents: whoever can build one gets the
/// access it describes. The REST API builds it after it has checked the caller's bearer token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityToken {
    /// The agent this token belongs to
    pub agent_id: AgentId,
    /// Org ID for validation
    pub org_id: OrgId,
    /// Team ID for validation
    pub team_id: TeamId,
    /// Scope chain this token grants access to
    pub scope_chain: ScopeChain,
    /// Additional capabilities (e.g., "promote", "delete")
    pub capabilities: Vec<Capability>,
    /// Token expiration
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

impl CapabilityToken {
    /// Create a token for an agent: read and write access for 24 hours
    pub fn new(agent: &Agent, team_scope: ScopeId, org_scope: ScopeId) -> Self {
        Self {
            agent_id: agent.id,
            org_id: agent.org_id,
            team_id: agent.team_id,
            scope_chain: ScopeChain::new(
                Some(agent.private_scope_id),
                Some(team_scope),
                Some(org_scope),
            ),
            capabilities: vec![Capability::Read, Capability::Write],
            expires_at: chrono::Utc::now() + chrono::Duration::hours(24),
        }
    }

    /// Check if this token grants a specific capability
    pub fn has_capability(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// Check if token is expired
    pub fn is_expired(&self) -> bool {
        chrono::Utc::now() > self.expires_at
    }

    /// A token grants access only while it has not expired
    pub fn is_valid(&self) -> bool {
        !self.is_expired()
    }

    /// Check if token can read from a scope
    ///
    /// Reads need an unexpired token with the `Read` capability, and are limited to the
    /// token's own scopes and their ancestors (its scope chain, which always includes
    /// Global). Admins can read every scope.
    pub fn can_read(&self, scope_id: ScopeId) -> bool {
        self.is_valid()
            && self.has_capability(Capability::Read)
            && (self.has_admin_capability() || self.scope_chain.can_read(scope_id))
    }

    /// Check if token can write to a scope
    ///
    /// Writes need an unexpired token with the `Write` capability, and are limited to the
    /// token's own scopes: its agent, team and org scopes. Global, and any scope outside
    /// the chain, is writable only with an admin capability.
    pub fn can_write(&self, scope_id: ScopeId) -> bool {
        self.is_valid()
            && self.has_capability(Capability::Write)
            && (self.has_admin_capability() || self.scope_chain.owns(scope_id))
    }

    /// Check if token has admin-level capabilities
    pub fn has_admin_capability(&self) -> bool {
        self.has_capability(Capability::ManageAgents)
            || self.has_capability(Capability::ManageTeam)
            || self.has_capability(Capability::ManageOrg)
    }

    /// Create a root token with all capabilities (for testing/admin)
    pub fn root() -> Self {
        Self {
            agent_id: AgentId::new(),
            org_id: OrgId::new(),
            team_id: TeamId::new(),
            scope_chain: ScopeChain::new(
                Some(ScopeId::new()),
                Some(ScopeId::new()),
                Some(ScopeId::new()),
            ),
            capabilities: vec![
                Capability::Read,
                Capability::Write,
                Capability::Promote,
                Capability::Delete,
                Capability::ManageAgents,
                Capability::ManageTeam,
                Capability::ManageOrg,
                Capability::Audit,
            ],
            expires_at: chrono::Utc::now() + chrono::Duration::hours(24 * 365),
        }
    }
}

/// Individual capabilities that can be granted
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Capability {
    /// Read from accessible scopes
    Read,
    /// Write to accessible scopes
    Write,
    /// Promote data to higher scopes
    Promote,
    /// Delete/forget data
    Delete,
    /// Manage agents in team
    ManageAgents,
    /// Manage team settings
    ManageTeam,
    /// Manage org settings
    ManageOrg,
    /// Access audit logs
    Audit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agent_creation() {
        let org = OrgId::new();
        let team = TeamId::new();
        let scope = ScopeId::new();
        let agent = Agent::new(org, team, "test-agent", scope);

        assert!(agent.is_active());
        assert_eq!(agent.org_id, org);
        assert_eq!(agent.team_id, team);
    }

    #[test]
    fn test_capability_token() {
        let org = OrgId::new();
        let team = TeamId::new();
        let private_scope = ScopeId::new();
        let team_scope = ScopeId::new();
        let org_scope = ScopeId::new();

        let agent = Agent::new(org, team, "test-agent", private_scope);
        let token = CapabilityToken::new(&agent, team_scope, org_scope);

        assert!(token.can_read(private_scope));
        assert!(token.can_read(team_scope));
        assert!(token.can_read(org_scope));
        assert!(token.can_read(ScopeId::global()));

        // Cannot read arbitrary scope
        let other_scope = ScopeId::new();
        assert!(!token.can_read(other_scope));
    }

    #[test]
    fn test_capability_token_write_rules() {
        let private_scope = ScopeId::new();
        let team_scope = ScopeId::new();
        let org_scope = ScopeId::new();
        let agent = Agent::new(OrgId::new(), TeamId::new(), "writer", private_scope);
        let token = CapabilityToken::new(&agent, team_scope, org_scope);

        // Own scopes are writable
        assert!(token.can_write(private_scope));
        assert!(token.can_write(team_scope));
        assert!(token.can_write(org_scope));
        // Global is readable but not writable without an admin capability
        assert!(token.can_read(ScopeId::global()));
        assert!(!token.can_write(ScopeId::global()));
        // Scopes outside the chain are neither
        let other = ScopeId::new();
        assert!(!token.can_read(other));
        assert!(!token.can_write(other));

        // Without the Write capability nothing is writable
        let mut read_only = token.clone();
        read_only.capabilities = vec![Capability::Read];
        assert!(!read_only.can_write(private_scope));

        // Admins can write Global and reach every scope
        let mut admin = token.clone();
        admin.capabilities.push(Capability::ManageAgents);
        assert!(admin.can_write(ScopeId::global()));
        assert!(admin.can_read(other));
        assert!(admin.can_write(other));
    }

    #[test]
    fn test_expired_token_grants_nothing() {
        let mut token = CapabilityToken::root();
        let scope = token.scope_chain.agent_scope.unwrap();
        assert!(token.can_read(scope));
        assert!(token.can_write(scope));

        token.expires_at = chrono::Utc::now() - chrono::Duration::seconds(1);
        assert!(!token.is_valid());
        assert!(!token.can_read(scope));
        assert!(!token.can_write(scope));
        // Admin capabilities don't outlive the token either
        assert!(!token.can_read(ScopeId::global()));
        assert!(!token.can_write(ScopeId::new()));
    }

    #[test]
    fn test_capability_token_root() {
        let token = CapabilityToken::root();

        // Root token should have all capabilities
        assert!(token.has_capability(Capability::Read));
        assert!(token.has_capability(Capability::Write));
        assert!(token.has_capability(Capability::Promote));
        assert!(token.has_capability(Capability::Delete));
        assert!(token.has_capability(Capability::ManageAgents));
        assert!(token.has_capability(Capability::ManageTeam));
        assert!(token.has_capability(Capability::ManageOrg));
        assert!(token.has_capability(Capability::Audit));

        // Root token should have admin capabilities
        assert!(token.has_admin_capability());

        // Root token should not be expired (1 year expiry)
        assert!(!token.is_expired());

        // Root token should have valid IDs
        assert_ne!(token.agent_id.0, uuid::Uuid::nil());
        assert_ne!(token.org_id.0, uuid::Uuid::nil());
        assert_ne!(token.team_id.0, uuid::Uuid::nil());
    }

    #[test]
    fn test_capability_token_root_can_read_write() {
        let token = CapabilityToken::root();
        let some_scope = ScopeId::new();

        // Its admin capabilities reach scopes outside its chain
        assert!(token.can_read(some_scope));
        assert!(token.can_write(some_scope));

        // Root token should be able to read its own scopes
        assert!(token.can_read(token.scope_chain.agent_scope.unwrap()));
        assert!(token.can_read(token.scope_chain.team_scope.unwrap()));
        assert!(token.can_read(token.scope_chain.org_scope.unwrap()));
        assert!(token.can_read(token.scope_chain.global_scope));

        // Root token should be able to write to its own scopes
        assert!(token.can_write(token.scope_chain.agent_scope.unwrap()));
        assert!(token.can_write(token.scope_chain.team_scope.unwrap()));
        assert!(token.can_write(token.scope_chain.org_scope.unwrap()));
    }
}
