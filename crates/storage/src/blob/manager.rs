//! Blob Manager - Unified interface for tiered blob storage

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::RwLock;
use tracing::{debug, info};
use uuid::Uuid;

use super::hot::HotStorage;
use super::tier::{BlobMeta, StorageTier, TierPolicy};
use crate::error::{StorageError, StorageResult};
use crate::kv::{cf, KvStore};

/// Blob manager configuration
#[derive(Debug, Clone)]
pub struct BlobManagerConfig {
    /// Hot storage directory
    pub hot_dir: std::path::PathBuf,
    /// Warm storage directory (optional)
    pub warm_dir: Option<std::path::PathBuf>,
    /// Hot tier capacity
    pub hot_capacity: u64,
    /// Warm tier capacity
    pub warm_capacity: u64,
    /// Tier policy
    pub policy: TierPolicy,
}

impl BlobManagerConfig {
    pub fn new(base_dir: impl AsRef<Path>) -> Self {
        let base = base_dir.as_ref();
        Self {
            hot_dir: base.join("blobs/hot"),
            warm_dir: Some(base.join("blobs/warm")),
            hot_capacity: 10 * 1024 * 1024 * 1024,   // 10GB
            warm_capacity: 100 * 1024 * 1024 * 1024, // 100GB
            policy: TierPolicy::default(),
        }
    }
}

/// Unified blob manager across tiers
pub struct BlobManager {
    /// Metadata store
    kv: Arc<KvStore>,
    /// Hot tier storage
    hot: HotStorage,
    /// Warm tier storage (optional)
    warm: Option<HotStorage>,
    /// Tier policy
    policy: TierPolicy,
    /// Metadata cache
    meta_cache: RwLock<HashMap<Uuid, BlobMeta>>,
}

impl BlobManager {
    /// Create a new blob manager
    pub fn new(kv: Arc<KvStore>, config: BlobManagerConfig) -> StorageResult<Self> {
        let hot = HotStorage::open(&config.hot_dir, config.hot_capacity)?;

        let warm = if let Some(warm_dir) = &config.warm_dir {
            Some(HotStorage::open(warm_dir, config.warm_capacity)?)
        } else {
            None
        };

        Ok(Self {
            kv,
            hot,
            warm,
            policy: config.policy,
            meta_cache: RwLock::new(HashMap::new()),
        })
    }

    /// Store a blob
    pub fn put(&self, data: &[u8]) -> StorageResult<BlobMeta> {
        let id = Uuid::new_v4();
        let size = data.len() as u64;

        // Determine initial tier
        let tier = self.policy.initial_tier(size);

        let meta = match tier {
            StorageTier::Hot => self.hot.put(id, data)?,
            StorageTier::Warm => {
                if let Some(ref warm) = self.warm {
                    warm.put(id, data)?
                } else {
                    self.hot.put(id, data)?
                }
            }
            StorageTier::Cold => {
                // For now, fall back to warm/hot (cold requires S3)
                if let Some(ref warm) = self.warm {
                    warm.put(id, data)?
                } else {
                    self.hot.put(id, data)?
                }
            }
        };

        // Store metadata
        self.save_meta(&meta)?;

        debug!(
            "Stored blob {} ({} bytes) in {:?} tier",
            id, size, meta.tier
        );
        Ok(meta)
    }

    /// Retrieve a blob
    pub fn get(&self, id: Uuid) -> StorageResult<Bytes> {
        // Get metadata to find tier
        let mut meta = self.load_meta(id)?;

        // Record access
        meta.record_access();
        self.save_meta(&meta)?;

        // Retrieve from appropriate tier
        let data = match meta.tier {
            StorageTier::Hot => self.hot.get(id)?,
            StorageTier::Warm => {
                if let Some(ref warm) = self.warm {
                    warm.get(id)?
                } else {
                    return Err(StorageError::NotFound {
                        key: id.to_string(),
                    });
                }
            }
            StorageTier::Cold => {
                // Cold tier not yet implemented
                return Err(StorageError::Blob("Cold tier not implemented".to_string()));
            }
        };

        // Verify integrity against the hash recorded at write time
        verify_hash(id, &data, &meta.hash)?;

        // Check if tier change is needed
        if let Some(new_tier) = self.policy.evaluate(&meta) {
            self.schedule_tier_change(id, meta.tier, new_tier);
        }

        Ok(data)
    }

    /// Delete a blob
    pub fn delete(&self, id: Uuid) -> StorageResult<()> {
        let meta = self.load_meta(id)?;

        // Delete from storage tier
        match meta.tier {
            StorageTier::Hot => self.hot.delete(id)?,
            StorageTier::Warm => {
                if let Some(ref warm) = self.warm {
                    warm.delete(id)?;
                }
            }
            StorageTier::Cold => {
                // Cold tier not yet implemented
            }
        }

        // Delete metadata
        self.kv.delete(cf::BLOBS, id.as_bytes())?;
        self.meta_cache.write().remove(&id);

        debug!("Deleted blob {}", id);
        Ok(())
    }

    /// Check if a blob exists
    pub fn exists(&self, id: Uuid) -> bool {
        self.load_meta(id).is_ok()
    }

    /// Get blob metadata
    pub fn meta(&self, id: Uuid) -> StorageResult<BlobMeta> {
        self.load_meta(id)
    }

    /// Save metadata to KV store
    fn save_meta(&self, meta: &BlobMeta) -> StorageResult<()> {
        let key = meta.id.as_bytes().to_vec();
        let value = bincode::serialize(meta)?;
        self.kv.put(cf::BLOBS, &key, &value)?;

        // Update cache
        self.meta_cache.write().insert(meta.id, meta.clone());

        Ok(())
    }

    /// Load metadata from KV store
    fn load_meta(&self, id: Uuid) -> StorageResult<BlobMeta> {
        // Check cache first
        if let Some(meta) = self.meta_cache.read().get(&id) {
            return Ok(meta.clone());
        }

        // Load from KV
        let key = id.as_bytes();
        let data = self
            .kv
            .get(cf::BLOBS, key)?
            .ok_or_else(|| StorageError::NotFound {
                key: id.to_string(),
            })?;

        let meta: BlobMeta = bincode::deserialize(&data)?;

        // Cache it
        self.meta_cache.write().insert(id, meta.clone());

        Ok(meta)
    }

    /// Schedule a tier change (async operation)
    fn schedule_tier_change(&self, id: Uuid, from: StorageTier, to: StorageTier) {
        // In a real implementation, this would queue a background task
        info!(
            "Scheduling tier change for blob {}: {:?} -> {:?}",
            id, from, to
        );
    }

    /// Move a blob between tiers
    pub fn move_tier(&self, id: Uuid, to: StorageTier) -> StorageResult<()> {
        let mut meta = self.load_meta(id)?;
        let from = meta.tier;

        if from == to {
            return Ok(());
        }

        // Read data from current tier
        let data = match from {
            StorageTier::Hot => self.hot.get(id)?,
            StorageTier::Warm => {
                if let Some(ref warm) = self.warm {
                    warm.get(id)?
                } else {
                    return Err(StorageError::NotFound {
                        key: id.to_string(),
                    });
                }
            }
            StorageTier::Cold => {
                return Err(StorageError::Blob("Cold tier not implemented".to_string()));
            }
        };

        // Never propagate a corrupt blob to another tier
        verify_hash(id, &data, &meta.hash)?;

        // Write to new tier
        match to {
            StorageTier::Hot => {
                self.hot.put(id, &data)?;
            }
            StorageTier::Warm => {
                if let Some(ref warm) = self.warm {
                    warm.put(id, &data)?;
                } else {
                    return Err(StorageError::Blob("Warm tier not available".to_string()));
                }
            }
            StorageTier::Cold => {
                return Err(StorageError::Blob("Cold tier not implemented".to_string()));
            }
        }

        // Delete from old tier
        match from {
            StorageTier::Hot => self.hot.delete(id)?,
            StorageTier::Warm => {
                if let Some(ref warm) = self.warm {
                    warm.delete(id)?;
                }
            }
            StorageTier::Cold => {}
        }

        // Update metadata
        meta.tier = to;
        self.save_meta(&meta)?;

        info!("Moved blob {} from {:?} to {:?}", id, from, to);
        Ok(())
    }

    /// Get storage statistics
    pub fn stats(&self) -> BlobStats {
        BlobStats {
            hot_usage: self.hot.usage(),
            hot_capacity: self.hot.capacity(),
            warm_usage: self.warm.as_ref().map(|w| w.usage()),
            warm_capacity: self.warm.as_ref().map(|w| w.capacity()),
        }
    }
}

/// Check blob bytes against their recorded BLAKE3 hash
fn verify_hash(id: Uuid, data: &[u8], expected: &[u8; 32]) -> StorageResult<()> {
    let actual = blake3::hash(data);
    if actual.as_bytes() != expected {
        return Err(StorageError::ChecksumMismatch {
            expected: format!(
                "blob {} blake3 {}",
                id,
                blake3::Hash::from(*expected).to_hex()
            ),
            actual: actual.to_hex().to_string(),
        });
    }
    Ok(())
}

/// Blob storage statistics
#[derive(Debug, Clone)]
pub struct BlobStats {
    pub hot_usage: u64,
    pub hot_capacity: u64,
    pub warm_usage: Option<u64>,
    pub warm_capacity: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_blob_manager_basic() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path().join("kv")).unwrap());
        let config = BlobManagerConfig::new(dir.path());
        let manager = BlobManager::new(kv, config).unwrap();

        let data = b"Test blob data";
        let meta = manager.put(data).unwrap();

        // Retrieve
        let retrieved = manager.get(meta.id).unwrap();
        assert_eq!(retrieved.as_ref(), data);

        // Check existence
        assert!(manager.exists(meta.id));

        // Delete
        manager.delete(meta.id).unwrap();
        assert!(!manager.exists(meta.id));
    }

    #[test]
    fn test_blob_corruption_is_detected() {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path().join("kv")).unwrap());
        let config = BlobManagerConfig::new(dir.path());
        let manager = BlobManager::new(kv, config).unwrap();

        let meta = manager.put(b"important bytes").unwrap();
        let hex = meta.id.to_string().replace('-', "");
        let path = dir
            .path()
            .join("blobs/hot")
            .join(&hex[0..2])
            .join(&hex[2..4])
            .join(&hex);
        std::fs::write(&path, b"tampered bytes!").unwrap();

        assert!(matches!(
            manager.get(meta.id),
            Err(StorageError::ChecksumMismatch { .. })
        ));
    }
}
