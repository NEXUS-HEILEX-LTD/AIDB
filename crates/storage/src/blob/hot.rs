//! Hot tier storage - local filesystem-based blob storage

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use uuid::Uuid;

use super::tier::{BlobMeta, StorageTier};
use crate::error::{StorageError, StorageResult};

/// Hot tier storage on local filesystem
pub struct HotStorage {
    /// Base directory for blobs
    base_dir: PathBuf,
    /// Maximum storage capacity
    max_capacity: u64,
    /// Current usage
    current_usage: std::sync::atomic::AtomicU64,
}

impl HotStorage {
    /// Create or open hot storage
    pub fn open(base_dir: impl AsRef<Path>, max_capacity: u64) -> StorageResult<Self> {
        let base_dir = base_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&base_dir)?;

        // Calculate current usage
        let usage = Self::calculate_usage(&base_dir)?;

        Ok(Self {
            base_dir,
            max_capacity,
            current_usage: std::sync::atomic::AtomicU64::new(usage),
        })
    }

    /// Calculate current storage usage
    fn calculate_usage(dir: &Path) -> StorageResult<u64> {
        let mut total = 0u64;

        fn walk(dir: &Path, total: &mut u64) -> std::io::Result<()> {
            if dir.is_dir() {
                for entry in std::fs::read_dir(dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path, total)?;
                    } else {
                        *total += entry.metadata()?.len();
                    }
                }
            }
            Ok(())
        }

        walk(dir, &mut total)?;
        Ok(total)
    }

    /// Get blob path from ID (uses two-level directory structure)
    fn blob_path(&self, id: Uuid) -> PathBuf {
        let hex = id.to_string().replace('-', "");
        let prefix = &hex[0..2];
        let suffix = &hex[2..4];
        self.base_dir.join(prefix).join(suffix).join(&hex)
    }

    /// Store a blob (atomically: written to a temp file, fsynced, then renamed into place)
    pub fn put(&self, id: Uuid, data: &[u8]) -> StorageResult<BlobMeta> {
        let size = data.len() as u64;
        let path = self.blob_path(id);
        let previous_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

        // Check capacity (an overwrite only adds the size difference)
        let current = self
            .current_usage
            .load(std::sync::atomic::Ordering::Relaxed);
        if current.saturating_sub(previous_size).saturating_add(size) > self.max_capacity {
            return Err(StorageError::Blob("Hot tier capacity exceeded".to_string()));
        }

        // Calculate hash
        let hash = blake3::hash(data);
        let hash_bytes: [u8; 32] = *hash.as_bytes();

        // Write to a temp file and rename, so readers never see a partial blob
        let parent = path
            .parent()
            .ok_or_else(|| StorageError::Blob("Invalid blob path".to_string()))?;
        std::fs::create_dir_all(parent)?;
        let tmp = parent.join(format!(".{}.tmp-{}", id.simple(), Uuid::new_v4().simple()));
        let write = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(data)?;
            file.sync_all()?;
            std::fs::rename(&tmp, &path)
        })();
        if let Err(e) = write {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }

        // Update usage: an overwrite replaces the previous bytes
        self.current_usage
            .fetch_add(size, std::sync::atomic::Ordering::Relaxed);
        self.current_usage
            .fetch_sub(previous_size, std::sync::atomic::Ordering::Relaxed);

        // Infer MIME type (simplified)
        let mime_type = infer_mime_type(data);

        Ok(BlobMeta::new(
            id,
            StorageTier::Hot,
            size,
            hash_bytes,
            mime_type,
        ))
    }

    /// Retrieve a blob
    pub fn get(&self, id: Uuid) -> StorageResult<Bytes> {
        let path = self.blob_path(id);

        if !path.exists() {
            return Err(StorageError::NotFound {
                key: id.to_string(),
            });
        }

        let mut file = std::fs::File::open(&path)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;

        Ok(Bytes::from(data))
    }

    /// Check if a blob exists
    pub fn exists(&self, id: Uuid) -> bool {
        self.blob_path(id).exists()
    }

    /// Delete a blob
    pub fn delete(&self, id: Uuid) -> StorageResult<()> {
        let path = self.blob_path(id);

        if !path.exists() {
            return Ok(()); // Already deleted
        }

        let size = std::fs::metadata(&path)?.len();
        std::fs::remove_file(&path)?;

        // Update usage
        self.current_usage
            .fetch_sub(size, std::sync::atomic::Ordering::Relaxed);

        Ok(())
    }

    /// Get blob size
    pub fn size(&self, id: Uuid) -> StorageResult<u64> {
        let path = self.blob_path(id);

        if !path.exists() {
            return Err(StorageError::NotFound {
                key: id.to_string(),
            });
        }

        Ok(std::fs::metadata(&path)?.len())
    }

    /// Get current usage
    pub fn usage(&self) -> u64 {
        self.current_usage
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Get capacity
    pub fn capacity(&self) -> u64 {
        self.max_capacity
    }

    /// Get usage percentage
    pub fn usage_percent(&self) -> f64 {
        self.usage() as f64 / self.max_capacity as f64 * 100.0
    }

    /// List all blob IDs
    pub fn list(&self) -> StorageResult<Vec<Uuid>> {
        let mut ids = Vec::new();

        fn walk(dir: &Path, ids: &mut Vec<Uuid>) -> std::io::Result<()> {
            if dir.is_dir() {
                for entry in std::fs::read_dir(dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path, ids)?;
                    } else if let Some(name) = path.file_name() {
                        if let Some(name_str) = name.to_str() {
                            if let Ok(id) = Uuid::parse_str(name_str) {
                                ids.push(id);
                            }
                        }
                    }
                }
            }
            Ok(())
        }

        walk(&self.base_dir, &mut ids)?;
        Ok(ids)
    }
}

/// Simple MIME type inference from magic bytes
fn infer_mime_type(data: &[u8]) -> String {
    if data.len() < 4 {
        return "application/octet-stream".to_string();
    }

    // Check magic bytes
    match &data[0..4] {
        // PNG
        [0x89, 0x50, 0x4E, 0x47] => "image/png".to_string(),
        // JPEG
        [0xFF, 0xD8, 0xFF, _] => "image/jpeg".to_string(),
        // GIF
        [0x47, 0x49, 0x46, 0x38] => "image/gif".to_string(),
        // WebP
        _ if data.len() >= 12 && &data[8..12] == b"WEBP" => "image/webp".to_string(),
        // PDF
        [0x25, 0x50, 0x44, 0x46] => "application/pdf".to_string(),
        // ZIP
        [0x50, 0x4B, 0x03, 0x04] => "application/zip".to_string(),
        // MP4/MOV
        _ if data.len() >= 8 && (&data[4..8] == b"ftyp") => "video/mp4".to_string(),
        // WAV
        _ if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" => {
            "audio/wav".to_string()
        }
        // MP3 (ID3 or frame sync)
        [0x49, 0x44, 0x33, _] | [0xFF, 0xFB, _, _] => "audio/mpeg".to_string(),
        // Default to plain text if printable ASCII
        _ if data
            .iter()
            .take(100)
            .all(|b| b.is_ascii_graphic() || b.is_ascii_whitespace()) =>
        {
            "text/plain".to_string()
        }
        _ => "application/octet-stream".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_hot_storage_basic() {
        let dir = TempDir::new().unwrap();
        let storage = HotStorage::open(dir.path(), 1024 * 1024).unwrap();

        let id = Uuid::new_v4();
        let data = b"Hello, World!";

        // Put
        let meta = storage.put(id, data).unwrap();
        assert_eq!(meta.size, data.len() as u64);
        assert_eq!(meta.tier, StorageTier::Hot);

        // Get
        let retrieved = storage.get(id).unwrap();
        assert_eq!(retrieved.as_ref(), data);

        // Exists
        assert!(storage.exists(id));

        // Delete
        storage.delete(id).unwrap();
        assert!(!storage.exists(id));
    }

    #[test]
    fn test_hot_storage_capacity() {
        let dir = TempDir::new().unwrap();
        let storage = HotStorage::open(dir.path(), 100).unwrap();

        let id = Uuid::new_v4();
        let data = vec![0u8; 200]; // Exceeds capacity

        let result = storage.put(id, &data);
        assert!(matches!(result, Err(StorageError::Blob(_))));
    }

    #[test]
    fn test_overwrite_counts_only_the_new_size() {
        let dir = TempDir::new().unwrap();
        let storage = HotStorage::open(dir.path(), 1024).unwrap();
        let id = Uuid::new_v4();

        storage.put(id, &[1u8; 600]).unwrap();
        // Replacing 600 bytes with 700 fits a 1024-byte tier
        storage.put(id, &[2u8; 700]).unwrap();
        assert_eq!(storage.usage(), 700);
        assert_eq!(storage.get(id).unwrap().as_ref(), &[2u8; 700][..]);

        // No temp files are left behind next to the blob
        let parent = storage.blob_path(id).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
    }

    #[test]
    fn test_mime_type_inference() {
        assert_eq!(infer_mime_type(&[0x89, 0x50, 0x4E, 0x47]), "image/png");
        assert_eq!(infer_mime_type(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(infer_mime_type(b"Hello World"), "text/plain");
    }
}
