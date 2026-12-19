//! Backup, restore and point-in-time recovery of a memory store
//!
//! Each test keeps its data directory inside a temporary root, so the previous contents a
//! restore moves aside (`<data>.pre-restore-<time>`) are cleaned up with it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use aidb_core::{AgentId, MemoryContent, MemoryId, MemoryObject, ScopeId};
use aidb_memory::{MemoryStore, MemoryStoreConfig};
use aidb_storage::BackupManager;
use tempfile::TempDir;

async fn open(dir: &Path) -> MemoryStore {
    MemoryStore::with_config(MemoryStoreConfig::new(dir).with_dimensions(4))
        .await
        .unwrap()
}

async fn set_text(store: &MemoryStore, id: MemoryId, text: &str) {
    let mut memory = store.get(id).await.unwrap().unwrap();
    memory.content = MemoryContent::Text(text.to_string());
    memory.version += 1;
    store.update(memory).await.unwrap();
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

/// A temporary root holding `data` (the data directory) and `backups`
fn layout() -> (TempDir, PathBuf, PathBuf) {
    let root = TempDir::new().unwrap();
    let data = root.path().join("data");
    let backups = root.path().join("backups");
    std::fs::create_dir_all(&backups).unwrap();
    (root, data, backups)
}

#[tokio::test]
async fn test_point_in_time_restore_replays_the_wal_after_the_backup() {
    let (root, data, backups) = layout();
    let backup = backups.join("base.aidb");
    let (scope, agent) = (ScopeId::new(), AgentId::new());
    let text = |content: &str| MemoryObject::text(scope, agent, content);

    // Before the backup: A at version 1
    let a = {
        let store = open(&data).await;
        store.store(text("A v1")).await.unwrap()
    };
    let metadata = BackupManager::new(&data).create_backup(&backup).unwrap();
    assert_eq!(metadata.wal_sequence, 1, "one WAL entry before the backup");

    // After the backup and before the target: A updated, B created
    let b = {
        let store = open(&data).await;
        set_text(&store, a, "A v2").await;
        store.store(text("B")).await.unwrap()
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    let target = now_ms();
    tokio::time::sleep(Duration::from_millis(30)).await;

    // After the target: A updated again, B deleted, C created
    let c = {
        let store = open(&data).await;
        set_text(&store, a, "A v3").await;
        store.delete(b).await.unwrap();
        store.store(text("C")).await.unwrap()
    };

    // Restore in place: the WAL source is the data directory being replaced
    let result = BackupManager::new(&data)
        .restore_pitr(&backup, &data, target, true)
        .unwrap();
    assert_eq!(result.entries_replayed, 2, "A's update and B's creation");

    let store = open(&data).await;
    let restored_a = store.get(a).await.unwrap().unwrap();
    assert_eq!(restored_a.as_text(), Some("A v2"), "updates replay too");
    assert_eq!(restored_a.version, 2);
    let restored_b = store.get(b).await.unwrap().unwrap();
    assert!(!restored_b.deleted, "B was deleted after the target");
    assert!(
        store.get(c).await.unwrap().is_none(),
        "C came after the target"
    );
    assert_eq!(store.stats().total, 2);

    // The replaced data, with everything after the target, is kept next to it
    let previous = result.previous_data_dir.expect("previous data kept");
    assert!(previous.starts_with(root.path()));
    drop(store);
    let old = open(&previous).await;
    assert!(old.get(c).await.unwrap().is_some());
    assert_eq!(old.get(a).await.unwrap().unwrap().as_text(), Some("A v3"));
}

#[tokio::test]
async fn test_point_in_time_restore_refuses_a_target_before_the_backup() {
    let (_root, data, backups) = layout();
    let backup = backups.join("base.aidb");
    {
        let store = open(&data).await;
        store
            .store(MemoryObject::text(ScopeId::new(), AgentId::new(), "x"))
            .await
            .unwrap();
    }
    let before = now_ms() - 60_000;
    BackupManager::new(&data).create_backup(&backup).unwrap();
    let err = BackupManager::new(&data)
        .restore_pitr(&backup, &data, before, true)
        .unwrap_err();
    assert!(err.to_string().contains("before the backup"), "{}", err);
}

#[tokio::test]
async fn test_restore_force_replaces_the_target_contents() {
    let (_root, data, backups) = layout();
    let backup = backups.join("base.aidb");
    let kept = {
        let store = open(&data).await;
        store
            .store(MemoryObject::text(ScopeId::new(), AgentId::new(), "kept"))
            .await
            .unwrap()
    };
    BackupManager::new(&data).create_backup(&backup).unwrap();

    // Later writes and a stray file must not survive the restore
    let later = {
        let store = open(&data).await;
        store
            .store(MemoryObject::text(ScopeId::new(), AgentId::new(), "later"))
            .await
            .unwrap()
    };
    std::fs::write(data.join("stray.txt"), b"left over").unwrap();

    let manager = BackupManager::new(&data);
    let err = manager.restore_backup(&backup, false).unwrap_err();
    assert!(err.to_string().contains("not empty"), "{}", err);

    let report = manager.restore_backup_report(&backup, true).unwrap();
    assert!(!data.join("stray.txt").exists());
    let store = open(&data).await;
    assert!(store.get(kept).await.unwrap().is_some());
    assert!(store.get(later).await.unwrap().is_none());

    // ...but nothing is deleted: the replaced contents are moved aside
    let previous = report.previous_data_dir.expect("previous data kept");
    assert_eq!(
        std::fs::read(previous.join("stray.txt")).unwrap(),
        b"left over"
    );
}

#[tokio::test]
async fn test_backup_and_forced_restore_refuse_a_store_in_use() {
    let (root, data, backups) = layout();
    let store = open(&data).await;
    store
        .store(MemoryObject::text(ScopeId::new(), AgentId::new(), "busy"))
        .await
        .unwrap();

    let manager = BackupManager::new(&data);
    let err = manager
        .create_backup(backups.join("busy.aidb"))
        .unwrap_err();
    assert!(err.to_string().contains("in use"), "{}", err);

    drop(store);
    manager.create_backup(backups.join("idle.aidb")).unwrap();
    let _reopened = open(&data).await;
    let err = manager
        .restore_backup(backups.join("idle.aidb"), true)
        .unwrap_err();
    assert!(err.to_string().contains("in use"), "{}", err);
    assert!(data.join("kv").exists(), "nothing was deleted");
    // No staging or moved-aside directories were left behind
    let mut names: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["backups", "data"]);
}
