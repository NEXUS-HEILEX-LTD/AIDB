//! Key-Value Store backed by RocksDB
//!
//! Provides fast point lookups and range scans for:
//! - Memory objects by ID
//! - Scope metadata
//! - Agent registry
//! - Index pointers

use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use rocksdb::{
    ColumnFamilyDescriptor, DBWithThreadMode, IteratorMode, MultiThreaded, Options, ReadOptions,
    WriteOptions,
};

use crate::error::{StorageError, StorageResult};

/// Column family names
pub mod cf {
    pub const MEMORY: &str = "memory";
    pub const SCOPES: &str = "scopes";
    pub const AGENTS: &str = "agents";
    pub const POLICIES: &str = "policies";
    pub const AUDIT: &str = "audit";
    pub const BLOBS: &str = "blobs";
    pub const INDEXES: &str = "indexes";
    pub const METADATA: &str = "metadata";
    /// Archive storage for cold tier memories
    pub const ARCHIVE: &str = "archive";
    /// Relations between knowledge graph entities
    pub const RELATIONS: &str = "relations";
}

/// Column families created in every KV store
const KNOWN_CFS: &[&str] = &[
    cf::MEMORY,
    cf::SCOPES,
    cf::AGENTS,
    cf::POLICIES,
    cf::AUDIT,
    cf::BLOBS,
    cf::INDEXES,
    cf::METADATA,
    cf::ARCHIVE,
    cf::RELATIONS,
];

/// RocksDB-backed key-value store
pub struct KvStore {
    db: Arc<DBWithThreadMode<MultiThreaded>>,
    /// Durable writes: fsynced before returning
    write_opts: WriteOptions,
    /// Relaxed writes: survive a process crash, may be lost on power loss
    relaxed_write_opts: WriteOptions,
    read_opts: ReadOptions,
}

impl KvStore {
    /// Open or create a KV store
    pub fn open(path: impl AsRef<Path>) -> StorageResult<Self> {
        let path = path.as_ref();

        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        opts.set_max_open_files(1000);
        opts.set_write_buffer_size(64 * 1024 * 1024); // 64MB
        opts.set_max_write_buffer_number(3);
        opts.set_target_file_size_base(64 * 1024 * 1024);
        opts.set_level_compaction_dynamic_level_bytes(true);
        opts.set_compression_type(rocksdb::DBCompressionType::Lz4);

        // Known column families, plus any that already exist on disk (e.g. created by a
        // newer version): RocksDB refuses to open a database unless every existing column
        // family is listed
        let mut cf_names: Vec<String> = KNOWN_CFS.iter().map(|s| s.to_string()).collect();
        if let Ok(existing) = DBWithThreadMode::<MultiThreaded>::list_cf(&Options::default(), path)
        {
            for name in existing {
                if name != rocksdb::DEFAULT_COLUMN_FAMILY_NAME && !cf_names.contains(&name) {
                    cf_names.push(name);
                }
            }
        }

        let cfs: Vec<ColumnFamilyDescriptor> = cf_names
            .iter()
            .map(|name| {
                let mut cf_opts = Options::default();
                cf_opts.set_compression_type(rocksdb::DBCompressionType::Lz4);
                ColumnFamilyDescriptor::new(name, cf_opts)
            })
            .collect();

        let db = DBWithThreadMode::<MultiThreaded>::open_cf_descriptors(&opts, path, cfs)
            .map_err(|e| StorageError::RocksDb(e.to_string()))?;

        let mut write_opts = WriteOptions::default();
        write_opts.set_sync(true);

        Ok(Self {
            db: Arc::new(db),
            write_opts,
            relaxed_write_opts: WriteOptions::default(),
            read_opts: ReadOptions::default(),
        })
    }

    /// Open an existing store read-only
    ///
    /// A read-only open takes no lock, so it works while another process (the server) has the
    /// store open, and sees the store as of the moment it was opened. Writes fail.
    pub fn open_read_only(path: impl AsRef<Path>) -> StorageResult<Self> {
        let path = path.as_ref();
        let opts = Options::default();
        let cf_names = [
            cf::MEMORY,
            cf::SCOPES,
            cf::AGENTS,
            cf::POLICIES,
            cf::AUDIT,
            cf::BLOBS,
            cf::INDEXES,
            cf::METADATA,
            cf::ARCHIVE,
            cf::RELATIONS,
        ];
        let db =
            DBWithThreadMode::<MultiThreaded>::open_cf_for_read_only(&opts, path, cf_names, false)
                .map_err(|e| StorageError::RocksDb(e.to_string()))?;
        Ok(Self {
            db: Arc::new(db),
            write_opts: WriteOptions::default(),
            relaxed_write_opts: WriteOptions::default(),
            read_opts: ReadOptions::default(),
        })
    }

    /// Write a consistent point-in-time copy of the store to `dir`, which must not exist yet
    ///
    /// RocksDB hard-links the immutable SST files (or copies them across file systems) and
    /// copies the rest, so this is cheap and safe while the store is in use.
    pub fn checkpoint(&self, dir: impl AsRef<Path>) -> StorageResult<()> {
        let checkpoint = rocksdb::checkpoint::Checkpoint::new(&self.db)
            .map_err(|e| StorageError::RocksDb(e.to_string()))?;
        checkpoint
            .create_checkpoint(dir)
            .map_err(|e| StorageError::RocksDb(e.to_string()))
    }

    /// Sync RocksDB's own log to disk, so every write so far survives a crash
    pub fn sync_wal(&self) -> StorageResult<()> {
        self.db
            .flush_wal(true)
            .map_err(|e| StorageError::RocksDb(e.to_string()))
    }

    /// Get a value by key from a column family
    pub fn get(&self, cf_name: &str, key: &[u8]) -> StorageResult<Option<Bytes>> {
        let cf = self
            .db
            .cf_handle(cf_name)
            .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", cf_name)))?;

        self.db
            .get_cf_opt(&cf, key, &self.read_opts)
            .map(|opt| opt.map(Bytes::from))
            .map_err(|e| StorageError::RocksDb(e.to_string()))
    }

    /// Put a key-value pair into a column family
    pub fn put(&self, cf_name: &str, key: &[u8], value: &[u8]) -> StorageResult<()> {
        let cf = self
            .db
            .cf_handle(cf_name)
            .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", cf_name)))?;

        self.db
            .put_cf_opt(&cf, key, value, &self.write_opts)
            .map_err(|e| StorageError::RocksDb(e.to_string()))
    }

    /// Put a key-value pair without waiting for an fsync
    ///
    /// The write goes through RocksDB's own log, so it survives a process crash, but the most
    /// recent relaxed writes can be lost on power loss. Only for data where that is acceptable
    /// (such as access statistics).
    pub fn put_relaxed(&self, cf_name: &str, key: &[u8], value: &[u8]) -> StorageResult<()> {
        let cf = self
            .db
            .cf_handle(cf_name)
            .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", cf_name)))?;

        self.db
            .put_cf_opt(&cf, key, value, &self.relaxed_write_opts)
            .map_err(|e| StorageError::RocksDb(e.to_string()))
    }

    /// Delete a key from a column family
    pub fn delete(&self, cf_name: &str, key: &[u8]) -> StorageResult<()> {
        let cf = self
            .db
            .cf_handle(cf_name)
            .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", cf_name)))?;

        self.db
            .delete_cf_opt(&cf, key, &self.write_opts)
            .map_err(|e| StorageError::RocksDb(e.to_string()))
    }

    /// Scan keys with a prefix
    pub fn scan_prefix(&self, cf_name: &str, prefix: &[u8]) -> StorageResult<Vec<(Bytes, Bytes)>> {
        let cf = self
            .db
            .cf_handle(cf_name)
            .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", cf_name)))?;

        let iter = self
            .db
            .iterator_cf(&cf, IteratorMode::From(prefix, rocksdb::Direction::Forward));

        let mut results = Vec::new();
        for item in iter {
            let (key, value) = item.map_err(|e| StorageError::RocksDb(e.to_string()))?;
            if !key.starts_with(prefix) {
                break;
            }
            results.push((Bytes::from(key.to_vec()), Bytes::from(value.to_vec())));
        }

        Ok(results)
    }

    /// Scan a range of keys
    pub fn scan_range(
        &self,
        cf_name: &str,
        start: &[u8],
        end: &[u8],
    ) -> StorageResult<Vec<(Bytes, Bytes)>> {
        let cf = self
            .db
            .cf_handle(cf_name)
            .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", cf_name)))?;

        let iter = self
            .db
            .iterator_cf(&cf, IteratorMode::From(start, rocksdb::Direction::Forward));

        let mut results = Vec::new();
        for item in iter {
            let (key, value) = item.map_err(|e| StorageError::RocksDb(e.to_string()))?;
            if key.as_ref() >= end {
                break;
            }
            results.push((Bytes::from(key.to_vec()), Bytes::from(value.to_vec())));
        }

        Ok(results)
    }

    /// Batch write multiple key-value pairs
    pub fn batch_write(&self, operations: Vec<BatchOp>) -> StorageResult<()> {
        let mut batch = rocksdb::WriteBatch::default();

        for op in operations {
            let cf = self
                .db
                .cf_handle(&op.cf)
                .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", op.cf)))?;

            match op.op_type {
                BatchOpType::Put => {
                    batch.put_cf(&cf, &op.key, op.value.as_deref().unwrap_or(&[]));
                }
                BatchOpType::Delete => {
                    batch.delete_cf(&cf, &op.key);
                }
            }
        }

        self.db
            .write_opt(batch, &self.write_opts)
            .map_err(|e| StorageError::RocksDb(e.to_string()))
    }

    /// Get database statistics
    pub fn stats(&self) -> String {
        self.db
            .property_value("rocksdb.stats")
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// Compact the database
    pub fn compact(&self, cf_name: &str) -> StorageResult<()> {
        let cf = self
            .db
            .cf_handle(cf_name)
            .ok_or_else(|| StorageError::RocksDb(format!("Unknown CF: {}", cf_name)))?;

        self.db.compact_range_cf(&cf, None::<&[u8]>, None::<&[u8]>);
        Ok(())
    }
}

/// Batch operation type
#[derive(Debug, Clone)]
pub enum BatchOpType {
    Put,
    Delete,
}

/// Batch operation
#[derive(Debug, Clone)]
pub struct BatchOp {
    pub cf: String,
    pub op_type: BatchOpType,
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

impl BatchOp {
    pub fn put(cf: impl Into<String>, key: Vec<u8>, value: Vec<u8>) -> Self {
        Self {
            cf: cf.into(),
            op_type: BatchOpType::Put,
            key,
            value: Some(value),
        }
    }

    pub fn delete(cf: impl Into<String>, key: Vec<u8>) -> Self {
        Self {
            cf: cf.into(),
            op_type: BatchOpType::Delete,
            key,
            value: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_kv_basic_ops() {
        let dir = TempDir::new().unwrap();
        let kv = KvStore::open(dir.path()).unwrap();

        // Put
        kv.put(cf::MEMORY, b"key1", b"value1").unwrap();

        // Get
        let value = kv.get(cf::MEMORY, b"key1").unwrap();
        assert_eq!(value, Some(Bytes::from("value1")));

        // Delete
        kv.delete(cf::MEMORY, b"key1").unwrap();
        let value = kv.get(cf::MEMORY, b"key1").unwrap();
        assert_eq!(value, None);
    }

    #[test]
    fn test_kv_scan_prefix() {
        let dir = TempDir::new().unwrap();
        let kv = KvStore::open(dir.path()).unwrap();

        kv.put(cf::MEMORY, b"prefix:1", b"v1").unwrap();
        kv.put(cf::MEMORY, b"prefix:2", b"v2").unwrap();
        kv.put(cf::MEMORY, b"prefix:3", b"v3").unwrap();
        kv.put(cf::MEMORY, b"other:1", b"v4").unwrap();

        let results = kv.scan_prefix(cf::MEMORY, b"prefix:").unwrap();
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn test_kv_batch_write() {
        let dir = TempDir::new().unwrap();
        let kv = KvStore::open(dir.path()).unwrap();

        let ops = vec![
            BatchOp::put(cf::MEMORY, b"k1".to_vec(), b"v1".to_vec()),
            BatchOp::put(cf::MEMORY, b"k2".to_vec(), b"v2".to_vec()),
            BatchOp::put(cf::MEMORY, b"k3".to_vec(), b"v3".to_vec()),
        ];

        kv.batch_write(ops).unwrap();

        assert_eq!(kv.get(cf::MEMORY, b"k1").unwrap(), Some(Bytes::from("v1")));
        assert_eq!(kv.get(cf::MEMORY, b"k2").unwrap(), Some(Bytes::from("v2")));
        assert_eq!(kv.get(cf::MEMORY, b"k3").unwrap(), Some(Bytes::from("v3")));
    }

    #[test]
    fn test_archive_column_family_exists() {
        let dir = TempDir::new().unwrap();
        let kv = KvStore::open(dir.path()).unwrap();

        // Should be able to write to archive CF
        kv.put(cf::ARCHIVE, b"test_key", b"test_value").unwrap();

        let value = kv.get(cf::ARCHIVE, b"test_key").unwrap();
        assert_eq!(value, Some(Bytes::from("test_value")));
    }

    #[test]
    fn test_checkpoint_is_an_openable_copy() {
        let dir = TempDir::new().unwrap();
        let kv = KvStore::open(dir.path().join("db")).unwrap();
        kv.put(cf::MEMORY, b"k", b"v").unwrap();

        let cp_dir = dir.path().join("cp");
        kv.checkpoint(&cp_dir).unwrap();
        kv.put(cf::MEMORY, b"k2", b"after").unwrap();

        let copy = KvStore::open(&cp_dir).unwrap();
        assert_eq!(copy.get(cf::MEMORY, b"k").unwrap(), Some(Bytes::from("v")));
        assert_eq!(copy.get(cf::MEMORY, b"k2").unwrap(), None);
    }

    #[test]
    fn test_open_tolerates_unknown_column_families() {
        let dir = TempDir::new().unwrap();
        {
            let mut opts = Options::default();
            opts.create_if_missing(true);
            opts.create_missing_column_families(true);
            let _db = DBWithThreadMode::<MultiThreaded>::open_cf(
                &opts,
                dir.path(),
                vec!["memory", "some_future_cf"],
            )
            .unwrap();
        }
        let kv = KvStore::open(dir.path()).unwrap();
        kv.put(cf::MEMORY, b"k", b"v").unwrap();
    }

    #[test]
    fn test_relaxed_put_is_readable() {
        let dir = TempDir::new().unwrap();
        let kv = KvStore::open(dir.path()).unwrap();
        kv.put_relaxed(cf::MEMORY, b"k", b"v").unwrap();
        assert_eq!(kv.get(cf::MEMORY, b"k").unwrap(), Some(Bytes::from("v")));
    }

    #[test]
    fn test_relations_column_family_exists() {
        let dir = TempDir::new().unwrap();
        let kv = KvStore::open(dir.path()).unwrap();

        // Should be able to write to relations CF
        kv.put(cf::RELATIONS, b"test_key", b"test_value").unwrap();

        let value = kv.get(cf::RELATIONS, b"test_key").unwrap();
        assert_eq!(value, Some(Bytes::from("test_value")));
    }
}
