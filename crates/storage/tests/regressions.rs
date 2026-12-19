//! Regression tests for WAL and backup integrity problems found in review

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use aidb_storage::*;
use bytes::Bytes;

/// Sequence numbers must be assigned in the order entries are written, or replay and
/// point-in-time recovery see them out of order
#[test]
fn concurrent_appends_are_written_in_sequence_order() {
    let dir = tempfile::TempDir::new().unwrap();
    let wal = Arc::new(WalWriter::open(WalConfig::new(dir.path())).unwrap());
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let wal = Arc::clone(&wal);
            std::thread::spawn(move || {
                for _ in 0..200 {
                    wal.append(EntryType::MemoryWrite, Bytes::from_static(b"x"))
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
    assert_eq!(seqs.len(), 1600);
    let inversions = seqs.windows(2).filter(|w| w[1] < w[0]).count();
    assert_eq!(inversions, 0, "WAL file order differs from sequence order");
}

/// Opening a WAL whose newest segment is empty looks back through earlier segments; a
/// corrupt one must neither hang the open nor make it fail
#[test]
fn open_returns_when_an_earlier_segment_is_corrupt_and_the_newest_is_empty() {
    let dir = tempfile::TempDir::new().unwrap();
    {
        let wal = WalWriter::open(WalConfig::new(dir.path())).unwrap();
        for _ in 0..3 {
            wal.append(EntryType::MemoryWrite, Bytes::from_static(b"entry"))
                .unwrap();
        }
    }
    // Garbage after the valid entries of segment 0 (bit rot or a torn write in a sealed
    // segment), and an empty newest segment, as a crash right after rotation leaves it
    let seg0 = dir.path().join(segment_filename(0));
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&seg0)
        .unwrap();
    f.write_all(&[0xAB; 40]).unwrap();
    drop(f);
    std::fs::File::create(dir.path().join(segment_filename(1))).unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let path = dir.path().to_path_buf();
    std::thread::spawn(move || {
        let next = WalWriter::open(WalConfig::new(&path)).map(|wal| wal.current_sequence());
        let _ = tx.send(next.map_err(|e| e.to_string()));
    });
    let next = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("WalWriter::open did not return within 10s");
    assert_eq!(
        next.unwrap(),
        3,
        "numbering continues after the readable entries"
    );
}

/// A crafted backup with an absurd length field is an error, never a panic or a huge
/// allocation
#[test]
fn crafted_backup_length_fields_are_rejected_without_panicking() {
    let dir = tempfile::TempDir::new().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let archive = dir.path().join("crafted.backup");
    let meta = br#"{"version":1,"created_at":"2026-01-01T00:00:00Z","source_dir":"x","file_count":1,"total_size":0,"wal_sequence":0}"#;
    let mut buf = Vec::new();
    buf.extend_from_slice(b"AIDB_BACKUP_V1\n");
    buf.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    buf.extend_from_slice(meta);
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(b"a");
    buf.extend_from_slice(&u64::MAX.to_le_bytes()); // content length
    std::fs::write(&archive, &buf).unwrap();

    let mgr = BackupManager::new(&data);
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mgr.verify_backup(&archive)));
    let verified = result.expect("verify_backup panicked on a crafted length field");
    assert!(verified.is_err());

    let restored = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        mgr.restore_backup(&archive, false)
    }));
    assert!(restored.expect("restore panicked").is_err());
    assert_eq!(
        std::fs::read_dir(&data).unwrap().count(),
        0,
        "nothing restored"
    );
}
