//! Validating and applying an import of a knowledge graph
//!
//! [`plan_migration`] compares the records parsed from a JSONL file with what
//! the store already holds and produces a [`MigrationReport`]: new entities, entities already
//! present unchanged, conflicts (an entity of the same name with another type or other
//! observations), names repeated in the input, ephemeral entities (Session, Thought and Cache
//! records are per-session scratch data and are skipped unless asked for), and relations that
//! are new, already present, or dangling (an end that exists neither in the store nor among
//! the entities being imported). Entities over the input limits (an empty or oversized name or
//! type, too many or too long observations) are reported and skipped, so an import never stops
//! halfway. Nothing is written until [`apply_migration`].

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::error::McpResult;
use crate::graph_manager::{validate_entity, KnowledgeGraphManager, MAX_OBSERVATIONS};
use crate::types::{AgentContext, GraphEntity, GraphRelation, ObservationAddition};

/// Entity types holding per-session scratch data
pub const EPHEMERAL_TYPES: [&str; 3] = ["Session", "Thought", "Cache"];

/// Longest list per finding kept in a report
const REPORT_LIMIT: usize = 200;

/// An entity whose name the store already uses differently
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EntityConflict {
    pub name: String,
    pub existing_type: String,
    pub incoming_type: String,
    /// Observations in the import that the stored entity lacks
    pub new_observations: usize,
    /// Observations the stored entity has that the import lacks
    pub missing_observations: usize,
}

/// An entity the import cannot take as it is
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InvalidEntity {
    pub name: String,
    pub reason: String,
}

/// A relation with an end that will not exist
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DanglingRelation {
    pub from: String,
    pub to: String,
    pub relation_type: String,
    pub missing_from: bool,
    pub missing_to: bool,
}

/// What a migration found, and did when applied
#[derive(Debug, Clone, Default, Serialize)]
pub struct MigrationReport {
    pub parsed_entities: usize,
    pub parsed_relations: usize,
    /// Lines that could not be read, with the reason
    pub parse_errors: Vec<String>,
    /// Entities not in the store yet
    pub new_entities: usize,
    /// Entities already stored with the same type and observations
    pub identical_entities: Vec<String>,
    /// Entities stored with another type or other observations
    pub conflicts: Vec<EntityConflict>,
    /// Names that appear more than once in the input (the first is used)
    pub duplicates_in_input: Vec<String>,
    /// Session, Thought and Cache entities, skipped unless included
    pub ephemeral_entities: Vec<String>,
    /// Entities over the input limits, skipped (and merges that would exceed them)
    pub invalid_entities: Vec<InvalidEntity>,
    pub new_relations: usize,
    pub existing_relations: usize,
    pub dangling_relations: Vec<DanglingRelation>,
    /// Whether the migration was applied (false for a validation run)
    pub applied: bool,
    pub imported_entities: usize,
    pub imported_relations: usize,
    /// Conflicting entities whose new observations were merged in (with merge)
    pub merged_entities: usize,
}

impl MigrationReport {
    /// Whether anything needs a look before applying
    pub fn has_findings(&self) -> bool {
        !self.parse_errors.is_empty()
            || !self.invalid_entities.is_empty()
            || !self.conflicts.is_empty()
            || !self.duplicates_in_input.is_empty()
            || !self.dangling_relations.is_empty()
    }
}

/// What applying a migration would write
#[derive(Debug, Clone, Default)]
pub struct MigrationPlan {
    pub entities: Vec<GraphEntity>,
    pub relations: Vec<GraphRelation>,
    /// Conflicts with the same type, whose new observations `merge` adds
    pub mergeable: Vec<ObservationAddition>,
}

fn push_limited<T>(list: &mut Vec<T>, item: T) {
    if list.len() < REPORT_LIMIT {
        list.push(item);
    }
}

/// Compare parsed records with the store
pub async fn plan_migration(
    manager: &KnowledgeGraphManager,
    entities: Vec<GraphEntity>,
    relations: Vec<GraphRelation>,
    include_ephemeral: bool,
) -> McpResult<(MigrationReport, MigrationPlan)> {
    let mut report = MigrationReport {
        parsed_entities: entities.len(),
        parsed_relations: relations.len(),
        ..MigrationReport::default()
    };
    let mut plan = MigrationPlan::default();
    let stored: HashMap<String, GraphEntity> = manager
        .all_entities()
        .await?
        .into_iter()
        .map(|e| (e.name.clone(), e))
        .collect();

    let mut seen: HashSet<String> = HashSet::new();
    for entity in entities {
        if !seen.insert(entity.name.clone()) {
            push_limited(&mut report.duplicates_in_input, entity.name);
            continue;
        }
        if !include_ephemeral && EPHEMERAL_TYPES.contains(&entity.entity_type.as_str()) {
            push_limited(&mut report.ephemeral_entities, entity.name);
            continue;
        }
        if let Err(e) = validate_entity(&entity) {
            push_limited(
                &mut report.invalid_entities,
                InvalidEntity {
                    name: entity.name,
                    reason: e.to_string(),
                },
            );
            continue;
        }
        match stored.get(&entity.name) {
            None => {
                report.new_entities += 1;
                plan.entities.push(entity);
            }
            Some(existing) => {
                let have: HashSet<&String> = existing.observations.iter().collect();
                let incoming: HashSet<&String> = entity.observations.iter().collect();
                let new_observations: Vec<String> = entity
                    .observations
                    .iter()
                    .filter(|o| !have.contains(o))
                    .cloned()
                    .collect();
                let missing = have.difference(&incoming).count();
                if existing.entity_type == entity.entity_type
                    && new_observations.is_empty()
                    && missing == 0
                {
                    push_limited(&mut report.identical_entities, entity.name);
                    continue;
                }
                if existing.entity_type == entity.entity_type && !new_observations.is_empty() {
                    if existing.observations.len() + new_observations.len() > MAX_OBSERVATIONS {
                        push_limited(
                            &mut report.invalid_entities,
                            InvalidEntity {
                                name: entity.name.clone(),
                                reason: format!(
                                    "merging would exceed {} observations",
                                    MAX_OBSERVATIONS
                                ),
                            },
                        );
                    } else {
                        plan.mergeable.push(ObservationAddition {
                            entity_name: entity.name.clone(),
                            contents: new_observations.clone(),
                        });
                    }
                }
                push_limited(
                    &mut report.conflicts,
                    EntityConflict {
                        name: entity.name,
                        existing_type: existing.entity_type.clone(),
                        incoming_type: entity.entity_type,
                        new_observations: new_observations.len(),
                        missing_observations: missing,
                    },
                );
            }
        }
    }

    // A relation needs both ends in the store or among the entities being imported
    let will_exist: HashSet<&str> = stored
        .keys()
        .map(String::as_str)
        .chain(plan.entities.iter().map(|e| e.name.as_str()))
        .collect();
    let mut seen_relations: HashSet<(String, String, String)> = HashSet::new();
    for relation in relations {
        let key = (
            relation.from.clone(),
            relation.to.clone(),
            relation.relation_type.clone(),
        );
        if !seen_relations.insert(key) {
            continue;
        }
        let (has_from, has_to) = (
            will_exist.contains(relation.from.as_str()),
            will_exist.contains(relation.to.as_str()),
        );
        if !has_from || !has_to {
            push_limited(
                &mut report.dangling_relations,
                DanglingRelation {
                    from: relation.from,
                    to: relation.to,
                    relation_type: relation.relation_type,
                    missing_from: !has_from,
                    missing_to: !has_to,
                },
            );
            continue;
        }
        if manager
            .relations()
            .exists(&relation.from, &relation.to, &relation.relation_type)
        {
            report.existing_relations += 1;
        } else {
            report.new_relations += 1;
            plan.relations.push(relation);
        }
    }

    Ok((report, plan))
}

/// Write a planned migration: new entities, then new relations, and with `merge` the new
/// observations of same-type conflicts. Runs as `ctx`, which must be allowed to write (the
/// migrate tool uses a trusted agent).
pub async fn apply_migration(
    manager: &KnowledgeGraphManager,
    plan: MigrationPlan,
    merge: bool,
    ctx: &AgentContext,
    report: &mut MigrationReport,
) -> McpResult<()> {
    for chunk in plan.entities.chunks(50) {
        report.imported_entities += manager.create_entities(chunk.to_vec(), ctx).await?.len();
    }
    if merge {
        for chunk in plan.mergeable.chunks(50) {
            report.merged_entities += manager.add_observations(chunk.to_vec(), ctx).await?.len();
        }
    }
    for chunk in plan.relations.chunks(100) {
        report.imported_relations += manager.create_relations(chunk.to_vec(), ctx).await?.len();
    }
    report.applied = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(name: &str, entity_type: &str, observations: &[&str]) -> GraphEntity {
        GraphEntity {
            name: name.to_string(),
            entity_type: entity_type.to_string(),
            observations: observations.iter().map(|o| o.to_string()).collect(),
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        }
    }

    fn relation(from: &str, to: &str) -> GraphRelation {
        GraphRelation {
            from: from.to_string(),
            to: to.to_string(),
            relation_type: "uses".to_string(),
        }
    }

    #[tokio::test]
    async fn test_plan_reports_conflicts_and_stale_data_then_applies() {
        let manager = KnowledgeGraphManager::in_memory().await.unwrap();
        let ctx = AgentContext::admin();
        manager
            .create_entities(
                vec![
                    entity("Same", "Project", &["a"]),
                    entity("Diff", "Project", &["a"]),
                    entity("Clash", "Project", &["a"]),
                ],
                &ctx,
            )
            .await
            .unwrap();
        manager
            .create_relations(vec![relation("Same", "Diff")], &ctx)
            .await
            .unwrap();

        let input = vec![
            entity("Same", "Project", &["a"]),
            entity("Diff", "Project", &["a", "b"]),
            entity("Clash", "Person", &["a"]),
            entity("New", "Project", &["n"]),
            entity("New", "Project", &["again"]),
            entity("Session_42", "Session", &["scratch"]),
        ];
        let relations = vec![
            relation("New", "Same"),
            relation("New", "Ghost"),
            relation("Same", "Diff"),
        ];
        let (report, plan) = plan_migration(&manager, input, relations, false)
            .await
            .unwrap();

        assert_eq!(report.parsed_entities, 6);
        assert_eq!(report.new_entities, 1);
        assert_eq!(report.identical_entities, vec!["Same".to_string()]);
        assert_eq!(report.duplicates_in_input, vec!["New".to_string()]);
        assert_eq!(report.ephemeral_entities, vec!["Session_42".to_string()]);
        let conflicts: Vec<&str> = report.conflicts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(conflicts, vec!["Diff", "Clash"]);
        assert_eq!(report.conflicts[0].new_observations, 1);
        assert_eq!(report.conflicts[1].incoming_type, "Person");
        assert_eq!(report.new_relations, 1);
        assert_eq!(report.existing_relations, 1);
        assert_eq!(report.dangling_relations.len(), 1);
        assert!(report.dangling_relations[0].missing_to);
        assert!(report.has_findings());
        // Validation wrote nothing
        assert!(manager.get_entity("New").await.unwrap().is_none());

        let mut report = report;
        apply_migration(&manager, plan, true, &ctx, &mut report)
            .await
            .unwrap();
        assert!(report.applied);
        assert_eq!(report.imported_entities, 1);
        assert_eq!(report.imported_relations, 1);
        assert_eq!(report.merged_entities, 1);
        assert!(manager.get_entity("New").await.unwrap().is_some());
        assert!(manager.get_entity("Session_42").await.unwrap().is_none());
        let diff = manager.get_entity("Diff").await.unwrap().unwrap();
        assert_eq!(diff.observations, vec!["a".to_string(), "b".to_string()]);
        // A type clash is never merged
        let clash = manager.get_entity("Clash").await.unwrap().unwrap();
        assert_eq!(clash.entity_type, "Project");
        assert!(manager.relations().exists("New", "Same", "uses"));
        assert!(!manager.relations().exists("New", "Ghost", "uses"));
    }

    #[tokio::test]
    async fn test_entities_over_the_limits_are_reported_not_imported() {
        let manager = KnowledgeGraphManager::in_memory().await.unwrap();
        let ctx = AgentContext::admin();
        let huge = "x".repeat(crate::graph_manager::MAX_OBSERVATION_LEN + 1);
        let input = vec![
            entity("Fine", "Project", &["ok"]),
            entity("Huge", "Project", &[huge.as_str()]),
            entity("", "Project", &["nameless"]),
        ];
        let (mut report, plan) = plan_migration(&manager, input, vec![], false)
            .await
            .unwrap();
        let invalid: Vec<&str> = report
            .invalid_entities
            .iter()
            .map(|i| i.name.as_str())
            .collect();
        assert_eq!(invalid, vec!["Huge", ""]);
        assert!(report.has_findings());
        assert_eq!(report.new_entities, 1);

        apply_migration(&manager, plan, false, &ctx, &mut report)
            .await
            .unwrap();
        assert_eq!(report.imported_entities, 1);
        assert!(manager.get_entity("Fine").await.unwrap().is_some());
    }
}
