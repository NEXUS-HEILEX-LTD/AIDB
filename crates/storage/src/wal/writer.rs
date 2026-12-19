//! WAL Writer - Manages writing to the write-ahead log
//!
//! The writer handles:
//! - Segment rotation when full
//! - Sequence number management (strictly increasing in file order)
//! - Fsync for durability, as the configured [`SyncMode`] asks
//! - Crash recovery of the active segment (torn-tail truncation)
//! - Checkpoints and removal of the sealed segments they make obsolete

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use parking_lot::RwLock;
use tracing::{debug, info, warn};

use super::entry::{EntryType, WalEntry, MAX_PAYLOAD_SIZE};
use super::segment::{
    parse_segment_id, scan_valid_prefix, segment_filename, Segment, DEFAULT_SEGMENT_SIZE,
};
use crate::error::{StorageError, StorageResult};

/// Configuration for the WAL writer
#[derive(Debug, Clone)]
pub struct WalConfig {
    /// Directory for WAL files
    pub dir: PathBuf,
    /// Maximum segment size in bytes
    pub segment_size: u64,
    /// Sync mode
    pub sync_mode: SyncMode,
}

impl WalConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            segment_size: DEFAULT_SEGMENT_SIZE,
            sync_mode: SyncMode::Sync,
        }
    }

    pub fn with_segment_size(mut self, size: u64) -> Self {
        self.segment_size = size;
        self
    }

    pub fn with_sync_mode(mut self, mode: SyncMode) -> Self {
        self.sync_mode = mode;
        self
    }
}

/// Sync mode for durability vs performance tradeoff
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Fsync after every write (most durable)
    Sync,
    /// Fsync once per `append_batch` call (single appends are still fsynced)
    BatchSync,
    /// No explicit sync (rely on OS)
    NoSync,
}

/// List the segment IDs present in a WAL directory, sorted ascending
pub(crate) fn list_segment_ids(dir: &Path) -> StorageResult<Vec<u64>> {
    let mut segment_ids: Vec<u64> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            parse_segment_id(name.to_str()?)
        })
        .collect();
    segment_ids.sort_unstable();
    Ok(segment_ids)
}

/// Fsync a directory so newly created or renamed entries in it are durable
pub(crate) fn sync_dir(dir: &Path) -> StorageResult<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// WAL writer handle
pub struct WalWriter {
    config: WalConfig,
    /// Current active segment. Its write lock also serializes sequence
    /// allocation, so sequence numbers are strictly increasing in file order.
    active_segment: RwLock<Segment>,
    /// Next sequence number
    next_sequence: AtomicU64,
    /// All segment IDs for iteration
    segment_ids: RwLock<Vec<u64>>,
}

impl WalWriter {
    /// Create or open a WAL
    pub fn open(config: WalConfig) -> StorageResult<Self> {
        std::fs::create_dir_all(&config.dir)?;

        let mut segment_ids = list_segment_ids(&config.dir)?;

        let (active_segment, next_sequence) = match segment_ids.last().copied() {
            None => {
                // Fresh WAL
                let segment = Segment::create(&config.dir, 0, config.segment_size)?;
                sync_dir(&config.dir)?;
                segment_ids.push(0);
                (segment, 0)
            }
            Some(last_id) => {
                // Validate the active segment and cut off any torn tail
                let path = config.dir.join(segment_filename(last_id));
                let (segment, scan) = Segment::recover(path, config.segment_size)?;

                // Continue after the highest sequence written. The active segment can be
                // empty (a crash right after a rotation), so look back through earlier
                // segments until one has entries: restarting the numbering would break
                // sequence-based recovery. Each earlier segment counts up to its first
                // invalid entry, so corruption there cannot stop the WAL from opening.
                let mut max_seq = scan.max_sequence;
                if max_seq.is_none() {
                    for id in segment_ids.iter().rev().skip(1) {
                        let path = config.dir.join(segment_filename(*id));
                        let earlier = scan_valid_prefix(&path)?;
                        if earlier.valid_len < earlier.file_len {
                            warn!(
                                "WAL segment {:?} is unreadable after offset {}; numbering \
                                 continues after its last readable entry",
                                path, earlier.valid_len
                            );
                        }
                        if earlier.max_sequence.is_some() {
                            max_seq = earlier.max_sequence;
                            break;
                        }
                    }
                }

                (segment, max_seq.map_or(0, |s| s + 1))
            }
        };

        info!(
            "Opened WAL with {} segments, next sequence: {}",
            segment_ids.len(),
            next_sequence
        );

        Ok(Self {
            config,
            active_segment: RwLock::new(active_segment),
            next_sequence: AtomicU64::new(next_sequence),
            segment_ids: RwLock::new(segment_ids),
        })
    }

    /// Refuse entries that cannot be written to (or read back from) a segment
    fn check_entry_size(&self, entry: &WalEntry) -> StorageResult<()> {
        if entry.payload.len() > MAX_PAYLOAD_SIZE || entry.size() as u64 > self.config.segment_size
        {
            return Err(StorageError::Wal(format!(
                "Entry of {} bytes exceeds the WAL limit (segment size {} bytes, payload at most \
                 {} bytes)",
                entry.size(),
                self.config.segment_size,
                MAX_PAYLOAD_SIZE
            )));
        }
        Ok(())
    }

    /// Append one entry while holding the active-segment write lock
    fn append_locked(
        &self,
        segment: &mut Segment,
        entry_type: EntryType,
        payload: Bytes,
        sync: bool,
    ) -> StorageResult<u64> {
        let sequence = self.next_sequence.load(Ordering::SeqCst);
        let entry = WalEntry::new(entry_type, sequence, payload);
        self.check_entry_size(&entry)?;

        if !segment.has_space(entry.size()) {
            self.rotate_segment(segment)?;
        }

        segment.append_with_sync(&entry, sync)?;
        // Only consume the sequence number once the entry is on disk
        self.next_sequence.store(sequence + 1, Ordering::SeqCst);
        Ok(sequence)
    }

    /// Append an entry to the WAL
    pub fn append(&self, entry_type: EntryType, payload: Bytes) -> StorageResult<u64> {
        let sync = self.config.sync_mode != SyncMode::NoSync;
        let mut segment = self.active_segment.write();
        let sequence = self.append_locked(&mut segment, entry_type, payload, sync)?;
        debug!("Appended entry {} to WAL", sequence);
        Ok(sequence)
    }

    /// Append an entry exactly as it is, keeping its sequence number and timestamp
    ///
    /// Used to copy entries from another WAL (point-in-time recovery). Later appends continue
    /// after the entry's sequence. Entries must arrive in increasing sequence order.
    pub fn append_entry(&self, entry: &WalEntry) -> StorageResult<u64> {
        self.check_entry_size(entry)?;
        let sequence = entry.header.sequence;

        let mut segment = self.active_segment.write();
        let next = self.next_sequence.load(Ordering::SeqCst);
        if sequence < next {
            return Err(StorageError::Wal(format!(
                "Entry sequence {} is not after this WAL's last entry ({})",
                sequence,
                next.saturating_sub(1)
            )));
        }

        if !segment.has_space(entry.size()) {
            self.rotate_segment(&mut segment)?;
        }
        segment.append_with_sync(entry, self.config.sync_mode != SyncMode::NoSync)?;
        self.next_sequence.store(sequence + 1, Ordering::SeqCst);
        Ok(sequence)
    }

    /// Start a new segment and write a checkpoint entry at its head
    ///
    /// The caller guarantees that the effects of every entry before the checkpoint are durable
    /// elsewhere (the KV store). All entries before it are then in sealed segments, which
    /// [`Self::remove_sealed_segments`] can delete. The checkpoint opens the new segment, so
    /// the WAL never ends in an empty segment that would hide the sequence numbering on
    /// reopen. Returns the checkpoint's sequence number.
    pub fn checkpoint(&self) -> StorageResult<u64> {
        let mut segment = self.active_segment.write();
        if segment.size() > 0 {
            self.rotate_segment(&mut segment)?;
        }
        let sequence = self.next_sequence.load(Ordering::SeqCst);
        let entry = WalEntry::new(
            EntryType::Checkpoint,
            sequence,
            Bytes::from(sequence.to_le_bytes().to_vec()),
        );
        // A checkpoint is always fsynced: segments before it are about to be deleted
        segment.append(&entry)?;
        self.next_sequence.store(sequence + 1, Ordering::SeqCst);
        info!("WAL checkpoint at sequence {}", sequence);
        Ok(sequence)
    }

    /// Delete sealed segments (every segment but the active one) last modified before
    /// `older_than`, or all of them when it is None. Returns how many were deleted.
    pub fn remove_sealed_segments(
        &self,
        older_than: Option<std::time::SystemTime>,
    ) -> StorageResult<usize> {
        let active_id = self.active_segment.read().id;
        let mut segment_ids = self.segment_ids.write();
        let mut removed = 0;
        let mut kept = Vec::with_capacity(segment_ids.len());
        for id in segment_ids.iter().copied() {
            let path = self.config.dir.join(segment_filename(id));
            let expired = match older_than {
                None => true,
                Some(cutoff) => std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .map(|modified| modified < cutoff)
                    .unwrap_or(false),
            };
            if id != active_id && expired {
                match std::fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => removed += 1,
                    Err(e) => return Err(e.into()),
                }
            } else {
                kept.push(id);
            }
        }
        *segment_ids = kept;
        if removed > 0 {
            sync_dir(&self.config.dir)?;
            info!("Removed {} sealed WAL segment(s)", removed);
        }
        Ok(removed)
    }

    /// Append multiple entries with contiguous sequence numbers
    pub fn append_batch(&self, entries: Vec<(EntryType, Bytes)>) -> StorageResult<Vec<u64>> {
        let per_entry_sync = self.config.sync_mode == SyncMode::Sync;
        let mut sequences = Vec::with_capacity(entries.len());
        let mut segment = self.active_segment.write();

        for (entry_type, payload) in entries {
            sequences.push(self.append_locked(
                &mut segment,
                entry_type,
                payload,
                per_entry_sync,
            )?);
        }

        if self.config.sync_mode == SyncMode::BatchSync && !sequences.is_empty() {
            segment.sync()?;
        }

        Ok(sequences)
    }

    /// Rotate to a new segment
    fn rotate_segment(&self, current: &mut Segment) -> StorageResult<()> {
        let current_id = current.id;
        info!(
            "Rotating WAL segment {} (size: {})",
            current_id,
            current.size()
        );

        // Make sure everything in the outgoing segment is durable
        current.seal()?;

        let new_id = current_id + 1;
        let new_segment = Segment::create(&self.config.dir, new_id, self.config.segment_size)?;
        // Persist the new directory entry before writing into it
        sync_dir(&self.config.dir)?;

        *current = new_segment;
        self.segment_ids.write().push(new_id);

        Ok(())
    }

    /// Get the current (next-to-be-assigned) sequence number
    pub fn current_sequence(&self) -> u64 {
        self.next_sequence.load(Ordering::SeqCst)
    }

    /// Get all segment IDs
    pub fn segment_ids(&self) -> Vec<u64> {
        self.segment_ids.read().clone()
    }

    /// Get the WAL directory
    pub fn dir(&self) -> &Path {
        &self.config.dir
    }

    /// Sync the WAL to disk
    pub fn sync(&self) -> StorageResult<()> {
        self.active_segment.read().sync()
    }

    /// Get total WAL size
    pub fn total_size(&self) -> StorageResult<u64> {
        let mut total = 0;
        for segment_id in self.segment_ids.read().iter() {
            let path = self.config.dir.join(segment_filename(*segment_id));
            if path.exists() {
                total += std::fs::metadata(&path)?.len();
            }
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal::WalReader;
    use std::io::Write;
    use tempfile::TempDir;

    fn sequences(dir: &Path) -> Vec<(u64, EntryType)> {
        WalReader::open(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.header.sequence, e.header.entry_type)
            })
            .collect()
    }

    #[test]
    fn test_checkpoint_truncation_keeps_numbering_across_reopen() {
        let dir = TempDir::new().unwrap();
        {
            let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
            for _ in 0..3 {
                wal.append(EntryType::MemoryWrite, Bytes::from_static(b"x"))
                    .unwrap();
            }
            assert_eq!(wal.checkpoint().unwrap(), 3);
            assert_eq!(wal.segment_ids().len(), 2);
            // Only the segment holding entries 0-2 goes; the checkpoint's segment stays
            assert_eq!(wal.remove_sealed_segments(None).unwrap(), 1);
            assert_eq!(wal.segment_ids().len(), 1);
        }
        assert_eq!(sequences(dir.path()), vec![(3, EntryType::Checkpoint)]);

        // Reopening continues after the checkpoint instead of restarting at 0
        let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
        assert_eq!(wal.current_sequence(), 4);
        assert_eq!(
            wal.append(EntryType::MemoryWrite, Bytes::from_static(b"y"))
                .unwrap(),
            4
        );
    }

    #[test]
    fn test_reopen_looks_past_an_empty_last_segment() {
        let dir = TempDir::new().unwrap();
        {
            let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
            for _ in 0..5 {
                wal.append(EntryType::MemoryWrite, Bytes::from_static(b"x"))
                    .unwrap();
            }
        }
        // A rotation that crashed before anything was written to the new segment
        std::fs::File::create(dir.path().join(segment_filename(1))).unwrap();
        let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
        assert_eq!(wal.current_sequence(), 5);
    }

    #[test]
    fn test_append_entry_keeps_sequence_and_timestamp() {
        let source = TempDir::new().unwrap();
        let target = TempDir::new().unwrap();
        let original = {
            let wal = WalWriter::open(WalConfig::new(source.path())).unwrap();
            for _ in 0..7 {
                wal.append(EntryType::MemoryWrite, Bytes::from_static(b"x"))
                    .unwrap();
            }
            WalReader::open(source.path())
                .unwrap()
                .last()
                .unwrap()
                .unwrap()
        };

        let wal = WalWriter::open(WalConfig::new(target.path())).unwrap();
        assert_eq!(wal.append_entry(&original).unwrap(), 6);
        assert!(wal.append_entry(&original).is_err(), "sequence 6 again");
        assert_eq!(
            wal.append(EntryType::MemoryWrite, Bytes::from_static(b"y"))
                .unwrap(),
            7
        );
        let copied = WalReader::open(target.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(copied.header.sequence, 6);
        assert_eq!(copied.header.timestamp, original.header.timestamp);
    }

    #[test]
    fn test_wal_writer_basic() {
        let dir = TempDir::new().unwrap();
        let config = WalConfig::new(dir.path());
        let wal = WalWriter::open(config).unwrap();

        let seq = wal
            .append(EntryType::MemoryWrite, Bytes::from("test"))
            .unwrap();
        assert_eq!(seq, 0);

        let seq = wal
            .append(EntryType::MemoryWrite, Bytes::from("test2"))
            .unwrap();
        assert_eq!(seq, 1);
    }

    #[test]
    fn test_wal_segment_rotation() {
        let dir = TempDir::new().unwrap();
        let config = WalConfig::new(dir.path()).with_segment_size(1024); // Small segment
        let wal = WalWriter::open(config).unwrap();

        // Write enough to trigger rotation
        for i in 0..100 {
            let payload = Bytes::from(format!("entry {}", i).repeat(10));
            wal.append(EntryType::MemoryWrite, payload).unwrap();
        }

        // Should have multiple segments
        assert!(wal.segment_ids().len() > 1);

        // And all entries must be readable, in order
        drop(wal);
        let seqs: Vec<u64> = WalReader::open(dir.path())
            .unwrap()
            .map(|e| e.unwrap().header.sequence)
            .collect();
        assert_eq!(seqs, (0..100).collect::<Vec<_>>());
    }

    #[test]
    fn test_wal_recovery() {
        let dir = TempDir::new().unwrap();

        // Write some entries
        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            for i in 0..10 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("entry {}", i)))
                    .unwrap();
            }
        }

        // Reopen and check sequence continues
        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            // Next sequence should be 10
            let seq = wal
                .append(EntryType::MemoryWrite, Bytes::from("new entry"))
                .unwrap();
            assert_eq!(seq, 10);
        }
    }

    #[test]
    fn test_reopen_does_not_overwrite_existing_entries() {
        let dir = TempDir::new().unwrap();
        {
            let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
            for i in 0..5 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("entry {}", i)))
                    .unwrap();
            }
        }
        {
            let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
            wal.append(EntryType::MemoryWrite, Bytes::from("after reopen"))
                .unwrap();
        }

        let entries: Vec<_> = WalReader::open(dir.path())
            .unwrap()
            .map(|e| e.unwrap())
            .collect();
        assert_eq!(entries.len(), 6);
        assert_eq!(&entries[0].payload[..], b"entry 0");
        assert_eq!(&entries[5].payload[..], b"after reopen");
        let seqs: Vec<u64> = entries.iter().map(|e| e.header.sequence).collect();
        assert_eq!(seqs, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn test_reopen_after_torn_write() {
        let dir = TempDir::new().unwrap();
        {
            let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
            for i in 0..3 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("entry {}", i)))
                    .unwrap();
            }
        }
        // Simulate a crash in the middle of writing an entry
        let path = dir.path().join(segment_filename(0));
        let torn = WalEntry::new(EntryType::MemoryWrite, 3, Bytes::from("half-written")).encode();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(&torn[..torn.len() - 4]).unwrap();
        drop(f);

        {
            let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
            assert_eq!(wal.current_sequence(), 3);
            wal.append(EntryType::MemoryWrite, Bytes::from("entry 3"))
                .unwrap();
        }

        let payloads: Vec<String> = WalReader::open(dir.path())
            .unwrap()
            .map(|e| String::from_utf8(e.unwrap().payload.to_vec()).unwrap())
            .collect();
        assert_eq!(payloads, vec!["entry 0", "entry 1", "entry 2", "entry 3"]);
    }

    #[test]
    fn test_sequence_continues_when_last_segment_is_empty() {
        let dir = TempDir::new().unwrap();
        {
            let config = WalConfig::new(dir.path()).with_segment_size(256);
            let wal = WalWriter::open(config).unwrap();
            for i in 0..20 {
                wal.append(
                    EntryType::MemoryWrite,
                    Bytes::from(format!("entry {:04}", i)),
                )
                .unwrap();
            }
        }
        // Simulate a crash right after rotation: an empty newest segment
        let ids = list_segment_ids(dir.path()).unwrap();
        let next_id = ids.last().unwrap() + 1;
        std::fs::File::create(dir.path().join(segment_filename(next_id))).unwrap();

        let wal = WalWriter::open(WalConfig::new(dir.path()).with_segment_size(256)).unwrap();
        assert_eq!(
            wal.current_sequence(),
            20,
            "sequence numbers must not be reused"
        );
    }

    #[test]
    fn test_open_uses_readable_prefix_of_a_corrupt_earlier_segment() {
        let dir = TempDir::new().unwrap();
        {
            let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
            for _ in 0..3 {
                wal.append(EntryType::MemoryWrite, Bytes::from_static(b"entry"))
                    .unwrap();
            }
        }
        // Garbage after the valid entries of segment 0, then an empty newest segment
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(segment_filename(0)))
            .unwrap();
        f.write_all(&[0xAB; 40]).unwrap();
        drop(f);
        std::fs::File::create(dir.path().join(segment_filename(1))).unwrap();

        let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
        assert_eq!(wal.current_sequence(), 3);
    }

    #[test]
    fn test_concurrent_appends_are_ordered_in_file() {
        let dir = TempDir::new().unwrap();
        let wal = std::sync::Arc::new(WalWriter::open(WalConfig::new(dir.path())).unwrap());
        let handles: Vec<_> = (0..4)
            .map(|t| {
                let wal = std::sync::Arc::clone(&wal);
                std::thread::spawn(move || {
                    for i in 0..25 {
                        wal.append(EntryType::MemoryWrite, Bytes::from(format!("{}-{}", t, i)))
                            .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        drop(wal);

        let seqs: Vec<u64> = WalReader::open(dir.path())
            .unwrap()
            .map(|e| e.unwrap().header.sequence)
            .collect();
        assert_eq!(seqs, (0..100).collect::<Vec<_>>());
    }

    #[test]
    fn test_oversized_entry_is_rejected_without_creating_segments() {
        let dir = TempDir::new().unwrap();
        let wal = WalWriter::open(WalConfig::new(dir.path()).with_segment_size(128)).unwrap();
        let result = wal.append(EntryType::MemoryWrite, Bytes::from(vec![0u8; 1024]));
        assert!(result.is_err());
        assert_eq!(wal.segment_ids().len(), 1);
        assert_eq!(
            wal.current_sequence(),
            0,
            "failed append must not consume a sequence"
        );
    }

    #[test]
    fn test_batch_sync_mode_writes_every_entry() {
        let dir = TempDir::new().unwrap();
        {
            let wal =
                WalWriter::open(WalConfig::new(dir.path()).with_sync_mode(SyncMode::BatchSync))
                    .unwrap();
            let batch = (0..5)
                .map(|i| (EntryType::MemoryWrite, Bytes::from(format!("b{}", i))))
                .collect();
            assert_eq!(wal.append_batch(batch).unwrap(), vec![0, 1, 2, 3, 4]);
        }
        assert_eq!(sequences(dir.path()).len(), 5);
    }
}
