//! Policy rules

use aidb_core::{AgentId, ScopeId};

use crate::context::{Action, EvaluationContext};

/// Effect of a rule - allow or deny
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Effect {
    /// Allow the action
    Allow,
    /// Deny the action (default)
    #[default]
    Deny,
}

/// Condition for rule matching
#[derive(Debug, Clone)]
pub enum RuleCondition {
    /// Match specific agent
    Agent(AgentId),
    /// Match specific scope
    Scope(ScopeId),
    /// Match specific action
    Action(Action),
    /// Match any agent
    AnyAgent,
    /// Match any scope
    AnyScope,
    /// Match any action
    AnyAction,
    /// All conditions must match
    All(Vec<RuleCondition>),
    /// Any condition must match
    Any(Vec<RuleCondition>),
    /// Attribute equals value
    AttributeEquals { key: String, value: String },
}

impl RuleCondition {
    /// Evaluate this condition against a context
    pub fn matches(&self, context: &EvaluationContext) -> bool {
        match self {
            RuleCondition::Agent(id) => context.agent_id == *id,
            RuleCondition::Scope(id) => context.scope_id == *id,
            RuleCondition::Action(action) => context.action == *action,
            RuleCondition::AnyAgent => true,
            RuleCondition::AnyScope => true,
            RuleCondition::AnyAction => true,
            RuleCondition::All(conditions) => conditions.iter().all(|c| c.matches(context)),
            RuleCondition::Any(conditions) => conditions.iter().any(|c| c.matches(context)),
            RuleCondition::AttributeEquals { key, value } => {
                context.get_attribute(key) == Some(value.as_str())
            }
        }
    }
}

/// A policy rule
#[derive(Debug, Clone)]
pub struct Rule {
    /// Rule name for debugging
    pub name: String,
    /// Condition that must match
    pub condition: RuleCondition,
    /// Effect if condition matches
    pub effect: Effect,
    /// Priority (higher = evaluated first)
    pub priority: i32,
}

impl Rule {
    /// Create a new rule
    pub fn new(name: impl Into<String>, condition: RuleCondition, effect: Effect) -> Self {
        Self {
            name: name.into(),
            condition,
            effect,
            priority: 0,
        }
    }

    /// Set the priority
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Check if this rule matches the context
    pub fn matches(&self, context: &EvaluationContext) -> bool {
        self.condition.matches(context)
    }
}
