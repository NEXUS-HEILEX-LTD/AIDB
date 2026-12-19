//! WAL Segment - Individual log file management
//!
//! Each segment is a size-bounded file containing sequential entries.
//! When a segment fills up, a new one is created.
//!
//! Integrity rules enforced here:
//! - Segment files are opened in **append mode**, so a write can never land on
//!   top of existing entries regardless of where the read cursor was left.
//! - A failed write is rolled back by truncating the file to its previous
//!   length, so a partial entry never sits in front of later entries.
//! - When a segment is reopened, a torn or corrupt tail (e.g. from a crash
//!   mid-write) is cut off; the discarded bytes are preserved in a
//!   `.corrupt-<offset>` sidecar file instead of being silently dropped.
//! - Readers check every length against the bytes actually remaining before
//!   allocating, and stop for good at the first corrupt entry.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use parking_lot::Mutex;
use tracing::error;

use super::entry::{EntryHeader, WalEntry, HEADER_SIZE, MAX_PAYLOAD_SIZE};
use crate::error::{StorageError, StorageResult};

/// Default segment size: 64MB
pub const DEFAULT_SEGMENT_SIZE: u64 = 64 * 1024 * 1024;

/// Segment file naming
pub fn segment_filename(segment_id: u64) -> String {
    format!("{:016x}.wal", segment_id)
}

/// Parse segment ID from filename
pub fn parse_segment_id(filename: &str) -> Option<u64> {
    filename
        .strip_suffix(".wal")
        .and_then(|s| u64::from_str_radix(s, 16).ok())
}

/// Result of scanning a segment file for its valid prefix
#[derive(Debug, Clone, Copy, Default)]
pub struct SegmentScan {
    /// Number of valid entries
    pub entries: u64,
    /// Byte offset just past the last valid entry
    pub valid_len: u64,
    /// Highest sequence number seen in the valid prefix
    pub max_sequence: Option<u64>,
    /// Total file length (exceeds `valid_len` when the tail is torn or corrupt)
    pub file_len: u64,
}

/// Scan a segment file and find the longest prefix of valid entries
pub fn scan_valid_prefix(path: &Path) -> StorageResult<SegmentScan> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut scan = SegmentScan {
        file_len,
        ..Default::default()
    };

    // Stops at a clean end of file, or at a torn/corrupt entry (the valid
    // prefix ends there)
    while let Ok(Some(entry)) = read_entry_bounded(&mut file, scan.valid_len, file_len) {
        scan.valid_len += entry.size() as u64;
        scan.entries += 1;
        let seq = entry.header.sequence;
        scan.max_sequence = Some(scan.max_sequence.map_or(seq, |m| m.max(seq)));
    }

    Ok(scan)
}

/// Read one entry starting at `offset`, never reading past `end`.
///
/// Returns `Ok(None)` at a clean end of data. A truncated header or payload,
/// bad magic or version, an implausible length, or a checksum mismatch is an
/// error. The payload length is checked against the remaining bytes (and the
/// maximum entry size) *before* allocating, so a corrupt header cannot
/// trigger a huge allocation.
fn read_entry_bounded(file: &mut File, offset: u64, end: u64) -> StorageResult<Option<WalEntry>> {
    if offset >= end {
        return Ok(None);
    }
    let remaining = end - offset;
    if remaining < HEADER_SIZE as u64 {
        return Err(StorageError::Corruption {
            reason: format!("Truncated entry header at offset {}", offset),
        });
    }

    file.seek(SeekFrom::Start(offset))?;
    let mut header_buf = [0u8; HEADER_SIZE];
    file.read_exact(&mut header_buf)?;
    let header = EntryHeader::decode(&header_buf)?;

    let payload_len = header.payload_len as u64;
    let available = remaining - HEADER_SIZE as u64;
    if payload_len > available || payload_len > MAX_PAYLOAD_SIZE as u64 {
        return Err(StorageError::Corruption {
            reason: format!(
                "Entry at offset {} claims {} payload bytes but only {} remain",
                offset, payload_len, available
            ),
        });
    }

    let mut payload = vec![0u8; payload_len as usize];
    file.read_exact(&mut payload)?;

    let computed = crc32fast::hash(&payload);
    if computed != header.checksum {
        return Err(StorageError::ChecksumMismatch {
            expected: format!("{:x}", header.checksum),
            actual: format!("{:x}", computed),
        });
    }

    Ok(Some(WalEntry {
        header,
        payload: Bytes::from(payload),
    }))
}

/// A single WAL segment file
pub struct Segment {
    /// Segment ID
    pub id: u64,
    /// Path to segment file
    path: PathBuf,
    /// File handle (append mode)
    file: Mutex<File>,
    /// Current write position (== logical file length)
    position: Mutex<u64>,
    /// Maximum segment size
    max_size: u64,
    /// Is this segment sealed (read-only)?
    sealed: bool,
}

impl Segment {
    fn open_append(path: &Path) -> StorageResult<File> {
        // Append mode: every write lands at the end, whatever a read seeked to
        Ok(OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?)
    }

    fn id_from_path(path: &Path) -> StorageResult<u64> {
        path.file_name()
            .and_then(|n| n.to_str())
            .and_then(parse_segment_id)
            .ok_or_else(|| StorageError::Corruption {
                reason: format!("Invalid segment filename: {:?}", path),
            })
    }

    /// Create a new segment (or reopen an existing file with that ID for append)
    pub fn create(dir: &Path, segment_id: u64, max_size: u64) -> StorageResult<Self> {
        let path = dir.join(segment_filename(segment_id));
        let file = Self::open_append(&path)?;
        let position = file.metadata()?.len();

        Ok(Self {
            id: segment_id,
            path,
            file: Mutex::new(file),
            position: Mutex::new(position),
            max_size,
            sealed: false,
        })
    }

    /// Open an existing segment for appending after validating its contents.
    ///
    /// Appends must follow the last complete entry: a torn or corrupt tail is
    /// moved to a sidecar file and cut off (see [`Segment::recover`]).
    pub fn open(path: PathBuf, max_size: u64) -> StorageResult<Self> {
        Ok(Self::recover(path, max_size)?.0)
    }

    /// Open a segment for appending after validating its contents.
    ///
    /// If the file ends with a torn or corrupt entry, the invalid tail is moved
    /// to a sidecar file (`<name>.wal.corrupt-<offset>`) and the segment is
    /// truncated to its last valid entry, so new appends follow valid data.
    pub fn recover(path: PathBuf, max_size: u64) -> StorageResult<(Self, SegmentScan)> {
        let segment_id = Self::id_from_path(&path)?;
        let scan = scan_valid_prefix(&path)?;

        if scan.valid_len < scan.file_len {
            let sidecar = path.with_extension(format!("wal.corrupt-{}", scan.valid_len));
            error!(
                "WAL segment {:?} has {} invalid trailing bytes after offset {}; \
                 preserving them in {:?} and truncating",
                path,
                scan.file_len - scan.valid_len,
                scan.valid_len,
                sidecar
            );

            let mut src = File::open(&path)?;
            src.seek(SeekFrom::Start(scan.valid_len))?;
            let mut tail = Vec::new();
            src.read_to_end(&mut tail)?;
            let mut out = File::create(&sidecar)?;
            out.write_all(&tail)?;
            out.sync_all()?;

            let f = OpenOptions::new().write(true).open(&path)?;
            f.set_len(scan.valid_len)?;
            f.sync_all()?;
        }

        let file = Self::open_append(&path)?;
        let position = file.metadata()?.len();
        let segment = Self {
            id: segment_id,
            path,
            file: Mutex::new(file),
            position: Mutex::new(position),
            max_size,
            sealed: false,
        };
        Ok((segment, scan))
    }

    /// Append an entry to this segment, optionally fsyncing it
    pub fn append_with_sync(&self, entry: &WalEntry, sync: bool) -> StorageResult<u64> {
        if self.sealed {
            return Err(StorageError::Wal("Segment is sealed".to_string()));
        }

        let encoded = entry.encode();
        let entry_size = encoded.len() as u64;

        let mut position = self.position.lock();
        if *position + entry_size > self.max_size {
            return Err(StorageError::Wal("Segment full".to_string()));
        }

        let mut file = self.file.lock();
        let offset = *position;

        let result =
            file.write_all(&encoded)
                .and_then(|_| if sync { file.sync_data() } else { Ok(()) });

        if let Err(e) = result {
            // Roll back any partial write so later entries never follow garbage
            if let Err(trunc_err) = file.set_len(offset) {
                error!(
                    "Failed to roll back partial WAL write in {:?}: {}",
                    self.path, trunc_err
                );
            }
            return Err(e.into());
        }

        *position += entry_size;
        Ok(offset)
    }

    /// Append an entry to this segment (always fsynced)
    pub fn append(&self, entry: &WalEntry) -> StorageResult<u64> {
        self.append_with_sync(entry, true)
    }

    /// Fsync the segment's data to disk
    pub fn sync(&self) -> StorageResult<()> {
        self.file.lock().sync_data()?;
        Ok(())
    }

    /// Read an entry at a specific offset
    pub fn read_at(&self, offset: u64) -> StorageResult<WalEntry> {
        let end = *self.position.lock();
        let mut file = self.file.lock();
        read_entry_bounded(&mut file, offset, end)?.ok_or_else(|| StorageError::NotFound {
            key: format!("WAL offset {}", offset),
        })
    }

    /// Check if segment has space for an entry of given size
    pub fn has_space(&self, entry_size: usize) -> bool {
        let position = *self.position.lock();
        position + entry_size as u64 <= self.max_size
    }

    /// Get current write position
    pub fn position(&self) -> u64 {
        *self.position.lock()
    }

    /// Seal this segment (make read-only)
    pub fn seal(&mut self) -> StorageResult<()> {
        self.file.lock().sync_all()?;
        self.sealed = true;
        Ok(())
    }

    /// Is this segment sealed?
    pub fn is_sealed(&self) -> bool {
        self.sealed
    }

    /// Path to this segment
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Size of this segment on disk
    pub fn size(&self) -> u64 {
        *self.position.lock()
    }
}

/// Iterator over entries in a segment.
///
/// The iterator is *fused on error*: after yielding a corruption or I/O error
/// it returns `None`, so callers that skip errors can never spin forever.
pub struct SegmentIterator {
    segment_path: PathBuf,
    file: File,
    position: u64,
    end_position: u64,
    failed: bool,
}

impl SegmentIterator {
    pub fn new(segment: &Segment) -> StorageResult<Self> {
        let file = File::open(&segment.path)?;
        let end_position = segment.position();

        Ok(Self {
            segment_path: segment.path.clone(),
            file,
            position: 0,
            end_position,
            failed: false,
        })
    }

    pub fn from_path(path: PathBuf) -> StorageResult<Self> {
        let file = File::open(&path)?;
        let end_position = file.metadata()?.len();

        Ok(Self {
            segment_path: path,
            file,
            position: 0,
            end_position,
            failed: false,
        })
    }

    /// Path of the segment being iterated
    pub fn path(&self) -> &Path {
        &self.segment_path
    }

    /// Byte offset just past the last entry returned
    pub fn position(&self) -> u64 {
        self.position
    }
}

impl Iterator for SegmentIterator {
    type Item = StorageResult<WalEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }

        match read_entry_bounded(&mut self.file, self.position, self.end_position) {
            Ok(Some(entry)) => {
                self.position += entry.size() as u64;
                Some(Ok(entry))
            }
            Ok(None) => None,
            Err(e) => {
                self.failed = true;
                Some(Err(e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::entry::EntryType;
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_segment_write_read() {
        let dir = TempDir::new().unwrap();
        let segment = Segment::create(dir.path(), 1, DEFAULT_SEGMENT_SIZE).unwrap();

        let payload = Bytes::from("test entry");
        let entry = WalEntry::new(EntryType::MemoryWrite, 1, payload.clone());

        let offset = segment.append(&entry).unwrap();
        assert_eq!(offset, 0);

        let read_entry = segment.read_at(0).unwrap();
        assert_eq!(read_entry.payload, payload);
    }

    fn entry(sequence: u64) -> WalEntry {
        WalEntry::new(
            EntryType::MemoryWrite,
            sequence,
            Bytes::from(format!("entry {}", sequence)),
        )
    }

    fn sequences(path: &Path) -> Vec<u64> {
        SegmentIterator::from_path(path.to_path_buf())
            .unwrap()
            .map(|e| e.unwrap().header.sequence)
            .collect()
    }

    #[test]
    fn test_reopened_segment_appends_after_existing_entries() {
        let dir = TempDir::new().unwrap();
        let path = {
            let segment = Segment::create(dir.path(), 0, DEFAULT_SEGMENT_SIZE).unwrap();
            segment.append(&entry(0)).unwrap();
            segment.append(&entry(1)).unwrap();
            segment.path().to_path_buf()
        };
        let segment = Segment::open(path.clone(), DEFAULT_SEGMENT_SIZE).unwrap();
        // A read seeks the shared handle; the append must still go to the end
        segment.read_at(0).unwrap();
        segment.append(&entry(2)).unwrap();
        assert_eq!(sequences(&path), vec![0, 1, 2]);
    }

    #[test]
    fn test_reopen_cuts_off_a_torn_tail() {
        let dir = TempDir::new().unwrap();
        let path = {
            let segment = Segment::create(dir.path(), 0, DEFAULT_SEGMENT_SIZE).unwrap();
            segment.append(&entry(0)).unwrap();
            segment.path().to_path_buf()
        };
        // Half of a second entry, as a crash mid-write leaves it
        let torn = entry(1).encode();
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&torn[..torn.len() / 2]).unwrap();
        drop(file);

        let segment = Segment::open(path.clone(), DEFAULT_SEGMENT_SIZE).unwrap();
        segment.append(&entry(1)).unwrap();
        assert_eq!(sequences(&path), vec![0, 1]);
    }

    #[test]
    fn test_segment_iterator() {
        let dir = TempDir::new().unwrap();
        let segment = Segment::create(dir.path(), 1, DEFAULT_SEGMENT_SIZE).unwrap();

        // Write multiple entries
        for i in 0..10 {
            let payload = Bytes::from(format!("entry {}", i));
            let entry = WalEntry::new(EntryType::MemoryWrite, i, payload);
            segment.append(&entry).unwrap();
        }

        // Read them back
        let iter = SegmentIterator::new(&segment).unwrap();
        let entries: Vec<_> = iter.collect();

        assert_eq!(entries.len(), 10);
        for (i, entry) in entries.iter().enumerate() {
            let entry = entry.as_ref().unwrap();
            assert_eq!(entry.header.sequence, i as u64);
        }
    }

    #[test]
    fn test_iterator_stops_after_corruption() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(segment_filename(0));
        {
            let segment = Segment::create(dir.path(), 0, DEFAULT_SEGMENT_SIZE).unwrap();
            segment.append(&entry(0)).unwrap();
        }
        // Append garbage that is not a valid entry
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[0xAB; 100]).unwrap();

        let results: Vec<_> = SegmentIterator::from_path(path).unwrap().collect();
        assert_eq!(results.len(), 2, "one good entry, one error, then stop");
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
    }

    #[test]
    fn test_huge_payload_len_is_rejected_without_allocating() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(segment_filename(0));
        // A valid header claiming a ~4GB payload, with no payload bytes
        let header = EntryHeader::new(EntryType::MemoryWrite, 0, u32::MAX, 0);
        std::fs::write(&path, header.encode()).unwrap();

        let results: Vec<_> = SegmentIterator::from_path(path).unwrap().collect();
        assert_eq!(results.len(), 1);
        assert!(matches!(results[0], Err(StorageError::Corruption { .. })));
    }

    #[test]
    fn test_recover_truncates_torn_tail_and_preserves_it() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(segment_filename(0));
        {
            let segment = Segment::create(dir.path(), 0, DEFAULT_SEGMENT_SIZE).unwrap();
            for i in 0..2 {
                segment
                    .append(&WalEntry::new(EntryType::MemoryWrite, i, Bytes::from("x")))
                    .unwrap();
            }
        }
        let good_len = std::fs::metadata(&path).unwrap().len();
        // Simulate a torn write: half an entry at the end
        let torn = WalEntry::new(EntryType::MemoryWrite, 2, Bytes::from("torn payload")).encode();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&torn[..torn.len() / 2]).unwrap();
        drop(f);

        let (segment, scan) = Segment::recover(path.clone(), DEFAULT_SEGMENT_SIZE).unwrap();
        assert_eq!(scan.entries, 2);
        assert_eq!(scan.max_sequence, Some(1));
        assert_eq!(segment.position(), good_len);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), good_len);

        let sidecar = path.with_extension(format!("wal.corrupt-{}", good_len));
        assert!(sidecar.exists(), "discarded tail must be preserved");
        assert_eq!(
            std::fs::metadata(&sidecar).unwrap().len(),
            (torn.len() / 2) as u64
        );
    }
}
