//! Persistent storage for Audit log entries
//!
//! Stores audit logs in RocksDB using the audit column family.
//! Uses timestamp-prefixed keys for efficient time-range queries.

use aidb_storage::{cf, KvStore};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use crate::error::MemoryResult;
use crate::MemoryError;

/// Stored audit log entry with all fields for serialization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredAuditEntry {
    pub id: String,
    pub timestamp: String,
    pub agent_id: String,
    pub agent_name: String,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub result: String, // "allowed", "denied"
    pub details: Option<String>,
}

impl StoredAuditEntry {
    /// Create a new audit entry with a generated ID and current timestamp
    pub fn new(
        agent_id: String,
        agent_name: String,
        action: String,
        resource_type: String,
        resource_id: String,
        result: String,
        details: Option<String>,
    ) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            timestamp: now.to_rfc3339(),
            agent_id,
            agent_name,
            action,
            resource_type,
            resource_id,
            result,
            details,
        }
    }

    /// Get the storage key for this entry (timestamp:id for ordering)
    fn storage_key(&self) -> String {
        // Use timestamp prefix for time-ordered iteration
        format!("{}:{}", self.timestamp, self.id)
    }
}

/// Query parameters for listing audit logs
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub agent_id: Option<String>,
    pub action: Option<String>,
    pub result: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

/// Persistent storage for audit logs
pub struct AuditStore {
    kv: Arc<KvStore>,
}

impl AuditStore {
    /// Create a new audit store backed by the given KvStore
    pub fn new(kv: Arc<KvStore>) -> Self {
        Self { kv }
    }

    /// Log an audit entry
    pub fn log(&self, entry: &StoredAuditEntry) -> MemoryResult<()> {
        let key = entry.storage_key();
        let value = serde_json::to_vec(entry).map_err(|e| {
            MemoryError::Internal(format!("Failed to serialize audit entry: {}", e))
        })?;

        self.kv.put(cf::AUDIT, key.as_bytes(), &value)?;
        Ok(())
    }

    /// Get an audit entry by ID
    pub fn get(&self, id: &str) -> MemoryResult<Option<StoredAuditEntry>> {
        // Since we use timestamp:id as key, we need to scan to find by id
        let entries = self.kv.scan_prefix(cf::AUDIT, b"")?;

        for (_key, value) in entries {
            let stored: StoredAuditEntry = serde_json::from_slice(&value).map_err(|e| {
                MemoryError::Internal(format!("Failed to deserialize audit entry: {}", e))
            })?;
            if stored.id == id {
                return Ok(Some(stored));
            }
        }
        Ok(None)
    }

    /// List audit entries with optional filtering
    pub fn list(&self, query: &AuditQuery) -> MemoryResult<(Vec<StoredAuditEntry>, u32)> {
        let entries = self.kv.scan_prefix(cf::AUDIT, b"")?;

        let mut results: Vec<StoredAuditEntry> = Vec::new();
        for (_key, value) in entries {
            let stored: StoredAuditEntry = serde_json::from_slice(&value).map_err(|e| {
                MemoryError::Internal(format!("Failed to deserialize audit entry: {}", e))
            })?;

            // Apply filters
            if let Some(ref agent_id) = query.agent_id {
                if stored.agent_id != *agent_id {
                    continue;
                }
            }
            if let Some(ref action) = query.action {
                if stored.action != *action {
                    continue;
                }
            }
            if let Some(ref result) = query.result {
                if stored.result != *result {
                    continue;
                }
            }
            if let Some(ref from) = query.from {
                if stored.timestamp < *from {
                    continue;
                }
            }
            if let Some(ref to) = query.to {
                if stored.timestamp > *to {
                    continue;
                }
            }

            results.push(stored);
        }

        // Sort by timestamp descending (most recent first)
        results.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));

        let total = results.len() as u32;

        // Apply pagination
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(50);

        let paginated: Vec<StoredAuditEntry> =
            results.into_iter().skip(offset).take(limit).collect();

        Ok((paginated, total))
    }

    /// Delete audit entries older than a certain date (for cleanup)
    pub fn cleanup_before(&self, before: &str) -> MemoryResult<usize> {
        let entries = self.kv.scan_prefix(cf::AUDIT, b"")?;
        let mut deleted = 0;

        for (key, value) in entries {
            let stored: StoredAuditEntry = serde_json::from_slice(&value).map_err(|e| {
                MemoryError::Internal(format!("Failed to deserialize audit entry: {}", e))
            })?;

            if stored.timestamp.as_str() < before {
                self.kv.delete(cf::AUDIT, &key)?;
                deleted += 1;
            }
        }

        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_entry() -> StoredAuditEntry {
        StoredAuditEntry::new(
            "agent-123".to_string(),
            "Test Agent".to_string(),
            "read".to_string(),
            "memory".to_string(),
            "mem-456".to_string(),
            "allowed".to_string(),
            Some("Test query".to_string()),
        )
    }

    #[test]
    fn test_audit_store_logs_entry() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = AuditStore::new(kv);

        let entry = create_test_entry();
        let entry_id = entry.id.clone();
        store.log(&entry).unwrap();

        // Retrieve it
        let retrieved = store.get(&entry_id).unwrap();
        assert!(retrieved.is_some());

        let stored = retrieved.unwrap();
        assert_eq!(stored.agent_id, "agent-123");
        assert_eq!(stored.action, "read");
        assert_eq!(stored.result, "allowed");
    }

    #[test]
    fn test_audit_store_lists_entries() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = AuditStore::new(kv);

        // Log multiple entries
        for i in 0..5 {
            let entry = StoredAuditEntry::new(
                format!("agent-{}", i),
                format!("Agent {}", i),
                "read".to_string(),
                "memory".to_string(),
                format!("mem-{}", i),
                "allowed".to_string(),
                None,
            );
            store.log(&entry).unwrap();
        }

        let (entries, total) = store.list(&AuditQuery::default()).unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(total, 5);
    }

    #[test]
    fn test_audit_store_filters_by_agent() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = AuditStore::new(kv);

        // Log entries for different agents
        let entry1 = StoredAuditEntry::new(
            "agent-1".to_string(),
            "Agent 1".to_string(),
            "read".to_string(),
            "memory".to_string(),
            "mem-1".to_string(),
            "allowed".to_string(),
            None,
        );
        let entry2 = StoredAuditEntry::new(
            "agent-2".to_string(),
            "Agent 2".to_string(),
            "write".to_string(),
            "memory".to_string(),
            "mem-2".to_string(),
            "allowed".to_string(),
            None,
        );
        store.log(&entry1).unwrap();
        store.log(&entry2).unwrap();

        // Filter by agent
        let query = AuditQuery {
            agent_id: Some("agent-1".to_string()),
            ..Default::default()
        };
        let (entries, total) = store.list(&query).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(total, 1);
        assert_eq!(entries[0].agent_id, "agent-1");
    }

    #[test]
    fn test_audit_store_filters_by_result() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = AuditStore::new(kv);

        // Log entries with different results
        let entry1 = StoredAuditEntry::new(
            "agent-1".to_string(),
            "Agent 1".to_string(),
            "read".to_string(),
            "memory".to_string(),
            "mem-1".to_string(),
            "allowed".to_string(),
            None,
        );
        let entry2 = StoredAuditEntry::new(
            "agent-2".to_string(),
            "Agent 2".to_string(),
            "write".to_string(),
            "memory".to_string(),
            "mem-2".to_string(),
            "denied".to_string(),
            None,
        );
        store.log(&entry1).unwrap();
        store.log(&entry2).unwrap();

        // Filter by result
        let query = AuditQuery {
            result: Some("denied".to_string()),
            ..Default::default()
        };
        let (entries, total) = store.list(&query).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(total, 1);
        assert_eq!(entries[0].result, "denied");
    }

    #[test]
    fn test_audit_store_pagination() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = AuditStore::new(kv);

        // Log 10 entries
        for i in 0..10 {
            let entry = StoredAuditEntry::new(
                format!("agent-{}", i),
                format!("Agent {}", i),
                "read".to_string(),
                "memory".to_string(),
                format!("mem-{}", i),
                "allowed".to_string(),
                None,
            );
            store.log(&entry).unwrap();
        }

        // Get first page
        let query = AuditQuery {
            limit: Some(3),
            offset: Some(0),
            ..Default::default()
        };
        let (entries, total) = store.list(&query).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(total, 10);

        // Get second page
        let query = AuditQuery {
            limit: Some(3),
            offset: Some(3),
            ..Default::default()
        };
        let (entries, _) = store.list(&query).unwrap();
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn test_audit_store_persists_across_reopen() {
        let dir = TempDir::new().unwrap();
        let entry_id: String;

        // First: create and store
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = AuditStore::new(kv);
            let entry = create_test_entry();
            entry_id = entry.id.clone();
            store.log(&entry).unwrap();
        }

        // Second: reopen and verify persistence
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = AuditStore::new(kv);

            let retrieved = store.get(&entry_id).unwrap();
            assert!(
                retrieved.is_some(),
                "Audit entry should persist after reopening KvStore"
            );

            let stored = retrieved.unwrap();
            assert_eq!(stored.agent_id, "agent-123");
        }
    }
}
