//! Relation store with optional persistence

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use aidb_storage::kv::{cf, BatchOp, KvStore};

use crate::error::{McpError, McpResult};
use crate::types::GraphRelation;

/// Stored relation with serializable format and metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredRelation {
    /// Source entity name
    pub from: String,
    /// Target entity name
    pub to: String,
    /// Type of relation
    pub relation_type: String,
    /// When the relation was created
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    /// Agent ID that created this relation
    #[serde(default)]
    pub created_by: Option<String>,
}

// Custom PartialEq: only compare key fields (from, to, relation_type)
impl PartialEq for StoredRelation {
    fn eq(&self, other: &Self) -> bool {
        self.from == other.from && self.to == other.to && self.relation_type == other.relation_type
    }
}

impl Eq for StoredRelation {}

// Custom Hash: only hash key fields (from, to, relation_type)
impl Hash for StoredRelation {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.from.hash(state);
        self.to.hash(state);
        self.relation_type.hash(state);
    }
}

impl From<GraphRelation> for StoredRelation {
    fn from(r: GraphRelation) -> Self {
        Self {
            from: r.from,
            to: r.to,
            relation_type: r.relation_type,
            created_at: None,
            created_by: None,
        }
    }
}

impl StoredRelation {
    /// Create a new stored relation with metadata
    pub fn new_with_metadata(
        from: impl Into<String>,
        to: impl Into<String>,
        relation_type: impl Into<String>,
        created_by: impl Into<String>,
    ) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            relation_type: relation_type.into(),
            created_at: Some(Utc::now()),
            created_by: Some(created_by.into()),
        }
    }
}

impl From<&StoredRelation> for GraphRelation {
    fn from(r: &StoredRelation) -> Self {
        Self {
            from: r.from.clone(),
            to: r.to.clone(),
            relation_type: r.relation_type.clone(),
        }
    }
}

/// In-memory relation store
pub struct RelationStore {
    relations: RwLock<HashSet<StoredRelation>>,
}

impl RelationStore {
    /// Create new empty relation store
    pub fn new() -> Self {
        Self {
            relations: RwLock::new(HashSet::new()),
        }
    }

    /// Add a relation
    pub fn add(&self, relation: StoredRelation) {
        self.relations.write().unwrap().insert(relation);
    }

    /// Remove a specific relation
    pub fn remove(&self, relation: &StoredRelation) {
        self.relations.write().unwrap().remove(relation);
    }

    /// Get all relations from an entity
    pub fn get_from(&self, entity_name: &str) -> Vec<StoredRelation> {
        self.relations
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.from == entity_name)
            .cloned()
            .collect()
    }

    /// Get all relations to an entity
    pub fn get_to(&self, entity_name: &str) -> Vec<StoredRelation> {
        self.relations
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.to == entity_name)
            .cloned()
            .collect()
    }

    /// Get all relations involving an entity (from or to)
    pub fn get_for_entity(&self, entity_name: &str) -> Vec<StoredRelation> {
        self.relations
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.from == entity_name || r.to == entity_name)
            .cloned()
            .collect()
    }

    /// Remove all relations involving an entity
    pub fn remove_for_entity(&self, entity_name: &str) {
        self.relations
            .write()
            .unwrap()
            .retain(|r| r.from != entity_name && r.to != entity_name);
    }

    /// Check if relation exists
    pub fn exists(&self, from: &str, to: &str, relation_type: &str) -> bool {
        self.relations.read().unwrap().contains(&StoredRelation {
            from: from.to_string(),
            to: to.to_string(),
            relation_type: relation_type.to_string(),
            created_at: None, // Ignored in Hash/Eq comparison
            created_by: None,
        })
    }

    /// Get all relations
    pub fn all(&self) -> Vec<StoredRelation> {
        self.relations.read().unwrap().iter().cloned().collect()
    }

    /// Get relation count
    pub fn len(&self) -> usize {
        self.relations.read().unwrap().len()
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.relations.read().unwrap().is_empty()
    }

    /// Clear all relations
    pub fn clear(&self) {
        self.relations.write().unwrap().clear();
    }
}

impl Default for RelationStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Persistent relation store backed by RocksDB
pub struct PersistentRelationStore {
    kv: Arc<KvStore>,
    cache: RwLock<HashSet<StoredRelation>>,
}

impl PersistentRelationStore {
    /// Create new persistent relation store with given KV backend
    pub fn new(kv: Arc<KvStore>) -> Self {
        Self {
            kv,
            cache: RwLock::new(HashSet::new()),
        }
    }

    /// Storage key format version (first byte of every key)
    const KEY_VERSION: u8 = 1;

    /// Generate the storage key for a relation
    ///
    /// Each part is length-prefixed, so names containing any character map to distinct
    /// keys. Under the old `from:to:type` format, ("a:b", "c", "d") and ("a", "b:c", "d")
    /// shared a key, and storing one overwrote the other.
    fn key(relation: &StoredRelation) -> Vec<u8> {
        let parts = [
            relation.from.as_bytes(),
            relation.to.as_bytes(),
            relation.relation_type.as_bytes(),
        ];
        let mut key = Vec::with_capacity(1 + 12 + parts.iter().map(|p| p.len()).sum::<usize>());
        key.push(Self::KEY_VERSION);
        for part in parts {
            key.extend_from_slice(&(part.len() as u32).to_be_bytes());
            key.extend_from_slice(part);
        }
        key
    }

    /// Load all relations from persistent storage into cache, moving records stored under
    /// the old key format to the current one
    pub fn load(&self) -> McpResult<()> {
        let entries = self
            .kv
            .scan_prefix(cf::RELATIONS, b"")
            .map_err(|e| McpError::Storage(e.to_string()))?;

        let mut cache = self.cache.write().unwrap();
        cache.clear();

        let mut migrations = Vec::new();
        for (key, value) in entries {
            let rel: StoredRelation = serde_json::from_slice(&value)
                .map_err(|e| McpError::Serialization(e.to_string()))?;
            let canonical = Self::key(&rel);
            if key.as_ref() != canonical.as_slice() {
                migrations.push(BatchOp::delete(cf::RELATIONS, key.to_vec()));
                migrations.push(BatchOp::put(cf::RELATIONS, canonical, value.to_vec()));
            }
            cache.insert(rel);
        }

        if !migrations.is_empty() {
            tracing::info!(
                "Moving {} relation keys to the current format",
                migrations.len() / 2
            );
            self.kv
                .batch_write(migrations)
                .map_err(|e| McpError::Storage(e.to_string()))?;
        }

        Ok(())
    }

    /// Look up a stored relation, with its metadata
    pub fn get(&self, from: &str, to: &str, relation_type: &str) -> Option<StoredRelation> {
        let probe = StoredRelation {
            from: from.to_string(),
            to: to.to_string(),
            relation_type: relation_type.to_string(),
            created_at: None, // Ignored in Hash/Eq comparison
            created_by: None,
        };
        self.cache.read().unwrap().get(&probe).cloned()
    }

    /// Add a relation (persisted immediately)
    pub fn add(&self, relation: StoredRelation) -> McpResult<()> {
        let key = Self::key(&relation);
        let value =
            serde_json::to_vec(&relation).map_err(|e| McpError::Serialization(e.to_string()))?;

        self.kv
            .put(cf::RELATIONS, &key, &value)
            .map_err(|e| McpError::Storage(e.to_string()))?;

        self.cache.write().unwrap().insert(relation);
        Ok(())
    }

    /// Remove a specific relation (persisted immediately)
    pub fn remove(&self, relation: &StoredRelation) -> McpResult<()> {
        let key = Self::key(relation);

        self.kv
            .delete(cf::RELATIONS, &key)
            .map_err(|e| McpError::Storage(e.to_string()))?;

        self.cache.write().unwrap().remove(relation);
        Ok(())
    }

    /// Get all relations from an entity
    pub fn get_from(&self, entity_name: &str) -> Vec<StoredRelation> {
        self.cache
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.from == entity_name)
            .cloned()
            .collect()
    }

    /// Get all relations to an entity
    pub fn get_to(&self, entity_name: &str) -> Vec<StoredRelation> {
        self.cache
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.to == entity_name)
            .cloned()
            .collect()
    }

    /// Get all relations involving an entity (from or to)
    pub fn get_for_entity(&self, entity_name: &str) -> Vec<StoredRelation> {
        self.cache
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.from == entity_name || r.to == entity_name)
            .cloned()
            .collect()
    }

    /// Remove all relations involving an entity (persisted immediately)
    pub fn remove_for_entity(&self, entity_name: &str) -> McpResult<()> {
        let to_remove: Vec<StoredRelation> = self
            .cache
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.from == entity_name || r.to == entity_name)
            .cloned()
            .collect();

        for rel in &to_remove {
            let key = Self::key(rel);
            self.kv
                .delete(cf::RELATIONS, &key)
                .map_err(|e| McpError::Storage(e.to_string()))?;
        }

        self.cache
            .write()
            .unwrap()
            .retain(|r| r.from != entity_name && r.to != entity_name);

        Ok(())
    }

    /// Check if relation exists
    pub fn exists(&self, from: &str, to: &str, relation_type: &str) -> bool {
        self.cache.read().unwrap().contains(&StoredRelation {
            from: from.to_string(),
            to: to.to_string(),
            relation_type: relation_type.to_string(),
            created_at: None, // Ignored in Hash/Eq comparison
            created_by: None,
        })
    }

    /// Get all relations
    pub fn all(&self) -> Vec<StoredRelation> {
        self.cache.read().unwrap().iter().cloned().collect()
    }

    /// Get relation count
    pub fn len(&self) -> usize {
        self.cache.read().unwrap().len()
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.cache.read().unwrap().is_empty()
    }

    /// Clear all relations (persisted immediately)
    pub fn clear(&self) -> McpResult<()> {
        let all_relations: Vec<StoredRelation> =
            self.cache.read().unwrap().iter().cloned().collect();

        for rel in &all_relations {
            let key = Self::key(rel);
            self.kv
                .delete(cf::RELATIONS, &key)
                .map_err(|e| McpError::Storage(e.to_string()))?;
        }

        self.cache.write().unwrap().clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_and_get_relations() {
        let store = RelationStore::new();

        let rel = StoredRelation {
            from: "Project_AIDB".to_string(),
            to: "Alice".to_string(),
            relation_type: "owned_by".to_string(),
            created_at: None,
            created_by: None,
        };

        store.add(rel.clone());

        let relations = store.get_from("Project_AIDB");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].to, "Alice");
    }

    #[test]
    fn test_remove_relations_for_entity() {
        let store = RelationStore::new();

        store.add(StoredRelation {
            from: "A".to_string(),
            to: "B".to_string(),
            relation_type: "relates".to_string(),
            created_at: None,
            created_by: None,
        });

        store.add(StoredRelation {
            from: "B".to_string(),
            to: "A".to_string(),
            relation_type: "relates".to_string(),
            created_at: None,
            created_by: None,
        });

        store.remove_for_entity("A");

        assert!(store.get_from("A").is_empty());
        assert!(store.get_to("A").is_empty());
    }

    #[test]
    fn test_relation_deduplication() {
        let store = RelationStore::new();

        let rel = StoredRelation {
            from: "A".to_string(),
            to: "B".to_string(),
            relation_type: "relates".to_string(),
            created_at: None,
            created_by: None,
        };

        store.add(rel.clone());
        store.add(rel.clone()); // Duplicate

        assert_eq!(store.len(), 1);
    }

    #[test]
    fn test_relation_deduplication_ignores_metadata() {
        let store = RelationStore::new();

        // Add relation with metadata
        let rel1 = StoredRelation::new_with_metadata("A", "B", "relates", "agent-1");
        store.add(rel1);

        // Try to add "same" relation with different metadata
        let rel2 = StoredRelation::new_with_metadata("A", "B", "relates", "agent-2");
        store.add(rel2);

        // Should still be 1 because from/to/type are the same
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn test_stored_relation_serialization() {
        let rel = StoredRelation {
            from: "A".to_string(),
            to: "B".to_string(),
            relation_type: "owns".to_string(),
            created_at: None,
            created_by: None,
        };
        let json = serde_json::to_string(&rel).unwrap();
        let deser: StoredRelation = serde_json::from_str(&json).unwrap();
        assert_eq!(rel, deser);
    }

    #[test]
    fn test_stored_relation_serialization_with_metadata() {
        let rel = StoredRelation::new_with_metadata("A", "B", "owns", "admin-agent");
        let json = serde_json::to_string(&rel).unwrap();
        let deser: StoredRelation = serde_json::from_str(&json).unwrap();

        assert_eq!(rel.from, deser.from);
        assert_eq!(rel.to, deser.to);
        assert_eq!(rel.relation_type, deser.relation_type);
        assert!(deser.created_at.is_some());
        assert_eq!(deser.created_by, Some("admin-agent".to_string()));
    }

    #[test]
    fn test_backward_compatible_deserialization() {
        // Simulate old data without metadata fields
        let old_json = r#"{"from":"A","to":"B","relation_type":"owns"}"#;
        let deser: StoredRelation = serde_json::from_str(old_json).unwrap();

        assert_eq!(deser.from, "A");
        assert_eq!(deser.to, "B");
        assert_eq!(deser.relation_type, "owns");
        assert_eq!(deser.created_at, None);
        assert_eq!(deser.created_by, None);
    }

    #[test]
    fn test_persistent_relation_add_and_load() {
        use aidb_storage::kv::KvStore;
        use std::sync::Arc;
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());

        // Create store, add relation
        let store = PersistentRelationStore::new(kv.clone());
        let rel = StoredRelation {
            from: "A".to_string(),
            to: "B".to_string(),
            relation_type: "owns".to_string(),
            created_at: None,
            created_by: None,
        };
        store.add(rel.clone()).unwrap();

        // Create new store with same KV, load relations
        let store2 = PersistentRelationStore::new(kv);
        store2.load().unwrap();

        assert_eq!(store2.len(), 1);
        assert!(store2.exists("A", "B", "owns"));
    }

    #[test]
    fn test_persistent_relation_remove() {
        use aidb_storage::kv::KvStore;
        use std::sync::Arc;
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());

        let store = PersistentRelationStore::new(kv.clone());
        let rel = StoredRelation {
            from: "A".to_string(),
            to: "B".to_string(),
            relation_type: "owns".to_string(),
            created_at: None,
            created_by: None,
        };
        store.add(rel.clone()).unwrap();
        store.remove(&rel).unwrap();

        // Reload and verify absent
        let store2 = PersistentRelationStore::new(kv);
        store2.load().unwrap();

        assert_eq!(store2.len(), 0);
        assert!(!store2.exists("A", "B", "owns"));
    }

    #[test]
    fn test_persistent_relation_survives_restart() {
        use aidb_storage::kv::KvStore;
        use std::sync::Arc;
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();

        // Create store, add relations, drop it
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = PersistentRelationStore::new(kv);
            store
                .add(StoredRelation {
                    from: "Project_X".to_string(),
                    to: "Alice".to_string(),
                    relation_type: "owned_by".to_string(),
                    created_at: None,
                    created_by: None,
                })
                .unwrap();
            store
                .add(StoredRelation {
                    from: "Project_X".to_string(),
                    to: "Rule_Y".to_string(),
                    relation_type: "follows".to_string(),
                    created_at: None,
                    created_by: None,
                })
                .unwrap();
            // store and kv dropped here
        }

        // Reopen database, load relations
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = PersistentRelationStore::new(kv);
            store.load().unwrap();

            assert_eq!(store.len(), 2);
            assert!(store.exists("Project_X", "Alice", "owned_by"));
            assert!(store.exists("Project_X", "Rule_Y", "follows"));
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use tempfile::TempDir;

    /// The `from:to:type` key made distinct relations collide
    #[test]
    fn test_relation_keys_do_not_collide() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        {
            let store = PersistentRelationStore::new(Arc::clone(&kv));
            store
                .add(StoredRelation::new_with_metadata("a:b", "c", "d", "x"))
                .unwrap();
            store
                .add(StoredRelation::new_with_metadata("a", "b:c", "d", "x"))
                .unwrap();
            assert_eq!(store.len(), 2);
        }
        let reopened = PersistentRelationStore::new(Arc::clone(&kv));
        reopened.load().unwrap();
        assert_eq!(reopened.len(), 2, "both relations must survive a reload");

        // Removing one must not remove the other on disk
        reopened
            .remove(&StoredRelation::from(GraphRelation {
                from: "a".into(),
                to: "b:c".into(),
                relation_type: "d".into(),
            }))
            .unwrap();
        let again = PersistentRelationStore::new(kv);
        again.load().unwrap();
        assert_eq!(again.len(), 1);
        assert!(again.exists("a:b", "c", "d"));
    }

    #[test]
    fn test_legacy_keys_are_migrated() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        let rel = StoredRelation::new_with_metadata("A", "B", "rel", "agent");
        kv.put(
            cf::RELATIONS,
            b"A:B:rel",
            &serde_json::to_vec(&rel).unwrap(),
        )
        .unwrap();

        let store = PersistentRelationStore::new(Arc::clone(&kv));
        store.load().unwrap();
        assert!(store.exists("A", "B", "rel"));
        assert_eq!(
            store.get("A", "B", "rel").unwrap().created_by.as_deref(),
            Some("agent")
        );
        assert!(
            kv.get(cf::RELATIONS, b"A:B:rel").unwrap().is_none(),
            "legacy key removed"
        );

        // Deletion works on migrated relations
        store.remove(&rel).unwrap();
        let reopened = PersistentRelationStore::new(kv);
        reopened.load().unwrap();
        assert_eq!(reopened.len(), 0);
    }
}
