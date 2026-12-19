//! Policy enforcement for memory operations
//!
//! Every memory operation the REST API performs is checked twice with the built-in rule
//! engine (`aidb-policy`):
//!
//! 1. The default rules ([`aidb_policy::default_rules`]): an agent reads and queries its own
//!    scopes and their ancestors, and writes, updates and deletes in its own scopes only.
//!    Global and every other scope are writable only with an admin capability, which also
//!    reaches every scope. Anything else is denied.
//! 2. The stored policies (`/api/v1/policies`) that are enabled, highest priority first. The
//!    first matching policy decides; if none matches, the default rules' answer stands.
//!
//! Both must allow, so stored policies can narrow what the default rules allow but never
//! widen it. An allow policy is still useful as an exception to a lower-priority deny policy.
//!
//! A stored policy's conditions must all match (AND). A condition's value may list several
//! alternatives separated by commas (OR). Condition types:
//! - `action`: read, query, write (create), update or delete;
//! - `agent`: agent ids;
//! - `scope`: scope ids, or "global";
//! - `scope_type`: global, org, team or agent.

use std::collections::HashMap;
use std::sync::Mutex;

use uuid::Uuid;

use aidb_core::{AgentId, MemoryObject, ScopeId};
use aidb_memory::{ScopeStore, StoredCondition, StoredPolicy, SCOPE_TYPES};
use aidb_policy::{
    Action, Effect, EvaluationContext, PolicyEngine, Rule, RuleCondition, ATTR_ADMIN,
    ATTR_SCOPE_RELATION, ATTR_SCOPE_TYPE, SCOPE_ANCESTOR, SCOPE_OTHER, SCOPE_OWN,
};

use crate::error::{ApiError, ApiResult};
use crate::middleware::AuthenticatedAgent;
use crate::state::AppState;

/// Condition types a stored policy may use
pub const CONDITION_TYPES: [&str; 4] = ["action", "agent", "scope", "scope_type"];

/// Effects a stored policy may have
pub const EFFECTS: [&str; 2] = ["allow", "deny"];

/// Actions a stored policy may name: the memory operations the API checks
pub const POLICY_ACTIONS: [Action; 5] = [
    Action::Read,
    Action::Query,
    Action::Write,
    Action::Update,
    Action::Delete,
];

/// Validate a policy effect and return it in lowercase
pub fn normalize_effect(effect: &str) -> ApiResult<String> {
    let effect = effect.trim().to_lowercase();
    if !EFFECTS.contains(&effect.as_str()) {
        return Err(ApiError::bad_request(format!(
            "Invalid effect {:?}: must be \"allow\" or \"deny\"",
            effect
        )));
    }
    Ok(effect)
}

/// Validate policy conditions and normalize them (lowercase types and names, trimmed values,
/// the global scope's UUID written as "global")
pub fn normalize_conditions(conditions: Vec<StoredCondition>) -> ApiResult<Vec<StoredCondition>> {
    conditions
        .into_iter()
        .map(|condition| {
            let condition_type = condition.condition_type.trim().to_lowercase();
            let values = split_values(&condition.value);
            if values.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "Condition {:?} needs a value",
                    condition_type
                )));
            }
            let values = values
                .into_iter()
                .map(|value| normalize_value(&condition_type, value))
                .collect::<ApiResult<Vec<String>>>()?;
            Ok(StoredCondition {
                condition_type,
                value: values.join(","),
            })
        })
        .collect()
}

/// Split a condition value into its comma-separated alternatives
fn split_values(value: &str) -> Vec<&str> {
    value
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect()
}

/// Validate one condition value
fn normalize_value(condition_type: &str, value: &str) -> ApiResult<String> {
    let invalid = |expected: &str| {
        ApiError::bad_request(format!(
            "Invalid {} condition value {:?}: expected {}",
            condition_type, value, expected
        ))
    };
    match condition_type {
        "action" => {
            let action = Action::from_name(value)
                .filter(|a| POLICY_ACTIONS.contains(a))
                .ok_or_else(|| invalid("read, query, write, update or delete"))?;
            Ok(action.name().to_string())
        }
        "agent" => value
            .parse::<Uuid>()
            .map(|id| id.to_string())
            .map_err(|_| invalid("an agent id")),
        "scope" => ScopeStore::scope_id_for(value)
            .map(ScopeStore::key_for)
            .ok_or_else(|| invalid("a scope id or \"global\"")),
        "scope_type" => {
            let scope_type = value.to_lowercase();
            if SCOPE_TYPES.contains(&scope_type.as_str()) {
                Ok(scope_type)
            } else {
                Err(invalid("global, org, team or agent"))
            }
        }
        other => Err(ApiError::bad_request(format!(
            "Invalid condition_type {:?}: must be one of {}",
            other,
            CONDITION_TYPES.join(", ")
        ))),
    }
}

/// Build the engine rule for a stored policy
///
/// Fails for a policy whose stored effect or conditions are invalid (saved before validation).
pub fn policy_rule(policy: &StoredPolicy) -> ApiResult<Rule> {
    let effect = match normalize_effect(&policy.effect)?.as_str() {
        "allow" => Effect::Allow,
        _ => Effect::Deny,
    };
    let conditions = normalize_conditions(policy.conditions.clone())?
        .into_iter()
        .map(|condition| {
            let alternatives = split_values(&condition.value)
                .into_iter()
                .map(|value| rule_condition(&condition.condition_type, value))
                .collect();
            RuleCondition::Any(alternatives)
        })
        .collect();
    Ok(
        Rule::new(policy.name.clone(), RuleCondition::All(conditions), effect)
            .with_priority(policy.priority),
    )
}

/// The engine condition for one normalized condition value
fn rule_condition(condition_type: &str, value: &str) -> RuleCondition {
    match condition_type {
        "action" => Action::from_name(value)
            .map(RuleCondition::Action)
            .unwrap_or(RuleCondition::Any(Vec::new())),
        "agent" => value
            .parse::<Uuid>()
            .map(|id| RuleCondition::Agent(AgentId(id)))
            .unwrap_or(RuleCondition::Any(Vec::new())),
        "scope" => ScopeStore::scope_id_for(value)
            .map(RuleCondition::Scope)
            .unwrap_or(RuleCondition::Any(Vec::new())),
        _ => RuleCondition::AttributeEquals {
            key: ATTR_SCOPE_TYPE.to_string(),
            value: value.to_string(),
        },
    }
}

/// Checks one caller's memory operations against the default rules and the stored policies
pub struct Enforcer<'a> {
    state: &'a AppState,
    caller: &'a AuthenticatedAgent,
    agent_id: AgentId,
    defaults: PolicyEngine,
    policies: PolicyEngine,
    /// Scope types looked up so far, so listing many memories reads each scope once
    scope_types: Mutex<HashMap<ScopeId, String>>,
}

impl<'a> Enforcer<'a> {
    /// Load the enabled stored policies for a request by `caller`
    pub fn load(state: &'a AppState, caller: &'a AuthenticatedAgent) -> ApiResult<Self> {
        let mut policies = PolicyEngine::permissive();
        let stored = state
            .policy_store
            .list()
            .map_err(|e| ApiError::internal(format!("Failed to load policies: {}", e)))?;
        for policy in stored.iter().filter(|p| p.enabled) {
            match policy_rule(policy) {
                Ok(rule) => policies.add_rule(rule),
                Err(e) => tracing::warn!(
                    "Ignoring invalid policy {} ({}): {}. Fix or delete it",
                    policy.name,
                    policy.id,
                    e
                ),
            }
        }
        let agent_id = caller
            .agent
            .id
            .parse::<Uuid>()
            .map(AgentId)
            .unwrap_or(AgentId(Uuid::nil()));
        Ok(Self {
            state,
            caller,
            agent_id,
            defaults: PolicyEngine::with_default_rules(),
            policies,
            scope_types: Mutex::new(HashMap::new()),
        })
    }

    /// How a scope relates to the caller's scope chain
    fn relation(&self, scope: ScopeId) -> &'static str {
        let chain = &self.caller.scope_chain;
        if chain.owns(scope) {
            SCOPE_OWN
        } else if chain.can_read(scope) {
            SCOPE_ANCESTOR
        } else {
            SCOPE_OTHER
        }
    }

    /// The stored type of a scope, or "" if the scope store does not know it
    fn scope_type(&self, scope: ScopeId) -> String {
        let mut cache = self.scope_types.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .entry(scope)
            .or_insert_with(|| {
                self.state
                    .scope_store
                    .get_by_scope_id(scope)
                    .ok()
                    .flatten()
                    .map(|s| s.scope_type)
                    .unwrap_or_default()
            })
            .clone()
    }

    /// Decide an action on a scope: Ok, or Err with the reason it is denied
    pub fn decide(&self, action: Action, scope: ScopeId) -> Result<(), String> {
        let context = EvaluationContext::new(self.agent_id, scope, action)
            .with_attribute(ATTR_SCOPE_RELATION, self.relation(scope))
            .with_attribute(ATTR_ADMIN, self.caller.is_admin().to_string())
            .with_attribute(ATTR_SCOPE_TYPE, self.scope_type(scope));

        if !self.defaults.decide(&context).is_allowed() {
            return Err(format!(
                "Agent {} may not {} in scope {}: agents read their own scopes and those \
                 scopes' ancestors and write only their own scopes; Global and other scopes \
                 need an admin capability",
                self.caller.agent.name,
                action.name(),
                ScopeStore::key_for(scope)
            ));
        }
        let decision = self.policies.decide(&context);
        if !decision.is_allowed() {
            return Err(format!(
                "Policy {:?} denies {} in scope {} for agent {}",
                decision.rule.unwrap_or_default(),
                action.name(),
                ScopeStore::key_for(scope),
                self.caller.agent.name
            ));
        }
        Ok(())
    }

    /// Check an action on a scope, answering 403 if it is denied
    pub fn check(&self, action: Action, scope: ScopeId) -> ApiResult<()> {
        self.decide(action, scope).map_err(ApiError::Forbidden)
    }

    /// Whether a memory may appear in list and query results: reading and querying its
    /// scope must both be allowed
    pub fn can_list(&self, memory: &MemoryObject) -> bool {
        self.decide(Action::Read, memory.scope_id).is_ok()
            && self.decide(Action::Query, memory.scope_id).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn condition(condition_type: &str, value: &str) -> StoredCondition {
        StoredCondition {
            condition_type: condition_type.to_string(),
            value: value.to_string(),
        }
    }

    #[test]
    fn test_effects_are_validated() {
        assert_eq!(normalize_effect(" Deny ").unwrap(), "deny");
        assert!(normalize_effect("maybe").is_err());
    }

    #[test]
    fn test_conditions_are_validated_and_normalized() {
        let global_uuid = ScopeId::global().to_string();
        let agent = Uuid::new_v4().to_string();
        let normalized = normalize_conditions(vec![
            condition("Action", "Read, WRITE"),
            condition("scope", &global_uuid),
            condition("scope_type", "Team"),
            condition("agent", &agent),
        ])
        .unwrap();
        assert_eq!(normalized[0].condition_type, "action");
        assert_eq!(normalized[0].value, "read,write");
        assert_eq!(normalized[1].value, "global");
        assert_eq!(normalized[2].value, "team");
        assert_eq!(normalized[3].value, agent);

        for bad in [
            condition("colour", "red"),
            condition("action", "fly"),
            condition("action", "admin"),
            condition("action", " , "),
            condition("agent", "bob"),
            condition("scope", "default"),
            condition("scope_type", "planet"),
        ] {
            assert!(
                normalize_conditions(vec![bad.clone()]).is_err(),
                "{:?}",
                bad
            );
        }
    }

    #[test]
    fn test_policy_rule_matches_its_conditions() {
        let policy = StoredPolicy::new(
            "no-team-deletes".to_string(),
            String::new(),
            "deny".to_string(),
            vec![
                condition("action", "delete,update"),
                condition("scope_type", "team"),
            ],
            5,
        );
        let rule = policy_rule(&policy).unwrap();
        assert_eq!(rule.effect, Effect::Deny);
        assert_eq!(rule.priority, 5);

        let ctx = |action, scope_type: &str| {
            EvaluationContext::new(AgentId::new(), ScopeId::new(), action)
                .with_attribute(ATTR_SCOPE_TYPE, scope_type)
        };
        assert!(rule.matches(&ctx(Action::Delete, "team")));
        assert!(rule.matches(&ctx(Action::Update, "team")));
        assert!(!rule.matches(&ctx(Action::Read, "team")));
        assert!(!rule.matches(&ctx(Action::Delete, "org")));
    }
}
