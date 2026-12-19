use aidb_mcp::*;
use std::sync::Arc;
use tempfile::TempDir;

#[tokio::test]
async fn test_full_workflow() {
    let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
    let ctx = AgentContext::admin();

    // 1. Create entities
    let entities = vec![
        GraphEntity {
            name: "Project_Test".to_string(),
            entity_type: "Project".to_string(),
            observations: vec!["Test project".to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        },
        GraphEntity {
            name: "Rule_Testing".to_string(),
            entity_type: "Rule".to_string(),
            observations: vec!["Always test".to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        },
    ];

    let created = manager.create_entities(entities, &ctx).await.unwrap();
    assert_eq!(created.len(), 2);

    // 2. Create relation
    let relations = vec![GraphRelation {
        from: "Project_Test".to_string(),
        to: "Rule_Testing".to_string(),
        relation_type: "follows".to_string(),
    }];

    manager.create_relations(relations, &ctx).await.unwrap();

    // 3. Search
    let graph = manager.search_nodes("test", &ctx).await.unwrap();
    assert!(graph.entities.iter().any(|e| e.name == "Project_Test"));

    // 4. Get stats
    let stats = manager.get_stats(&ctx).await.unwrap();
    assert_eq!(stats.entity_count, 2);
    assert_eq!(stats.relation_count, 1);

    // 5. Add observations
    manager
        .add_observations(
            vec![ObservationAddition {
                entity_name: "Project_Test".to_string(),
                contents: vec!["Added via test".to_string()],
            }],
            &ctx,
        )
        .await
        .unwrap();

    let entity = manager.get_entity("Project_Test").await.unwrap().unwrap();
    assert_eq!(entity.observations.len(), 2);
}

#[tokio::test]
async fn test_relations_persist_across_restart() {
    let dir = TempDir::new().unwrap();
    let ctx = AgentContext::admin();

    // Phase 1: Create manager, add entities and relation
    {
        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();

        // Create two entities
        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "Entity_A".to_string(),
                        entity_type: "Entity".to_string(),
                        observations: vec!["First entity".to_string()],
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
                        observations: vec!["Second entity".to_string()],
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

        // Create relation between them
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
        assert_eq!(
            stats.relation_count, 1,
            "Relation should exist before restart"
        );

        // Manager dropped here - simulates process shutdown
    }

    // Phase 2: Reopen manager from same directory, verify relation persisted
    {
        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();

        // Relation should still exist after restart
        let stats = manager.get_stats(&ctx).await.unwrap();
        assert_eq!(
            stats.relation_count, 1,
            "Relation should persist across restart"
        );

        // Verify the relation is correct
        let graph = manager
            .open_nodes(vec!["Entity_A".to_string(), "Entity_B".to_string()], &ctx)
            .await
            .unwrap();

        assert_eq!(graph.relations.len(), 1);
        assert_eq!(graph.relations[0].from, "Entity_A");
        assert_eq!(graph.relations[0].to, "Entity_B");
        assert_eq!(graph.relations[0].relation_type, "relates_to");
    }
}

#[tokio::test]
async fn test_text_search_finds_entities_from_earlier_sessions() {
    let dir = TempDir::new().unwrap();
    let ctx = AgentContext::admin();
    let entity = GraphEntity {
        name: "Entity_Saved_Earlier".to_string(),
        entity_type: "Entity".to_string(),
        observations: vec!["Uses the zanzibar protocol".to_string()],
        access: None,
        created_at: None,
        last_accessed: None,
        decay_score: None,
        created_by: None,
        scope: "global".to_string(),
    };

    // Session 1: save the entity and find it by a word from its observation
    {
        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();
        manager.create_entities(vec![entity], &ctx).await.unwrap();

        let graph = manager.search_nodes("zanzibar", &ctx).await.unwrap();
        assert_eq!(graph.entities.len(), 1, "found in the saving session");
    }

    // Session 2: a new process over the same data directory.
    // Mock embeddings are unrelated hashes, so only text search can match "zanzibar".
    {
        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();

        let graph = manager.search_nodes("zanzibar", &ctx).await.unwrap();
        assert_eq!(graph.entities.len(), 1, "found after a restart");
        assert_eq!(graph.entities[0].name, "Entity_Saved_Earlier");
    }
}
