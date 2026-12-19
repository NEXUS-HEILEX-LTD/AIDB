//! Memory Store - Persistent storage for memory objects
//!
//! The MemoryStore handles:
//! - Storing and retrieving MemoryObjects via RocksDB KV store
//! - Vector indexing via HNSW for similarity search
//! - Write-ahead logging for durability
//! - Scope-based partitioning and indexing

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::{Mutex, MutexGuard, RwLock};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use aidb_core::{MemoryId, MemoryObject, Modality, ScopeId, Vector};
use aidb_storage::{cf, EntryType, KvStore, WalConfig, WalReader, WalWriter};
use aidb_vector::{DistanceMetric, HnswConfig, HnswIndex, SearchResult};

use crate::error::{MemoryError, MemoryResult};

/// Configuration for the memory store
#[derive(Debug, Clone)]
pub struct MemoryStoreConfig {
    /// Path to the data directory
    pub data_dir: std::path::PathBuf,
    /// Vector dimensions for embeddings
    pub vector_dimensions: usize,
    /// HNSW M parameter (connections per node)
    pub hnsw_m: usize,
    /// HNSW ef_construction parameter
    pub hnsw_ef_construction: usize,
    /// HNSW ef_search parameter
    pub hnsw_ef_search: usize,
    /// Distance metric for vector search
    pub distance_metric: DistanceMetric,
    /// Enable write-ahead logging
    pub wal_enabled: bool,
    /// WAL segment size in bytes
    pub wal_segment_size: u64,
}

impl Default for MemoryStoreConfig {
    fn default() -> Self {
        Self {
            data_dir: std::path::PathBuf::from("./data"),
            vector_dimensions: 768, // Common embedding size (BERT, etc.)
            hnsw_m: 16,
            hnsw_ef_construction: 200,
            hnsw_ef_search: 50,
            distance_metric: DistanceMetric::Cosine,
            wal_enabled: true,
            wal_segment_size: 64 * 1024 * 1024, // 64MB segments
        }
    }
}

impl MemoryStoreConfig {
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            data_dir: data_dir.as_ref().to_path_buf(),
            ..Default::default()
        }
    }

    pub fn with_dimensions(mut self, dimensions: usize) -> Self {
        self.vector_dimensions = dimensions;
        self
    }

    pub fn with_metric(mut self, metric: DistanceMetric) -> Self {
        self.distance_metric = metric;
        self
    }

    pub fn with_wal(mut self, enabled: bool) -> Self {
        self.wal_enabled = enabled;
        self
    }

    pub fn with_wal_segment_size(mut self, size: u64) -> Self {
        self.wal_segment_size = size;
        self
    }
}

/// Query for searching memories
#[derive(Debug, Clone)]
pub struct MemoryQuery {
    /// Text search query
    pub text: Option<String>,
    /// Vector for similarity search
    pub vector: Option<Vector>,
    /// Filter by modality
    pub modality: Option<Modality>,
    /// Filter by scope IDs
    pub scopes: Vec<ScopeId>,
    /// Maximum results
    pub limit: usize,
    /// Offset for pagination
    pub offset: usize,
    /// Include deleted items
    pub include_deleted: bool,
    /// Minimum similarity score (for vector search)
    pub min_score: Option<f32>,
}

impl MemoryQuery {
    /// Create a text search query
    pub fn text(query: impl Into<String>) -> Self {
        Self {
            text: Some(query.into()),
            vector: None,
            modality: None,
            scopes: Vec::new(),
            limit: 10,
            offset: 0,
            include_deleted: false,
            min_score: None,
        }
    }

    /// Create a vector similarity query
    pub fn vector(embedding: Vector) -> Self {
        Self {
            text: None,
            vector: Some(embedding),
            modality: None,
            scopes: Vec::new(),
            limit: 10,
            offset: 0,
            include_deleted: false,
            min_score: Some(0.7),
        }
    }

    /// Create an empty query (returns all)
    pub fn all() -> Self {
        Self {
            text: None,
            vector: None,
            modality: None,
            scopes: Vec::new(),
            limit: 100,
            offset: 0,
            include_deleted: false,
            min_score: None,
        }
    }

    /// Filter by modality
    pub fn with_modality(mut self, modality: Modality) -> Self {
        self.modality = Some(modality);
        self
    }

    /// Filter by scopes
    pub fn with_scopes(mut self, scopes: Vec<ScopeId>) -> Self {
        self.scopes = scopes;
        self
    }

    /// Set result limit
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }

    /// Set result offset
    pub fn with_offset(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }

    /// Include deleted items
    pub fn with_deleted(mut self, include: bool) -> Self {
        self.include_deleted = include;
        self
    }

    /// Set minimum similarity score
    pub fn with_min_score(mut self, score: f32) -> Self {
        self.min_score = Some(score);
        self
    }
}

impl Default for MemoryQuery {
    fn default() -> Self {
        Self::all()
    }
}

/// Number of lock stripes used to serialize read-modify-write per memory ID
const LOCK_STRIPES: usize = 64;

/// How long a soft-deleted memory is kept before cleanup purges it
const DELETED_TTL_DAYS: i64 = 30;

/// Shortest word the keyword index holds (in bytes)
const MIN_INDEXED_WORD_LEN: usize = 2;

/// Split text into lowercase words for the keyword index: runs of letters and digits, so
/// punctuation never sticks to a word ("mode." and "(mode)" both index "mode")
fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The words of `text` the keyword index holds
fn indexed_words(text: &str) -> impl Iterator<Item = String> {
    tokenize(text)
        .into_iter()
        .filter(|word| word.len() >= MIN_INDEXED_WORD_LEN)
}

/// Inverted keyword index with a reverse map, so removing a memory costs only its own words
#[derive(Default)]
struct TextIndex {
    postings: HashMap<String, BTreeSet<MemoryId>>,
    words_by_memory: HashMap<MemoryId, Vec<String>>,
}

impl TextIndex {
    fn add(&mut self, id: MemoryId, text: &str) {
        self.remove(id);
        let mut words: Vec<String> = indexed_words(text).collect();
        words.sort_unstable();
        words.dedup();
        for word in &words {
            self.postings.entry(word.clone()).or_default().insert(id);
        }
        self.words_by_memory.insert(id, words);
    }

    fn remove(&mut self, id: MemoryId) {
        if let Some(words) = self.words_by_memory.remove(&id) {
            for word in words {
                if let Some(ids) = self.postings.get_mut(&word) {
                    ids.remove(&id);
                    if ids.is_empty() {
                        self.postings.remove(&word);
                    }
                }
            }
        }
    }

    /// Candidates ranked by the number of distinct query words they contain
    fn search(&self, query: &str) -> Vec<(MemoryId, f32)> {
        let mut words = tokenize(query);
        words.sort_unstable();
        words.dedup();

        let mut scores: HashMap<MemoryId, f32> = HashMap::new();
        for word in &words {
            if let Some(ids) = self.postings.get(word) {
                for id in ids {
                    *scores.entry(*id).or_default() += 1.0;
                }
            }
        }

        let mut results: Vec<(MemoryId, f32)> = scores.into_iter().collect();
        results.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.cmp(&b.0))
        });
        results
    }

    fn term_count(&self) -> usize {
        self.postings.len()
    }
}

/// A memory belongs in the in-memory indexes: not soft-deleted and not expired
fn is_live(memory: &MemoryObject) -> bool {
    !memory.deleted && !memory.is_expired()
}

fn encode(memory: &MemoryObject) -> MemoryResult<Vec<u8>> {
    serde_json::to_vec(memory)
        .map_err(|e| MemoryError::Internal(format!("Serialization error: {}", e)))
}

fn decode(bytes: &[u8]) -> MemoryResult<MemoryObject> {
    serde_json::from_slice(bytes)
        .map_err(|e| MemoryError::Internal(format!("Deserialization error: {}", e)))
}

/// Payload of a MemoryDelete entry: the id (16 bytes) and the version the delete produced
/// (8 bytes, big-endian). Older WALs hold only the 16-byte id.
fn encode_delete_payload(id: MemoryId, version: u64) -> Bytes {
    let mut v = Vec::with_capacity(24);
    v.extend_from_slice(id.0.as_bytes());
    v.extend_from_slice(&version.to_be_bytes());
    Bytes::from(v)
}

/// Decode a MemoryDelete (or MemoryPurge) payload: the id, and the version when present
fn decode_delete_payload(payload: &[u8]) -> Option<(MemoryId, Option<u64>)> {
    let id = Uuid::from_slice(payload.get(..16)?).ok().map(MemoryId)?;
    match payload.len() {
        16 => Some((id, None)),
        24 => {
            let mut b = [0u8; 8];
            b.copy_from_slice(&payload[16..24]);
            Some((id, Some(u64::from_be_bytes(b))))
        }
        _ => None,
    }
}

/// Mark a memory deleted at `version` and start its retention period
fn soft_delete_in_place(memory: &mut MemoryObject, version: u64) {
    let now = chrono::Utc::now();
    memory.deleted = true;
    memory.updated_at = now;
    memory.version = version;
    if memory.expires_at.is_none() {
        memory.expires_at = Some(now + chrono::Duration::days(DELETED_TTL_DAYS));
    }
}

/// Memory store backed by RocksDB, HNSW, and WAL
///
/// # Consistency model
///
/// - Every mutation of a memory runs under a per-ID lock stripe, so read-modify-write
///   sequences (version checks, access tracking, deletes, decay refreshes) are atomic with
///   respect to each other.
/// - Mutations are appended to the WAL before the KV store is written. On startup the WAL
///   entries after the last checkpoint are replayed; replay is version-aware and idempotent.
/// - The in-memory indexes (scope, keyword, vector) hold exactly the live memories: not
///   soft-deleted and, when they were indexed, not expired. Queries that ask for deleted
///   memories scan the KV store instead.
pub struct MemoryStore {
    /// RocksDB key-value store
    kv: Arc<KvStore>,
    /// HNSW vector index: one vector (the primary embedding) per live memory
    vector_index: Arc<HnswIndex>,
    /// Write-ahead log (optional)
    wal: Option<Arc<WalWriter>>,
    /// Scope index: ScopeId -> live memories in that scope
    scope_index: RwLock<HashMap<ScopeId, BTreeSet<MemoryId>>>,
    /// Keyword index over live memories
    text_index: RwLock<TextIndex>,
    /// Held (shared) by each write across its WAL append and KV write, and exclusively by a
    /// WAL checkpoint, so a checkpoint never lands between the two
    checkpoint_lock: RwLock<()>,
    /// Lock stripes for per-memory read-modify-write
    locks: Vec<Mutex<()>>,
    /// Configuration
    config: MemoryStoreConfig,
    /// Storage owned by stores created with [`MemoryStore::new`]. Declared last, so it is
    /// deleted only after the KV store and the WAL are closed.
    _temp_dir: Option<tempfile::TempDir>,
}

impl MemoryStore {
    /// Create a throwaway memory store backed by a temporary directory, which is deleted
    /// when the store is dropped
    pub async fn new() -> MemoryResult<Self> {
        let temp_dir = tempfile::Builder::new()
            .prefix("aidb-")
            .tempdir()
            .map_err(|e| MemoryError::Internal(format!("Failed to create temp dir: {}", e)))?;

        let mut store = Self::with_config(MemoryStoreConfig::new(temp_dir.path())).await?;
        store._temp_dir = Some(temp_dir);
        Ok(store)
    }

    /// Create a new memory store with custom configuration
    pub async fn with_config(config: MemoryStoreConfig) -> MemoryResult<Self> {
        // Create data directory if needed
        std::fs::create_dir_all(&config.data_dir)
            .map_err(|e| MemoryError::Internal(format!("Failed to create data dir: {}", e)))?;

        // Open KV store
        let kv_path = config.data_dir.join("kv");
        let kv = Arc::new(KvStore::open(&kv_path)?);

        // Open WAL if enabled (this also cuts off a torn tail left by a crash)
        let wal = if config.wal_enabled {
            let wal_path = config.data_dir.join("wal");
            let wal_config = WalConfig::new(&wal_path).with_segment_size(config.wal_segment_size);
            let wal_writer = WalWriter::open(wal_config)?;
            Some(Arc::new(wal_writer))
        } else {
            None
        };

        // Create HNSW index
        let hnsw_config = HnswConfig {
            dimensions: config.vector_dimensions,
            m: config.hnsw_m,
            m0: config.hnsw_m * 2,
            ef_construction: config.hnsw_ef_construction,
            ef_search: config.hnsw_ef_search,
            metric: config.distance_metric,
            max_elements: 10_000_000,
        };
        let vector_index = Arc::new(HnswIndex::new(hnsw_config));

        let store = Self {
            kv,
            vector_index,
            wal,
            scope_index: RwLock::new(HashMap::new()),
            text_index: RwLock::new(TextIndex::default()),
            checkpoint_lock: RwLock::new(()),
            locks: (0..LOCK_STRIPES).map(|_| Mutex::new(())).collect(),
            config,
            _temp_dir: None,
        };

        // Apply WAL entries that may not have reached the KV store
        store.replay_wal().await?;

        // Rebuild indexes from persisted data
        store.rebuild_indexes().await?;

        info!("Memory store initialized at {:?}", store.config.data_dir);
        Ok(store)
    }

    /// Lock the stripe that guards `id`
    fn lock(&self, id: MemoryId) -> MutexGuard<'_, ()> {
        let idx = (id.0.as_u128() % LOCK_STRIPES as u128) as usize;
        self.locks[idx].lock()
    }

    /// Read a memory from the KV store (no locking)
    fn load(&self, id: MemoryId) -> MemoryResult<Option<MemoryObject>> {
        match self.kv.get(cf::MEMORY, id.0.as_bytes())? {
            Some(data) => Ok(Some(decode(&data)?)),
            None => Ok(None),
        }
    }

    /// Replay WAL entries to recover state after a crash
    ///
    /// Entries before the last checkpoint are already in the KV store and are skipped. Replay
    /// is version-aware, so it never rolls a memory back. Corrupt WAL data is reported and
    /// skipped: reading resumes at the next segment.
    async fn replay_wal(&self) -> MemoryResult<()> {
        let wal_path = self.config.data_dir.join("wal");
        if !wal_path.exists() {
            return Ok(());
        }

        // Everything before the last checkpoint is already in the KV store
        let mut checkpoint = self.last_checkpoint()?;
        if let (Some(cp), Some(wal)) = (checkpoint, self.wal.as_ref()) {
            if wal.current_sequence() <= cp {
                warn!(
                    "The WAL ends at sequence {} but the recorded checkpoint is {}: the WAL was \
                     reset, so all of it is replayed",
                    wal.current_sequence(),
                    cp
                );
                checkpoint = None;
            }
        }

        let mut reader = WalReader::open(&wal_path)?;
        if let Some(cp) = checkpoint {
            reader = reader.from_sequence(cp.saturating_add(1));
        }

        let mut replayed = 0u64;
        let mut unreadable = 0u64;
        let mut corrupt = 0u64;

        for result in reader {
            // The KV store is durable on its own; the WAL only covers a crash between the two
            // writes. Corrupt WAL data (such as entries older versions overwrote on reopen)
            // must not keep the store from opening, so it is reported and skipped.
            let entry = match result {
                Ok(entry) => entry,
                Err(e) => {
                    corrupt += 1;
                    error!("Corrupt WAL data skipped during recovery: {}", e);
                    continue;
                }
            };
            let seq = entry.header.sequence;

            match entry.header.entry_type {
                EntryType::MemoryWrite => match decode(&entry.payload) {
                    Ok(memory) => {
                        if self.replay_write(&memory)? {
                            replayed += 1;
                        }
                    }
                    Err(e) => {
                        unreadable += 1;
                        warn!("Skipping unreadable WAL write at sequence {}: {}", seq, e);
                    }
                },
                EntryType::MemoryDelete => match decode_delete_payload(&entry.payload) {
                    Some((id, version)) => {
                        if self.replay_delete(id, version)? {
                            replayed += 1;
                        }
                    }
                    None => {
                        unreadable += 1;
                        warn!("Skipping malformed WAL delete at sequence {}", seq);
                    }
                },
                EntryType::MemoryPurge => match decode_delete_payload(&entry.payload) {
                    // A purge is permanent: drop the memory the earlier writes re-created
                    Some((id, _)) => {
                        if self.kv.get(cf::MEMORY, id.0.as_bytes())?.is_some() {
                            self.kv.delete(cf::MEMORY, id.0.as_bytes())?;
                            replayed += 1;
                        }
                    }
                    None => {
                        unreadable += 1;
                        warn!("Skipping malformed WAL purge at sequence {}", seq);
                    }
                },
                _ => {
                    // Other entry types (ScopeCreate, etc.) not handled in memory store
                    debug!("Skipping WAL entry type {:?}", entry.header.entry_type);
                }
            }
        }

        if replayed > 0 {
            info!("Replayed {} WAL entries during recovery", replayed);
        }
        if unreadable > 0 {
            warn!(
                "{} WAL entries could not be decoded and were skipped",
                unreadable
            );
        }
        if corrupt > 0 {
            error!(
                "{} corrupt WAL region(s) skipped in {:?}; data already in the KV store is \
                 unaffected",
                corrupt, wal_path
            );
        }

        Ok(())
    }

    /// Apply a logged write unless the stored copy is already as new (a crash between the
    /// WAL append and the KV write leaves the KV store without it, or with an older version)
    fn replay_write(&self, memory: &MemoryObject) -> MemoryResult<bool> {
        let key = memory.id.0.as_bytes();
        if let Some(existing) = self.kv.get(cf::MEMORY, key)? {
            if let Ok(existing) = decode(&existing) {
                if existing.version >= memory.version {
                    return Ok(false);
                }
            }
        }
        self.kv.put(cf::MEMORY, key, &encode(memory)?)?;
        Ok(true)
    }

    /// Apply a logged soft-delete unless the stored copy already reflects it
    fn replay_delete(&self, id: MemoryId, version: Option<u64>) -> MemoryResult<bool> {
        let Some(mut memory) = self.load(id)? else {
            return Ok(false);
        };
        let applies = match version {
            // Only a stored copy older than the delete gets it: a memory restored or updated
            // after the delete keeps its newer state
            Some(v) => memory.version < v,
            // Records from older versions carry no version
            None => !memory.deleted,
        };
        if !applies {
            return Ok(false);
        }
        let new_version = version.unwrap_or_else(|| memory.version.saturating_add(1));
        soft_delete_in_place(&mut memory, new_version);
        self.kv
            .put(cf::MEMORY, id.0.as_bytes(), &encode(&memory)?)?;
        Ok(true)
    }

    /// Rebuild in-memory indexes from KV store
    async fn rebuild_indexes(&self) -> MemoryResult<()> {
        let entries = self.kv.scan_prefix(cf::MEMORY, b"")?;

        let mut count = 0;
        let mut unreadable = 0;

        for (_key, value) in entries {
            match decode(&value) {
                Ok(memory) => {
                    if is_live(&memory) {
                        self.index_memory(&memory);
                        count += 1;
                    }
                }
                Err(e) => {
                    unreadable += 1;
                    warn!(
                        "Skipping unreadable memory record during index rebuild: {}",
                        e
                    );
                }
            }
        }

        if count > 0 {
            info!("Rebuilt indexes for {} memories", count);
        }
        if unreadable > 0 {
            warn!("{} memory records could not be decoded", unreadable);
        }

        Ok(())
    }

    /// Add a live memory to every index (nothing for deleted or expired memories)
    fn index_memory(&self, memory: &MemoryObject) {
        if !is_live(memory) {
            return;
        }

        self.scope_index
            .write()
            .entry(memory.scope_id)
            .or_default()
            .insert(memory.id);

        if let Some(text) = memory.as_text() {
            self.text_index.write().add(memory.id, text);
        }

        // The vector index holds one vector per memory: the primary embedding
        if let Some(embedding) = memory.embeddings.first() {
            if let Err(e) = self
                .vector_index
                .insert(memory.id.0, embedding.values.clone())
            {
                warn!("Failed to index vector for {}: {}", memory.id, e);
            }
        }
    }

    /// Remove a memory from the scope and keyword indexes
    fn unindex_scope_and_text(&self, memory: &MemoryObject) {
        {
            let mut scope_index = self.scope_index.write();
            if let Some(ids) = scope_index.get_mut(&memory.scope_id) {
                ids.remove(&memory.id);
                if ids.is_empty() {
                    scope_index.remove(&memory.scope_id);
                }
            }
        }
        self.text_index.write().remove(memory.id);
    }

    /// Remove a memory from every index
    fn unindex_memory(&self, memory: &MemoryObject) {
        self.unindex_scope_and_text(memory);
        self.vector_index.delete(memory.id.0);
    }

    /// Store a new memory object
    ///
    /// Fails with [`MemoryError::MemoryExists`] if a memory with the same ID already exists
    /// (deleted or not); use [`update`](Self::update) to change one.
    pub async fn store(&self, memory: MemoryObject) -> MemoryResult<MemoryId> {
        let id = memory.id;
        let value = encode(&memory)?;

        let _guard = self.lock(id);
        if self.kv.get(cf::MEMORY, id.0.as_bytes())?.is_some() {
            return Err(MemoryError::MemoryExists { id: id.0 });
        }

        // Write to WAL first (for durability), then to the KV store
        let key = id.0.as_bytes().to_vec();
        self.log_and_apply(EntryType::MemoryWrite, Bytes::from(value.clone()), || {
            self.kv.put(cf::MEMORY, &key, &value)
        })?;

        self.index_memory(&memory);

        debug!("Stored memory {} in scope {:?}", id, memory.scope_id);
        Ok(id)
    }

    /// Append a WAL entry (when the WAL is enabled), then apply the change to the KV store
    fn log_and_apply(
        &self,
        entry_type: EntryType,
        payload: Bytes,
        apply: impl FnOnce() -> aidb_storage::StorageResult<()>,
    ) -> MemoryResult<()> {
        let _no_checkpoint = self.checkpoint_lock.read();
        if let Some(ref wal) = self.wal {
            wal.append(entry_type, payload)?;
        }
        apply()?;
        Ok(())
    }

    /// The sequence of the last WAL checkpoint: every WAL entry before it is in the KV store
    pub fn last_checkpoint(&self) -> MemoryResult<Option<u64>> {
        Ok(self
            .kv
            .get(cf::METADATA, CHECKPOINT_KEY)?
            .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_ref()).ok())
            .map(u64::from_le_bytes))
    }

    /// Checkpoint the WAL and delete segments it no longer needs
    ///
    /// Every write applied so far is synced in the KV store, a checkpoint entry starts a new
    /// WAL segment, and startup replay skips everything before it from then on. Sealed
    /// segments last written more than `retention` ago are deleted; keep them as long as
    /// point-in-time recovery from your oldest backup needs them. Does nothing when nothing
    /// was written since the last checkpoint, or when the WAL is disabled.
    pub fn checkpoint_wal(&self, retention: std::time::Duration) -> MemoryResult<WalCheckpoint> {
        let Some(ref wal) = self.wal else {
            return Ok(WalCheckpoint::default());
        };
        let _no_writes = self.checkpoint_lock.write();

        let last = self.last_checkpoint()?;
        let sequence = if last.is_some_and(|cp| wal.current_sequence() <= cp + 1) {
            None
        } else {
            self.kv.sync_wal()?;
            let sequence = wal.checkpoint()?;
            self.kv
                .put(cf::METADATA, CHECKPOINT_KEY, &sequence.to_le_bytes())?;
            Some(sequence)
        };

        let cutoff = std::time::SystemTime::now()
            .checked_sub(retention)
            .unwrap_or(std::time::UNIX_EPOCH);
        let removed_segments = wal.remove_sealed_segments(Some(cutoff))?;
        Ok(WalCheckpoint {
            sequence,
            removed_segments,
        })
    }

    /// Get a memory by ID
    pub async fn get(&self, id: MemoryId) -> MemoryResult<Option<MemoryObject>> {
        self.load(id)
    }

    /// Get a memory by ID and update access tracking metadata
    ///
    /// This updates:
    /// - `last_accessed` timestamp
    /// - `access_count` (incremented)
    /// - `decay_score` and `compression_tier` (recalculated based on the new access)
    ///
    /// Use this when the memory is being actively accessed/read by an agent. Access metadata
    /// is not versioned and not written to the WAL.
    pub async fn get_and_track(&self, id: MemoryId) -> MemoryResult<Option<MemoryObject>> {
        let _guard = self.lock(id);

        let Some(mut memory) = self.load(id)? else {
            return Ok(None);
        };

        // Update access metadata
        memory.last_accessed = chrono::Utc::now();
        memory.access_count = memory.access_count.saturating_add(1);

        // Recalculate decay score and tier based on new access
        let config = crate::decay::DecayConfig::default();
        memory.decay_score = crate::decay::calculate_decay_score(
            &memory.entity_type,
            memory.last_accessed,
            memory.access_count,
            &config,
        );
        memory.compression_tier = crate::decay::determine_tier(memory.decay_score, &config);

        // Persist updated metadata under the lock, so it cannot clobber a concurrent update.
        // Access statistics need no fsync per read: losing the last few on power loss is
        // acceptable.
        self.kv
            .put_relaxed(cf::MEMORY, id.0.as_bytes(), &encode(&memory)?)?;

        Ok(Some(memory))
    }

    /// Update a memory object
    ///
    /// `memory.version` must be exactly one greater than the stored version (optimistic
    /// concurrency); the check and the write are atomic.
    pub async fn update(&self, memory: MemoryObject) -> MemoryResult<()> {
        let id = memory.id;
        let _guard = self.lock(id);

        let existing = self.load(id)?.ok_or_else(|| MemoryError::not_found(id.0))?;
        let expected = existing.version.checked_add(1).ok_or_else(|| {
            MemoryError::internal(format!("Version counter overflow for memory {}", id))
        })?;
        if memory.version != expected {
            return Err(MemoryError::version_conflict(expected, memory.version));
        }

        let value = encode(&memory)?;

        // Write to WAL first, then the KV store
        let key = id.0.as_bytes().to_vec();
        self.log_and_apply(EntryType::MemoryWrite, Bytes::from(value.clone()), || {
            self.kv.put(cf::MEMORY, &key, &value)
        })?;

        // Re-index only after the write succeeded
        let (was_live, now_live) = (is_live(&existing), is_live(&memory));
        self.unindex_scope_and_text(&existing);
        if now_live {
            self.scope_index
                .write()
                .entry(memory.scope_id)
                .or_default()
                .insert(id);
            if let Some(text) = memory.as_text() {
                self.text_index.write().add(id, text);
            }
        }
        if was_live != now_live || existing.embeddings.first() != memory.embeddings.first() {
            self.vector_index.delete(id.0);
            if now_live {
                if let Some(embedding) = memory.embeddings.first() {
                    if let Err(e) = self.vector_index.insert(id.0, embedding.values.clone()) {
                        warn!("Failed to re-index vector for {}: {}", id, e);
                    }
                }
            }
        }

        debug!("Updated memory {}", id);
        Ok(())
    }

    /// Soft-delete a memory
    ///
    /// The memory is kept for `DELETED_TTL_DAYS` (unless it expires sooner), then purged by
    /// [`cleanup_expired`](Self::cleanup_expired). Deleting a deleted memory changes nothing.
    pub async fn delete(&self, id: MemoryId) -> MemoryResult<()> {
        let _guard = self.lock(id);

        let mut memory = self.load(id)?.ok_or_else(|| MemoryError::not_found(id.0))?;
        if memory.deleted {
            return Ok(());
        }

        let new_version = memory.version.saturating_add(1);
        soft_delete_in_place(&mut memory, new_version);

        // Write the delete marker (with the version it produced) to the WAL first, then
        // store the updated memory
        let key = id.0.as_bytes().to_vec();
        let value = encode(&memory)?;
        self.log_and_apply(
            EntryType::MemoryDelete,
            encode_delete_payload(id, new_version),
            || self.kv.put(cf::MEMORY, &key, &value),
        )?;

        // Deleted memories leave every index, as a reopened store would skip them
        self.unindex_memory(&memory);

        debug!("Soft-deleted memory {}", id);
        Ok(())
    }

    /// Hard-delete a memory (permanent removal)
    ///
    /// A purge record goes to the WAL first, so replaying the WAL on the next start removes
    /// the memory again instead of re-creating it from its earlier write records.
    pub async fn purge(&self, id: MemoryId) -> MemoryResult<()> {
        let _guard = self.lock(id);

        let memory = self.load(id)?.ok_or_else(|| MemoryError::not_found(id.0))?;

        // Log the purge, then remove it from the KV store
        let key = id.0.as_bytes();
        self.log_and_apply(EntryType::MemoryPurge, Bytes::from(key.to_vec()), || {
            self.kv.delete(cf::MEMORY, key)
        })?;

        self.unindex_memory(&memory);

        debug!("Purged memory {}", id);
        Ok(())
    }

    /// Query memories
    pub async fn query(&self, query: MemoryQuery) -> MemoryResult<Vec<MemoryObject>> {
        // Saturating: a huge limit or offset must not overflow
        let wanted = query.limit.saturating_add(query.offset);
        let query_words: Vec<String> = query.text.as_deref().map(tokenize).unwrap_or_default();

        // Determine search strategy. The indexes only hold live memories, so queries that
        // include deleted memories scan the KV store instead.
        let mut needs_text_filter = false;
        let candidate_ids: Vec<MemoryId> = if let Some(ref embedding) = query.vector {
            // Vector similarity search via HNSW (over-fetch for filtering)
            let search_limit = wanted.saturating_mul(2).max(1);
            let results = self.vector_index.search(&embedding.values, search_limit);

            results
                .iter()
                .filter(|r| {
                    // Convert distance to similarity score
                    let score = 1.0 - r.distance.min(2.0) / 2.0;
                    query.min_score.map(|min| score >= min).unwrap_or(true)
                })
                .map(|r| MemoryId(r.id))
                .collect()
        } else if let Some(ref text) = query.text {
            if query.include_deleted {
                needs_text_filter = true;
                self.scan_all_ids()?
            } else {
                self.text_index
                    .read()
                    .search(text)
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect()
            }
        } else if !query.scopes.is_empty() && !query.include_deleted {
            // Scope-based lookup
            let scope_index = self.scope_index.read();
            query
                .scopes
                .iter()
                .filter_map(|scope_id| scope_index.get(scope_id))
                .flat_map(|ids| ids.iter().copied())
                .collect()
        } else {
            // Full scan (expensive, avoid in production)
            self.scan_all_ids()?
        };

        // Fetch and filter candidates
        let mut results: Vec<(MemoryObject, f32)> = Vec::new();

        for id in candidate_ids {
            let Some(memory) = self.load(id)? else {
                continue;
            };

            // Skip deleted unless requested
            if memory.deleted && !query.include_deleted {
                continue;
            }

            // Skip expired
            if memory.is_expired() {
                continue;
            }

            // Filter by modality
            if let Some(modality) = query.modality {
                if memory.modality != modality {
                    continue;
                }
            }

            // Filter by scope
            if !query.scopes.is_empty() && !query.scopes.contains(&memory.scope_id) {
                continue;
            }

            // Text queries over a full scan must match an indexed word, as index lookups do
            if needs_text_filter {
                let words: HashSet<String> = memory
                    .as_text()
                    .map(indexed_words)
                    .into_iter()
                    .flatten()
                    .collect();
                if !query_words.iter().any(|w| words.contains(w)) {
                    continue;
                }
            }

            // Calculate score
            let score = self.calculate_score(&memory, &query, &query_words);

            // Filter by minimum score
            if let Some(min_score) = query.min_score {
                if score < min_score {
                    continue;
                }
            }

            results.push((memory, score));
        }

        // Sort by score descending; ties by id so pagination is stable
        results.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.id.cmp(&b.0.id))
        });

        // Apply pagination
        let results: Vec<MemoryObject> = results
            .into_iter()
            .skip(query.offset)
            .take(query.limit)
            .map(|(m, _)| m)
            .collect();

        Ok(results)
    }

    /// Get memories by scope
    pub async fn get_by_scope(&self, scope_id: ScopeId) -> MemoryResult<Vec<MemoryObject>> {
        let ids: Vec<MemoryId> = self
            .scope_index
            .read()
            .get(&scope_id)
            .map(|ids| ids.iter().copied().collect())
            .unwrap_or_default();

        let mut results = Vec::new();
        for id in ids {
            if let Some(memory) = self.load(id)? {
                if !memory.deleted && !memory.is_expired() {
                    results.push(memory);
                }
            }
        }

        Ok(results)
    }

    /// Vector similarity search
    pub fn search_similar(&self, embedding: &[f32], k: usize) -> Vec<SearchResult> {
        self.vector_index.search(embedding, k)
    }

    /// Scan all memory IDs (expensive operation)
    fn scan_all_ids(&self) -> MemoryResult<Vec<MemoryId>> {
        let entries = self.kv.scan_prefix(cf::MEMORY, b"")?;

        Ok(entries
            .iter()
            .filter_map(|(key, _)| Uuid::from_slice(key).ok().map(MemoryId))
            .collect())
    }

    /// Calculate relevance score for a memory
    ///
    /// Combined score: 70% similarity + 30% decay
    /// This prioritizes relevant content while also favoring frequently accessed memories.
    fn calculate_score(
        &self,
        memory: &MemoryObject,
        query: &MemoryQuery,
        query_words: &[String],
    ) -> f32 {
        const SIMILARITY_WEIGHT: f32 = 0.7;
        const DECAY_WEIGHT: f32 = 0.3;

        let mut similarity_score = 1.0;

        // Text matching: the share of query words present in the memory
        if let (Some(_), Some(memory_text)) = (&query.text, memory.as_text()) {
            let memory_words: HashSet<String> = tokenize(memory_text).into_iter().collect();

            let mut text_score = 0.0;
            for word in query_words {
                if memory_words.contains(word) {
                    text_score += 1.0 / query_words.len() as f32;
                }
            }
            similarity_score *= text_score.max(0.1);
        }

        // Vector similarity
        if let Some(query_vector) = &query.vector {
            if !memory.embeddings.is_empty() {
                let max_similarity = memory
                    .embeddings
                    .iter()
                    .map(|e| cosine_similarity(&query_vector.values, &e.values))
                    .fold(0.0_f32, |a, b| a.max(b));
                similarity_score *= max_similarity;
            }
        }

        // Recency boost (applied to similarity score); a creation time in the future counts
        // as brand new
        let age_hours = (chrono::Utc::now() - memory.created_at).num_hours().max(0) as f32;
        let recency_factor = 1.0 / (1.0 + (age_hours / 168.0));
        similarity_score *= 1.0 + (0.1 * recency_factor);

        // Combine similarity score with decay score, so memories with higher decay scores
        // (fresher/more accessed) rank higher. The decay score is clamped, so a stored
        // out-of-range value cannot dominate the ranking.
        let decay = if memory.decay_score.is_finite() {
            memory.decay_score.clamp(0.0, 1.0)
        } else {
            0.0
        };
        (SIMILARITY_WEIGHT * similarity_score) + (DECAY_WEIGHT * decay)
    }

    /// Number of live memories in each scope that holds any
    pub fn scope_counts(&self) -> HashMap<ScopeId, usize> {
        self.scope_index
            .read()
            .iter()
            .map(|(scope, ids)| (*scope, ids.len()))
            .filter(|(_, count)| *count > 0)
            .collect()
    }

    /// Check that the store can serve requests: the KV store answers a read, and the WAL
    /// directory (when the WAL is enabled) exists
    pub fn health_check(&self) -> MemoryResult<StoreHealth> {
        self.kv.get(cf::METADATA, b"health-probe")?;
        let wal = match &self.wal {
            Some(wal) => {
                let wal_dir = self.config.data_dir.join("wal");
                if !wal_dir.is_dir() {
                    return Err(MemoryError::Internal(format!(
                        "WAL directory {:?} is missing",
                        wal_dir
                    )));
                }
                Some(wal.current_sequence())
            }
            None => None,
        };
        Ok(StoreHealth { wal_sequence: wal })
    }

    /// Get store statistics
    pub fn stats(&self) -> StoreStats {
        let (scopes, total) = {
            let scope_index = self.scope_index.read();
            (
                scope_index.len(),
                scope_index.values().map(|ids| ids.len()).sum(),
            )
        };
        let text_terms = self.text_index.read().term_count();
        let vector_count = self.vector_index.len();

        StoreStats {
            total,
            scopes,
            text_terms,
            vector_count,
            ..Default::default()
        }
    }

    /// Recompute every memory's decay score and tier (Hot, Warm, Cold)
    ///
    /// Scores fall with time since the last access, so they are refreshed periodically.
    /// Only memories whose tier changed or whose score moved by 0.01 or more are written.
    /// Like access tracking, this bookkeeping is not logged to the WAL. Each memory is
    /// re-read under its lock, so a refresh never writes back a copy older than a concurrent
    /// update.
    pub fn refresh_decay(&self, config: &crate::decay::DecayConfig) -> MemoryResult<TierCounts> {
        let mut counts = TierCounts::default();
        for (key, _) in self.kv.scan_prefix(cf::MEMORY, b"")? {
            let Ok(uuid) = Uuid::from_slice(&key) else {
                continue;
            };
            let id = MemoryId(uuid);
            let _guard = self.lock(id);
            let Some(mut memory) = self.load(id).ok().flatten() else {
                continue;
            };
            if memory.deleted {
                continue;
            }
            let score = crate::decay::calculate_decay_score(
                &memory.entity_type,
                memory.last_accessed,
                memory.access_count,
                config,
            );
            let tier = crate::decay::determine_tier(score, config);
            match tier {
                aidb_core::CompressionTier::Hot => counts.hot += 1,
                aidb_core::CompressionTier::Warm => counts.warm += 1,
                aidb_core::CompressionTier::Cold => counts.cold += 1,
            }
            if tier != memory.compression_tier || (score - memory.decay_score).abs() >= 0.01 {
                memory.decay_score = score;
                memory.compression_tier = tier;
                self.kv
                    .put_relaxed(cf::MEMORY, id.0.as_bytes(), &encode(&memory)?)?;
                counts.updated += 1;
            }
        }
        Ok(counts)
    }

    /// Permanently remove memories whose TTL has passed (including soft-deleted memories
    /// past their retention period). Returns how many were purged.
    pub async fn cleanup_expired(&self) -> usize {
        let mut to_purge: Vec<MemoryId> = Vec::new();

        // Scan all memories
        match self.kv.scan_prefix(cf::MEMORY, b"") {
            Ok(entries) => {
                for (_key, value) in entries {
                    if let Ok(memory) = decode(&value) {
                        if memory.is_expired() {
                            to_purge.push(memory.id);
                        }
                    }
                }
            }
            Err(e) => warn!("Failed to scan memories for cleanup: {}", e),
        }

        let mut purged = 0;
        for id in to_purge {
            match self.purge(id).await {
                Ok(()) => purged += 1,
                Err(e) => warn!("Failed to purge expired memory {}: {}", id, e),
            }
        }

        if purged > 0 {
            info!("Cleaned up {} expired memories", purged);
        }

        purged
    }

    /// Access the underlying KV store
    pub fn kv(&self) -> &Arc<KvStore> {
        &self.kv
    }

    /// Access the vector index
    pub fn vector_index(&self) -> &Arc<HnswIndex> {
        &self.vector_index
    }

    /// Access the WAL writer (if enabled)
    pub fn wal(&self) -> Option<&Arc<WalWriter>> {
        self.wal.as_ref()
    }

    /// Sync WAL to disk (ensure durability)
    pub fn sync(&self) -> MemoryResult<()> {
        if let Some(ref wal) = self.wal {
            wal.sync()?;
        }
        Ok(())
    }

    /// Get WAL sequence number (for checkpoint tracking)
    pub fn wal_sequence(&self) -> Option<u64> {
        self.wal.as_ref().map(|w| w.current_sequence())
    }
}

/// Calculate cosine similarity between two vectors
fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }

    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();

    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }

    dot / (norm_a * norm_b)
}

/// METADATA key holding the sequence of the last WAL checkpoint (8 bytes, little-endian)
const CHECKPOINT_KEY: &[u8] = b"wal:checkpoint_sequence";

/// Result of [`MemoryStore::refresh_decay`]: live memories per tier, and how many changed
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TierCounts {
    pub hot: usize,
    pub warm: usize,
    pub cold: usize,
    /// Memories whose score or tier was written
    pub updated: usize,
}

/// Result of [`MemoryStore::checkpoint_wal`]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalCheckpoint {
    /// Sequence of the checkpoint written, or None if nothing changed since the last one
    pub sequence: Option<u64>,
    /// WAL segments deleted
    pub removed_segments: usize,
}

/// Result of [`MemoryStore::health_check`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreHealth {
    /// Next WAL sequence number, or None when the WAL is disabled
    pub wal_sequence: Option<u64>,
}

/// Store statistics
#[derive(Debug, Default, Clone)]
pub struct StoreStats {
    /// Live memories: stored, not marked deleted and not expired when indexed
    pub total: usize,
    pub deleted: usize,
    pub text: usize,
    pub image: usize,
    pub audio: usize,
    pub video: usize,
    pub embedding: usize,
    pub structured: usize,
    /// Scopes holding live memories
    pub scopes: usize,
    pub text_terms: usize,
    pub vector_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::AgentId;
    use tempfile::TempDir;

    async fn create_test_store() -> (MemoryStore, TempDir) {
        let dir = TempDir::new().unwrap();
        let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
        let store = MemoryStore::with_config(config).await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn test_store_and_get() {
        let (store, _dir) = create_test_store().await;

        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "Hello, world!");

        let id = store.store(memory.clone()).await.unwrap();
        let retrieved = store.get(id).await.unwrap().unwrap();

        assert_eq!(retrieved.id, id);
        assert_eq!(retrieved.as_text(), Some("Hello, world!"));
    }

    #[tokio::test]
    async fn test_text_search() {
        let (store, _dir) = create_test_store().await;

        let scope = ScopeId::new();
        let agent = AgentId::new();

        store
            .store(MemoryObject::text(scope, agent, "The quick brown fox"))
            .await
            .unwrap();
        store
            .store(MemoryObject::text(scope, agent, "The lazy dog"))
            .await
            .unwrap();
        store
            .store(MemoryObject::text(scope, agent, "Something else"))
            .await
            .unwrap();

        let query = MemoryQuery::text("quick fox");
        let results = store.query(query).await.unwrap();

        assert_eq!(results.len(), 1);
        assert!(results[0].as_text().unwrap().contains("quick"));
    }

    #[tokio::test]
    async fn test_vector_search() {
        let (store, _dir) = create_test_store().await;

        let scope = ScopeId::new();
        let agent = AgentId::new();

        // Create memories with embeddings
        let mut m1 = MemoryObject::text(scope, agent, "First memory");
        m1.embeddings.push(Vector::new(vec![1.0, 0.0, 0.0, 0.0]));

        let mut m2 = MemoryObject::text(scope, agent, "Second memory");
        m2.embeddings.push(Vector::new(vec![0.0, 1.0, 0.0, 0.0]));

        let mut m3 = MemoryObject::text(scope, agent, "Third memory");
        m3.embeddings.push(Vector::new(vec![0.9, 0.1, 0.0, 0.0])); // Similar to m1

        store.store(m1).await.unwrap();
        store.store(m2).await.unwrap();
        store.store(m3).await.unwrap();

        // Search for vectors similar to [1, 0, 0, 0]
        let results = store.search_similar(&[1.0, 0.0, 0.0, 0.0], 2);

        assert_eq!(results.len(), 2);
        // First result should be very close to query
        assert!(results[0].distance < 0.5);
    }

    #[tokio::test]
    async fn test_delete() {
        let (store, _dir) = create_test_store().await;

        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "To be deleted");

        let id = store.store(memory).await.unwrap();
        store.delete(id).await.unwrap();

        // Should still exist but be marked deleted
        let retrieved = store.get(id).await.unwrap().unwrap();
        assert!(retrieved.deleted);

        // Should not appear in queries by default
        let results = store.query(MemoryQuery::text("deleted")).await.unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_persistence() {
        let dir = TempDir::new().unwrap();
        let scope = ScopeId::new();
        let agent = AgentId::new();
        let stored_id;

        // Store data
        {
            let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
            let store = MemoryStore::with_config(config).await.unwrap();

            let memory = MemoryObject::text(scope, agent, "Persistent memory");
            stored_id = store.store(memory).await.unwrap();
        }

        // Reopen and verify data persisted
        {
            let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
            let store = MemoryStore::with_config(config).await.unwrap();

            let retrieved = store.get(stored_id).await.unwrap();
            assert!(retrieved.is_some());
            assert_eq!(retrieved.unwrap().as_text(), Some("Persistent memory"));
        }
    }

    #[tokio::test]
    async fn test_wal_enabled() {
        let dir = TempDir::new().unwrap();
        let scope = ScopeId::new();
        let agent = AgentId::new();

        // Create store with WAL enabled
        let config = MemoryStoreConfig::new(dir.path())
            .with_dimensions(4)
            .with_wal(true);
        let store = MemoryStore::with_config(config).await.unwrap();

        // WAL should be present
        assert!(store.wal().is_some());

        // Store some memories
        let m1 = MemoryObject::text(scope, agent, "WAL test 1");
        let m2 = MemoryObject::text(scope, agent, "WAL test 2");

        let id1 = store.store(m1).await.unwrap();
        let id2 = store.store(m2).await.unwrap();

        // WAL sequence should be > 0
        assert!(store.wal_sequence().unwrap() > 0);

        // Verify data accessible
        assert!(store.get(id1).await.unwrap().is_some());
        assert!(store.get(id2).await.unwrap().is_some());

        // WAL directory should exist
        assert!(dir.path().join("wal").exists());
    }

    #[tokio::test]
    async fn test_wal_disabled() {
        let dir = TempDir::new().unwrap();
        let scope = ScopeId::new();
        let agent = AgentId::new();

        // Create store with WAL disabled
        let config = MemoryStoreConfig::new(dir.path())
            .with_dimensions(4)
            .with_wal(false);
        let store = MemoryStore::with_config(config).await.unwrap();

        // WAL should not be present
        assert!(store.wal().is_none());
        assert!(store.wal_sequence().is_none());

        // Should still be able to store data
        let memory = MemoryObject::text(scope, agent, "No WAL test");
        let id = store.store(memory).await.unwrap();

        assert!(store.get(id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn test_query_ranking_with_decay() {
        let (store, _dir) = create_test_store().await;

        let scope = ScopeId::new();
        let agent = AgentId::new();

        // Create two memories with same text but different decay scores
        // Store LOW decay first to ensure we're not just getting insertion order
        let mut m_low_decay = MemoryObject::text(scope, agent, "Important fact about rust");
        m_low_decay.decay_score = 0.3; // Old, low relevance
        m_low_decay.entity_type = "Session".to_string();

        let mut m_high_decay = MemoryObject::text(scope, agent, "Important fact about rust");
        m_high_decay.decay_score = 1.0; // Fresh, high relevance
        m_high_decay.entity_type = "Rule".to_string();

        let id_low = store.store(m_low_decay).await.unwrap();
        let id_high = store.store(m_high_decay).await.unwrap();

        // Query for both - high decay should rank first despite being stored second
        let query = MemoryQuery::text("rust");
        let results = store.query(query).await.unwrap();

        assert_eq!(results.len(), 2);
        // Memory with higher decay score should be ranked first
        assert_eq!(results[0].id, id_high, "High decay score should rank first");
        assert_eq!(results[1].id, id_low, "Low decay score should rank second");
    }

    #[tokio::test]
    async fn test_access_tracking_on_retrieval() {
        let (store, _dir) = create_test_store().await;

        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "Access tracking test");
        let id = store.store(memory).await.unwrap();

        // Initial state
        let initial = store.get(id).await.unwrap().unwrap();
        let initial_access_count = initial.access_count;
        let initial_last_accessed = initial.last_accessed;

        // Wait a tiny bit to ensure timestamps differ
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;

        // Access via get_and_track
        let after_get = store.get_and_track(id).await.unwrap().unwrap();

        // Access count should be incremented
        assert_eq!(
            after_get.access_count,
            initial_access_count + 1,
            "Access count should increment on retrieval"
        );

        // Last accessed should be updated
        assert!(
            after_get.last_accessed > initial_last_accessed,
            "Last accessed timestamp should be updated"
        );

        // Verify persistence - retrieve again without tracking
        let persisted = store.get(id).await.unwrap().unwrap();
        assert_eq!(
            persisted.access_count,
            initial_access_count + 1,
            "Updated access count should be persisted"
        );
    }

    #[tokio::test]
    async fn test_stats_total_counts_live_memories() {
        let (store, _dir) = create_test_store().await;
        let (scope, agent) = (ScopeId::new(), AgentId::new());
        let text = |content: &str| MemoryObject::text(scope, agent, content);

        // No embeddings, so these never reach the vector index
        let a = store.store(text("a")).await.unwrap();
        let b = store.store(text("b")).await.unwrap();
        let c = store.store(text("c")).await.unwrap();
        assert_eq!(store.stats().total, 3);

        // A soft delete leaves the count once, however often it is repeated
        store.delete(a).await.unwrap();
        store.delete(a).await.unwrap();
        assert_eq!(store.stats().total, 2);

        // Purging an already deleted memory changes nothing; purging a live one does
        store.purge(a).await.unwrap();
        store.purge(b).await.unwrap();
        assert_eq!(store.stats().total, 1);

        // An update that marks a memory deleted counts like a delete
        let mut memory = store.get(c).await.unwrap().unwrap();
        memory.deleted = true;
        memory.version += 1;
        store.update(memory).await.unwrap();
        assert_eq!(store.stats().total, 0);
    }

    #[tokio::test]
    async fn test_stats_total_is_rebuilt_on_reopen() {
        let dir = TempDir::new().unwrap();
        let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
        let (scope, agent) = (ScopeId::new(), AgentId::new());
        let text = |content: &str| MemoryObject::text(scope, agent, content);

        {
            let store = MemoryStore::with_config(config.clone()).await.unwrap();
            let gone = store.store(text("gone")).await.unwrap();
            store.store(text("kept")).await.unwrap();
            store.delete(gone).await.unwrap();
        }

        let store = MemoryStore::with_config(config).await.unwrap();
        assert_eq!(store.stats().total, 1);
    }

    #[tokio::test]
    async fn test_update_moves_a_memory_between_scopes() {
        let (store, _dir) = create_test_store().await;
        let (old_scope, new_scope) = (ScopeId::new(), ScopeId::new());
        let id = store
            .store(MemoryObject::text(old_scope, AgentId::new(), "moving"))
            .await
            .unwrap();
        let mut memory = store.get(id).await.unwrap().unwrap();
        memory.scope_id = new_scope;
        memory.version += 1;
        store.update(memory).await.unwrap();

        let by_scope = |scope| MemoryQuery::all().with_scopes(vec![scope]);
        assert!(store.query(by_scope(old_scope)).await.unwrap().is_empty());
        assert_eq!(store.query(by_scope(new_scope)).await.unwrap().len(), 1);
        assert_eq!(store.scope_counts().get(&new_scope), Some(&1));
        assert_eq!(store.scope_counts().get(&old_scope), None);
    }

    #[tokio::test]
    async fn test_wal_checkpoint_truncates_old_segments_and_keeps_data() {
        let dir = TempDir::new().unwrap();
        let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
        let (scope, agent) = (ScopeId::new(), AgentId::new());
        let wal_dir = dir.path().join("wal");
        let segments = || std::fs::read_dir(&wal_dir).unwrap().count();

        let (ids, checkpoint) = {
            let store = MemoryStore::with_config(config.clone()).await.unwrap();
            let mut ids = Vec::new();
            for i in 0..3 {
                let memory = MemoryObject::text(scope, agent, format!("before {}", i));
                ids.push(store.store(memory).await.unwrap());
            }
            store.delete(ids[2]).await.unwrap();

            let result = store.checkpoint_wal(std::time::Duration::ZERO).unwrap();
            let checkpoint = result.sequence.expect("a checkpoint was written");
            assert_eq!(checkpoint, 4, "three writes and a delete came first");
            assert_eq!(result.removed_segments, 1);
            assert_eq!(segments(), 1);
            assert_eq!(store.last_checkpoint().unwrap(), Some(checkpoint));

            // Nothing new: no further checkpoint
            let again = store.checkpoint_wal(std::time::Duration::ZERO).unwrap();
            assert_eq!(again.sequence, None);

            ids.push(
                store
                    .store(MemoryObject::text(scope, agent, "after"))
                    .await
                    .unwrap(),
            );
            (ids, checkpoint)
        };

        // The data lives on in the KV store; the WAL numbering continues after the checkpoint
        let store = MemoryStore::with_config(config).await.unwrap();
        for id in &ids {
            assert!(store.get(*id).await.unwrap().is_some());
        }
        assert!(store.get(ids[2]).await.unwrap().unwrap().deleted);
        assert_eq!(store.stats().total, 3);
        assert!(store.wal_sequence().unwrap() > checkpoint + 1);
    }

    #[test]
    fn test_tokenize_splits_on_punctuation() {
        assert_eq!(
            tokenize("Prefers dark mode. (Really!) e-mail: A@B.com"),
            vec!["prefers", "dark", "mode", "really", "e", "mail", "a", "b", "com"]
        );
    }

    #[tokio::test]
    async fn test_text_search_ignores_punctuation() {
        let (store, _dir) = create_test_store().await;
        let id = store
            .store(MemoryObject::text(
                ScopeId::new(),
                AgentId::new(),
                "User prefers dark mode.",
            ))
            .await
            .unwrap();
        for query in ["mode", "MODE", "dark-mode", "mode?"] {
            let found = store.query(MemoryQuery::text(query)).await.unwrap();
            assert_eq!(found.len(), 1, "{:?} should find the memory", query);
            assert_eq!(found[0].id, id);
        }
    }

    #[tokio::test]
    async fn test_refresh_decay_moves_memories_between_tiers() {
        let (store, _dir) = create_test_store().await;
        let config = crate::decay::DecayConfig::default();
        let scope = ScopeId::new();
        let fresh = store
            .store(MemoryObject::text(scope, AgentId::new(), "fresh"))
            .await
            .unwrap();
        let mut old = MemoryObject::text(scope, AgentId::new(), "old");
        old.last_accessed = chrono::Utc::now() - chrono::Duration::days(60);
        let old = store.store(old).await.unwrap();

        let counts = store.refresh_decay(&config).unwrap();
        assert_eq!((counts.hot, counts.warm, counts.cold), (1, 0, 1));
        assert_eq!(counts.updated, 1, "only the old memory changed");
        let old_memory = store.get(old).await.unwrap().unwrap();
        assert_eq!(
            old_memory.compression_tier,
            aidb_core::CompressionTier::Cold
        );
        assert!(old_memory.decay_score < config.cold_threshold);

        // Reading the old memory makes it Hot again
        let read = store.get_and_track(old).await.unwrap().unwrap();
        assert_eq!(read.compression_tier, aidb_core::CompressionTier::Hot);
        assert_eq!(
            store.get(fresh).await.unwrap().unwrap().compression_tier,
            aidb_core::CompressionTier::Hot
        );
        // Nothing to write the second time
        assert_eq!(store.refresh_decay(&config).unwrap().updated, 0);
    }

    #[tokio::test]
    async fn test_purged_memory_stays_gone_after_restart() {
        let dir = TempDir::new().unwrap();
        let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
        let (scope, agent) = (ScopeId::new(), AgentId::new());

        let (purged, kept) = {
            let store = MemoryStore::with_config(config.clone()).await.unwrap();
            let purged = store
                .store(MemoryObject::text(scope, agent, "purge me"))
                .await
                .unwrap();
            let kept = store
                .store(MemoryObject::text(scope, agent, "keep me"))
                .await
                .unwrap();
            store.purge(purged).await.unwrap();
            assert!(store.get(purged).await.unwrap().is_none());
            (purged, kept)
        };

        // Replaying the WAL re-runs the purged memory's write record, then its purge record
        let store = MemoryStore::with_config(config).await.unwrap();
        assert!(store.get(purged).await.unwrap().is_none());
        assert!(store.get(kept).await.unwrap().is_some());
        assert_eq!(store.stats().total, 1);
        assert!(store
            .query(MemoryQuery::text("purge"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn test_cleanup_purges_expired_memories_for_good() {
        let dir = TempDir::new().unwrap();
        let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
        let (scope, agent) = (ScopeId::new(), AgentId::new());

        let (expired, deleted, live) = {
            let store = MemoryStore::with_config(config.clone()).await.unwrap();
            let mut old = MemoryObject::text(scope, agent, "expired");
            old.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(5));
            let expired = store.store(old).await.unwrap();

            // A soft-deleted memory whose retention has run out
            let deleted = store
                .store(MemoryObject::text(scope, agent, "deleted"))
                .await
                .unwrap();
            store.delete(deleted).await.unwrap();
            let mut memory = store.get(deleted).await.unwrap().unwrap();
            memory.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(5));
            memory.version += 1;
            store.update(memory).await.unwrap();

            let live = store
                .store(MemoryObject::text(scope, agent, "live"))
                .await
                .unwrap();
            assert_eq!(store.cleanup_expired().await, 2);
            (expired, deleted, live)
        };

        let store = MemoryStore::with_config(config).await.unwrap();
        assert!(store.get(expired).await.unwrap().is_none());
        assert!(store.get(deleted).await.unwrap().is_none());
        assert!(store.get(live).await.unwrap().is_some());
        assert_eq!(store.cleanup_expired().await, 0);
    }

    #[tokio::test]
    async fn test_replay_applies_a_newer_version_missing_from_the_kv_store() {
        let dir = TempDir::new().unwrap();
        let config = MemoryStoreConfig::new(dir.path()).with_dimensions(4);
        let (scope, agent) = (ScopeId::new(), AgentId::new());

        let id = {
            let store = MemoryStore::with_config(config.clone()).await.unwrap();
            let id = store
                .store(MemoryObject::text(scope, agent, "version one"))
                .await
                .unwrap();
            // Simulate a crash after the WAL append of an update but before its KV write
            let mut memory = store.get(id).await.unwrap().unwrap();
            memory.content = aidb_core::MemoryContent::Text("version two".to_string());
            memory.version += 1;
            let payload = serde_json::to_vec(&memory).unwrap();
            store
                .wal()
                .unwrap()
                .append(EntryType::MemoryWrite, Bytes::from(payload))
                .unwrap();
            id
        };

        let store = MemoryStore::with_config(config).await.unwrap();
        let memory = store.get(id).await.unwrap().unwrap();
        assert_eq!(memory.as_text(), Some("version two"));
        assert_eq!(memory.version, 2);
    }

    async fn open_store(dir: &std::path::Path) -> MemoryStore {
        MemoryStore::with_config(MemoryStoreConfig::new(dir).with_dimensions(4))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn test_store_rejects_duplicate_id() {
        let (store, _dir) = create_test_store().await;
        let m = MemoryObject::text(ScopeId::new(), AgentId::new(), "one");
        store.store(m.clone()).await.unwrap();
        let mut dup = m.clone();
        dup.content = aidb_core::MemoryContent::Text("overwrite attempt".into());
        assert!(matches!(
            store.store(dup).await,
            Err(MemoryError::MemoryExists { .. })
        ));
        assert_eq!(
            store.get(m.id).await.unwrap().unwrap().as_text(),
            Some("one")
        );
        assert_eq!(store.get_by_scope(m.scope_id).await.unwrap().len(), 1);
        assert_eq!(store.stats().total, 1);
    }

    #[tokio::test]
    async fn test_update_with_version_zero_is_a_conflict() {
        let (store, _dir) = create_test_store().await;
        let mut m = MemoryObject::text(ScopeId::new(), AgentId::new(), "x");
        store.store(m.clone()).await.unwrap();
        m.version = 0;
        assert!(matches!(
            store.update(m).await,
            Err(MemoryError::VersionConflict { .. })
        ));
    }

    #[tokio::test]
    async fn test_concurrent_updates_with_same_base_version_conflict() {
        let (store, _dir) = create_test_store().await;
        let store = Arc::new(store);
        let m = MemoryObject::text(ScopeId::new(), AgentId::new(), "base");
        let id = store.store(m.clone()).await.unwrap();

        let mut handles = Vec::new();
        for i in 0..8 {
            let store = Arc::clone(&store);
            let mut edit = m.clone();
            edit.version = 2;
            edit.content = aidb_core::MemoryContent::Text(format!("edit {}", i));
            handles.push(tokio::spawn(async move { store.update(edit).await }));
        }
        let mut ok = 0;
        for h in handles {
            if h.await.unwrap().is_ok() {
                ok += 1;
            }
        }
        assert_eq!(ok, 1, "exactly one update may win a version");
        assert_eq!(store.get(id).await.unwrap().unwrap().version, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_access_tracking_cannot_revert_update() {
        let (store, _dir) = create_test_store().await;
        let store = Arc::new(store);
        let mut m = MemoryObject::text(ScopeId::new(), AgentId::new(), "v1");
        let id = store.store(m.clone()).await.unwrap();

        let reader = {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                for _ in 0..200 {
                    store.get_and_track(id).await.unwrap();
                }
            })
        };
        for v in 2..=50u64 {
            m.version = v;
            m.content = aidb_core::MemoryContent::Text(format!("v{}", v));
            store.update(m.clone()).await.unwrap();
        }
        reader.await.unwrap();

        let final_m = store.get(id).await.unwrap().unwrap();
        assert_eq!(final_m.version, 50);
        assert_eq!(final_m.as_text(), Some("v50"));
    }

    #[tokio::test]
    async fn test_huge_limit_and_offset_do_not_overflow() {
        let (store, _dir) = create_test_store().await;
        let mut m = MemoryObject::text(ScopeId::new(), AgentId::new(), "vec");
        m.embeddings.push(Vector::new(vec![1.0, 0.0, 0.0, 0.0]));
        store.store(m).await.unwrap();

        let query = || MemoryQuery::vector(Vector::new(vec![1.0, 0.0, 0.0, 0.0]));
        let q = query().with_limit(usize::MAX).with_offset(usize::MAX);
        assert!(store.query(q).await.unwrap().is_empty());
        let q = query().with_limit(usize::MAX).with_offset(usize::MAX - 1);
        assert!(store.query(q).await.unwrap().is_empty());
        let q = query().with_limit(usize::MAX);
        assert_eq!(store.query(q).await.unwrap().len(), 1);
        let q = MemoryQuery::text("vec")
            .with_limit(usize::MAX)
            .with_offset(usize::MAX);
        assert!(store.query(q).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_delete_removes_memory_from_every_index() {
        let (store, _dir) = create_test_store().await;
        let mut m = MemoryObject::text(ScopeId::new(), AgentId::new(), "ephemeral words");
        m.embeddings.push(Vector::new(vec![1.0, 0.0, 0.0, 0.0]));
        let id = store.store(m).await.unwrap();
        assert!(store.stats().text_terms > 0);
        assert_eq!(store.stats().vector_count, 1);

        store.delete(id).await.unwrap();
        let stats = store.stats();
        assert_eq!(stats.total, 0);
        assert_eq!(
            stats.text_terms, 0,
            "deleted memory left in the keyword index"
        );
        assert_eq!(stats.vector_count, 0);
        assert!(store
            .query(MemoryQuery::text("ephemeral"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn test_delete_is_idempotent_and_logged_once() {
        let (store, _dir) = create_test_store().await;
        let id = store
            .store(MemoryObject::text(ScopeId::new(), AgentId::new(), "x"))
            .await
            .unwrap();
        store.delete(id).await.unwrap();
        let after_first = (
            store.get(id).await.unwrap().unwrap().version,
            store.wal_sequence(),
        );
        store.delete(id).await.unwrap();
        let after_second = (
            store.get(id).await.unwrap().unwrap().version,
            store.wal_sequence(),
        );
        assert_eq!(after_first, after_second);
        assert_eq!(after_first.0, 2);
    }

    #[tokio::test]
    async fn test_deleted_memories_consistent_across_restart() {
        let dir = TempDir::new().unwrap();
        let scope = ScopeId::new();
        let id;
        {
            let store = open_store(dir.path()).await;
            id = store
                .store(MemoryObject::text(scope, AgentId::new(), "deleted note"))
                .await
                .unwrap();
            store.delete(id).await.unwrap();
            assert_eq!(store.stats().total, 0);
        }
        let store = open_store(dir.path()).await;
        assert_eq!(store.stats().total, 0);
        assert!(store
            .query(MemoryQuery::text("deleted"))
            .await
            .unwrap()
            .is_empty());
        let with_deleted = store
            .query(MemoryQuery::text("deleted").with_deleted(true))
            .await
            .unwrap();
        assert_eq!(with_deleted.len(), 1);
        assert_eq!(with_deleted[0].id, id);
        // A text query over deleted items must still require a match
        assert!(store
            .query(MemoryQuery::text("unrelated").with_deleted(true))
            .await
            .unwrap()
            .is_empty());
        // So must a scope query
        let in_scope = store
            .query(
                MemoryQuery::all()
                    .with_scopes(vec![scope])
                    .with_deleted(true),
            )
            .await
            .unwrap();
        assert_eq!(in_scope.len(), 1);
    }

    #[tokio::test]
    async fn test_replay_does_not_roll_back_or_undelete() {
        let dir = TempDir::new().unwrap();
        let id;
        {
            let store = open_store(dir.path()).await;
            let mut m = MemoryObject::text(ScopeId::new(), AgentId::new(), "original");
            id = store.store(m.clone()).await.unwrap();
            m.content = aidb_core::MemoryContent::Text("edited".into());
            m.version = 2;
            store.update(m).await.unwrap();
            store.delete(id).await.unwrap();
        }
        // Reopening replays the whole WAL (no checkpoint was written)
        let store = open_store(dir.path()).await;
        let m = store.get(id).await.unwrap().unwrap();
        assert!(m.deleted);
        assert_eq!(m.version, 3);
        assert_eq!(m.as_text(), Some("edited"));
    }

    #[tokio::test]
    async fn test_replayed_legacy_delete_still_applies() {
        let dir = TempDir::new().unwrap();
        let id = {
            let store = open_store(dir.path()).await;
            let id = store
                .store(MemoryObject::text(
                    ScopeId::new(),
                    AgentId::new(),
                    "old format",
                ))
                .await
                .unwrap();
            // A delete record as older versions wrote it (id only), whose KV write was lost
            store
                .wal()
                .unwrap()
                .append(
                    EntryType::MemoryDelete,
                    Bytes::copy_from_slice(id.0.as_bytes()),
                )
                .unwrap();
            id
        };
        let store = open_store(dir.path()).await;
        let m = store.get(id).await.unwrap().unwrap();
        assert!(m.deleted);
        assert_eq!(m.version, 2);
    }

    #[tokio::test]
    async fn test_recovered_update_is_indexed() {
        let dir = TempDir::new().unwrap();
        let mut memory = MemoryObject::text(ScopeId::new(), AgentId::new(), "first");
        {
            let store = open_store(dir.path()).await;
            store.store(memory.clone()).await.unwrap();
            // Simulate a crash after the WAL append but before the KV write
            memory.content = aidb_core::MemoryContent::Text("second".into());
            memory.version = 2;
            store
                .wal()
                .unwrap()
                .append(
                    EntryType::MemoryWrite,
                    Bytes::from(encode(&memory).unwrap()),
                )
                .unwrap();
        }
        let store = open_store(dir.path()).await;
        assert_eq!(
            store
                .query(MemoryQuery::text("second"))
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(store
            .query(MemoryQuery::text("first"))
            .await
            .unwrap()
            .is_empty());
    }

    /// Corrupt WAL data in an older segment is skipped; later segments are still replayed
    #[tokio::test]
    async fn test_replay_continues_past_a_corrupt_segment() {
        let dir = TempDir::new().unwrap();
        let config = MemoryStoreConfig::new(dir.path())
            .with_dimensions(4)
            .with_wal_segment_size(4096);
        let (survivor, mut late) = {
            let store = MemoryStore::with_config(config.clone()).await.unwrap();
            let survivor = store
                .store(MemoryObject::text(
                    ScopeId::new(),
                    AgentId::new(),
                    "survivor",
                ))
                .await
                .unwrap();
            for i in 0..40 {
                store
                    .store(MemoryObject::text(
                        ScopeId::new(),
                        AgentId::new(),
                        format!("filler {}", i),
                    ))
                    .await
                    .unwrap();
            }
            assert!(store.wal().unwrap().segment_ids().len() > 1);
            let late = MemoryObject::text(ScopeId::new(), AgentId::new(), "late v1");
            store.store(late.clone()).await.unwrap();
            (survivor, late)
        };

        // Damage the first (sealed) segment
        let first = dir
            .path()
            .join("wal")
            .join(aidb_storage::segment_filename(0));
        let mut bytes = std::fs::read(&first).unwrap();
        for b in bytes.iter_mut().skip(100).take(64) {
            *b ^= 0xFF;
        }
        std::fs::write(&first, bytes).unwrap();

        // An update that reached the WAL (in the newest segment) but not the KV store
        {
            let wal =
                WalWriter::open(WalConfig::new(dir.path().join("wal")).with_segment_size(4096))
                    .unwrap();
            late.content = aidb_core::MemoryContent::Text("late v2".into());
            late.version = 2;
            wal.append(EntryType::MemoryWrite, Bytes::from(encode(&late).unwrap()))
                .unwrap();
        }

        let store = MemoryStore::with_config(config).await.unwrap();
        assert_eq!(
            store.get(survivor).await.unwrap().unwrap().as_text(),
            Some("survivor")
        );
        assert_eq!(
            store.get(late.id).await.unwrap().unwrap().as_text(),
            Some("late v2")
        );
    }

    /// A refresh re-reads each memory under its lock, so it never writes back a copy older
    /// than a concurrent update (which would revert it, and fail the next version check)
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_refresh_decay_never_writes_back_a_stale_copy() {
        let (store, _dir) = create_test_store().await;
        let store = Arc::new(store);
        let mut m = MemoryObject::text(ScopeId::new(), AgentId::new(), "v1");
        m.last_accessed = chrono::Utc::now() - chrono::Duration::days(60);
        let id = store.store(m.clone()).await.unwrap();

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let refresher = {
            let (store, stop) = (Arc::clone(&store), Arc::clone(&stop));
            std::thread::spawn(move || {
                let config = crate::decay::DecayConfig::default();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    store.refresh_decay(&config).unwrap();
                }
            })
        };
        for v in 2..=50u64 {
            m.version = v;
            m.content = aidb_core::MemoryContent::Text(format!("v{}", v));
            // Each update stores the stale Hot tier again, so the next refresh rewrites it
            store.update(m.clone()).await.unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        refresher.join().unwrap();

        let now = store.get(id).await.unwrap().unwrap();
        assert_eq!(now.version, 50);
        assert_eq!(now.as_text(), Some("v50"));
    }

    #[tokio::test]
    async fn test_temporary_store_removes_its_directory() {
        let path = {
            let store = MemoryStore::new().await.unwrap();
            store
                .store(MemoryObject::text(ScopeId::new(), AgentId::new(), "x"))
                .await
                .unwrap();
            store.config.data_dir.clone()
        };
        assert!(
            !path.exists(),
            "temporary store directory must be removed on drop"
        );
    }
}
