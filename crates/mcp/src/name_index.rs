//! Name-to-ID index for fast entity lookup by name

use std::collections::HashMap;
use std::sync::RwLock;

use aidb_core::MemoryId;

/// Index mapping entity names to memory IDs
pub struct NameIndex {
    index: RwLock<HashMap<String, MemoryId>>,
}

impl NameIndex {
    /// Create a new empty name index
    pub fn new() -> Self {
        Self {
            index: RwLock::new(HashMap::new()),
        }
    }

    /// Insert a name → ID mapping
    pub fn insert(&self, name: &str, id: MemoryId) {
        self.index.write().unwrap().insert(name.to_string(), id);
    }

    /// Get ID by name
    pub fn get(&self, name: &str) -> Option<MemoryId> {
        self.index.read().unwrap().get(name).copied()
    }

    /// Check if name exists
    pub fn exists(&self, name: &str) -> bool {
        self.index.read().unwrap().contains_key(name)
    }

    /// Remove a name mapping
    pub fn remove(&self, name: &str) {
        self.index.write().unwrap().remove(name);
    }

    /// Get all names
    pub fn all_names(&self) -> Vec<String> {
        self.index.read().unwrap().keys().cloned().collect()
    }

    /// Get count
    pub fn len(&self) -> usize {
        self.index.read().unwrap().len()
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.index.read().unwrap().is_empty()
    }

    /// Clear the index
    pub fn clear(&self) {
        self.index.write().unwrap().clear();
    }
}

impl Default for NameIndex {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::MemoryId;

    #[test]
    fn test_name_index_insert_and_get() {
        let index = NameIndex::new();
        let id = MemoryId::new();

        index.insert("Project_AIDB", id);
        assert_eq!(index.get("Project_AIDB"), Some(id));
    }

    #[test]
    fn test_name_index_remove() {
        let index = NameIndex::new();
        let id = MemoryId::new();

        index.insert("Project_AIDB", id);
        index.remove("Project_AIDB");
        assert_eq!(index.get("Project_AIDB"), None);
    }

    #[test]
    fn test_name_index_exists() {
        let index = NameIndex::new();
        let id = MemoryId::new();

        assert!(!index.exists("Project_AIDB"));
        index.insert("Project_AIDB", id);
        assert!(index.exists("Project_AIDB"));
    }
}
