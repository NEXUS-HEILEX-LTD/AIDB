//! Create entity and relation handlers

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::error::McpResult;
use crate::graph_manager::KnowledgeGraphManager;
use crate::types::{AgentContext, GraphEntity, GraphRelation};

/// Input for create_entities tool
#[derive(Debug, Deserialize)]
pub struct CreateEntitiesInput {
    pub entities: Vec<GraphEntity>,
}

/// Output for create_entities tool
#[derive(Debug, Serialize)]
pub struct CreateEntitiesOutput {
    pub entities: Vec<GraphEntity>,
    pub agent: AgentContext,
}

/// Handle create_entities MCP tool
///
/// Server-managed fields (owner, timestamps, decay score) are not taken from MCP clients:
/// otherwise an agent could backdate entities or pin them to the top of every ranking. The
/// offline migration calls the manager directly and keeps them.
pub async fn handle_create_entities(
    manager: Arc<KnowledgeGraphManager>,
    input: CreateEntitiesInput,
    ctx: AgentContext,
) -> McpResult<String> {
    let entities = input
        .entities
        .into_iter()
        .map(|mut entity| {
            entity.created_by = None;
            entity.created_at = None;
            entity.last_accessed = None;
            entity.decay_score = None;
            entity
        })
        .collect();
    let created = manager.create_entities(entities, &ctx).await?;

    let output = CreateEntitiesOutput {
        entities: created,
        agent: ctx,
    };

    Ok(serde_json::to_string(&output).unwrap())
}

/// Input for create_relations tool
#[derive(Debug, Deserialize)]
pub struct CreateRelationsInput {
    pub relations: Vec<GraphRelation>,
}

/// Output for create_relations tool
#[derive(Debug, Serialize)]
pub struct CreateRelationsOutput {
    pub relations: Vec<GraphRelation>,
}

/// Handle create_relations MCP tool
pub async fn handle_create_relations(
    manager: Arc<KnowledgeGraphManager>,
    input: CreateRelationsInput,
    ctx: AgentContext,
) -> McpResult<String> {
    let created = manager.create_relations(input.relations, &ctx).await?;

    let output = CreateRelationsOutput { relations: created };

    Ok(serde_json::to_string(&output).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_create_entities_handler() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        let input = CreateEntitiesInput {
            entities: vec![GraphEntity {
                name: "Test".to_string(),
                entity_type: "Entity".to_string(),
                observations: vec!["obs".to_string()],
                access: None,
                created_at: None,
                last_accessed: None,
                decay_score: None,
                created_by: None,
                scope: "global".to_string(),
            }],
        };

        let result = handle_create_entities(manager, input, ctx).await.unwrap();
        assert!(result.contains("Test"));
    }

    #[tokio::test]
    async fn test_create_relations_handler() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        // Create entities first
        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "A".to_string(),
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
                        name: "B".to_string(),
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

        let input = CreateRelationsInput {
            relations: vec![GraphRelation {
                from: "A".to_string(),
                to: "B".to_string(),
                relation_type: "relates".to_string(),
            }],
        };

        let result = handle_create_relations(manager, input, ctx).await.unwrap();
        assert!(result.contains("relates"));
    }
}
