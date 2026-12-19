//! Regression tests for bugs found in review: each failed before its fix

use aidb_mcp::*;
use std::sync::Arc;

fn worker(agent_id: &str, scopes: &[&str]) -> AgentContext {
    AgentContext {
        agent_id: agent_id.to_string(),
        role: "worker".to_string(),
        project: "global".to_string(),
        trust_level: 1,
        scopes: scopes.iter().map(|s| s.to_string()).collect(),
    }
}

fn entity(name: &str, entity_type: &str) -> GraphEntity {
    GraphEntity {
        name: name.to_string(),
        entity_type: entity_type.to_string(),
        observations: vec!["o".into()],
        access: None,
        created_at: None,
        last_accessed: None,
        decay_score: None,
        created_by: None,
        scope: "global".to_string(),
    }
}

/// Relations were stored under `from:to:type`, so ("a:b", "c", "d") and ("a", "b:c", "d")
/// shared one key and one of them was lost on reload
#[test]
fn relation_keys_with_separators_stay_distinct() {
    let dir = tempfile::TempDir::new().unwrap();
    let kv = Arc::new(aidb_storage::KvStore::open(dir.path().join("kv")).unwrap());
    let rel = |from: &str, to: &str, relation_type: &str| StoredRelation {
        from: from.into(),
        to: to.into(),
        relation_type: relation_type.into(),
        created_at: None,
        created_by: None,
    };
    {
        let store = PersistentRelationStore::new(Arc::clone(&kv));
        store.add(rel("a:b", "c", "d")).unwrap();
        store.add(rel("a", "b:c", "d")).unwrap();
        assert_eq!(store.len(), 2);
    }
    let store = PersistentRelationStore::new(kv);
    store.load().unwrap();
    assert_eq!(
        store.len(),
        2,
        "two distinct relations share one storage key"
    );
}

/// An entity hidden from an agent answered PermissionDenied (naming its scope) where a
/// missing one answered NotFound, and read_graph returned relations touching hidden entities
#[tokio::test]
async fn hidden_entity_is_indistinguishable_and_its_relations_stay_hidden() {
    let m = KnowledgeGraphManager::in_memory().await.unwrap();
    let alice = worker("alice", &["team_a"]);
    let bob = worker("bob", &["team_b"]);
    m.create_entities(vec![entity("Secret_A", "Note")], &alice)
        .await
        .unwrap();
    let add = |n: &str| {
        vec![ObservationAddition {
            entity_name: n.into(),
            contents: vec!["x".into()],
        }]
    };
    let hidden = m.add_observations(add("Secret_A"), &bob).await;
    let missing = m.add_observations(add("Missing_X"), &bob).await;

    let admin = AgentContext::admin();
    m.create_entities(vec![entity("Public_G", "Rule")], &admin)
        .await
        .unwrap();
    m.create_relations(
        vec![GraphRelation {
            from: "Public_G".into(),
            to: "Secret_A".into(),
            relation_type: "mentions".into(),
        }],
        &admin,
    )
    .await
    .unwrap();
    let g = m.read_graph(&bob).await.unwrap();
    let rels: Vec<_> = g
        .relations
        .iter()
        .map(|r| format!("{}->{}", r.from, r.to))
        .collect();
    let same = format!("{:?}", hidden.err()).replace("Secret_A", "N")
        == format!("{:?}", missing.err()).replace("Missing_X", "N");
    assert!(
        same && rels.is_empty(),
        "hidden entity is distinguishable or leaks via relations"
    );
}
