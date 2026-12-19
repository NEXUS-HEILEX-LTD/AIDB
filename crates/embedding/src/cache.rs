//! Embedding cache to avoid re-computing embeddings for identical content

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;
use tracing::debug;

/// Cache statistics
#[derive(Debug, Default, Clone)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
}

impl CacheStats {
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }
}

/// LRU-style embedding cache
pub struct EmbeddingCache {
    /// Cache storage: content_hash -> (embedding, last_access_time)
    cache: RwLock<HashMap<String, CacheEntry>>,
    /// Maximum number of entries
    max_entries: usize,
    /// Current time counter for LRU
    time_counter: AtomicU64,
    /// Statistics
    hits: AtomicU64,
    misses: AtomicU64,
}

struct CacheEntry {
    embedding: Vec<f32>,
    last_access: u64,
}

impl EmbeddingCache {
    /// Create a new cache with specified maximum entries
    pub fn new(max_entries: usize) -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
            max_entries,
            time_counter: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Compute cache key from content
    pub fn cache_key(content: &str) -> String {
        let hash = blake3::hash(content.as_bytes());
        hash.to_hex().to_string()
    }

    /// Get embedding from cache if available
    pub fn get(&self, content: &str) -> Option<Vec<f32>> {
        let key = Self::cache_key(content);
        let mut cache = self.cache.write();

        if let Some(entry) = cache.get_mut(&key) {
            // Update last access time
            entry.last_access = self.time_counter.fetch_add(1, Ordering::Relaxed);
            self.hits.fetch_add(1, Ordering::Relaxed);
            debug!("Cache hit for key: {}", &key[..16]);
            Some(entry.embedding.clone())
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    /// Store embedding in cache
    pub fn put(&self, content: &str, embedding: Vec<f32>) {
        let key = Self::cache_key(content);
        let mut cache = self.cache.write();

        // Evict if at capacity
        if cache.len() >= self.max_entries && !cache.contains_key(&key) {
            self.evict_lru(&mut cache);
        }

        let entry = CacheEntry {
            embedding,
            last_access: self.time_counter.fetch_add(1, Ordering::Relaxed),
        };

        cache.insert(key, entry);
    }

    /// Evict least recently used entry
    fn evict_lru(&self, cache: &mut HashMap<String, CacheEntry>) {
        if let Some((oldest_key, _)) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.last_access)
            .map(|(k, v)| (k.clone(), v.last_access))
        {
            cache.remove(&oldest_key);
            debug!("Evicted LRU cache entry: {}", &oldest_key[..16]);
        }
    }

    /// Clear the cache
    pub fn clear(&self) {
        self.cache.write().clear();
    }

    /// Get cache statistics
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            entries: self.cache.read().len(),
        }
    }

    /// Get number of entries
    pub fn len(&self) -> usize {
        self.cache.read().len()
    }

    /// Check if cache is empty
    pub fn is_empty(&self) -> bool {
        self.cache.read().is_empty()
    }
}

impl Default for EmbeddingCache {
    fn default() -> Self {
        Self::new(10_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cache_hit() {
        let cache = EmbeddingCache::new(100);

        let content = "Hello, world!";
        let embedding = vec![1.0, 2.0, 3.0];

        // Miss initially
        assert!(cache.get(content).is_none());

        // Store
        cache.put(content, embedding.clone());

        // Hit
        let cached = cache.get(content).unwrap();
        assert_eq!(cached, embedding);

        // Stats
        let stats = cache.stats();
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.entries, 1);
    }

    #[test]
    fn test_cache_eviction() {
        let cache = EmbeddingCache::new(3);

        // Fill cache
        cache.put("a", vec![1.0]);
        cache.put("b", vec![2.0]);
        cache.put("c", vec![3.0]);

        assert_eq!(cache.len(), 3);

        // Access "a" to make it recently used
        cache.get("a");

        // Add new entry, should evict "b" (oldest)
        cache.put("d", vec![4.0]);

        assert_eq!(cache.len(), 3);
        assert!(cache.get("a").is_some());
        assert!(cache.get("b").is_none()); // Evicted
        assert!(cache.get("c").is_some());
        assert!(cache.get("d").is_some());
    }

    #[test]
    fn test_deterministic_key() {
        let key1 = EmbeddingCache::cache_key("test content");
        let key2 = EmbeddingCache::cache_key("test content");
        let key3 = EmbeddingCache::cache_key("different content");

        assert_eq!(key1, key2);
        assert_ne!(key1, key3);
    }
}
