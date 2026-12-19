//! Query tool handlers: read_graph, search_nodes, open_nodes, get_stats

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::error::McpResult;
use crate::graph_manager::KnowledgeGraphManager;
use crate::types::{AgentContext, KnowledgeGraph, ProjectedEntity, ProjectedGraph, Projection};

/// Handle read_graph MCP tool
pub async fn handle_read_graph(
    manager: Arc<KnowledgeGraphManager>,
    ctx: AgentContext,
) -> McpResult<String> {
    let graph = manager.read_graph(&ctx).await?;

    #[derive(Serialize)]
    struct Output {
        #[serde(flatten)]
        graph: KnowledgeGraph,
        agent: AgentContext,
    }

    let output = Output { graph, agent: ctx };

    Ok(serde_json::to_string(&output).unwrap())
}

/// Input for search_nodes tool
#[derive(Debug, Deserialize)]
pub struct SearchNodesInput {
    pub query: String,
    /// Projection level: "minimal", "summary" (default), or "full"
    #[serde(default)]
    pub projection: Option<Projection>,
    /// Maximum number of results to return
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Handle search_nodes MCP tool
/// Returns projected results based on projection level for token efficiency
pub async fn handle_search_nodes(
    manager: Arc<KnowledgeGraphManager>,
    input: SearchNodesInput,
    ctx: AgentContext,
) -> McpResult<String> {
    let graph = manager.search_nodes(&input.query, &ctx).await?;
    let projection = input.projection.unwrap_or_default();

    // Apply limit if specified
    let entities = if let Some(limit) = input.limit {
        graph.entities.into_iter().take(limit).collect()
    } else {
        graph.entities
    };

    // Project entities based on projection level
    let projected_entities: Vec<ProjectedEntity> = entities
        .iter()
        .map(|e| ProjectedEntity::from_entity(e, projection))
        .collect();

    let projected_graph = ProjectedGraph {
        entities: projected_entities,
        relations: graph.relations,
    };

    Ok(serde_json::to_string(&projected_graph).unwrap())
}

/// Input for open_nodes tool
#[derive(Debug, Deserialize)]
pub struct OpenNodesInput {
    pub names: Vec<String>,
}

/// Handle open_nodes MCP tool
pub async fn handle_open_nodes(
    manager: Arc<KnowledgeGraphManager>,
    input: OpenNodesInput,
    ctx: AgentContext,
) -> McpResult<String> {
    let graph = manager.open_nodes(input.names, &ctx).await?;

    Ok(serde_json::to_string(&graph).unwrap())
}

/// Handle get_stats MCP tool
pub async fn handle_get_stats(
    manager: Arc<KnowledgeGraphManager>,
    ctx: AgentContext,
) -> McpResult<String> {
    let stats = manager.get_stats(&ctx).await?;

    Ok(serde_json::to_string(&stats).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::GraphEntity;

    #[tokio::test]
    async fn test_search_nodes_handler() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Project_Test".to_string(),
                    entity_type: "Project".to_string(),
                    observations: vec!["A test project".to_string()],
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

        let input = SearchNodesInput {
            query: "test".to_string(),
            projection: None, // Default to Summary
            limit: None,
        };

        let result = handle_search_nodes(manager, input, ctx).await.unwrap();
        assert!(result.contains("Project_Test"));
        // Should have summary (first observation) but NOT full observations array
        assert!(result.contains("A test project")); // summary is first observation
    }

    #[tokio::test]
    async fn test_search_nodes_with_projection() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Entity_Projected".to_string(),
                    entity_type: "Entity".to_string(),
                    observations: vec![
                        "First observation".to_string(),
                        "Second observation".to_string(),
                    ],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: Some(0.9),
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Test Minimal projection
        let input_minimal = SearchNodesInput {
            query: "observation".to_string(),
            projection: Some(Projection::Minimal),
            limit: None,
        };
        let result_minimal = handle_search_nodes(Arc::clone(&manager), input_minimal, ctx.clone())
            .await
            .unwrap();
        let parsed: ProjectedGraph = serde_json::from_str(&result_minimal).unwrap();
        assert_eq!(parsed.entities.len(), 1);
        assert!(parsed.entities[0].summary.is_none());
        assert!(parsed.entities[0].observations.is_none());

        // Test Full projection
        let input_full = SearchNodesInput {
            query: "observation".to_string(),
            projection: Some(Projection::Full),
            limit: None,
        };
        let result_full = handle_search_nodes(Arc::clone(&manager), input_full, ctx.clone())
            .await
            .unwrap();
        let parsed_full: ProjectedGraph = serde_json::from_str(&result_full).unwrap();
        assert!(parsed_full.entities[0].observations.is_some());
        assert_eq!(
            parsed_full.entities[0].observations.as_ref().unwrap().len(),
            2
        );
    }

    #[tokio::test]
    async fn test_search_nodes_with_limit() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        // Create multiple entities
        for i in 1..=5 {
            manager
                .create_entities(
                    vec![GraphEntity {
                        name: format!("Limited_{}", i),
                        entity_type: "Entity".to_string(),
                        observations: vec![format!("Limited entity {}", i)],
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
        }

        let input = SearchNodesInput {
            query: "Limited".to_string(),
            projection: None,
            limit: Some(2),
        };

        let result = handle_search_nodes(manager, input, ctx).await.unwrap();
        let parsed: ProjectedGraph = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed.entities.len(), 2);
    }

    #[tokio::test]
    async fn test_open_nodes_handler() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Node_A".to_string(),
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

        let input = OpenNodesInput {
            names: vec!["Node_A".to_string()],
        };

        let result = handle_open_nodes(manager, input, ctx).await.unwrap();
        assert!(result.contains("Node_A"));
    }

    #[tokio::test]
    async fn test_get_stats_handler() {
        let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
        let ctx = AgentContext::admin();

        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "Entity1".to_string(),
                        entity_type: "Project".to_string(),
                        observations: vec![],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                    GraphEntity {
                        name: "Entity2".to_string(),
                        entity_type: "Rule".to_string(),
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

        let result = handle_get_stats(manager, ctx).await.unwrap();
        assert!(result.contains("entity_count"));
        assert!(result.contains("2"));
    }
}
