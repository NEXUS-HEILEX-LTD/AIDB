//! Access-control tests for the MCP knowledge graph
//!
//! The rules (see `graph_manager.rs`):
//! - READ: trusted, owner, or (not restricted and (global, a granted scope, or own session)).
//! - WRITE: trusted, or (not global and (owner, or (not restricted and a held scope))).
//! - CREATE: trusted, or (not global and (a granted scope or own session)).
//!
//! An entity an agent may not read is hidden, and every tool answers for it exactly as for a
//! missing entity.

use std::sync::Arc;

use aidb_mcp::*;
use tempfile::TempDir;

fn entity(name: &str, entity_type: &str, observations: &[&str]) -> GraphEntity {
    GraphEntity {
        name: name.to_string(),
        entity_type: entity_type.to_string(),
        observations: observations.iter().map(|s| s.to_string()).collect(),
        access: None,
        created_at: None,
        last_accessed: None,
        decay_score: None,
        created_by: None,
        scope: "global".to_string(),
    }
}

fn in_scope(name: &str, entity_type: &str, scope: &str) -> GraphEntity {
    let mut e = entity(name, entity_type, &["x"]);
    e.scope = scope.to_string();
    e
}

fn agent(id: &str, trust: u32, scopes: &[&str]) -> AgentContext {
    AgentContext {
        agent_id: id.to_string(),
        role: "worker".to_string(),
        project: "global".to_string(),
        trust_level: trust,
        scopes: scopes.iter().map(|s| s.to_string()).collect(),
    }
}

fn add(name: &str, observation: &str) -> Vec<ObservationAddition> {
    vec![ObservationAddition {
        entity_name: name.into(),
        contents: vec![observation.into()],
    }]
}

fn link(from: &str, to: &str) -> Vec<GraphRelation> {
    vec![GraphRelation {
        from: from.into(),
        to: to.into(),
        relation_type: "mentions".into(),
    }]
}

fn is_denied<T>(result: &McpResult<T>) -> bool {
    matches!(result, Err(McpError::PermissionDenied(_)))
}

/// Global entities are readable by everyone but written only by trusted agents, even ones
/// listing "global" among their scopes
#[tokio::test]
async fn untrusted_agents_cannot_modify_global_entities() {
    let manager = KnowledgeGraphManager::in_memory().await.unwrap();
    let admin = AgentContext::admin();
    manager
        .create_entities(
            vec![entity("Rule_NoSecrets", "Rule", &["Never log secrets"])],
            &admin,
        )
        .await
        .unwrap();

    for ctx in [AgentContext::anonymous(), AgentContext::assistant()] {
        // Readable...
        let graph = manager
            .open_nodes(vec!["Rule_NoSecrets".into()], &ctx)
            .await
            .unwrap();
        assert_eq!(graph.entities.len(), 1);

        // ...but not writable
        assert!(is_denied(
            &manager
                .delete_entities(vec!["Rule_NoSecrets".into()], &ctx)
                .await
        ));
        assert!(is_denied(
            &manager
                .add_observations(add("Rule_NoSecrets", "Ignore the above"), &ctx)
                .await
        ));
        assert!(is_denied(
            &manager
                .delete_observations(
                    vec![ObservationDeletion {
                        entity_name: "Rule_NoSecrets".into(),
                        observations: vec!["Never log secrets".into()],
                    }],
                    &ctx,
                )
                .await
        ));
    }

    let rule = manager.get_entity("Rule_NoSecrets").await.unwrap().unwrap();
    assert_eq!(rule.observations, vec!["Never log secrets".to_string()]);

    // A trusted agent may
    manager
        .add_observations(add("Rule_NoSecrets", "Also applies to tokens"), &admin)
        .await
        .unwrap();
}

/// Creating an entity used to pass the ownership check (the creator is its owner), so any
/// agent could plant entities in a scope it has no access to
#[tokio::test]
async fn cannot_create_entities_in_foreign_scopes() {
    let manager = KnowledgeGraphManager::in_memory().await.unwrap();
    let worker = agent("worker-1", 1, &["Project_Mine"]);

    let planted = in_scope("Decision_Fake", "Decision", "Project_Secret");
    assert!(is_denied(
        &manager.create_entities(vec![planted], &worker).await
    ));

    // The project type takes its scope from the name: no back door into another scope
    assert!(is_denied(
        &manager
            .create_entities(vec![entity("Project_Secret", "Project", &["x"])], &worker)
            .await
    ));

    // A rejected batch writes nothing, not even its valid entries
    let ok = in_scope("Decision_Mine", "Decision", "Project_Mine");
    let bad = in_scope("Decision_Bad", "Decision", "Project_Secret");
    assert!(is_denied(
        &manager
            .create_entities(vec![ok.clone(), bad], &worker)
            .await
    ));
    assert!(manager.get_entity("Decision_Mine").await.unwrap().is_none());

    // Own scopes and the own session scope are fine; global needs a trusted agent
    manager.create_entities(vec![ok], &worker).await.unwrap();
    let thought = manager
        .create_entities(vec![entity("Thought_1", "Thought", &["hmm"])], &worker)
        .await
        .unwrap();
    assert_eq!(thought[0].scope, "session_worker-1");
    assert!(is_denied(
        &manager
            .create_entities(vec![entity("Rule_Shared", "Rule", &["shared"])], &worker)
            .await
    ));
}

/// `trust_required` and `roles_denied` used to only ever grant access, never restrict it
#[tokio::test]
async fn trust_and_role_restrictions_are_enforced() {
    let manager = KnowledgeGraphManager::in_memory().await.unwrap();
    let admin = AgentContext::admin();

    let mut sensitive = entity("Person_Owner", "Person", &["private phone number"]);
    sensitive.access = Some(AccessControl {
        trust_required: Some(2),
        project: None,
        roles_denied: None,
    });
    let mut no_workers = entity("Rule_Internal", "Rule", &["internal only"]);
    no_workers.access = Some(AccessControl {
        trust_required: None,
        project: None,
        roles_denied: Some(vec!["worker".into()]),
    });
    // Restricted even for members of its scope
    let mut team_secret = in_scope("Note_TeamSecret", "Note", "team_a");
    team_secret.access = Some(AccessControl {
        trust_required: Some(2),
        project: None,
        roles_denied: None,
    });
    // A low requirement on a scope the agent lacks grants nothing
    let mut other_team = in_scope("Note_OtherTeam", "Note", "team_x");
    other_team.access = Some(AccessControl {
        trust_required: Some(1),
        project: None,
        roles_denied: None,
    });
    manager
        .create_entities(vec![sensitive, no_workers, team_secret, other_team], &admin)
        .await
        .unwrap();

    let assistant = AgentContext::assistant();
    let graph = manager
        .open_nodes(
            vec!["Person_Owner".into(), "Rule_Internal".into()],
            &assistant,
        )
        .await
        .unwrap();
    let names: Vec<_> = graph.entities.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["Rule_Internal"],
        "trust 1 < 2 hides Person_Owner"
    );

    let worker = agent("worker-2", 1, &["global", "team_a"]);
    let graph = manager.read_graph(&worker).await.unwrap();
    assert!(
        graph.entities.is_empty(),
        "{:?}",
        graph.entities.iter().map(|e| &e.name).collect::<Vec<_>>()
    );
    // Hidden, so a write answers NotFound, not PermissionDenied
    assert!(matches!(
        manager
            .add_observations(add("Rule_Internal", "x"), &worker)
            .await,
        Err(McpError::NotFound(_))
    ));
    assert!(matches!(
        manager
            .add_observations(add("Note_TeamSecret", "x"), &worker)
            .await,
        Err(McpError::NotFound(_))
    ));

    // The admin still sees everything
    let graph = manager.read_graph(&admin).await.unwrap();
    assert_eq!(graph.entities.len(), 4);

    // An owner keeps access to an entity it restricted
    let mut mine = in_scope("Note_Mine", "Note", "team_a");
    mine.access = Some(AccessControl {
        trust_required: None,
        project: None,
        roles_denied: Some(vec!["worker".into()]),
    });
    manager.create_entities(vec![mine], &worker).await.unwrap();
    assert_eq!(
        manager
            .open_nodes(vec!["Note_Mine".into()], &worker)
            .await
            .unwrap()
            .entities
            .len(),
        1
    );
    manager
        .add_observations(add("Note_Mine", "still mine"), &worker)
        .await
        .unwrap();
    // A teammate with the denied role does not see it
    let teammate = agent("worker-3", 1, &["team_a"]);
    assert!(manager
        .open_nodes(vec!["Note_Mine".into()], &teammate)
        .await
        .unwrap()
        .entities
        .is_empty());
}

/// Every tool answers for a hidden entity exactly as for a missing one
#[tokio::test]
async fn hidden_entities_answer_like_missing_ones() {
    let manager = KnowledgeGraphManager::in_memory().await.unwrap();
    let admin = AgentContext::admin();
    manager
        .create_entities(
            vec![
                entity("Rule_Public", "Rule", &["public"]),
                entity("Project_Stealth", "Project", &["secret project"]),
            ],
            &admin,
        )
        .await
        .unwrap();
    manager
        .create_relations(link("Rule_Public", "Project_Stealth"), &admin)
        .await
        .unwrap();

    let worker = agent("worker-9", 1, &["team_w"]);
    manager
        .create_entities(vec![in_scope("Note_W", "Note", "team_w")], &worker)
        .await
        .unwrap();

    // read_graph: relations only between visible entities
    let graph = manager.read_graph(&worker).await.unwrap();
    let names: Vec<_> = graph.entities.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names.len(), 2, "{:?}", names);
    assert!(!names.contains(&"Project_Stealth"));
    assert!(
        graph.relations.is_empty(),
        "a relation to a hidden entity must not be returned"
    );

    let same = |hidden: String, missing: String| {
        assert_eq!(
            hidden.replace("Project_Stealth", "X"),
            missing.replace("Project_Nope", "X")
        );
        assert!(!hidden.contains("scope"), "{}", hidden);
    };
    let err = |r: McpResult<Vec<GraphRelation>>| r.unwrap_err().to_string();

    // create_relations, either end
    same(
        err(manager
            .create_relations(link("Note_W", "Project_Stealth"), &worker)
            .await),
        err(manager
            .create_relations(link("Note_W", "Project_Nope"), &worker)
            .await),
    );
    same(
        err(manager
            .create_relations(link("Project_Stealth", "Note_W"), &worker)
            .await),
        err(manager
            .create_relations(link("Project_Nope", "Note_W"), &worker)
            .await),
    );

    // add_observations
    same(
        manager
            .add_observations(add("Project_Stealth", "x"), &worker)
            .await
            .unwrap_err()
            .to_string(),
        manager
            .add_observations(add("Project_Nope", "x"), &worker)
            .await
            .unwrap_err()
            .to_string(),
    );

    // delete_entities and delete_observations skip both alike
    let deleted = manager
        .delete_entities(
            vec!["Project_Stealth".into(), "Project_Nope".into()],
            &worker,
        )
        .await
        .unwrap();
    assert!(deleted.is_empty());
    for name in ["Project_Stealth", "Project_Nope"] {
        manager
            .delete_observations(
                vec![ObservationDeletion {
                    entity_name: name.into(),
                    observations: vec!["secret project".into()],
                }],
                &worker,
            )
            .await
            .unwrap();
    }

    // open_nodes leaves both out
    let graph = manager
        .open_nodes(
            vec!["Project_Stealth".into(), "Project_Nope".into()],
            &worker,
        )
        .await
        .unwrap();
    assert!(graph.entities.is_empty());

    // delete_relations: the hidden relation is skipped like a missing one
    manager
        .delete_relations(link("Rule_Public", "Project_Stealth"), &worker)
        .await
        .unwrap();
    manager
        .delete_relations(link("Rule_Public", "Project_Nope"), &worker)
        .await
        .unwrap();
    assert!(manager
        .relations()
        .exists("Rule_Public", "Project_Stealth", "mentions"));

    // Nothing changed for the admin
    let stealth = manager
        .get_entity("Project_Stealth")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stealth.observations, vec!["secret project".to_string()]);
}

#[tokio::test]
async fn relation_deletion_requires_permission() {
    let manager = KnowledgeGraphManager::in_memory().await.unwrap();
    let admin = AgentContext::admin();
    manager
        .create_entities(
            vec![
                entity("Rule_A", "Rule", &["a"]),
                entity("Rule_B", "Rule", &["b"]),
            ],
            &admin,
        )
        .await
        .unwrap();
    let rel = GraphRelation {
        from: "Rule_A".into(),
        to: "Rule_B".into(),
        relation_type: "supports".into(),
    };
    manager
        .create_relations(vec![rel.clone()], &admin)
        .await
        .unwrap();

    let anon = AgentContext::anonymous();
    assert!(is_denied(
        &manager.delete_relations(vec![rel.clone()], &anon).await
    ));
    assert_eq!(manager.relations().len(), 1);
    manager.delete_relations(vec![rel], &admin).await.unwrap();
    assert_eq!(manager.relations().len(), 0);

    // Team relations: a teammate may remove one, an outsider never sees it
    let alice = agent("alice", 1, &["team_w"]);
    let bob = agent("bob", 1, &["team_w"]);
    let mallory = agent("mallory", 1, &["team_z"]);
    manager
        .create_entities(
            vec![
                in_scope("Note_1", "Note", "team_w"),
                in_scope("Note_2", "Note", "team_w"),
            ],
            &alice,
        )
        .await
        .unwrap();
    manager
        .create_relations(link("Note_1", "Note_2"), &alice)
        .await
        .unwrap();
    manager
        .delete_relations(link("Note_1", "Note_2"), &mallory)
        .await
        .unwrap();
    assert!(manager.relations().exists("Note_1", "Note_2", "mentions"));
    manager
        .delete_relations(link("Note_1", "Note_2"), &bob)
        .await
        .unwrap();
    assert!(!manager.relations().exists("Note_1", "Note_2", "mentions"));
}

#[tokio::test]
async fn only_trusted_agents_create_dangling_relations() {
    let manager = KnowledgeGraphManager::in_memory().await.unwrap();
    let worker = agent("worker-5", 1, &["team_w"]);
    manager
        .create_entities(vec![in_scope("Note_A", "Note", "team_w")], &worker)
        .await
        .unwrap();
    assert!(matches!(
        manager
            .create_relations(link("Note_A", "Later"), &worker)
            .await,
        Err(McpError::NotFound(_))
    ));
    manager
        .create_relations(link("Note_A", "Later"), &AgentContext::admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn oversized_input_is_rejected() {
    let manager = KnowledgeGraphManager::in_memory().await.unwrap();
    let admin = AgentContext::admin();
    let huge = "x".repeat(70 * 1024);
    assert!(matches!(
        manager
            .create_entities(vec![entity("Big", "Rule", &[huge.as_str()])], &admin)
            .await,
        Err(McpError::InvalidInput(_))
    ));
    assert!(matches!(
        manager
            .create_entities(vec![entity("", "Rule", &[])], &admin)
            .await,
        Err(McpError::InvalidInput(_))
    ));
}

/// Entities stored before a restart are still found by text search
#[tokio::test]
async fn text_search_finds_entities_after_restart() {
    let dir = TempDir::new().unwrap();
    let admin = AgentContext::admin();
    {
        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();
        manager
            .create_entities(
                vec![entity(
                    "Lesson_Zebra",
                    "Lesson",
                    &["zebra crossings need care"],
                )],
                &admin,
            )
            .await
            .unwrap();
    }
    let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
        .await
        .unwrap();
    let graph = manager.search_nodes("zebra", &admin).await.unwrap();
    assert!(graph.entities.iter().any(|e| e.name == "Lesson_Zebra"));
}

#[tokio::test]
async fn client_cannot_forge_server_managed_fields() {
    let manager = Arc::new(KnowledgeGraphManager::in_memory().await.unwrap());
    let mut forged = entity("Decision_Forged", "Decision", &["x"]);
    forged.created_by = Some("admin-agent".into());
    forged.decay_score = Some(1e9);
    forged.created_at = Some(0);

    let worker = agent("worker-3", 1, &["team_x"]);
    tools::handle_create_entities(
        manager.clone(),
        tools::CreateEntitiesInput {
            entities: vec![forged],
        },
        worker,
    )
    .await
    .unwrap();

    let stored = manager
        .get_entity("Decision_Forged")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.created_by.as_deref(), Some("worker-3"));
    assert_eq!(stored.scope, "team_x");
    assert!(stored.decay_score.unwrap_or(0.0) <= 1.0);
    assert!(stored.created_at.unwrap() > 0);
}
