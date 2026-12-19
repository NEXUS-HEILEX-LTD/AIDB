//! Modify tool handlers: add_observations

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::error::McpResult;
use crate::graph_manager::KnowledgeGraphManager;
use crate::types::{AgentContext, ObservationAddition};

/// Input for add_observations tool
#[derive(Debug, Deserialize)]
pub struct AddObservationsInput {
    pub observations: Vec<ObservationAddition>,
}

/// Output for add_observations tool
#[derive(Debug, Serialize)]
pub struct AddObservationsOutput {
    pub results: Vec<ObservationResult>,
}

#[derive(Debug, Serialize)]
pub struct ObservationResult {
    #[serde(rename = "entityName")]
    pub entity_name: String,
    #[serde(rename = "addedObservations")]
    pub added_observations: Vec<String>,
}

/// Handle add_observations MCP tool
pub async fn handle_add_observations(
    manager: Arc<KnowledgeGraphManager>,
    input: AddObservationsInput,
    ctx: AgentContext,
) -> McpResult<String> {
    let added = manager.add_observations(input.observations, &ctx).await?;

    let results: Vec<ObservationResult> = added
        .into_iter()
        .map(|a| ObservationResult {
            entity_name: a.entity_name,
            added_observations: a.contents,
        })
        .collect();

    let output = AddObservationsOutput { results };

    Ok(serde_json::to_string(&output).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::GraphEntity;

    #[tokio::test]
    async fn test_add_observations_handler() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Entity_Test".to_string(),
                    entity_type: "Entity".to_string(),
                    observations: vec!["Initial".to_string()],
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

        let input = AddObservationsInput {
            observations: vec![ObservationAddition {
                entity_name: "Entity_Test".to_string(),
                contents: vec!["New observation".to_string()],
            }],
        };

        let result = handle_add_observations(manager.clone(), input, ctx.clone())
            .await
            .unwrap();
        assert!(result.contains("New observation"));

        // Verify observation was added
        let entity = manager.get_entity("Entity_Test").await.unwrap().unwrap();
        assert_eq!(entity.observations.len(), 2);
    }
}
