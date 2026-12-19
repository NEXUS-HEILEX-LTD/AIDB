//! Delete entity, observation, and relation handlers

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::error::McpResult;
use crate::graph_manager::KnowledgeGraphManager;
use crate::types::{AgentContext, GraphRelation, ObservationDeletion};

/// Input for delete_entities tool
#[derive(Debug, Deserialize)]
pub struct DeleteEntitiesInput {
    #[serde(rename = "entityNames")]
    pub entity_names: Vec<String>,
}

/// Output for delete_entities tool
#[derive(Debug, Serialize)]
pub struct DeleteEntitiesOutput {
    pub deleted: Vec<String>,
}

/// Handle delete_entities MCP tool
pub async fn handle_delete_entities(
    manager: Arc<KnowledgeGraphManager>,
    input: DeleteEntitiesInput,
    ctx: AgentContext,
) -> McpResult<String> {
    let deleted = manager.delete_entities(input.entity_names, &ctx).await?;

    let output = DeleteEntitiesOutput { deleted };

    Ok(serde_json::to_string(&output).unwrap())
}

/// Input for delete_observations tool
#[derive(Debug, Deserialize)]
pub struct DeleteObservationsInput {
    pub deletions: Vec<ObservationDeletion>,
}

/// Handle delete_observations MCP tool
pub async fn handle_delete_observations(
    manager: Arc<KnowledgeGraphManager>,
    input: DeleteObservationsInput,
    ctx: AgentContext,
) -> McpResult<String> {
    manager.delete_observations(input.deletions, &ctx).await?;

    Ok(serde_json::to_string(&serde_json::json!({"success": true})).unwrap())
}

/// Input for delete_relations tool
#[derive(Debug, Deserialize)]
pub struct DeleteRelationsInput {
    pub relations: Vec<GraphRelation>,
}

/// Handle delete_relations MCP tool
pub async fn handle_delete_relations(
    manager: Arc<KnowledgeGraphManager>,
    input: DeleteRelationsInput,
    ctx: AgentContext,
) -> McpResult<String> {
    manager.delete_relations(input.relations, &ctx).await?;

    Ok(serde_json::to_string(&serde_json::json!({"success": true})).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::GraphEntity;

    #[tokio::test]
    async fn test_delete_entities_handler() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        // Create first
        manager
            .create_entities(
                vec![GraphEntity {
                    name: "ToDelete".to_string(),
                    entity_type: "Entity".to_string(),
                    observations: vec![],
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

        let input = DeleteEntitiesInput {
            entity_names: vec!["ToDelete".to_string()],
        };

        let result = handle_delete_entities(manager.clone(), input, ctx.clone())
            .await
            .unwrap();
        assert!(result.contains("ToDelete"));

        // Verify deleted
        assert!(manager.get_entity("ToDelete").await.unwrap().is_none());
    }
}
