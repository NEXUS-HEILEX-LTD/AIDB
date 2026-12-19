//! Store statistics, export and import
//!
//! `aidb stats` and `aidb export` open the store read-only, so they also work while the
//! server is running (they see the store as of the moment they open it). `aidb import`
//! writes, so the server must be stopped first.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::Path;

use aidb_core::{MemoryObject, ScopeId};
use aidb_memory::{MemoryError, MemoryLayer, ScopeStore};
use aidb_storage::{cf, KvStore};

/// Boxed error for the CLI commands
pub type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

/// What `aidb stats` reports
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreStatistics {
    /// Live memories (not deleted, not expired)
    pub memories: usize,
    /// Soft-deleted memories still within their retention
    pub deleted: usize,
    /// Memories past their expiry, waiting for the cleanup to purge them
    pub expired: usize,
    /// Live memories per modality
    pub by_modality: BTreeMap<String, usize>,
    /// Live memories per scope id ("global" for the global scope)
    pub by_scope: BTreeMap<String, usize>,
    pub scopes: usize,
    pub agents: usize,
    pub policies: usize,
    pub audit_entries: usize,
    /// WAL segment files and their total size
    pub wal_segments: usize,
    pub wal_bytes: u64,
    /// Sequence of the last WAL checkpoint
    pub last_checkpoint: Option<u64>,
    /// Size of the RocksDB store on disk
    pub kv_bytes: u64,
}

/// Total size of the files under a directory
fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| {
                    let path = entry.path();
                    if path.is_dir() {
                        dir_size(&path)
                    } else {
                        entry.metadata().map(|m| m.len()).unwrap_or(0)
                    }
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Open a data directory's KV store read-only
pub fn open_read_only(data_dir: &Path) -> CliResult<KvStore> {
    let kv_dir = data_dir.join("kv");
    if !kv_dir.join("CURRENT").is_file() {
        return Err(format!(
            "No AIDB store at {} (run `aidb init` or pass --data-dir)",
            data_dir.display()
        )
        .into());
    }
    Ok(KvStore::open_read_only(&kv_dir)?)
}

/// Every memory in the store, deleted and expired ones included
fn all_memories(kv: &KvStore) -> CliResult<Vec<MemoryObject>> {
    let mut memories = Vec::new();
    for (key, value) in kv.scan_prefix(cf::MEMORY, b"")? {
        if key.len() != 16 {
            continue;
        }
        memories.push(serde_json::from_slice(&value)?);
    }
    Ok(memories)
}

/// Gather the statistics `aidb stats` prints
pub fn collect_stats(data_dir: &Path) -> CliResult<StoreStatistics> {
    let kv = open_read_only(data_dir)?;
    let mut stats = StoreStatistics::default();

    for memory in all_memories(&kv)? {
        if memory.deleted {
            stats.deleted += 1;
        } else if memory.is_expired() {
            stats.expired += 1;
        } else {
            stats.memories += 1;
            *stats
                .by_modality
                .entry(format!("{:?}", memory.modality))
                .or_default() += 1;
            *stats
                .by_scope
                .entry(ScopeStore::key_for(memory.scope_id))
                .or_default() += 1;
        }
    }
    stats.scopes = kv.scan_prefix(cf::SCOPES, b"")?.len();
    stats.agents = kv.scan_prefix(cf::AGENTS, b"")?.len();
    stats.policies = kv.scan_prefix(cf::POLICIES, b"")?.len();
    stats.audit_entries = kv.scan_prefix(cf::AUDIT, b"")?.len();
    stats.last_checkpoint = kv
        .get(cf::METADATA, b"wal:checkpoint_sequence")?
        .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_ref()).ok())
        .map(u64::from_le_bytes);

    let wal_dir = data_dir.join("wal");
    if let Ok(entries) = std::fs::read_dir(&wal_dir) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|e| e == "wal") {
                stats.wal_segments += 1;
                stats.wal_bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    stats.kv_bytes = dir_size(&data_dir.join("kv"));
    Ok(stats)
}

/// Write memories as JSON Lines (one memory object per line), for `aidb import`
///
/// Only memories in `scopes` are written when it is not empty. Deleted and expired memories
/// are left out unless `include_deleted`. Returns how many were written.
pub fn export_memories(
    data_dir: &Path,
    out: &mut dyn Write,
    scopes: &[ScopeId],
    include_deleted: bool,
) -> CliResult<usize> {
    let kv = open_read_only(data_dir)?;
    let mut written = 0;
    for memory in all_memories(&kv)? {
        if !scopes.is_empty() && !scopes.contains(&memory.scope_id) {
            continue;
        }
        if !include_deleted && (memory.deleted || memory.is_expired()) {
            continue;
        }
        serde_json::to_writer(&mut *out, &memory)?;
        out.write_all(b"\n")?;
        written += 1;
    }
    out.flush()?;
    Ok(written)
}

/// What `aidb import` did
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// New memories stored
    pub imported: usize,
    /// Memories whose id already existed and were replaced (with `replace`)
    pub replaced: usize,
    /// Memories whose id already existed and were left alone
    pub skipped_existing: usize,
    /// Memories skipped because the scope store does not know their scope, per scope id
    pub skipped_unknown_scope: BTreeMap<String, usize>,
}

/// Parse an import file: a JSON array of memory objects, or JSON Lines (one per line)
pub fn parse_memories(input: &mut dyn BufRead) -> CliResult<Vec<MemoryObject>> {
    let mut text = String::new();
    input.read_to_string(&mut text)?;
    if text.trim_start().starts_with('[') {
        return Ok(serde_json::from_str(&text)?);
    }
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(number, line)| {
            serde_json::from_str(line)
                .map_err(|e| format!("Line {}: not a memory object: {}", number + 1, e).into())
        })
        .collect()
}

/// Store memories from an export file
///
/// Each memory keeps its id, scope, author and content. A memory whose scope the scope store
/// does not know is skipped (create the scope first), as it could not be listed or reached.
/// A memory whose id already exists is skipped, or replaced with `replace`.
pub async fn import_memories(
    memory: &MemoryLayer,
    input: &mut dyn BufRead,
    replace: bool,
) -> CliResult<ImportReport> {
    let scopes = ScopeStore::new(std::sync::Arc::clone(memory.store().kv()));
    scopes.init_defaults()?;
    let mut report = ImportReport::default();

    for mut object in parse_memories(input)? {
        let scope_key = ScopeStore::key_for(object.scope_id);
        if scopes.get(&scope_key)?.is_none() {
            *report.skipped_unknown_scope.entry(scope_key).or_default() += 1;
            continue;
        }
        match memory.store().get(object.id).await? {
            Some(existing) if replace => {
                object.version = existing.version + 1;
                memory.store().update(object).await?;
                report.replaced += 1;
            }
            Some(_) => report.skipped_existing += 1,
            None => match memory.store().store(object).await {
                Ok(_) => report.imported += 1,
                // The store refuses to overwrite an id; one that appeared since the check
                // above counts as existing
                Err(MemoryError::MemoryExists { .. }) => report.skipped_existing += 1,
                Err(e) => return Err(e.into()),
            },
        }
    }
    memory.sync()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::AgentId;
    use aidb_memory::StoredScope;
    use std::io::BufReader;
    use tempfile::TempDir;

    async fn store_with(dir: &Path, texts: &[&str], scope: ScopeId) -> MemoryLayer {
        let memory = MemoryLayer::with_data_dir(dir).await.unwrap();
        for text in texts {
            memory
                .remember(MemoryObject::text(scope, AgentId::new(), *text))
                .await
                .unwrap();
        }
        memory
    }

    #[tokio::test]
    async fn test_export_then_import_round_trips_memories() {
        let source = TempDir::new().unwrap();
        let target = TempDir::new().unwrap();
        let memory = store_with(source.path(), &["one", "two", "three"], ScopeId::global()).await;
        let gone = memory
            .remember(MemoryObject::text(
                ScopeId::global(),
                AgentId::new(),
                "gone",
            ))
            .await
            .unwrap();
        memory.store().delete(gone).await.unwrap();

        // Export works while the store is open (read-only)
        let mut exported = Vec::new();
        let written = export_memories(source.path(), &mut exported, &[], false).unwrap();
        assert_eq!(written, 3);
        let mut with_deleted = Vec::new();
        assert_eq!(
            export_memories(source.path(), &mut with_deleted, &[], true).unwrap(),
            4
        );

        let target_memory = MemoryLayer::with_data_dir(target.path()).await.unwrap();
        let report = import_memories(&target_memory, &mut BufReader::new(&exported[..]), false)
            .await
            .unwrap();
        assert_eq!(report.imported, 3);
        // Importing again changes nothing, unless replacing
        let again = import_memories(&target_memory, &mut BufReader::new(&exported[..]), false)
            .await
            .unwrap();
        assert_eq!((again.imported, again.skipped_existing), (0, 3));
        let replaced = import_memories(&target_memory, &mut BufReader::new(&exported[..]), true)
            .await
            .unwrap();
        assert_eq!(replaced.replaced, 3);
        drop(target_memory);

        let stats = collect_stats(target.path()).unwrap();
        assert_eq!(stats.memories, 3);
        assert_eq!(stats.by_scope.get("global"), Some(&3));
        assert_eq!(stats.by_modality.get("Text"), Some(&3));
    }

    #[tokio::test]
    async fn test_import_skips_unknown_scopes_and_reads_json_arrays() {
        let source = TempDir::new().unwrap();
        let target = TempDir::new().unwrap();
        let known = ScopeId::new();
        let unknown = ScopeId::new();
        let memory = store_with(source.path(), &["known"], known).await;
        memory
            .remember(MemoryObject::text(unknown, AgentId::new(), "unknown"))
            .await
            .unwrap();
        let mut exported = Vec::new();
        export_memories(source.path(), &mut exported, &[], false).unwrap();
        // The same memories as one JSON array
        let objects: Vec<serde_json::Value> = String::from_utf8(exported)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let array = serde_json::to_vec(&objects).unwrap();

        let target_memory = MemoryLayer::with_data_dir(target.path()).await.unwrap();
        let scopes = ScopeStore::new(std::sync::Arc::clone(target_memory.store().kv()));
        scopes
            .store(&StoredScope::with_id(
                known.to_string(),
                "known".to_string(),
                "org".to_string(),
                Some("global".to_string()),
                String::new(),
            ))
            .unwrap();
        let report = import_memories(&target_memory, &mut BufReader::new(&array[..]), false)
            .await
            .unwrap();
        assert_eq!(report.imported, 1);
        assert_eq!(
            report.skipped_unknown_scope.get(&unknown.to_string()),
            Some(&1)
        );
    }

    #[tokio::test]
    async fn test_export_filters_by_scope() {
        let dir = TempDir::new().unwrap();
        let team = ScopeId::new();
        let memory = store_with(dir.path(), &["team note"], team).await;
        memory
            .remember(MemoryObject::text(
                ScopeId::global(),
                AgentId::new(),
                "global",
            ))
            .await
            .unwrap();
        let mut out = Vec::new();
        assert_eq!(
            export_memories(dir.path(), &mut out, &[team], false).unwrap(),
            1
        );
        assert!(String::from_utf8(out).unwrap().contains("team note"));
    }

    #[test]
    fn test_parse_reports_the_bad_line() {
        let input = "{}\n\nnot json\n";
        let err = parse_memories(&mut BufReader::new(input.as_bytes())).unwrap_err();
        assert!(err.to_string().starts_with("Line 1"), "{}", err);
    }
}
