//! Backup and Restore functionality for AIDB
//!
//! Provides:
//! - Full database backup to archive file, taken through RocksDB checkpoints
//! - Restore from backup archive
//! - Point-in-time recovery: a backup plus the WAL written after it
//! - Backup verification
//!
//! A backup opens every RocksDB store in the data directory (the `kv` store, and any other
//! directory holding one), so the server or MCP server using it must be stopped first:
//! RocksDB lets only one process open a store. Each store is copied through a RocksDB
//! checkpoint, a consistent snapshot, and the WAL segments are copied as they are.
//!
//! # Safety properties
//!
//! - **Untrusted archives.** Every path in an archive must be a plain relative path (no `..`,
//!   no absolute paths); every length is checked against the bytes actually remaining before
//!   anything is allocated, so a crafted archive fails with an error instead of a panic.
//! - **Atomic writes.** An archive is written to a temporary file, fsynced, then renamed into
//!   place, so a crash never leaves a truncated archive under the final name.
//! - **Restores never delete data.** An archive is extracted and verified into a staging
//!   directory next to the data directory, and only then swapped in. The previous contents
//!   are moved aside to `<data_dir>.pre-restore-<timestamp>`, never overwritten or deleted.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::error::{StorageError, StorageResult};
use crate::kv::KvStore;
use crate::wal::{max_sequence_in_dir, sync_dir, WalConfig, WalReader, WalWriter};

/// Archive magic header (format version 1)
const BACKUP_MAGIC: &[u8; 15] = b"AIDB_BACKUP_V1\n";
/// Archive format version written into the metadata
const BACKUP_FORMAT_VERSION: u32 = 1;
/// Upper bound for the JSON metadata block
const MAX_METADATA_LEN: u64 = 1 << 20;
/// Upper bound for a single relative path
const MAX_PATH_LEN: u64 = 4096;
/// Copy buffer size
const COPY_CHUNK: usize = 64 * 1024;

/// Backup metadata stored in the archive
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupMetadata {
    /// Version of backup format
    pub version: u32,
    /// Timestamp when backup was created
    pub created_at: DateTime<Utc>,
    /// Source data directory
    pub source_dir: String,
    /// Total files in backup
    pub file_count: usize,
    /// Total size in bytes
    pub total_size: u64,
    /// Next WAL sequence at the time of the backup: the backup holds every entry before it,
    /// so point-in-time recovery replays entries from this sequence on
    pub wal_sequence: u64,
}

/// Outcome of a restore
#[derive(Debug, Clone)]
pub struct RestoreReport {
    /// Metadata of the restored backup
    pub metadata: BackupMetadata,
    /// Where the previous contents of the data directory were moved, if there were any
    pub previous_data_dir: Option<PathBuf>,
}

/// Result of Point-in-Time Recovery
#[derive(Debug, Clone)]
pub struct PitrResult {
    /// Metadata from the base backup that was restored
    pub backup_metadata: BackupMetadata,
    /// Target timestamp that was recovered to (unix milliseconds)
    pub target_timestamp: u64,
    /// Number of WAL entries added to the restored WAL; they are applied when the store opens
    pub entries_replayed: u64,
    /// Where the previous contents of the data directory were moved, if there were any
    pub previous_data_dir: Option<PathBuf>,
}

/// WAL recovery information for PITR planning
#[derive(Debug, Clone)]
pub struct WalRecoveryInfo {
    /// Total number of WAL entries
    pub entry_count: u64,
    /// Earliest timestamp in WAL (unix milliseconds)
    pub min_timestamp: Option<u64>,
    /// Latest timestamp in WAL (unix milliseconds)
    pub max_timestamp: Option<u64>,
    /// Minimum sequence number
    pub min_sequence: Option<u64>,
    /// Maximum sequence number
    pub max_sequence: Option<u64>,
}

/// A file to put in the archive: where to read it, and its path inside the archive
struct ArchiveFile {
    source: PathBuf,
    /// Relative path inside the archive ('/' separated)
    archive_path: String,
    size: u64,
}

/// Whether a directory holds a RocksDB store
fn is_rocksdb_dir(dir: &Path) -> bool {
    dir.join("CURRENT").is_file()
}

/// Open a RocksDB store, explaining a lock held by another process
fn open_store(dir: &Path) -> StorageResult<KvStore> {
    KvStore::open(dir).map_err(|e| {
        let message = e.to_string();
        if message.contains("lock") || message.contains("LOCK") {
            StorageError::Io(std::io::Error::other(format!(
                "The store at {} is in use by another process. Stop the server or aidb-mcp \
                 using it first: RocksDB lets only one process open a store ({})",
                dir.display(),
                message
            )))
        } else {
            e
        }
    })
}

/// The WAL directory a `--wal-source` names: a data directory's `wal` subdirectory, or the
/// directory itself when it holds the segments
pub fn resolve_wal_dir(wal_source: &Path) -> PathBuf {
    let nested = wal_source.join("wal");
    if nested.is_dir() {
        nested
    } else {
        wal_source.to_path_buf()
    }
}

/// Join a relative archive path and a file name with '/'
fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", rel, name)
    }
}

/// Every RocksDB store at or below `dir` (symbolic links are not followed)
fn find_stores(dir: &Path, stores: &mut Vec<PathBuf>) -> StorageResult<()> {
    if is_rocksdb_dir(dir) {
        stores.push(dir.to_path_buf());
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            find_stores(&entry.path(), stores)?;
        }
    }
    Ok(())
}

/// Collect the regular files below `dir` as archive entries under `rel`.
///
/// Symbolic links (which could point outside the data directory, or loop) and names that are
/// not UTF-8 (which could not be restored faithfully) are skipped with a warning. RocksDB's
/// `LOCK` file says which process has a store open; it is never copied.
fn collect_files(dir: &Path, rel: &str, files: &mut Vec<ArchiveFile>) -> StorageResult<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(name) => {
                warn!("Skipping non-UTF-8 path {:?} in backup", name);
                continue;
            }
        };
        let child_rel = join_rel(rel, &name);
        let file_type = entry.file_type()?;

        if file_type.is_symlink() {
            warn!("Skipping symbolic link {:?} in backup", entry.path());
        } else if file_type.is_dir() {
            collect_files(&entry.path(), &child_rel, files)?;
        } else if file_type.is_file() {
            if name == "LOCK" {
                continue;
            }
            files.push(ArchiveFile {
                source: entry.path(),
                archive_path: child_rel,
                size: entry.metadata()?.len(),
            });
        }
    }
    Ok(())
}

/// Backup manager for creating and restoring backups
pub struct BackupManager {
    /// Data directory to backup/restore
    data_dir: PathBuf,
}

impl BackupManager {
    /// Create a new backup manager for the given data directory
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            data_dir: data_dir.as_ref().to_path_buf(),
        }
    }

    /// Create a full backup of the database
    ///
    /// Each RocksDB store in the data directory is copied through a checkpoint; fails if a
    /// running process holds one of them. The archive is written atomically and may not be
    /// placed inside the data directory.
    pub fn create_backup(&self, backup_path: impl AsRef<Path>) -> StorageResult<BackupMetadata> {
        let backup_path = backup_path.as_ref();

        // Ensure data directory exists
        if !self.data_dir.is_dir() {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("Data directory does not exist: {:?}", self.data_dir),
            )));
        }
        self.ensure_outside_data_dir(backup_path)?;

        // Snapshot every RocksDB store through a checkpoint, next to the data directory so
        // the SST files can be hard-linked
        let staging = match self.data_dir.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => tempfile::Builder::new()
                .prefix(".aidb-backup-")
                .tempdir_in(parent)
                .or_else(|_| tempfile::tempdir())?,
            _ => tempfile::tempdir()?,
        };

        let mut stores = Vec::new();
        find_stores(&self.data_dir, &mut stores)?;

        let mut files = Vec::new();
        for (index, store) in stores.iter().enumerate() {
            let rel = store
                .strip_prefix(&self.data_dir)
                .ok()
                .and_then(|p| p.to_str())
                .map(|p| p.replace(std::path::MAIN_SEPARATOR, "/"))
                .unwrap_or_default();
            let snapshot = staging.path().join(format!("store-{}", index));
            open_store(store)?.checkpoint(&snapshot)?;
            collect_files(&snapshot, &rel, &mut files)?;
        }

        // Everything else (the WAL, blobs) as it is
        let mut plain = Vec::new();
        if !is_rocksdb_dir(&self.data_dir) {
            collect_files(&self.data_dir, "", &mut plain)?;
        }
        files.extend(
            plain
                .into_iter()
                .filter(|f| !stores.iter().any(|store| f.source.starts_with(store))),
        );
        files.sort_by(|a, b| a.archive_path.cmp(&b.archive_path));

        let metadata = BackupMetadata {
            version: BACKUP_FORMAT_VERSION,
            created_at: Utc::now(),
            source_dir: self.data_dir.to_string_lossy().to_string(),
            file_count: files.len(),
            total_size: files.iter().map(|f| f.size).sum(),
            wal_sequence: self.next_wal_sequence()?,
        };

        write_archive(backup_path, &metadata, &files)?;
        info!(
            "Backup written to {:?}: {} files, {} bytes",
            backup_path, metadata.file_count, metadata.total_size
        );
        Ok(metadata)
    }

    /// Restore database from a backup file
    ///
    /// The data directory must be empty or missing; with `force`, its previous contents are
    /// moved aside to `<data_dir>.pre-restore-<timestamp>` (unless a running process still
    /// holds one of its stores). See [`Self::restore_backup_report`] for where they went.
    pub fn restore_backup(
        &self,
        backup_path: impl AsRef<Path>,
        force: bool,
    ) -> StorageResult<BackupMetadata> {
        Ok(self.restore_backup_report(backup_path, force)?.metadata)
    }

    /// Like [`Self::restore_backup`], and reports where the previous data was moved
    pub fn restore_backup_report(
        &self,
        backup_path: impl AsRef<Path>,
        force: bool,
    ) -> StorageResult<RestoreReport> {
        let backup_path = backup_path.as_ref();

        if !backup_path.exists() {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("Backup file does not exist: {:?}", backup_path),
            )));
        }

        self.check_target(force)?;

        // Extract and verify everything before the data directory is touched
        let staging = self.new_sibling_dir("restore")?;
        let metadata = match read_archive(backup_path, Some(&staging)) {
            Ok(metadata) => metadata,
            Err(e) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(e);
            }
        };

        let previous_data_dir = self.swap_in(&staging)?;
        Ok(RestoreReport {
            metadata,
            previous_data_dir,
        })
    }

    /// Verify a backup file is valid without restoring
    pub fn verify_backup(&self, backup_path: impl AsRef<Path>) -> StorageResult<BackupMetadata> {
        let backup_path = backup_path.as_ref();

        if !backup_path.exists() {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("Backup file does not exist: {:?}", backup_path),
            )));
        }

        // Read metadata and verify checksums without extracting
        read_archive(backup_path, None)
    }

    /// Point-in-Time Recovery: restore a backup, then the WAL written after it up to a time
    ///
    /// `wal_source` is a data directory (its `wal` subdirectory is used) or a WAL directory;
    /// it may be this data directory, as it is read before anything is replaced. The WAL
    /// entries written after the backup and before `target_timestamp` (Unix milliseconds)
    /// are added to the restored WAL, and the memory store applies them when it opens.
    /// `force` moves a non-empty data directory aside, as for [`Self::restore_backup`].
    pub fn restore_pitr(
        &self,
        backup_path: impl AsRef<Path>,
        wal_source: impl AsRef<Path>,
        target_timestamp: u64,
        force: bool,
    ) -> StorageResult<PitrResult> {
        let backup_path = backup_path.as_ref();
        let backup_metadata = self.verify_backup(backup_path)?;

        let backup_time = backup_metadata.created_at.timestamp_millis().max(0) as u64;
        if target_timestamp < backup_time {
            return Err(StorageError::Wal(format!(
                "The target time is before the backup was taken ({}); use an older backup",
                backup_metadata.created_at.to_rfc3339()
            )));
        }

        let wal_dir = resolve_wal_dir(wal_source.as_ref());
        if !wal_dir.is_dir() {
            return Err(StorageError::Wal(format!(
                "WAL directory {} does not exist",
                wal_dir.display()
            )));
        }

        self.check_target(force)?;

        // The WAL must reach back to the backup, or the changes in between are lost
        let first_sequence = WalReader::open(&wal_dir)?
            .next()
            .transpose()?
            .map(|entry| entry.header.sequence);
        if first_sequence.is_some_and(|first| first > backup_metadata.wal_sequence) {
            return Err(StorageError::Wal(format!(
                "The WAL starts at sequence {}, after the backup's {}: entries in between were \
                 truncated, so it cannot be replayed onto this backup",
                first_sequence.unwrap_or_default(),
                backup_metadata.wal_sequence
            )));
        }

        // Restore the base backup into a staging directory, then add the later entries to
        // its WAL as they were. The data directory is only replaced once all of that worked.
        let staging = self.new_sibling_dir("pitr")?;
        let staged = (|| -> StorageResult<u64> {
            read_archive(backup_path, Some(&staging))?;
            let writer = WalWriter::open(WalConfig::new(staging.join("wal")))?;
            let mut entries_replayed = 0u64;
            for entry in WalReader::open(&wal_dir)?.until_timestamp(target_timestamp) {
                let entry = entry?;
                if entry.header.sequence < writer.current_sequence() {
                    continue; // Already in the backup
                }
                writer.append_entry(&entry)?;
                entries_replayed += 1;
            }
            writer.sync()?;
            Ok(entries_replayed)
        })();
        let entries_replayed = match staged {
            Ok(count) => count,
            Err(e) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(e);
            }
        };

        let previous_data_dir = self.swap_in(&staging)?;

        Ok(PitrResult {
            backup_metadata,
            target_timestamp,
            entries_replayed,
            previous_data_dir,
        })
    }

    /// Get WAL statistics for a directory
    pub fn get_wal_stats(&self, wal_dir: impl AsRef<Path>) -> StorageResult<WalRecoveryInfo> {
        let wal_dir = wal_dir.as_ref();
        let mut info = WalRecoveryInfo {
            entry_count: 0,
            min_timestamp: None,
            max_timestamp: None,
            min_sequence: None,
            max_sequence: None,
        };

        if !wal_dir.exists() {
            return Ok(info);
        }

        for result in WalReader::open(wal_dir)? {
            let entry = result?;
            let ts = entry.header.timestamp;
            let seq = entry.header.sequence;

            info.entry_count += 1;
            info.min_timestamp = Some(info.min_timestamp.map_or(ts, |m: u64| m.min(ts)));
            info.max_timestamp = Some(info.max_timestamp.map_or(ts, |m: u64| m.max(ts)));
            info.min_sequence = Some(info.min_sequence.map_or(seq, |m: u64| m.min(seq)));
            info.max_sequence = Some(info.max_sequence.map_or(seq, |m: u64| m.max(seq)));
        }

        Ok(info)
    }

    // ---------------------------------------------------------------------
    // Helpers
    // ---------------------------------------------------------------------

    /// The next WAL sequence number in the data directory: one past its last readable entry
    fn next_wal_sequence(&self) -> StorageResult<u64> {
        Ok(max_sequence_in_dir(self.data_dir.join("wal"))?.map_or(0, |max| max + 1))
    }

    /// Check a restore may replace the data directory: it must be missing or empty, or
    /// `force` must be given and no running process may hold one of its stores
    fn check_target(&self, force: bool) -> StorageResult<()> {
        if !self.data_dir.exists() || fs::read_dir(&self.data_dir)?.next().is_none() {
            return Ok(());
        }
        if !force {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "Data directory {} is not empty; use --force to replace its contents \
                     (they are moved aside, not deleted)",
                    self.data_dir.display()
                ),
            )));
        }
        let mut stores = Vec::new();
        find_stores(&self.data_dir, &mut stores)?;
        for store in stores {
            // Opening it takes its lock, so this fails while a server uses it
            drop(open_store(&store)?);
        }
        Ok(())
    }

    /// Parent directory of the data directory (never empty)
    fn data_parent(&self) -> PathBuf {
        match self.data_dir.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        }
    }

    fn data_dir_name(&self) -> StorageResult<String> {
        self.data_dir
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .ok_or_else(|| {
                StorageError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Data directory {:?} has no name", self.data_dir),
                ))
            })
    }

    /// Create a fresh, empty directory next to the data directory
    fn new_sibling_dir(&self, purpose: &str) -> StorageResult<PathBuf> {
        let parent = self.data_parent();
        fs::create_dir_all(&parent)?;
        let dir = parent.join(format!(
            ".{}.{}-{}",
            self.data_dir_name()?,
            purpose,
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&dir)?;
        Ok(dir)
    }

    /// Replace the data directory with `staging`.
    ///
    /// A non-empty data directory is renamed to `<name>.pre-restore-<timestamp>` and that
    /// path returned; an empty one is removed. If the swap fails, the original data is put
    /// back.
    fn swap_in(&self, staging: &Path) -> StorageResult<Option<PathBuf>> {
        let parent = self.data_parent();
        let mut previous = None;

        if self.data_dir.exists() {
            if fs::read_dir(&self.data_dir)?.next().is_none() {
                fs::remove_dir(&self.data_dir)?;
            } else {
                let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
                let name = self.data_dir_name()?;
                let mut moved = parent.join(format!("{}.pre-restore-{}", name, stamp));
                if moved.exists() {
                    moved = parent.join(format!(
                        "{}.pre-restore-{}-{}",
                        name,
                        stamp,
                        uuid::Uuid::new_v4().simple()
                    ));
                }
                fs::rename(&self.data_dir, &moved)?;
                warn!(
                    "Moved the previous contents of {:?} to {:?}",
                    self.data_dir, moved
                );
                previous = Some(moved);
            }
        }

        if let Err(e) = fs::rename(staging, &self.data_dir) {
            // Put the original data back if it was moved
            if let Some(ref prev) = previous {
                if let Err(e2) = fs::rename(prev, &self.data_dir) {
                    warn!(
                        "Could not move {:?} back to {:?}: {}",
                        prev, self.data_dir, e2
                    );
                }
            }
            let _ = fs::remove_dir_all(staging);
            return Err(e.into());
        }

        sync_dir(&parent)?;
        Ok(previous)
    }

    /// Refuse to write a backup file inside the data directory: later backups would include
    /// it, and a restore would bring it back as data
    fn ensure_outside_data_dir(&self, backup_path: &Path) -> StorageResult<()> {
        let data = fs::canonicalize(&self.data_dir)?;
        let parent = match backup_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        // The parent may not exist yet; canonicalize the closest existing ancestor
        let mut probe = parent;
        let mut suffix = Vec::new();
        while !probe.exists() {
            match (probe.file_name(), probe.parent()) {
                (Some(name), Some(up)) => {
                    suffix.push(name.to_os_string());
                    probe = if up.as_os_str().is_empty() {
                        PathBuf::from(".")
                    } else {
                        up.to_path_buf()
                    };
                }
                _ => break,
            }
        }
        let mut resolved = fs::canonicalize(&probe)?;
        for part in suffix.into_iter().rev() {
            resolved.push(part);
        }

        if resolved.starts_with(&data) {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Backup path {:?} is inside the data directory {:?}",
                    backup_path, self.data_dir
                ),
            )));
        }
        Ok(())
    }
}

/// Validate a relative path read from an untrusted archive
fn validate_rel_path(raw: &str) -> StorageResult<PathBuf> {
    let corrupt = |reason: String| StorageError::Corruption { reason };
    if raw.is_empty() {
        return Err(corrupt("Empty path in backup archive".to_string()));
    }
    if raw.contains('\0') {
        return Err(corrupt(format!("NUL byte in archive path {:?}", raw)));
    }
    let path = Path::new(raw);
    if !path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(corrupt(format!(
            "Backup holds a path outside the data directory: {:?} (only plain relative paths \
             are allowed)",
            raw
        )));
    }
    Ok(path.to_path_buf())
}

/// Write an archive to `path` atomically (temp file, fsync, rename)
fn write_archive(
    path: &Path,
    metadata: &BackupMetadata,
    files: &[ArchiveFile],
) -> StorageResult<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    fs::create_dir_all(&parent)?;

    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "backup".to_string());
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        file_name,
        uuid::Uuid::new_v4().simple()
    ));

    let result = (|| -> StorageResult<()> {
        let mut writer = BufWriter::new(File::create(&tmp)?);
        writer.write_all(BACKUP_MAGIC)?;

        let metadata_json =
            serde_json::to_vec(metadata).map_err(|e| StorageError::Serialization(e.to_string()))?;
        writer.write_all(&(metadata_json.len() as u32).to_le_bytes())?;
        writer.write_all(&metadata_json)?;
        writer.write_all(&(files.len() as u32).to_le_bytes())?;

        let mut buf = vec![0u8; COPY_CHUNK];
        for f in files {
            let path_bytes = f.archive_path.as_bytes();
            writer.write_all(&(path_bytes.len() as u32).to_le_bytes())?;
            writer.write_all(path_bytes)?;

            // Stream the content: files are never held in memory whole
            let mut src = File::open(&f.source)?;
            let len = src.metadata()?.len();
            writer.write_all(&len.to_le_bytes())?;

            let mut hasher = crc32fast::Hasher::new();
            let mut remaining = len;
            while remaining > 0 {
                let want = remaining.min(buf.len() as u64) as usize;
                src.read_exact(&mut buf[..want])?;
                hasher.update(&buf[..want]);
                writer.write_all(&buf[..want])?;
                remaining -= want as u64;
            }
            writer.write_all(&hasher.finalize().to_le_bytes())?;
        }

        let file = writer
            .into_inner()
            .map_err(|e| StorageError::Io(e.into_error()))?;
        file.sync_all()?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            fs::rename(&tmp, path)?;
            sync_dir(&parent)?;
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Reader that tracks how many bytes remain in the archive
struct BoundedReader {
    inner: BufReader<File>,
    remaining: u64,
}

impl BoundedReader {
    fn read_exact(&mut self, buf: &mut [u8]) -> StorageResult<()> {
        if buf.len() as u64 > self.remaining {
            return Err(StorageError::Corruption {
                reason: "Backup archive is truncated".to_string(),
            });
        }
        self.inner.read_exact(buf)?;
        self.remaining -= buf.len() as u64;
        Ok(())
    }

    fn read_u32(&mut self) -> StorageResult<u32> {
        let mut b = [0u8; 4];
        self.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> StorageResult<u64> {
        let mut b = [0u8; 8];
        self.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    /// Read a length-prefixed blob, enforcing `max` and the remaining bytes
    fn read_len_prefixed(&mut self, len: u64, max: u64, what: &str) -> StorageResult<Vec<u8>> {
        if len > max || len > self.remaining {
            return Err(StorageError::Corruption {
                reason: format!("Implausible {} length {} in backup archive", what, len),
            });
        }
        let mut v = vec![0u8; len as usize];
        self.read_exact(&mut v)?;
        Ok(v)
    }
}

/// Parse (and, if `dest` is given, extract) an archive, verifying every checksum and path.
/// Nothing is written outside `dest`.
fn read_archive(path: &Path, dest: Option<&Path>) -> StorageResult<BackupMetadata> {
    let file = File::open(path)?;
    let total = file.metadata()?.len();
    let mut reader = BoundedReader {
        inner: BufReader::new(file),
        remaining: total,
    };

    let invalid_magic = || StorageError::Corruption {
        reason: "Invalid backup magic header".to_string(),
    };
    let mut magic = [0u8; 15];
    reader.read_exact(&mut magic).map_err(|_| invalid_magic())?;
    if &magic != BACKUP_MAGIC {
        return Err(invalid_magic());
    }

    let metadata_len = reader.read_u32()? as u64;
    let metadata_buf = reader.read_len_prefixed(metadata_len, MAX_METADATA_LEN, "metadata")?;
    let metadata: BackupMetadata = serde_json::from_slice(&metadata_buf)
        .map_err(|e| StorageError::Serialization(e.to_string()))?;
    if metadata.version != BACKUP_FORMAT_VERSION {
        return Err(StorageError::Corruption {
            reason: format!("Unsupported backup format version {}", metadata.version),
        });
    }

    let file_count = reader.read_u32()?;
    if file_count as usize != metadata.file_count {
        return Err(StorageError::Corruption {
            reason: format!(
                "Backup holds {} files but its metadata says {}",
                file_count, metadata.file_count
            ),
        });
    }

    let mut buf = vec![0u8; COPY_CHUNK];
    for _ in 0..file_count {
        let path_len = reader.read_u32()? as u64;
        let path_bytes = reader.read_len_prefixed(path_len, MAX_PATH_LEN, "path")?;
        let rel = String::from_utf8(path_bytes).map_err(|_| StorageError::Corruption {
            reason: "Non-UTF-8 path in backup archive".to_string(),
        })?;
        let rel_path = validate_rel_path(&rel)?;

        // The content and its 4-byte checksum must fit in what is left
        let content_len = reader.read_u64()?;
        if content_len > reader.remaining.saturating_sub(4) {
            return Err(StorageError::Corruption {
                reason: format!(
                    "File {:?} claims {} bytes but the archive is shorter",
                    rel, content_len
                ),
            });
        }

        let mut out = match dest {
            Some(dest) => {
                let target = dest.join(&rel_path);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                // create_new: a duplicate entry is corruption, not an overwrite
                Some(
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&target)
                        .map_err(|e| {
                            if e.kind() == std::io::ErrorKind::AlreadyExists {
                                StorageError::Corruption {
                                    reason: format!("Duplicate path {:?} in backup archive", rel),
                                }
                            } else {
                                StorageError::Io(e)
                            }
                        })?,
                )
            }
            None => None,
        };

        let mut hasher = crc32fast::Hasher::new();
        let mut remaining = content_len;
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            reader.read_exact(&mut buf[..want])?;
            hasher.update(&buf[..want]);
            if let Some(ref mut f) = out {
                f.write_all(&buf[..want])?;
            }
            remaining -= want as u64;
        }

        let stored = reader.read_u32()?;
        let computed = hasher.finalize();
        if stored != computed {
            return Err(StorageError::ChecksumMismatch {
                expected: format!("{:x}", stored),
                actual: format!("{:x}", computed),
            });
        }

        if let Some(f) = out {
            f.sync_all()?;
        }
    }

    if reader.remaining != 0 {
        return Err(StorageError::Corruption {
            reason: format!(
                "{} unexpected trailing bytes in backup archive",
                reader.remaining
            ),
        });
    }

    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::cf;
    use crate::wal::EntryType;
    use bytes::Bytes;
    use tempfile::TempDir;

    fn write_raw_archive(path: &Path, entries: &[(&str, &[u8])]) {
        let metadata = BackupMetadata {
            version: 1,
            created_at: Utc::now(),
            source_dir: "x".into(),
            file_count: entries.len(),
            total_size: 0,
            wal_sequence: 0,
        };
        let mut out = Vec::new();
        out.extend_from_slice(BACKUP_MAGIC);
        let json = serde_json::to_vec(&metadata).unwrap();
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(&json);
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (p, content) in entries {
            out.extend_from_slice(&(p.len() as u32).to_le_bytes());
            out.extend_from_slice(p.as_bytes());
            out.extend_from_slice(&(content.len() as u64).to_le_bytes());
            out.extend_from_slice(content);
            out.extend_from_slice(&crc32fast::hash(content).to_le_bytes());
        }
        fs::write(path, out).unwrap();
    }

    #[test]
    fn test_backup_creates_valid_file() {
        // Setup: Create a data directory with some test files
        let data_dir = TempDir::new().unwrap();
        let backup_dir = TempDir::new().unwrap();

        // Create some test data
        let test_file = data_dir.path().join("test.txt");
        fs::write(&test_file, b"test data").unwrap();

        let sub_dir = data_dir.path().join("subdir");
        fs::create_dir(&sub_dir).unwrap();
        fs::write(sub_dir.join("nested.txt"), b"nested data").unwrap();

        // Test: Create backup
        let manager = BackupManager::new(data_dir.path());
        let backup_path = backup_dir.path().join("backup.aidb");
        let metadata = manager.create_backup(&backup_path).unwrap();

        // Verify
        assert_eq!(metadata.version, 1);
        assert_eq!(metadata.file_count, 2);
        assert!(backup_path.exists());
    }

    #[test]
    fn test_backup_and_restore_roundtrip() {
        // Setup: Create original data
        let original_dir = TempDir::new().unwrap();
        let backup_dir = TempDir::new().unwrap();
        let restore_dir = TempDir::new().unwrap();

        // Create test files
        fs::write(original_dir.path().join("file1.txt"), b"content 1").unwrap();
        fs::write(original_dir.path().join("file2.txt"), b"content 2").unwrap();

        // Create backup
        let manager = BackupManager::new(original_dir.path());
        let backup_path = backup_dir.path().join("backup.aidb");
        manager.create_backup(&backup_path).unwrap();

        // Restore to new location
        let restore_manager = BackupManager::new(restore_dir.path());
        let metadata = restore_manager.restore_backup(&backup_path, false).unwrap();

        // Verify restored files match original
        assert_eq!(metadata.file_count, 2);

        let restored1 = fs::read(restore_dir.path().join("file1.txt")).unwrap();
        let restored2 = fs::read(restore_dir.path().join("file2.txt")).unwrap();

        assert_eq!(restored1, b"content 1");
        assert_eq!(restored2, b"content 2");
    }

    #[test]
    fn test_backup_verify() {
        // Setup
        let data_dir = TempDir::new().unwrap();
        let backup_dir = TempDir::new().unwrap();

        fs::write(data_dir.path().join("test.txt"), b"test data").unwrap();

        // Create backup
        let manager = BackupManager::new(data_dir.path());
        let backup_path = backup_dir.path().join("backup.aidb");
        manager.create_backup(&backup_path).unwrap();

        // Verify backup
        let metadata = manager.verify_backup(&backup_path).unwrap();
        assert_eq!(metadata.file_count, 1);
    }

    #[test]
    fn test_backup_detects_corruption() {
        // Setup
        let data_dir = TempDir::new().unwrap();
        let backup_dir = TempDir::new().unwrap();

        fs::write(data_dir.path().join("test.txt"), b"test data").unwrap();

        // Create backup
        let manager = BackupManager::new(data_dir.path());
        let backup_path = backup_dir.path().join("backup.aidb");
        manager.create_backup(&backup_path).unwrap();

        // Corrupt the backup
        let mut content = fs::read(&backup_path).unwrap();
        if let Some(last) = content.last_mut() {
            *last ^= 0xFF;
        }
        fs::write(&backup_path, content).unwrap();

        // Verify should fail
        let result = manager.verify_backup(&backup_path);
        assert!(result.is_err());
    }

    #[test]
    fn test_backup_missing_source() {
        let manager = BackupManager::new("/nonexistent/path");
        let result = manager.create_backup("/tmp/backup.aidb");
        assert!(result.is_err());
    }

    #[test]
    fn test_restore_missing_backup() {
        let restore_dir = TempDir::new().unwrap();
        let manager = BackupManager::new(restore_dir.path());
        let result = manager.restore_backup("/nonexistent/backup.aidb", false);
        assert!(result.is_err());
    }

    #[test]
    fn test_restore_rejects_path_traversal() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("pwned.txt");
        let data_dir = tmp.path().join("nested").join("data");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("keep.txt"), b"original").unwrap();

        for evil in [
            "../../pwned.txt",
            outside.to_str().unwrap(),
            "a/../../../pwned.txt",
            "./a",
        ] {
            let archive = tmp.path().join("evil.aidb");
            write_raw_archive(&archive, &[("ok.txt", b"fine"), (evil, b"evil")]);

            let result = BackupManager::new(&data_dir).restore_backup(&archive, true);
            assert!(result.is_err(), "path {:?} must be rejected", evil);
            assert!(
                !outside.exists(),
                "nothing may be written outside the data dir"
            );
            // The data directory is untouched on failure
            assert_eq!(fs::read(data_dir.join("keep.txt")).unwrap(), b"original");
            assert!(!data_dir.join("ok.txt").exists());
        }
        // No staging directories are left behind
        let leftovers: Vec<_> = fs::read_dir(tmp.path().join("nested"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("data")]);
    }

    #[test]
    fn test_restore_rejects_duplicate_paths() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("dup.aidb");
        write_raw_archive(&archive, &[("a.txt", b"one"), ("a.txt", b"two")]);
        let result = BackupManager::new(tmp.path().join("data")).restore_backup(&archive, false);
        assert!(matches!(result, Err(StorageError::Corruption { .. })));
        assert!(!tmp.path().join("data").exists());
    }

    #[test]
    fn test_crafted_lengths_are_errors_not_panics() {
        let tmp = TempDir::new().unwrap();

        // Metadata length far beyond the file
        let archive = tmp.path().join("big-meta.aidb");
        let mut out = Vec::new();
        out.extend_from_slice(BACKUP_MAGIC);
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&archive, out).unwrap();
        let result = BackupManager::new(tmp.path().join("data")).verify_backup(&archive);
        assert!(matches!(result, Err(StorageError::Corruption { .. })));

        // A file claiming u64::MAX bytes
        let archive = tmp.path().join("big-file.aidb");
        let mut bytes = Vec::new();
        write_raw_archive(&archive, &[("a", b"")]);
        bytes.extend_from_slice(&fs::read(&archive).unwrap());
        let len_at = bytes.len() - 4 - 8; // content length sits before the checksum
        bytes[len_at..len_at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(&archive, bytes).unwrap();
        let result = BackupManager::new(tmp.path().join("data")).verify_backup(&archive);
        assert!(matches!(result, Err(StorageError::Corruption { .. })));
    }

    #[test]
    fn test_restore_force_keeps_previous_data() {
        let tmp = TempDir::new().unwrap();
        let source = tmp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.txt"), b"from backup").unwrap();
        let backup = tmp.path().join("b.aidb");
        BackupManager::new(&source).create_backup(&backup).unwrap();

        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("newer.txt"), b"would be lost").unwrap();

        // Without --force a non-empty directory is refused and left alone
        let err = BackupManager::new(&target)
            .restore_backup(&backup, false)
            .unwrap_err();
        assert!(err.to_string().contains("not empty"), "{}", err);
        assert!(target.join("newer.txt").exists());

        let report = BackupManager::new(&target)
            .restore_backup_report(&backup, true)
            .unwrap();
        assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"from backup");
        assert!(
            !target.join("newer.txt").exists(),
            "no mixing of old and restored files"
        );
        let prev = report.previous_data_dir.expect("old data must be kept");
        assert!(prev
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("target.pre-restore-"));
        assert_eq!(fs::read(prev.join("newer.txt")).unwrap(), b"would be lost");
    }

    #[test]
    fn test_backup_refuses_output_inside_data_dir() {
        let data = TempDir::new().unwrap();
        fs::write(data.path().join("x"), b"x").unwrap();
        let result =
            BackupManager::new(data.path()).create_backup(data.path().join("sub/backup.aidb"));
        assert!(result.is_err());
        assert!(!data.path().join("sub/backup.aidb").exists());
    }

    #[test]
    fn test_archive_is_written_atomically() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("f"), b"x").unwrap();
        let out = tmp.path().join("out");
        BackupManager::new(&data)
            .create_backup(out.join("b.aidb"))
            .unwrap();
        // Only the final archive: no temporary file is left next to it
        let names: Vec<_> = fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("b.aidb")]);
    }

    #[cfg(unix)]
    #[test]
    fn test_backup_skips_symbolic_links() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("real.txt"), b"x").unwrap();
        fs::write(tmp.path().join("secret.txt"), b"outside").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("secret.txt"), data.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&data, data.join("loop")).unwrap();

        let meta = BackupManager::new(&data)
            .create_backup(tmp.path().join("b.aidb"))
            .unwrap();
        assert_eq!(meta.file_count, 1);
    }

    #[test]
    fn test_backup_of_rocksdb_uses_consistent_checkpoint() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        {
            let kv = KvStore::open(data.join("kv")).unwrap();
            kv.put(cf::MEMORY, b"k", b"v").unwrap();
        }
        let backup = tmp.path().join("b.aidb");
        BackupManager::new(&data).create_backup(&backup).unwrap();

        let restored = tmp.path().join("restored");
        BackupManager::new(&restored)
            .restore_backup(&backup, false)
            .unwrap();
        let kv = KvStore::open(restored.join("kv")).unwrap();
        assert_eq!(kv.get(cf::MEMORY, b"k").unwrap(), Some(Bytes::from("v")));
    }

    #[test]
    fn test_pitr_from_same_data_dir_keeps_previous_data() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        let wal_dir = data.join("wal");

        {
            let wal = WalWriter::open(WalConfig::new(&wal_dir)).unwrap();
            wal.append(EntryType::MemoryWrite, Bytes::from("before backup"))
                .unwrap();
        }
        let backup = tmp.path().join("b.aidb");
        let meta = BackupManager::new(&data).create_backup(&backup).unwrap();
        assert_eq!(meta.wal_sequence, 1);

        std::thread::sleep(std::time::Duration::from_millis(20));
        let midpoint;
        {
            let wal = WalWriter::open(WalConfig::new(&wal_dir)).unwrap();
            wal.append(EntryType::MemoryWrite, Bytes::from("after backup 1"))
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            midpoint = Utc::now().timestamp_millis() as u64;
            std::thread::sleep(std::time::Duration::from_millis(20));
            wal.append(EntryType::MemoryWrite, Bytes::from("after target"))
                .unwrap();
        }

        let result = BackupManager::new(&data)
            .restore_pitr(&backup, &data, midpoint, true)
            .unwrap();
        assert_eq!(result.entries_replayed, 1);

        let payloads: Vec<String> = WalReader::open(data.join("wal"))
            .unwrap()
            .map(|e| String::from_utf8(e.unwrap().payload.to_vec()).unwrap())
            .collect();
        assert_eq!(payloads, vec!["before backup", "after backup 1"]);

        // The replaced WAL, including the entry after the target, is kept
        let previous = result.previous_data_dir.expect("previous data kept");
        let kept: Vec<String> = WalReader::open(previous.join("wal"))
            .unwrap()
            .map(|e| String::from_utf8(e.unwrap().payload.to_vec()).unwrap())
            .collect();
        assert_eq!(kept.last().map(String::as_str), Some("after target"));
    }

    #[test]
    fn test_failed_pitr_leaves_the_data_dir_untouched() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        fs::create_dir_all(data.join("wal")).unwrap();
        fs::write(data.join("f"), b"x").unwrap();
        let backup = tmp.path().join("b.aidb");
        BackupManager::new(&data).create_backup(&backup).unwrap();

        let result = BackupManager::new(&data).restore_pitr(&backup, &data, 1, true);
        assert!(result.is_err());
        assert_eq!(fs::read(data.join("f")).unwrap(), b"x");
        assert_eq!(
            fs::read_dir(tmp.path()).unwrap().count(),
            2,
            "data and b.aidb"
        );
    }
}
