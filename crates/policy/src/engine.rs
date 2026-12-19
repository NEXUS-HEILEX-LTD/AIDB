//! Policy engine

use thiserror::Error;

use crate::context::{Action, EvaluationContext};
use crate::rule::{Effect, Rule, RuleCondition};

/// Policy engine errors
#[derive(Error, Debug)]
pub enum PolicyError {
    /// No matching rule found
    #[error("No matching rule for context")]
    NoMatchingRule,

    /// Invalid rule configuration
    #[error("Invalid rule: {0}")]
    InvalidRule(String),
}

/// Result type for policy operations
pub type PolicyResult<T> = Result<T, PolicyError>;

/// The outcome of an evaluation: the effect, and the rule that decided it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Allow or deny
    pub effect: Effect,
    /// Name of the matching rule, or None when no rule matched and the default applied
    pub rule: Option<String>,
}

impl Decision {
    /// Whether the decision allows the action
    pub fn is_allowed(&self) -> bool {
        self.effect == Effect::Allow
    }
}

/// Context attribute holding how the target scope relates to the caller's scope chain:
/// [`SCOPE_OWN`], [`SCOPE_ANCESTOR`] or [`SCOPE_OTHER`]
pub const ATTR_SCOPE_RELATION: &str = "scope_relation";
/// One of the caller's own scopes (its agent, team or org scope)
pub const SCOPE_OWN: &str = "own";
/// An ancestor of the caller's own scopes that is not its own, such as Global
pub const SCOPE_ANCESTOR: &str = "ancestor";
/// Any other scope
pub const SCOPE_OTHER: &str = "other";
/// Context attribute that is "true" when the caller holds an admin capability
pub const ATTR_ADMIN: &str = "admin";
/// Context attribute holding the target scope's type ("global", "org", "team" or "agent")
pub const ATTR_SCOPE_TYPE: &str = "scope_type";

/// The default access rules, evaluated with default-deny:
/// - admins may do anything in any scope;
/// - anyone may read and query their own scopes and those scopes' ancestors (Global included);
/// - anyone may write, update and delete in their own scopes only, so Global and every
///   other scope are writable only by admins.
pub fn default_rules() -> Vec<Rule> {
    let reads = RuleCondition::Any(vec![
        RuleCondition::Action(Action::Read),
        RuleCondition::Action(Action::Query),
    ]);
    let writes = RuleCondition::Any(vec![
        RuleCondition::Action(Action::Write),
        RuleCondition::Action(Action::Update),
        RuleCondition::Action(Action::Delete),
    ]);
    let relation = |value: &str| RuleCondition::AttributeEquals {
        key: ATTR_SCOPE_RELATION.to_string(),
        value: value.to_string(),
    };
    vec![
        Rule::new(
            "admins-reach-every-scope",
            RuleCondition::AttributeEquals {
                key: ATTR_ADMIN.to_string(),
                value: "true".to_string(),
            },
            Effect::Allow,
        ),
        Rule::new(
            "read-own-and-ancestor-scopes",
            RuleCondition::All(vec![
                reads,
                RuleCondition::Any(vec![relation(SCOPE_OWN), relation(SCOPE_ANCESTOR)]),
            ]),
            Effect::Allow,
        ),
        Rule::new(
            "write-own-scopes",
            RuleCondition::All(vec![writes, relation(SCOPE_OWN)]),
            Effect::Allow,
        ),
    ]
}

/// Policy engine for evaluating access control
#[derive(Debug, Default)]
pub struct PolicyEngine {
    /// Rules to evaluate
    rules: Vec<Rule>,
    /// Default effect when no rules match
    default_effect: Effect,
}

impl PolicyEngine {
    /// Create a new policy engine with default-deny
    pub fn new() -> Self {
        Self {
            rules: Vec::new(),
            default_effect: Effect::Deny,
        }
    }

    /// Create a default-deny engine holding the [`default_rules`]
    pub fn with_default_rules() -> Self {
        let mut engine = Self::new();
        for rule in default_rules() {
            engine.add_rule(rule);
        }
        engine
    }

    /// Create a new policy engine with default-allow
    pub fn permissive() -> Self {
        Self {
            rules: Vec::new(),
            default_effect: Effect::Allow,
        }
    }

    /// Add a rule to the engine
    pub fn add_rule(&mut self, rule: Rule) {
        self.rules.push(rule);
        // Sort by priority (highest first)
        self.rules
            .sort_by_key(|rule| std::cmp::Reverse(rule.priority));
    }

    /// Set the default effect
    pub fn set_default_effect(&mut self, effect: Effect) {
        self.default_effect = effect;
    }

    /// Evaluate a context against all rules
    pub fn evaluate(&self, context: &EvaluationContext) -> Effect {
        // Find the first matching rule
        for rule in &self.rules {
            if rule.matches(context) {
                return rule.effect;
            }
        }

        // No matching rule, return default
        self.default_effect
    }

    /// Evaluate a context and report which rule decided
    ///
    /// Rules are tried from the highest priority down; among equal priorities, in the order
    /// they were added. The first matching rule decides.
    pub fn decide(&self, context: &EvaluationContext) -> Decision {
        match self.rules.iter().find(|rule| rule.matches(context)) {
            Some(rule) => Decision {
                effect: rule.effect,
                rule: Some(rule.name.clone()),
            },
            None => Decision {
                effect: self.default_effect,
                rule: None,
            },
        }
    }

    /// Check if an action is allowed
    pub fn is_allowed(&self, context: &EvaluationContext) -> bool {
        self.evaluate(context) == Effect::Allow
    }

    /// Get all rules
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Clear all rules
    pub fn clear_rules(&mut self) {
        self.rules.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::{AgentId, ScopeId};

    #[test]
    fn test_default_deny() {
        let engine = PolicyEngine::new();
        let context = EvaluationContext::new(AgentId::new(), ScopeId::new(), Action::Read);

        assert_eq!(engine.evaluate(&context), Effect::Deny);
    }

    #[test]
    fn test_allow_rule() {
        let mut engine = PolicyEngine::new();
        engine.add_rule(Rule::new(
            "allow-all-reads",
            RuleCondition::Action(Action::Read),
            Effect::Allow,
        ));

        let context = EvaluationContext::new(AgentId::new(), ScopeId::new(), Action::Read);
        assert_eq!(engine.evaluate(&context), Effect::Allow);

        let write_context = EvaluationContext::new(AgentId::new(), ScopeId::new(), Action::Write);
        assert_eq!(engine.evaluate(&write_context), Effect::Deny);
    }

    fn ctx(action: Action, relation: &str, admin: bool) -> EvaluationContext {
        EvaluationContext::new(AgentId::new(), ScopeId::new(), action)
            .with_attribute(ATTR_SCOPE_RELATION, relation)
            .with_attribute(ATTR_ADMIN, if admin { "true" } else { "false" })
    }

    #[test]
    fn test_default_rules() {
        let engine = PolicyEngine::with_default_rules();

        // Own scopes: everything
        for action in [
            Action::Read,
            Action::Query,
            Action::Write,
            Action::Update,
            Action::Delete,
        ] {
            assert!(
                engine.is_allowed(&ctx(action, SCOPE_OWN, false)),
                "{:?}",
                action
            );
        }
        // Ancestors such as Global: read and query only
        assert!(engine.is_allowed(&ctx(Action::Read, SCOPE_ANCESTOR, false)));
        assert!(engine.is_allowed(&ctx(Action::Query, SCOPE_ANCESTOR, false)));
        assert!(!engine.is_allowed(&ctx(Action::Write, SCOPE_ANCESTOR, false)));
        assert!(!engine.is_allowed(&ctx(Action::Delete, SCOPE_ANCESTOR, false)));
        // Other scopes: nothing
        assert!(!engine.is_allowed(&ctx(Action::Read, SCOPE_OTHER, false)));
        assert!(!engine.is_allowed(&ctx(Action::Write, SCOPE_OTHER, false)));
        // Admins: everything, Global included
        assert!(engine.is_allowed(&ctx(Action::Write, SCOPE_ANCESTOR, true)));
        assert!(engine.is_allowed(&ctx(Action::Read, SCOPE_OTHER, true)));

        let denied = engine.decide(&ctx(Action::Write, SCOPE_ANCESTOR, false));
        assert_eq!(denied.rule, None);
        let allowed = engine.decide(&ctx(Action::Write, SCOPE_OWN, false));
        assert_eq!(allowed.rule.as_deref(), Some("write-own-scopes"));
    }

    #[test]
    fn test_action_names_round_trip() {
        for action in Action::ALL {
            assert_eq!(Action::from_name(action.name()), Some(action));
        }
        assert_eq!(Action::from_name(" Read "), Some(Action::Read));
        assert_eq!(Action::from_name("fly"), None);
    }

    #[test]
    fn test_priority() {
        let mut engine = PolicyEngine::new();

        // Low priority allow-all
        engine.add_rule(
            Rule::new("allow-all", RuleCondition::AnyAction, Effect::Allow).with_priority(0),
        );

        // High priority deny writes
        engine.add_rule(
            Rule::new(
                "deny-writes",
                RuleCondition::Action(Action::Write),
                Effect::Deny,
            )
            .with_priority(10),
        );

        let read_context = EvaluationContext::new(AgentId::new(), ScopeId::new(), Action::Read);
        assert_eq!(engine.evaluate(&read_context), Effect::Allow);

        let write_context = EvaluationContext::new(AgentId::new(), ScopeId::new(), Action::Write);
        assert_eq!(engine.evaluate(&write_context), Effect::Deny);
    }
}
