//! Auditor module for detecting and resolving knowledge graph issues
//!
//! Provides functionality for:
//! - Orphan relation detection (relations pointing to non-existent entities)
//! - Cleanup of invalid relations

use crate::error::McpResult;
use crate::graph_manager::KnowledgeGraphManager;
use crate::relation_store::StoredRelation;
use crate::types::AgentContext;

/// Represents an orphan relation (pointing to non-existent entities)
#[derive(Debug, Clone)]
pub struct OrphanRelation {
    /// The orphan relation
    pub relation: StoredRelation,
    /// Whether the 'from' entity is missing
    pub missing_from: bool,
    /// Whether the 'to' entity is missing
    pub missing_to: bool,
}

/// Auditor for knowledge graph integrity checks
pub struct Auditor<'a> {
    manager: &'a KnowledgeGraphManager,
}

impl<'a> Auditor<'a> {
    /// Create a new auditor for the given manager
    pub fn new(manager: &'a KnowledgeGraphManager) -> Self {
        Self { manager }
    }

    /// Find the orphan relations (relations where one or both entities don't exist) that
    /// `ctx` may see
    ///
    /// A relation naming an entity the agent cannot see is left out, so the report never
    /// reveals a hidden entity's name. Entities are checked without recording an access.
    pub async fn find_orphan_relations(
        &self,
        ctx: &AgentContext,
    ) -> McpResult<Vec<OrphanRelation>> {
        let mut orphans = Vec::new();

        for relation in self.manager.relations().all() {
            let from = self.manager.peek_entity(&relation.from).await?;
            let to = self.manager.peek_entity(&relation.to).await?;
            if from.is_some() && to.is_some() {
                continue;
            }
            let hidden = [&from, &to]
                .into_iter()
                .flatten()
                .any(|entity| !self.manager.can_access(entity, ctx));
            if hidden {
                continue;
            }
            orphans.push(OrphanRelation {
                missing_from: from.is_none(),
                missing_to: to.is_none(),
                relation,
            });
        }

        Ok(orphans)
    }

    /// Remove all orphan relations and return the count removed
    pub async fn cleanup_orphan_relations(&self, ctx: &AgentContext) -> McpResult<usize> {
        let orphans = self.find_orphan_relations(ctx).await?;
        let count = orphans.len();

        for orphan in orphans {
            self.manager.relations().remove(&orphan.relation)?;
        }

        Ok(count)
    }
}

/// What `audit_graph` reports
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct AuditReport {
    /// Relations whose source or target entity does not exist
    pub orphan_relations: Vec<OrphanRelationSummary>,
    /// Relations removed (with fix)
    pub removed_relations: usize,
    /// Groups of entity names that differ only in case
    pub duplicate_names: Vec<Vec<String>>,
    /// Entities without observations
    pub empty_entities: Vec<String>,
    /// Entities whose decay score is below the cold threshold
    pub cold_entities: Vec<String>,
    /// Entities checked
    pub entities: usize,
}

/// One orphan relation in a report
#[derive(Debug, Clone, serde::Serialize)]
pub struct OrphanRelationSummary {
    pub from: String,
    pub to: String,
    pub relation_type: String,
    pub missing_from: bool,
    pub missing_to: bool,
}

/// Longest list per finding in a report
const REPORT_LIMIT: usize = 50;

impl<'a> Auditor<'a> {
    /// Check the part of the graph `ctx` may see (all of it for a trusted agent); with
    /// `fix`, remove those orphan relations (the caller checks trust)
    pub async fn report(&self, ctx: &AgentContext, fix: bool) -> McpResult<AuditReport> {
        let orphans = self.find_orphan_relations(ctx).await?;
        let mut report = AuditReport {
            orphan_relations: orphans
                .iter()
                .take(REPORT_LIMIT)
                .map(|o| OrphanRelationSummary {
                    from: o.relation.from.clone(),
                    to: o.relation.to.clone(),
                    relation_type: o.relation.relation_type.clone(),
                    missing_from: o.missing_from,
                    missing_to: o.missing_to,
                })
                .collect(),
            ..AuditReport::default()
        };
        if fix {
            for orphan in &orphans {
                self.manager.relations().remove(&orphan.relation)?;
            }
            report.removed_relations = orphans.len();
        }

        let entities = self.manager.visible_entities(ctx).await?;
        report.entities = entities.len();
        let cold = aidb_memory::DecayConfig::default().cold_threshold;
        let mut by_lowercase: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for entity in &entities {
            by_lowercase
                .entry(entity.name.to_lowercase())
                .or_default()
                .push(entity.name.clone());
            if entity.observations.is_empty() && report.empty_entities.len() < REPORT_LIMIT {
                report.empty_entities.push(entity.name.clone());
            }
            if entity.decay_score.is_some_and(|d| d < cold)
                && report.cold_entities.len() < REPORT_LIMIT
            {
                report.cold_entities.push(entity.name.clone());
            }
        }
        report.duplicate_names = by_lowercase
            .into_values()
            .filter(|names| names.len() > 1)
            .take(REPORT_LIMIT)
            .map(|mut names| {
                names.sort();
                names
            })
            .collect();
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GraphEntity, GraphRelation};
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_report_finds_problems_and_fix_removes_orphans() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();
        let entity = |name: &str, observations: &[&str]| GraphEntity {
            name: name.to_string(),
            entity_type: "Entity".to_string(),
            observations: observations.iter().map(|o| o.to_string()).collect(),
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        };
        manager
            .create_entities(
                vec![
                    entity("Alpha", &["a"]),
                    entity("alpha", &["b"]),
                    entity("Empty", &[]),
                ],
                &ctx,
            )
            .await
            .unwrap();
        manager
            .create_relations(
                vec![GraphRelation {
                    from: "Alpha".to_string(),
                    to: "Gone".to_string(),
                    relation_type: "uses".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        let auditor = Auditor::new(&manager);
        let report = auditor.report(&ctx, false).await.unwrap();
        assert_eq!(report.entities, 3);
        assert_eq!(report.orphan_relations.len(), 1);
        assert!(report.orphan_relations[0].missing_to);
        assert_eq!(report.removed_relations, 0);
        // Sorted, so "Alpha" (uppercase sorts first) leads
        assert_eq!(
            report.duplicate_names,
            vec![vec!["Alpha".to_string(), "alpha".to_string()]]
        );
        assert_eq!(report.empty_entities, vec!["Empty".to_string()]);

        let fixed = auditor.report(&ctx, true).await.unwrap();
        assert_eq!(fixed.removed_relations, 1);
        assert!(auditor
            .report(&ctx, false)
            .await
            .unwrap()
            .orphan_relations
            .is_empty());
    }

    /// An untrusted agent may run the audit, but its report must not name entities it
    /// cannot see
    #[tokio::test]
    async fn test_report_leaves_out_hidden_entities() {
        let (manager, _dir) = create_test_manager().await;
        let admin = AgentContext::admin();
        let entity = |name: &str, entity_type: &str, scope: &str| GraphEntity {
            name: name.to_string(),
            entity_type: entity_type.to_string(),
            observations: vec![],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: scope.to_string(),
        };
        manager
            .create_entities(
                vec![
                    entity("Secret_Empty", "Note", "team_secret"),
                    entity("secret_empty", "Note", "team_secret"),
                    entity("Public_Empty", "Rule", "global"),
                ],
                &admin,
            )
            .await
            .unwrap();
        manager
            .create_relations(
                vec![GraphRelation {
                    from: "Secret_Empty".to_string(),
                    to: "Gone".to_string(),
                    relation_type: "uses".to_string(),
                }],
                &admin,
            )
            .await
            .unwrap();

        let outsider = AgentContext::anonymous();
        let report = Auditor::new(&manager)
            .report(&outsider, false)
            .await
            .unwrap();
        let text = serde_json::to_string(&report).unwrap().to_lowercase();
        assert!(!text.contains("secret"), "{}", text);
        assert_eq!(report.entities, 1);
        assert_eq!(report.empty_entities, vec!["Public_Empty".to_string()]);

        // The admin sees everything
        let full = Auditor::new(&manager).report(&admin, false).await.unwrap();
        assert_eq!(full.entities, 3);
        assert_eq!(full.orphan_relations.len(), 1);
        assert_eq!(full.duplicate_names.len(), 1);
    }

    async fn create_test_manager() -> (KnowledgeGraphManager, TempDir) {
        let dir = TempDir::new().unwrap();
        // Use in_memory() for tests - it uses mock embeddings and doesn't need API key
        let manager = KnowledgeGraphManager::in_memory().await.unwrap();
        (manager, dir)
    }

    #[tokio::test]
    async fn test_detect_orphan_relation_missing_from() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create only the 'to' entity (not the 'from' entity)
        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Entity_B".to_string(),
                    entity_type: "Entity".to_string(),
                    observations: vec!["B exists".to_string()],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: None,
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Create relation pointing FROM non-existent entity
        manager
            .create_relations(
                vec![GraphRelation {
                    from: "Entity_A".to_string(), // Does not exist
                    to: "Entity_B".to_string(),
                    relation_type: "relates_to".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Find orphans
        let auditor = Auditor::new(&manager);
        let orphans = auditor.find_orphan_relations(&ctx).await.unwrap();

        assert_eq!(orphans.len(), 1);
        assert!(orphans[0].missing_from);
        assert!(!orphans[0].missing_to);
    }

    #[tokio::test]
    async fn test_detect_orphan_relation_missing_to() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create only the 'from' entity (not the 'to' entity)
        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Entity_A".to_string(),
                    entity_type: "Entity".to_string(),
                    observations: vec!["A exists".to_string()],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: None,
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Create relation pointing TO non-existent entity
        manager
            .create_relations(
                vec![GraphRelation {
                    from: "Entity_A".to_string(),
                    to: "Entity_B".to_string(), // Does not exist
                    relation_type: "relates_to".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Find orphans
        let auditor = Auditor::new(&manager);
        let orphans = auditor.find_orphan_relations(&ctx).await.unwrap();

        assert_eq!(orphans.len(), 1);
        assert!(!orphans[0].missing_from);
        assert!(orphans[0].missing_to);
    }

    #[tokio::test]
    async fn test_cleanup_removes_orphans() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create entity then delete it, leaving orphan relation
        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "Entity_A".to_string(),
                        entity_type: "Entity".to_string(),
                        observations: vec![],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                    GraphEntity {
                        name: "Entity_B".to_string(),
                        entity_type: "Entity".to_string(),
                        observations: vec![],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                ],
                &ctx,
            )
            .await
            .unwrap();

        // Create relation
        manager
            .create_relations(
                vec![GraphRelation {
                    from: "Entity_A".to_string(),
                    to: "Entity_B".to_string(),
                    relation_type: "relates_to".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Verify relation exists
        let stats = manager.get_stats(&ctx).await.unwrap();
        assert_eq!(stats.relation_count, 1);

        // Delete one entity (this already removes relations via remove_for_entity)
        // So let's manually add an orphan relation to test cleanup
        // We need to bypass the normal flow to create a true orphan

        // Actually, let's test by deleting via the store directly
        // For now, we'll test that cleanup works when orphans exist

        // Delete Entity_A through the normal flow (which removes relations)
        manager
            .delete_entities(vec!["Entity_A".to_string()], &ctx)
            .await
            .unwrap();

        // Add a new orphan relation manually for testing
        manager
            .create_relations(
                vec![GraphRelation {
                    from: "NonExistent".to_string(),
                    to: "Entity_B".to_string(),
                    relation_type: "orphan".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Now cleanup should find and remove the orphan
        let auditor = Auditor::new(&manager);
        let removed = auditor.cleanup_orphan_relations(&ctx).await.unwrap();

        assert_eq!(removed, 1);

        // Verify orphans are gone
        let orphans = auditor.find_orphan_relations(&ctx).await.unwrap();
        assert_eq!(orphans.len(), 0);
    }
}
