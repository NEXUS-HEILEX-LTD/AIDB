//! Policy Engine for AIDB
//!
//! Provides RBAC-like policy evaluation for controlling agent access to memory scopes.
//! Policies are composed of rules that evaluate against agent capabilities, scopes, and actions.
//!
//! This built-in rule engine is AIDB's only policy engine (there is no OPA/Rego integration).
//! The REST API evaluates every memory operation twice: against [`default_rules`] (an agent
//! reads its own scopes and their ancestors and writes its own scopes; admins reach every
//! scope), then against the stored policies, which can narrow that but never widen it.
//!
//! # Example
//!
//! ```no_run
//! use aidb_policy::{PolicyEngine, Rule, Action, EvaluationContext};
//! use aidb_core::{AgentId, ScopeId};
//!
//! let engine = PolicyEngine::new();
//! let agent_id = AgentId::new();
//! let scope_id = ScopeId::new();
//!
//! let context = EvaluationContext::new(agent_id, scope_id, Action::Read);
//! let allowed = engine.evaluate(&context);
//! ```

pub mod context;
pub mod engine;
pub mod rule;

pub use context::{Action, EvaluationContext};
pub use engine::{
    default_rules, Decision, PolicyEngine, PolicyError, PolicyResult, ATTR_ADMIN,
    ATTR_SCOPE_RELATION, ATTR_SCOPE_TYPE, SCOPE_ANCESTOR, SCOPE_OTHER, SCOPE_OWN,
};
pub use rule::{Effect, Rule, RuleCondition};
