//! Persistent storage for Policy entities
//!
//! Stores policies in RocksDB using the policies column family.

use aidb_storage::{cf, KvStore};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use crate::error::MemoryResult;
use crate::MemoryError;

/// Stored policy condition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCondition {
    pub condition_type: String,
    pub value: String,
}

/// Stored policy record with all fields for serialization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPolicy {
    pub id: String,
    pub name: String,
    pub description: String,
    pub effect: String,
    pub conditions: Vec<StoredCondition>,
    pub priority: i32,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl StoredPolicy {
    /// Create a new stored policy with a generated ID
    pub fn new(
        name: String,
        description: String,
        effect: String,
        conditions: Vec<StoredCondition>,
        priority: i32,
    ) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            description,
            effect,
            conditions,
            priority,
            enabled: true,
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

/// Persistent storage for policies
pub struct PolicyStore {
    kv: Arc<KvStore>,
}

impl PolicyStore {
    /// Create a new policy store backed by the given KvStore
    pub fn new(kv: Arc<KvStore>) -> Self {
        Self { kv }
    }

    /// Store a policy
    pub fn store(&self, policy: &StoredPolicy) -> MemoryResult<()> {
        let key = &policy.id;
        let value = serde_json::to_vec(policy)
            .map_err(|e| MemoryError::Internal(format!("Failed to serialize policy: {}", e)))?;

        self.kv.put(cf::POLICIES, key.as_bytes(), &value)?;
        Ok(())
    }

    /// Get a policy by ID
    pub fn get(&self, id: &str) -> MemoryResult<Option<StoredPolicy>> {
        let value = self.kv.get(cf::POLICIES, id.as_bytes())?;

        match value {
            Some(bytes) => {
                let stored: StoredPolicy = serde_json::from_slice(&bytes).map_err(|e| {
                    MemoryError::Internal(format!("Failed to deserialize policy: {}", e))
                })?;
                Ok(Some(stored))
            }
            None => Ok(None),
        }
    }

    /// List all policies
    pub fn list(&self) -> MemoryResult<Vec<StoredPolicy>> {
        let entries = self.kv.scan_prefix(cf::POLICIES, b"")?;

        let mut policies = Vec::new();
        for (_key, value) in entries {
            let stored: StoredPolicy = serde_json::from_slice(&value).map_err(|e| {
                MemoryError::Internal(format!("Failed to deserialize policy: {}", e))
            })?;
            policies.push(stored);
        }

        Ok(policies)
    }

    /// Delete a policy by ID
    pub fn delete(&self, id: &str) -> MemoryResult<()> {
        self.kv.delete(cf::POLICIES, id.as_bytes())?;
        Ok(())
    }

    /// Update a policy
    pub fn update(&self, stored: &StoredPolicy) -> MemoryResult<()> {
        let value = serde_json::to_vec(stored)
            .map_err(|e| MemoryError::Internal(format!("Failed to serialize policy: {}", e)))?;

        self.kv.put(cf::POLICIES, stored.id.as_bytes(), &value)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_policy() -> StoredPolicy {
        StoredPolicy::new(
            "Test Policy".to_string(),
            "A test policy".to_string(),
            "allow".to_string(),
            vec![StoredCondition {
                condition_type: "action".to_string(),
                value: "read".to_string(),
            }],
            10,
        )
    }

    #[test]
    fn test_policy_store_persists_policy() {
        // Create a temp directory for the KV store
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = PolicyStore::new(kv);

        // Create and store a policy
        let policy = create_test_policy();
        let policy_id = policy.id.clone();
        store.store(&policy).unwrap();

        // Retrieve it and verify
        let retrieved = store.get(&policy_id).unwrap();
        assert!(retrieved.is_some());

        let stored = retrieved.unwrap();
        assert_eq!(stored.name, "Test Policy");
        assert_eq!(stored.effect, "allow");
        assert_eq!(stored.priority, 10);
        assert!(stored.enabled);
        assert_eq!(stored.conditions.len(), 1);
        assert_eq!(stored.conditions[0].condition_type, "action");
    }

    #[test]
    fn test_policy_store_lists_policies() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = PolicyStore::new(kv);

        // Create multiple policies
        let policy1 = create_test_policy();
        let policy2 = create_test_policy();

        store.store(&policy1).unwrap();
        store.store(&policy2).unwrap();

        // List all policies
        let policies = store.list().unwrap();
        assert_eq!(policies.len(), 2);
    }

    #[test]
    fn test_policy_store_deletes_policy() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = PolicyStore::new(kv);

        let policy = create_test_policy();
        let policy_id = policy.id.clone();
        store.store(&policy).unwrap();

        // Verify it exists
        assert!(store.get(&policy_id).unwrap().is_some());

        // Delete it
        store.delete(&policy_id).unwrap();

        // Verify it's gone
        assert!(store.get(&policy_id).unwrap().is_none());
    }

    #[test]
    fn test_policy_store_updates_policy() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let store = PolicyStore::new(kv);

        let policy = create_test_policy();
        let policy_id = policy.id.clone();
        store.store(&policy).unwrap();

        // Get and update
        let mut stored = store.get(&policy_id).unwrap().unwrap();
        stored.name = "Updated Policy".to_string();
        stored.enabled = false;
        stored.priority = 20;

        store.update(&stored).unwrap();

        // Verify the update
        let retrieved = store.get(&policy_id).unwrap().unwrap();
        assert_eq!(retrieved.name, "Updated Policy");
        assert!(!retrieved.enabled);
        assert_eq!(retrieved.priority, 20);
    }

    #[test]
    fn test_policy_store_persists_across_reopen() {
        let dir = TempDir::new().unwrap();
        let policy_id: String;

        // First: create and store
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = PolicyStore::new(kv);
            let policy = create_test_policy();
            policy_id = policy.id.clone();
            store.store(&policy).unwrap();
        }

        // Second: reopen and verify persistence
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = PolicyStore::new(kv);

            let retrieved = store.get(&policy_id).unwrap();
            assert!(
                retrieved.is_some(),
                "Policy should persist after reopening KvStore"
            );

            let stored = retrieved.unwrap();
            assert_eq!(stored.name, "Test Policy");
            assert_eq!(stored.effect, "allow");
        }
    }
}
