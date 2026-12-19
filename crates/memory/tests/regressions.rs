//! Regression tests for memory store integrity problems found in review

use std::sync::Arc;

use aidb_core::{AgentId, MemoryContent, MemoryObject, ScopeId};
use aidb_memory::*;

async fn open(dir: &std::path::Path) -> MemoryStore {
    MemoryStore::with_config(MemoryStoreConfig::new(dir).with_dimensions(4))
        .await
        .unwrap()
}

/// WAL replay re-applied an old delete to a memory that was restored after it
#[tokio::test]
async fn replayed_delete_does_not_delete_a_restored_memory_again() {
    let dir = tempfile::TempDir::new().unwrap();
    let id;
    {
        let store = open(dir.path()).await;
        let m = MemoryObject::text(ScopeId::global(), AgentId::new(), "hello");
        id = store.store(m).await.unwrap();
        store.delete(id).await.unwrap();
        let mut m = store.get(id).await.unwrap().unwrap();
        m.deleted = false;
        m.version += 1;
        store.update(m).await.unwrap();
        assert!(!store.get(id).await.unwrap().unwrap().deleted);
    }
    let store = open(dir.path()).await;
    let after = store.get(id).await.unwrap().unwrap();
    assert!(
        !after.deleted,
        "restored memory is deleted again by WAL replay"
    );
    assert_eq!(after.version, 3);
}

/// store() silently replaced an existing memory and left two scope-index rows for one id
#[tokio::test]
async fn store_refuses_to_replace_an_existing_id() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = open(dir.path()).await;
    let scope = ScopeId::global();
    let a = MemoryObject::text(scope, AgentId::new(), "original");
    let id = store.store(a).await.unwrap();

    let mut b = MemoryObject::text(scope, AgentId::new(), "replacement");
    b.id = id;
    let result = store.store(b).await;
    assert!(
        matches!(result, Err(MemoryError::MemoryExists { .. })),
        "store() replaced an existing memory: {:?}",
        result.map(|_| ())
    );
    assert_eq!(
        store.get(id).await.unwrap().unwrap().as_text(),
        Some("original")
    );
    let rows = store.get_by_scope(scope).await.unwrap();
    assert_eq!(rows.iter().filter(|m| m.id == id).count(), 1);
}

/// The optimistic version check and the write were not atomic: several updates from the
/// same base version could all succeed
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_updates_from_one_base_version_let_exactly_one_win() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(open(dir.path()).await);
    let id = store
        .store(MemoryObject::text(ScopeId::global(), AgentId::new(), "v"))
        .await
        .unwrap();

    for round in 0..300 {
        let base = store.get(id).await.unwrap().unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(8));
        let mut tasks = Vec::new();
        for t in 0..8 {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let mut m = base.clone();
            tasks.push(tokio::spawn(async move {
                m.content = MemoryContent::Text(format!("r{} t{}", round, t));
                m.version += 1;
                barrier.wait().await;
                store.update(m).await.is_ok()
            }));
        }
        let mut wins = 0;
        for task in tasks {
            if task.await.unwrap() {
                wins += 1;
            }
        }
        assert_eq!(wins, 1, "round {}: {} updates won one version", round, wins);
    }
}

/// Archived memories with structured (JSON) content could not be read back
#[tokio::test]
async fn archived_structured_memory_can_be_read_back() {
    let dir = tempfile::TempDir::new().unwrap();
    let kv = Arc::new(aidb_storage::KvStore::open(dir.path().join("kv")).unwrap());
    let mgr = ArchiveManager::new(kv);
    let m = MemoryObject::structured(
        ScopeId::global(),
        AgentId::new(),
        serde_json::json!({"k": [1, 2]}),
    );
    mgr.archive(&m).unwrap();
    let archived = mgr.get_archived(m.id).unwrap().expect("archived memory");
    match archived.original_content {
        MemoryContent::Structured(value) => assert_eq!(value, serde_json::json!({"k": [1, 2]})),
        other => panic!("unexpected content {:?}", other),
    }
}
