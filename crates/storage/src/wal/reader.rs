//! WAL Reader - Read and replay WAL entries
//!
//! Used for:
//! - Recovery: Replay entries to reconstruct state
//! - Replication: Stream entries to followers
//! - Debugging: Inspect WAL contents

use std::path::Path;

use super::entry::WalEntry;
use super::segment::{scan_valid_prefix, segment_filename, SegmentIterator};
use super::writer::list_segment_ids;
use crate::error::StorageResult;

/// Highest sequence number stored in a WAL directory (`None` if it holds no entries).
///
/// Scans segments from newest to oldest and stops at the first one that holds entries. Each
/// segment counts up to its first unreadable entry, so corruption cannot make this fail.
pub fn max_sequence_in_dir(dir: impl AsRef<Path>) -> StorageResult<Option<u64>> {
    let dir = dir.as_ref();
    if !dir.is_dir() {
        return Ok(None);
    }
    for id in list_segment_ids(dir)?.into_iter().rev() {
        if let Some(max) = scan_valid_prefix(&dir.join(segment_filename(id)))?.max_sequence {
            return Ok(Some(max));
        }
    }
    Ok(None)
}

/// Reader for iterating over WAL entries
///
/// A corrupt or unreadable entry is returned as one error; the rest of that segment is
/// skipped and reading continues with the next segment.
pub struct WalReader {
    /// Directory containing WAL segments
    dir: std::path::PathBuf,
    /// Segment IDs to read
    segment_ids: Vec<u64>,
    /// Current segment index
    current_segment_idx: usize,
    /// Current segment iterator
    current_iterator: Option<SegmentIterator>,
    /// Starting sequence (skip entries before this)
    start_sequence: Option<u64>,
    /// Starting timestamp (skip entries before this timestamp, unix millis)
    start_timestamp: Option<u64>,
    /// Ending timestamp (stop at entries with timestamp >= this, unix millis)
    end_timestamp: Option<u64>,
}

impl WalReader {
    /// Create a reader for all entries in a WAL directory
    pub fn open(dir: impl AsRef<Path>) -> StorageResult<Self> {
        let dir = dir.as_ref().to_path_buf();

        // Find all segments
        let segment_ids = list_segment_ids(&dir)?;

        Ok(Self {
            dir,
            segment_ids,
            current_segment_idx: 0,
            current_iterator: None,
            start_sequence: None,
            start_timestamp: None,
            end_timestamp: None,
        })
    }

    /// Start reading from a specific sequence number
    pub fn from_sequence(mut self, sequence: u64) -> Self {
        self.start_sequence = Some(sequence);
        self
    }

    /// Start reading from a specific timestamp (unix milliseconds)
    ///
    /// Only returns entries with timestamp >= the specified timestamp.
    /// This is used for Point-in-Time Recovery to replay entries from a specific point.
    pub fn from_timestamp(mut self, timestamp: u64) -> Self {
        self.start_timestamp = Some(timestamp);
        self
    }

    /// Stop reading at a specific timestamp (unix milliseconds)
    ///
    /// Only returns entries with timestamp < the specified timestamp.
    /// This is used for Point-in-Time Recovery to restore to a specific point in time.
    pub fn until_timestamp(mut self, timestamp: u64) -> Self {
        self.end_timestamp = Some(timestamp);
        self
    }

    /// Open the next segment iterator
    fn open_next_segment(&mut self) -> StorageResult<bool> {
        if self.current_segment_idx >= self.segment_ids.len() {
            return Ok(false);
        }

        let segment_id = self.segment_ids[self.current_segment_idx];
        let segment_path = self.dir.join(segment_filename(segment_id));

        // Move past this segment before opening it: if it cannot be opened, the error is
        // reported once and reading resumes at the next segment instead of retrying forever
        self.current_segment_idx += 1;
        self.current_iterator = None;
        self.current_iterator = Some(SegmentIterator::from_path(segment_path)?);

        Ok(true)
    }
}

impl Iterator for WalReader {
    type Item = StorageResult<WalEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // Try to get next entry from current segment
            if let Some(ref mut iter) = self.current_iterator {
                if let Some(result) = iter.next() {
                    // Check filters
                    if let Ok(ref entry) = result {
                        // Check sequence filter
                        if let Some(start) = self.start_sequence {
                            if entry.header.sequence < start {
                                continue; // Skip entries before start_sequence
                            }
                        }

                        // Check start timestamp filter (PITR: from_timestamp)
                        if let Some(start_ts) = self.start_timestamp {
                            if entry.header.timestamp < start_ts {
                                continue; // Skip entries before start_timestamp
                            }
                        }

                        // Check end timestamp filter (PITR: until_timestamp)
                        if let Some(end_ts) = self.end_timestamp {
                            if entry.header.timestamp >= end_ts {
                                return None; // Stop iteration at end_timestamp
                            }
                        }
                    }
                    return Some(result);
                }
            }

            // Move to next segment
            match self.open_next_segment() {
                Ok(true) => continue,
                Ok(false) => return None, // No more segments
                Err(e) => return Some(Err(e)),
            }
        }
    }
}

/// Stream entries from a WAL for replication
pub struct WalStream {
    reader: WalReader,
    /// Last sequence number seen
    last_sequence: u64,
}

impl WalStream {
    pub fn new(dir: impl AsRef<Path>, from_sequence: u64) -> StorageResult<Self> {
        let reader = WalReader::open(dir)?.from_sequence(from_sequence);
        Ok(Self {
            reader,
            last_sequence: from_sequence.saturating_sub(1),
        })
    }

    /// Get the last sequence number seen
    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }
}

impl Iterator for WalStream {
    type Item = StorageResult<WalEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        let result = self.reader.next()?;
        if let Ok(ref entry) = result {
            self.last_sequence = entry.header.sequence;
        }
        Some(result)
    }
}

/// Scan a WAL and return statistics
#[derive(Debug, Default)]
pub struct WalStats {
    pub total_entries: u64,
    pub total_bytes: u64,
    pub min_sequence: Option<u64>,
    pub max_sequence: Option<u64>,
    pub entries_by_type: std::collections::HashMap<u8, u64>,
}

impl WalStats {
    pub fn scan(dir: impl AsRef<Path>) -> StorageResult<Self> {
        let reader = WalReader::open(dir)?;
        let mut stats = WalStats::default();

        for result in reader {
            let entry = result?;
            stats.total_entries += 1;
            stats.total_bytes += entry.size() as u64;

            let seq = entry.header.sequence;
            stats.min_sequence = Some(stats.min_sequence.map_or(seq, |m| m.min(seq)));
            stats.max_sequence = Some(stats.max_sequence.map_or(seq, |m| m.max(seq)));

            *stats
                .entries_by_type
                .entry(entry.header.entry_type as u8)
                .or_insert(0) += 1;
        }

        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal::{EntryType, WalConfig, WalWriter};
    use bytes::Bytes;
    use tempfile::TempDir;

    #[test]
    fn test_wal_reader_from_timestamp() {
        let dir = TempDir::new().unwrap();

        // Write entries with small delays to ensure different timestamps
        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            // Write first batch
            for i in 0..5 {
                wal.append(
                    EntryType::MemoryWrite,
                    Bytes::from(format!("early entry {}", i)),
                )
                .unwrap();
            }

            // Small delay to create timestamp gap
            std::thread::sleep(std::time::Duration::from_millis(50));
            let midpoint_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            std::thread::sleep(std::time::Duration::from_millis(50));

            // Write second batch
            for i in 0..5 {
                wal.append(
                    EntryType::MemoryWrite,
                    Bytes::from(format!("late entry {}", i)),
                )
                .unwrap();
            }

            // Read from midpoint timestamp
            drop(wal);

            let reader = WalReader::open(dir.path())
                .unwrap()
                .from_timestamp(midpoint_ts);
            let entries: Vec<_> = reader.collect();

            // Should only get the second batch (5 entries)
            assert_eq!(entries.len(), 5);
            for entry in &entries {
                let entry = entry.as_ref().unwrap();
                let content = String::from_utf8_lossy(&entry.payload);
                assert!(
                    content.starts_with("late entry"),
                    "Expected late entry, got: {}",
                    content
                );
            }
        }
    }

    #[test]
    fn test_wal_reader_until_timestamp() {
        let dir = TempDir::new().unwrap();

        // Write entries with small delays to ensure different timestamps
        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            // Write first batch
            for i in 0..5 {
                wal.append(
                    EntryType::MemoryWrite,
                    Bytes::from(format!("early entry {}", i)),
                )
                .unwrap();
            }

            // Small delay to create timestamp gap
            std::thread::sleep(std::time::Duration::from_millis(50));
            let midpoint_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            std::thread::sleep(std::time::Duration::from_millis(50));

            // Write second batch
            for i in 0..5 {
                wal.append(
                    EntryType::MemoryWrite,
                    Bytes::from(format!("late entry {}", i)),
                )
                .unwrap();
            }

            drop(wal);

            // Read until midpoint timestamp (exclusive - stop before this time)
            let reader = WalReader::open(dir.path())
                .unwrap()
                .until_timestamp(midpoint_ts);
            let entries: Vec<_> = reader.collect();

            // Should only get the first batch (5 entries)
            assert_eq!(entries.len(), 5);
            for entry in &entries {
                let entry = entry.as_ref().unwrap();
                let content = String::from_utf8_lossy(&entry.payload);
                assert!(
                    content.starts_with("early entry"),
                    "Expected early entry, got: {}",
                    content
                );
            }
        }
    }

    #[test]
    fn test_wal_reader_timestamp_range() {
        let dir = TempDir::new().unwrap();

        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            // Write first batch (before range)
            for i in 0..3 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("before {}", i)))
                    .unwrap();
            }

            std::thread::sleep(std::time::Duration::from_millis(50));
            let start_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            std::thread::sleep(std::time::Duration::from_millis(50));

            // Write middle batch (in range)
            for i in 0..4 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("during {}", i)))
                    .unwrap();
            }

            std::thread::sleep(std::time::Duration::from_millis(50));
            let end_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            std::thread::sleep(std::time::Duration::from_millis(50));

            // Write last batch (after range)
            for i in 0..3 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("after {}", i)))
                    .unwrap();
            }

            drop(wal);

            // Read only entries within timestamp range
            let reader = WalReader::open(dir.path())
                .unwrap()
                .from_timestamp(start_ts)
                .until_timestamp(end_ts);
            let entries: Vec<_> = reader.collect();

            // Should only get the middle batch (4 entries)
            assert_eq!(entries.len(), 4);
            for entry in &entries {
                let entry = entry.as_ref().unwrap();
                let content = String::from_utf8_lossy(&entry.payload);
                assert!(
                    content.starts_with("during"),
                    "Expected during entry, got: {}",
                    content
                );
            }
        }
    }

    #[test]
    fn test_wal_reader() {
        let dir = TempDir::new().unwrap();

        // Write entries
        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            for i in 0..10 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("entry {}", i)))
                    .unwrap();
            }
        }

        // Read entries
        let reader = WalReader::open(dir.path()).unwrap();
        let entries: Vec<_> = reader.collect();

        assert_eq!(entries.len(), 10);
        for (i, entry) in entries.iter().enumerate() {
            let entry = entry.as_ref().unwrap();
            assert_eq!(entry.header.sequence, i as u64);
        }
    }

    #[test]
    fn test_wal_reader_from_sequence() {
        let dir = TempDir::new().unwrap();

        // Write entries
        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            for i in 0..10 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("entry {}", i)))
                    .unwrap();
            }
        }

        // Read from sequence 5
        let reader = WalReader::open(dir.path()).unwrap().from_sequence(5);
        let entries: Vec<_> = reader.collect();

        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].as_ref().unwrap().header.sequence, 5);
    }

    #[test]
    fn test_wal_stats() {
        let dir = TempDir::new().unwrap();

        // Write entries
        {
            let config = WalConfig::new(dir.path());
            let wal = WalWriter::open(config).unwrap();

            for i in 0..10 {
                wal.append(EntryType::MemoryWrite, Bytes::from(format!("entry {}", i)))
                    .unwrap();
            }
            for i in 0..5 {
                wal.append(
                    EntryType::MemoryDelete,
                    Bytes::from(format!("delete {}", i)),
                )
                .unwrap();
            }
        }

        let stats = WalStats::scan(dir.path()).unwrap();
        assert_eq!(stats.total_entries, 15);
        assert_eq!(stats.min_sequence, Some(0));
        assert_eq!(stats.max_sequence, Some(14));
        assert_eq!(stats.entries_by_type.get(&1), Some(&10)); // MemoryWrite
        assert_eq!(stats.entries_by_type.get(&2), Some(&5)); // MemoryDelete
    }
}
