//! Archive system for cold memory storage
//!
//! Handles:
//! - Moving memories to cold storage
//! - Resurrecting archived memories
//! - Maintaining index stubs

use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use aidb_core::{CompressionTier, MemoryContent, MemoryId, MemoryObject};
use aidb_storage::{cf, KvStore};

use crate::error::{MemoryError, MemoryResult};

/// Archived memory record
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchivedMemory {
    /// Original memory ID
    pub memory_id: MemoryId,
    /// Original full content
    pub original_content: MemoryContent,
    /// When it was archived
    pub archived_at: DateTime<Utc>,
    /// Original compression tier before archiving
    pub original_tier: CompressionTier,
    /// Size of original content in bytes
    pub content_size: u64,
}

impl ArchivedMemory {
    pub fn new(memory: &MemoryObject) -> Self {
        let content_size = match &memory.content {
            MemoryContent::Text(s) => s.len() as u64,
            MemoryContent::Structured(v) => v.to_string().len() as u64,
            MemoryContent::Blob(b) => b.size,
            MemoryContent::Embedding(v) => (v.values.len() * 4) as u64,
            MemoryContent::Empty => 0,
        };

        Self {
            memory_id: memory.id,
            original_content: memory.content.clone(),
            archived_at: Utc::now(),
            original_tier: memory.compression_tier,
            content_size,
        }
    }
}

/// Decode an archive record: JSON (current format) or bincode (records
/// written by earlier versions).
fn decode_archived(data: &[u8]) -> MemoryResult<ArchivedMemory> {
    serde_json::from_slice(data).or_else(|json_err| {
        bincode::deserialize(data)
            .map_err(|_| MemoryError::Internal(format!("Deserialization error: {}", json_err)))
    })
}

/// Archive manager for cold storage operations
pub struct ArchiveManager {
    kv: Arc<KvStore>,
}

impl ArchiveManager {
    pub fn new(kv: Arc<KvStore>) -> Self {
        Self { kv }
    }

    /// Archive a memory's content to cold storage
    pub fn archive(&self, memory: &MemoryObject) -> MemoryResult<ArchivedMemory> {
        let archived = ArchivedMemory::new(memory);

        let key = memory.id.0.as_bytes().to_vec();
        // JSON, not bincode: archived content may contain `serde_json::Value`
        // (structured memories), which bincode cannot deserialize.
        let value = serde_json::to_vec(&archived)
            .map_err(|e| MemoryError::Internal(format!("Serialization error: {}", e)))?;

        self.kv.put(cf::ARCHIVE, &key, &value)?;

        Ok(archived)
    }

    /// Retrieve archived content for a memory
    pub fn get_archived(&self, memory_id: MemoryId) -> MemoryResult<Option<ArchivedMemory>> {
        let key = memory_id.0.as_bytes();

        match self.kv.get(cf::ARCHIVE, key)? {
            Some(data) => decode_archived(&data).map(Some),
            None => Ok(None),
        }
    }

    /// Remove archived content (after resurrection)
    pub fn remove_archived(&self, memory_id: MemoryId) -> MemoryResult<()> {
        let key = memory_id.0.as_bytes();
        self.kv.delete(cf::ARCHIVE, key)?;
        Ok(())
    }

    /// Get archive statistics
    pub fn stats(&self) -> MemoryResult<ArchiveStats> {
        let entries = self.kv.scan_prefix(cf::ARCHIVE, b"")?;

        let mut total_count = 0;
        let mut total_size = 0u64;

        for (_, value) in entries {
            if let Ok(archived) = decode_archived(&value) {
                total_count += 1;
                total_size += archived.content_size;
            }
        }

        Ok(ArchiveStats {
            total_count,
            total_size,
        })
    }
}

/// Archive statistics
#[derive(Debug, Clone, Default)]
pub struct ArchiveStats {
    pub total_count: usize,
    pub total_size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::{AgentId, ScopeId};
    use tempfile::TempDir;

    fn create_test_kv() -> (Arc<KvStore>, TempDir) {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        (kv, dir)
    }

    #[test]
    fn test_archive_and_retrieve() {
        let (kv, _dir) = create_test_kv();
        let manager = ArchiveManager::new(kv);

        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "Content to archive");

        // Archive
        let archived = manager.archive(&memory).unwrap();
        assert_eq!(archived.memory_id, memory.id);

        // Retrieve
        let retrieved = manager.get_archived(memory.id).unwrap().unwrap();
        assert_eq!(retrieved.memory_id, memory.id);

        match retrieved.original_content {
            MemoryContent::Text(s) => assert_eq!(s, "Content to archive"),
            _ => panic!("Expected text content"),
        }
    }

    #[test]
    fn test_archive_stats() {
        let (kv, _dir) = create_test_kv();
        let manager = ArchiveManager::new(kv);

        let scope = ScopeId::new();
        let agent = AgentId::new();

        // Archive multiple memories
        for i in 0..5 {
            let memory = MemoryObject::text(scope, agent, format!("Memory {}", i));
            manager.archive(&memory).unwrap();
        }

        let stats = manager.stats().unwrap();
        assert_eq!(stats.total_count, 5);
        assert!(stats.total_size > 0);
    }

    #[test]
    fn test_remove_archived() {
        let (kv, _dir) = create_test_kv();
        let manager = ArchiveManager::new(kv);

        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "To be removed");

        manager.archive(&memory).unwrap();
        assert!(manager.get_archived(memory.id).unwrap().is_some());

        manager.remove_archived(memory.id).unwrap();
        assert!(manager.get_archived(memory.id).unwrap().is_none());
    }
}

#[cfg(test)]
mod format_tests {
    use super::*;
    use aidb_core::{AgentId, ScopeId};
    use tempfile::TempDir;

    /// Regression: structured content archived with bincode was unreadable.
    #[test]
    fn test_archive_roundtrip_structured() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let mgr = ArchiveManager::new(kv);
        let m =
            MemoryObject::structured(ScopeId::new(), AgentId::new(), serde_json::json!({"a": 1}));
        mgr.archive(&m).unwrap();
        let back = mgr.get_archived(m.id).unwrap().unwrap();
        match back.original_content {
            MemoryContent::Structured(v) => assert_eq!(v, serde_json::json!({"a": 1})),
            other => panic!("unexpected content {:?}", other),
        }
    }

    #[test]
    fn test_reads_legacy_bincode_records() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let m = MemoryObject::text(ScopeId::new(), AgentId::new(), "legacy text");
        let legacy = bincode::serialize(&ArchivedMemory::new(&m)).unwrap();
        kv.put(cf::ARCHIVE, m.id.0.as_bytes(), &legacy).unwrap();

        let mgr = ArchiveManager::new(kv);
        let back = mgr.get_archived(m.id).unwrap().unwrap();
        assert_eq!(back.memory_id, m.id);
        assert_eq!(mgr.stats().unwrap().total_count, 1);
    }
}
