//! Evaluation context for policy decisions

use aidb_core::{AgentId, ScopeId};

/// Actions that can be performed on memories
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Read a memory
    Read,
    /// Write/create a memory
    Write,
    /// Delete a memory
    Delete,
    /// Update a memory
    Update,
    /// Query memories
    Query,
    /// Manage scope settings
    Admin,
}

impl Action {
    /// Every action, in the order the API documents them
    pub const ALL: [Action; 6] = [
        Action::Read,
        Action::Query,
        Action::Write,
        Action::Update,
        Action::Delete,
        Action::Admin,
    ];

    /// The action's name in stored policies: "read", "query", "write", "update", "delete"
    /// or "admin"
    pub fn name(&self) -> &'static str {
        match self {
            Action::Read => "read",
            Action::Query => "query",
            Action::Write => "write",
            Action::Update => "update",
            Action::Delete => "delete",
            Action::Admin => "admin",
        }
    }

    /// Parse an action name (case-insensitive)
    pub fn from_name(name: &str) -> Option<Action> {
        let name = name.trim().to_lowercase();
        Action::ALL.into_iter().find(|a| a.name() == name)
    }

    /// Check if this action is a read-only operation
    pub fn is_read_only(&self) -> bool {
        matches!(self, Action::Read | Action::Query)
    }

    /// Check if this action requires admin privileges
    pub fn requires_admin(&self) -> bool {
        matches!(self, Action::Admin)
    }
}

/// Context for policy evaluation
#[derive(Debug, Clone)]
pub struct EvaluationContext {
    /// The agent performing the action
    pub agent_id: AgentId,
    /// The scope being accessed
    pub scope_id: ScopeId,
    /// The action being performed
    pub action: Action,
    /// Additional attributes for evaluation
    pub attributes: std::collections::HashMap<String, String>,
}

impl EvaluationContext {
    /// Create a new evaluation context
    pub fn new(agent_id: AgentId, scope_id: ScopeId, action: Action) -> Self {
        Self {
            agent_id,
            scope_id,
            action,
            attributes: std::collections::HashMap::new(),
        }
    }

    /// Add an attribute to the context
    pub fn with_attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.attributes.insert(key.into(), value.into());
        self
    }

    /// Get an attribute value
    pub fn get_attribute(&self, key: &str) -> Option<&str> {
        self.attributes.get(key).map(|s| s.as_str())
    }
}
