//! Knowledge Graph Manager - Coordinates entities and relations

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lru::LruCache;
use parking_lot::RwLock;
use uuid::Uuid;

use aidb_core::{AgentId, MemoryId, ScopeId};
use aidb_embedding::{EmbeddingConfig, EmbeddingService};
use aidb_memory::{
    AuditQuery, AuditStore, MemoryLayer, MemoryQuery, MemoryStoreConfig, StoredAuditEntry,
};
use aidb_storage::kv::{cf, BatchOp, KvStore};
use aidb_vector::hnsw::{HnswConfig, HnswIndex, SearchResult};

use crate::convert::{entity_to_memory, memory_to_entity};
use crate::error::{McpError, McpResult};
use crate::name_index::NameIndex;
use crate::relation_store::{PersistentRelationStore, StoredRelation};
use crate::types::{
    AgentContext, GraphEntity, GraphRelation, GraphStats, KnowledgeGraph, ObservationAddition,
    ObservationDeletion,
};

/// Default cache TTL: 5 minutes
const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(300);
/// Default cache capacity
const DEFAULT_CACHE_CAPACITY: usize = 500;
/// Default embedding dimensions (text-embedding-3-large = 3072)
pub(crate) const DEFAULT_EMBEDDING_DIMENSIONS: usize = 3072;
/// Semantic search similarity threshold (cosine distance)
const SEMANTIC_SEARCH_THRESHOLD: f32 = 0.5;
/// Metadata key holding the scope id that entities are stored under
pub(crate) const DEFAULT_SCOPE_KEY: &[u8] = b"mcp:default_scope_id";

/// Longest entity name or scope, in bytes
pub(crate) const MAX_NAME_LEN: usize = 512;
/// Longest entity or relation type, in bytes
pub(crate) const MAX_TYPE_LEN: usize = 128;
/// Longest observation, in bytes
pub(crate) const MAX_OBSERVATION_LEN: usize = 64 * 1024;
/// Most observations one entity may hold
pub(crate) const MAX_OBSERVATIONS: usize = 1000;
/// Most entities, relations or observation changes one call may carry
pub(crate) const MAX_BATCH: usize = 1000;

/// Load the scope id this store keeps its entities under, creating it on first use.
///
/// Text search only sees memories in this scope, so it must not change between processes:
/// with a fresh id per process, every entity saved by an earlier session dropped out of
/// text search.
pub(crate) fn load_or_create_default_scope(memory: &MemoryLayer) -> McpResult<ScopeId> {
    let kv = memory.store().kv();
    let stored = kv
        .get(cf::METADATA, DEFAULT_SCOPE_KEY)
        .map_err(|e| McpError::Storage(format!("Failed to read default scope id: {}", e)))?;

    if let Some(bytes) = stored {
        // Refuse to replace an unreadable id: a new one would hide every stored entity again
        let id = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| McpError::Storage("Stored default scope id is not a UUID".into()))?;
        return Ok(ScopeId(id));
    }

    let scope = ScopeId::new();
    let value = scope.0.to_string();
    kv.put(cf::METADATA, DEFAULT_SCOPE_KEY, value.as_bytes())
        .map_err(|e| McpError::Storage(format!("Failed to save default scope id: {}", e)))?;
    Ok(scope)
}

// === Input limits ===
//
// Entities are shared between agents, so one agent must not be able to bloat the graph (or
// the embedding bill) for all of them. The same limits apply to migrations, which report
// entities over them instead of importing them.

fn check_len(what: &str, value: &str, max: usize) -> McpResult<()> {
    if value.trim().is_empty() {
        return Err(McpError::InvalidInput(format!(
            "{} must not be empty",
            what
        )));
    }
    if value.len() > max {
        return Err(McpError::InvalidInput(format!(
            "{} is longer than {} bytes",
            what, max
        )));
    }
    Ok(())
}

fn check_batch(what: &str, n: usize) -> McpResult<()> {
    if n > MAX_BATCH {
        return Err(McpError::InvalidInput(format!(
            "At most {} {} per call (got {})",
            MAX_BATCH, what, n
        )));
    }
    Ok(())
}

fn validate_observations(observations: &[String]) -> McpResult<()> {
    if observations.len() > MAX_OBSERVATIONS {
        return Err(McpError::InvalidInput(format!(
            "At most {} observations per entity",
            MAX_OBSERVATIONS
        )));
    }
    if observations.iter().any(|o| o.len() > MAX_OBSERVATION_LEN) {
        return Err(McpError::InvalidInput(format!(
            "Observation longer than {} bytes",
            MAX_OBSERVATION_LEN
        )));
    }
    Ok(())
}

/// Check an entity's name, type, scope and observations against the input limits
pub(crate) fn validate_entity(entity: &GraphEntity) -> McpResult<()> {
    check_len("Entity name", &entity.name, MAX_NAME_LEN)?;
    check_len("Entity type", &entity.entity_type, MAX_TYPE_LEN)?;
    check_len("Entity scope", &entity.scope, MAX_NAME_LEN)?;
    validate_observations(&entity.observations)
}

fn validate_relation(relation: &GraphRelation) -> McpResult<()> {
    check_len("Relation 'from'", &relation.from, MAX_NAME_LEN)?;
    check_len("Relation 'to'", &relation.to, MAX_NAME_LEN)?;
    check_len("Relation type", &relation.relation_type, MAX_TYPE_LEN)
}

/// Cached query result
struct CachedQuery {
    entity_names: Vec<String>,
    cached_at: Instant,
}

impl CachedQuery {
    fn new(entity_names: Vec<String>) -> Self {
        Self {
            entity_names,
            cached_at: Instant::now(),
        }
    }

    fn is_expired(&self, ttl: Duration) -> bool {
        self.cached_at.elapsed() > ttl
    }
}

/// Normalize query for cache key
fn normalize_query(query: &str) -> String {
    query
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Cache key for a search
///
/// A cached result is already filtered for one agent's permissions, so the agent's id, role,
/// trust and scopes are part of the key: another agent must never be served that list.
fn search_cache_key(query: &str, ctx: &AgentContext) -> String {
    let mut scopes = ctx.scopes.clone();
    scopes.sort();
    format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        ctx.agent_id,
        ctx.role,
        ctx.trust_level,
        scopes.join("\u{1e}"),
        normalize_query(query)
    )
}

/// An entity embedding as stored, keyed by the entity's memory id
///
/// Reused across restarts while the model and the embedded text are unchanged, so the
/// provider (often a paid API) is only called for new or edited entities. Only a hash of
/// the text is kept: the observations themselves already live in the memory store.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredEmbedding {
    /// The provider's model id
    model: String,
    /// BLAKE3 hash of the embedded text (name, type and observations)
    text_hash: String,
    vector: Vec<f32>,
}

/// Key prefix of stored embeddings, in the INDEXES column family of the MCP's own KV store
const EMBEDDING_KEY_PREFIX: &[u8] = b"emb:";

/// Key prefix under which earlier versions stored embeddings by entity name, with a
/// plaintext copy of the text, in the memory store's METADATA column family. Read once to
/// spare the provider calls, then removed.
const LEGACY_EMBEDDING_PREFIX: &[u8] = b"mcp:embedding:";

/// An embedding in the earlier, name-keyed format
#[derive(serde::Deserialize)]
struct LegacyStoredEmbedding {
    model: String,
    text: String,
    vector: Vec<f32>,
}

fn embedding_key(id: MemoryId) -> Vec<u8> {
    let mut key = EMBEDDING_KEY_PREFIX.to_vec();
    key.extend_from_slice(id.0.as_bytes());
    key
}

/// The text that stands for an entity in semantic search
fn embedding_text(entity: &GraphEntity) -> String {
    format!(
        "{} {} {}",
        entity.name,
        entity.entity_type,
        entity.observations.join(" ")
    )
}

fn text_hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

/// Knowledge graph manager: runs the operations behind the MCP tools
pub struct KnowledgeGraphManager {
    /// AIDB memory layer
    memory: Arc<MemoryLayer>,
    /// Name → ID index
    name_index: NameIndex,
    /// Persistent relation store
    relations: PersistentRelationStore,
    /// The MCP's own KV store: relations and stored embeddings
    kv: Arc<KvStore>,
    /// Default scope for entities
    default_scope: ScopeId,
    /// Default agent ID
    default_agent: AgentId,
    /// Query result cache, per agent (see [`search_cache_key`])
    query_cache: RwLock<LruCache<String, CachedQuery>>,
    /// Cache TTL
    cache_ttl: Duration,
    /// Embedding service for semantic search
    embedding_service: Option<EmbeddingService>,
    /// HNSW vector index for semantic search, keyed by entity memory id
    vector_index: Option<HnswIndex>,
    /// Memory id → entity name, to map vector hits back to entities
    id_to_name: RwLock<HashMap<Uuid, String>>,
    /// Embeddings computed by the provider (not reused from the store) since start
    embeddings_computed: AtomicUsize,
    /// Storage owned by `in_memory()` managers; declared last so it is removed only after
    /// the stores above are closed
    _temp_dir: Option<tempfile::TempDir>,
}

/// The embedding service the `[embedding]` config section asks for
///
/// An empty provider (or "none") disables embeddings: search_nodes then uses keyword search.
/// An invalid provider or a missing API key is an error. "mock/<dims>" works but is only
/// meaningful for tests, and says so.
fn embedding_service_from(
    section: &crate::config::EmbeddingSection,
) -> McpResult<Option<EmbeddingService>> {
    let spec = section.provider.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("none") {
        tracing::info!(
            "No embedding provider configured ([embedding] provider in ~/.aidb/config.toml): \
             search_nodes uses keyword search only"
        );
        return Ok(None);
    }
    let config = EmbeddingConfig::try_unified(spec, &section.api_key)
        .map_err(|e| {
            McpError::InvalidInput(format!(
                "Embedding provider {:?} in ~/.aidb/config.toml: {}",
                spec, e
            ))
        })?
        .with_cache(section.cache_enabled)
        .with_cache_size(section.cache_max_entries)
        .with_batch_size(section.max_batch_size);
    let service = EmbeddingService::new(config)
        .map_err(|e| McpError::Storage(format!("Failed to initialize embedding service: {}", e)))?;
    if spec.to_lowercase().starts_with("mock/") {
        tracing::warn!("Using mock embeddings: semantic search results are not meaningful");
    }
    tracing::info!(
        "Embedding provider: {}, dimensions: {}",
        service.model_id(),
        service.dimensions()
    );
    Ok(Some(service))
}

/// Mock embeddings for tests: deterministic, no API key
fn mock_embedding_service() -> McpResult<EmbeddingService> {
    EmbeddingService::new(EmbeddingConfig::mock(DEFAULT_EMBEDDING_DIMENSIONS))
        .map_err(|e| McpError::Storage(format!("Failed to initialize embedding service: {}", e)))
}

impl KnowledgeGraphManager {
    /// Create a new manager with persistent storage, using the embedding provider configured
    /// in `~/.aidb/config.toml`
    ///
    /// No provider means keyword search only; a provider that cannot be set up is an error,
    /// never a silent switch to mock embeddings.
    pub async fn new(data_dir: impl AsRef<Path>) -> McpResult<Self> {
        let app_config = crate::config::load_config();
        let embedding_service = embedding_service_from(&app_config.embedding)?;
        Self::open(data_dir.as_ref(), embedding_service).await
    }

    /// Create a new manager with persistent storage but mock embeddings (for testing)
    /// This is useful for testing persistence without needing an API key
    pub async fn new_with_mock_embeddings(data_dir: impl AsRef<Path>) -> McpResult<Self> {
        Self::open(data_dir.as_ref(), Some(mock_embedding_service()?)).await
    }

    /// Create a new manager with throwaway storage and mock embeddings (for testing);
    /// everything is deleted when the manager is dropped
    pub async fn in_memory() -> McpResult<Self> {
        let dir = tempfile::TempDir::new()
            .map_err(|e| McpError::Storage(format!("Failed to create temp dir: {}", e)))?;
        let mut manager = Self::open(dir.path(), Some(mock_embedding_service()?)).await?;
        manager._temp_dir = Some(dir);
        Ok(manager)
    }

    /// Open (or create) the stores under `data_path` and rebuild the indexes
    async fn open(
        data_path: &Path,
        embedding_service: Option<EmbeddingService>,
    ) -> McpResult<Self> {
        let config = MemoryStoreConfig::new(data_path)
            .with_dimensions(DEFAULT_EMBEDDING_DIMENSIONS)
            .with_wal(true);
        let memory = Arc::new(MemoryLayer::with_config(config).await?);
        let default_scope = load_or_create_default_scope(&memory)?;

        // The MCP's own KV store (relations and stored embeddings) in a subdirectory
        let relations_path = data_path.join("relations");
        std::fs::create_dir_all(&relations_path)
            .map_err(|e| McpError::Storage(format!("Failed to create relations dir: {}", e)))?;
        let kv =
            Arc::new(KvStore::open(&relations_path).map_err(|e| {
                McpError::Storage(format!("Failed to open relations KvStore: {}", e))
            })?);
        let relations = PersistentRelationStore::new(Arc::clone(&kv));
        relations.load()?;

        let vector_index = embedding_service.as_ref().map(|service| {
            HnswIndex::new(HnswConfig {
                dimensions: service.dimensions(),
                ..Default::default()
            })
        });

        let manager = Self {
            memory,
            name_index: NameIndex::new(),
            relations,
            kv,
            default_scope,
            default_agent: AgentId::new(),
            query_cache: RwLock::new(LruCache::new(
                NonZeroUsize::new(DEFAULT_CACHE_CAPACITY).unwrap(),
            )),
            cache_ttl: DEFAULT_CACHE_TTL,
            embedding_service,
            vector_index,
            id_to_name: RwLock::new(HashMap::new()),
            embeddings_computed: AtomicUsize::new(0),
            _temp_dir: None,
        };

        // Rebuild the name index and the vector index from the stored entities. Stored
        // embeddings are reused, so only entities without a current one cost a provider call.
        let all_memories = manager
            .memory
            .store()
            .query(MemoryQuery::all().with_limit(usize::MAX))
            .await?;
        for mem in &all_memories {
            manager.name_index.insert(&mem.entity_name, mem.id);
        }
        let (legacy, legacy_keys) = manager.load_legacy_embeddings();
        for mem in &all_memories {
            let entity = memory_to_entity(mem);
            if let Err(e) = manager
                .index_entity_embedding_with(mem.id, &entity, legacy.get(&entity.name))
                .await
            {
                tracing::warn!("Failed to index entity '{}' in HNSW: {}", entity.name, e);
            }
        }
        manager.remove_legacy_embeddings(legacy_keys);

        Ok(manager)
    }

    /// Invalidate query cache (call after any entity change)
    fn invalidate_query_cache(&self) {
        self.query_cache.write().clear();
    }

    /// Embeddings stored by earlier versions (by entity name), and their keys
    fn load_legacy_embeddings(&self) -> (HashMap<String, LegacyStoredEmbedding>, Vec<Vec<u8>>) {
        let entries = match self
            .memory
            .store()
            .kv()
            .scan_prefix(cf::METADATA, LEGACY_EMBEDDING_PREFIX)
        {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!(
                    "Failed to read embeddings stored by an earlier version: {}",
                    e
                );
                return (HashMap::new(), Vec::new());
            }
        };
        let mut legacy = HashMap::new();
        let mut keys = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            let name = String::from_utf8_lossy(&key[LEGACY_EMBEDDING_PREFIX.len()..]).into_owned();
            if let Ok(record) = serde_json::from_slice::<LegacyStoredEmbedding>(&value) {
                legacy.insert(name, record);
            }
            keys.push(key.to_vec());
        }
        (legacy, keys)
    }

    /// Delete the embeddings earlier versions stored (they hold a plaintext copy of the text)
    fn remove_legacy_embeddings(&self, keys: Vec<Vec<u8>>) {
        if keys.is_empty() {
            return;
        }
        let count = keys.len();
        let ops = keys
            .into_iter()
            .map(|key| BatchOp::delete(cf::METADATA, key))
            .collect();
        match self.memory.store().kv().batch_write(ops) {
            Ok(()) => tracing::info!("Moved {} embeddings to the current storage format", count),
            Err(e) => tracing::warn!("Failed to remove embeddings in the old format: {}", e),
        }
    }

    fn load_embedding(&self, id: MemoryId) -> Option<StoredEmbedding> {
        let bytes = self.kv.get(cf::INDEXES, &embedding_key(id)).ok()??;
        bincode::deserialize(&bytes).ok()
    }

    /// Index (or re-index) an entity in the HNSW vector index for semantic search
    async fn index_entity_embedding(&self, id: MemoryId, entity: &GraphEntity) -> McpResult<()> {
        self.index_entity_embedding_with(id, entity, None).await
    }

    /// Index an entity, reusing a stored vector computed from the same text by the same
    /// model: the current record first, then one an earlier version stored
    ///
    /// Vectors are keyed by the entity's memory id, so re-indexing replaces the previous
    /// vector instead of leaving a stale one behind to take search results.
    async fn index_entity_embedding_with(
        &self,
        id: MemoryId,
        entity: &GraphEntity,
        legacy: Option<&LegacyStoredEmbedding>,
    ) -> McpResult<()> {
        let (service, index) = match (&self.embedding_service, &self.vector_index) {
            (Some(service), Some(index)) => (service, index),
            _ => return Ok(()), // Semantic search disabled
        };

        let text = embedding_text(entity);
        let hash = text_hash(&text);
        let model = service.model_id();
        let usable = |stored_model: &str, vector: &[f32]| {
            stored_model == model
                && vector.len() == service.dimensions()
                && vector.iter().all(|v| v.is_finite())
        };

        let vector = match self.load_embedding(id) {
            Some(stored) if stored.text_hash == hash && usable(&stored.model, &stored.vector) => {
                stored.vector
            }
            _ => {
                let vector = match legacy {
                    Some(old) if old.text == text && usable(&old.model, &old.vector) => {
                        old.vector.clone()
                    }
                    _ => {
                        let vector = service.embed(&text).await.map_err(|e| {
                            McpError::Storage(format!("Failed to generate embedding: {}", e))
                        })?;
                        self.embeddings_computed.fetch_add(1, Ordering::Relaxed);
                        vector
                    }
                };
                let record = StoredEmbedding {
                    model: model.to_string(),
                    text_hash: hash,
                    vector,
                };
                let bytes = bincode::serialize(&record)
                    .map_err(|e| McpError::Serialization(e.to_string()))?;
                self.kv
                    .put(cf::INDEXES, &embedding_key(id), &bytes)
                    .map_err(|e| McpError::Storage(format!("Failed to store embedding: {}", e)))?;
                record.vector
            }
        };

        // Replace this entity's previous vector, if any
        index.delete(id.0);
        index
            .insert(id.0, vector)
            .map_err(|e| McpError::Storage(format!("Failed to insert into HNSW: {}", e)))?;
        self.id_to_name.write().insert(id.0, entity.name.clone());

        tracing::debug!("Indexed entity '{}' in HNSW ({})", entity.name, id);
        Ok(())
    }

    /// Remove an entity from the vector index and drop its stored embedding
    fn remove_entity_embedding(&self, id: MemoryId) {
        if let Some(index) = &self.vector_index {
            index.delete(id.0);
        }
        self.id_to_name.write().remove(&id.0);
        if let Err(e) = self.kv.delete(cf::INDEXES, &embedding_key(id)) {
            tracing::warn!("Failed to delete the stored embedding of {}: {}", id, e);
        }
    }

    /// Perform semantic search using embeddings and HNSW
    /// Returns (entity_name, distance) tuples where lower distance = more similar
    async fn semantic_search(&self, query: &str, limit: usize) -> McpResult<Vec<(String, f32)>> {
        let (service, index) = match (&self.embedding_service, &self.vector_index) {
            (Some(service), Some(index)) => (service, index),
            _ => return Ok(Vec::new()), // Semantic search disabled
        };

        if index.is_empty() {
            return Ok(Vec::new());
        }

        // Generate query embedding
        let query_embedding = service
            .embed(query)
            .await
            .map_err(|e| McpError::Storage(format!("Failed to generate query embedding: {}", e)))?;

        // Search HNSW and map hits back to entity names (no lock is held across an await)
        let results: Vec<SearchResult> = index.search(&query_embedding, limit);
        let scored_results: Vec<(String, f32)> = {
            let id_to_name = self.id_to_name.read();
            results
                .into_iter()
                .filter(|r| r.distance <= SEMANTIC_SEARCH_THRESHOLD)
                .filter_map(|r| id_to_name.get(&r.id).map(|name| (name.clone(), r.distance)))
                .collect()
        };

        tracing::debug!(
            "Semantic search for '{}' found {} results",
            query,
            scored_results.len()
        );

        Ok(scored_results)
    }

    /// Create entities (skip duplicates)
    ///
    /// Sets ownership (created_by) and scope automatically based on entity type. Every
    /// entity is validated and permission-checked before any is stored, so a rejected batch
    /// leaves nothing behind.
    pub async fn create_entities(
        &self,
        entities: Vec<GraphEntity>,
        ctx: &AgentContext,
    ) -> McpResult<Vec<GraphEntity>> {
        check_batch("entities", entities.len())?;

        let mut pending: Vec<GraphEntity> = Vec::new();
        for mut entity in entities {
            validate_entity(&entity)?;

            // Skip if already exists, or repeated within this batch
            if self.name_index.exists(&entity.name) || pending.iter().any(|p| p.name == entity.name)
            {
                continue;
            }

            // Set ownership - agent who creates it owns it
            entity.created_by = Some(ctx.agent_id.clone());

            // An out-of-range decay score would dominate every ranking
            entity.decay_score = entity
                .decay_score
                .filter(|d| d.is_finite())
                .map(|d| d.clamp(0.0, 1.0));

            // Determine scope based on entity type (if not already set or "global" default)
            if entity.scope == "global" {
                entity.scope = self.determine_scope(&entity, ctx);
            }

            // Check permission to create in that scope
            self.check_create_permission(&entity, ctx, "create_entities")?;
            pending.push(entity);
        }

        let mut created = Vec::new();
        for entity in pending {
            // Convert to MemoryObject and store
            let memory = entity_to_memory(entity.clone(), self.default_scope, self.default_agent);

            let id = self.memory.remember(memory).await?;

            // Update index
            self.name_index.insert(&entity.name, id);

            // Index entity embedding for semantic search
            if let Err(e) = self.index_entity_embedding(id, &entity).await {
                tracing::warn!("Failed to index entity '{}' embedding: {}", entity.name, e);
            }

            self.audit(
                ctx,
                "create_entities",
                "entity",
                &entity.name,
                true,
                format!("type={} scope={}", entity.entity_type, entity.scope),
            );
            created.push(entity);
        }

        // Invalidate cache if any entities were created
        if !created.is_empty() {
            self.invalidate_query_cache();
        }

        Ok(created)
    }

    /// Get entity by name (no access check; records an access)
    pub async fn get_entity(&self, name: &str) -> McpResult<Option<GraphEntity>> {
        let id = match self.name_index.get(name) {
            Some(id) => id,
            None => return Ok(None),
        };

        // Use get_and_track to update access metadata
        match self.memory.store().get_and_track(id).await? {
            Some(memory) => Ok(Some(memory_to_entity(&memory))),
            None => {
                // ID in index but not in store - clean up
                self.name_index.remove(name);
                Ok(None)
            }
        }
    }

    /// Load an entity without recording an access (for permission checks and filtering)
    pub(crate) async fn peek_entity(&self, name: &str) -> McpResult<Option<GraphEntity>> {
        let id = match self.name_index.get(name) {
            Some(id) => id,
            None => return Ok(None),
        };
        Ok(self
            .memory
            .store()
            .get(id)
            .await?
            .filter(|m| !m.deleted)
            .map(|m| memory_to_entity(&m)))
    }

    /// Read an entity on behalf of `ctx`: the entity (recording the access) only if the
    /// agent may see it, so a probe never touches a hidden entity's access statistics
    async fn read_entity_for(
        &self,
        name: &str,
        ctx: &AgentContext,
    ) -> McpResult<Option<GraphEntity>> {
        match self.peek_entity(name).await? {
            Some(entity) if self.can_access(&entity, ctx) => self.get_entity(name).await,
            _ => Ok(None),
        }
    }

    /// Every entity `ctx` may see, without recording accesses (for audits)
    pub(crate) async fn visible_entities(&self, ctx: &AgentContext) -> McpResult<Vec<GraphEntity>> {
        Ok(self
            .all_entities()
            .await?
            .into_iter()
            .filter(|entity| self.can_access(entity, ctx))
            .collect())
    }

    /// Create relations (skip duplicates)
    ///
    /// A relation changes its source entity's links: it needs write access to the source
    /// and read access to the target. Only trusted agents (migrations) may link entities
    /// that do not exist; for everyone else a hidden end answers exactly like a missing one.
    /// All relations are checked before any is stored.
    pub async fn create_relations(
        &self,
        relations: Vec<GraphRelation>,
        ctx: &AgentContext,
    ) -> McpResult<Vec<GraphRelation>> {
        check_batch("relations", relations.len())?;
        let allow_dangling = ctx.is_trusted();
        for relation in &relations {
            validate_relation(relation)?;
            match self.peek_entity(&relation.from).await? {
                Some(from) => self.check_modify_permission(&from, ctx, "create_relations")?,
                None if allow_dangling => {}
                None => return Err(McpError::NotFound(relation.from.clone())),
            }
            match self.peek_entity(&relation.to).await? {
                Some(to) => self.check_read_permission(&to, ctx, "create_relations")?,
                None if allow_dangling => {}
                None => return Err(McpError::NotFound(relation.to.clone())),
            }
        }

        let mut created = Vec::new();
        for relation in relations {
            // Skip if already exists
            if self
                .relations
                .exists(&relation.from, &relation.to, &relation.relation_type)
            {
                continue;
            }

            // Store relation with metadata (persisted to RocksDB)
            let stored = StoredRelation::new_with_metadata(
                &relation.from,
                &relation.to,
                &relation.relation_type,
                &ctx.agent_id,
            );
            self.relations.add(stored)?;
            self.audit(
                ctx,
                "create_relations",
                "relation",
                &format!(
                    "{} -{}-> {}",
                    relation.from, relation.relation_type, relation.to
                ),
                true,
                String::new(),
            );
            created.push(relation);
        }

        Ok(created)
    }

    /// Add observations to existing entities
    ///
    /// A missing or hidden entity is NotFound; every target is checked (write access and
    /// the observation limit) before any is changed.
    pub async fn add_observations(
        &self,
        additions: Vec<ObservationAddition>,
        ctx: &AgentContext,
    ) -> McpResult<Vec<ObservationAddition>> {
        check_batch("observation additions", additions.len())?;

        let mut targets = Vec::new();
        // Observations each target will hold, counting earlier additions in this batch
        let mut planned: HashMap<MemoryId, HashSet<String>> = HashMap::new();
        for addition in additions {
            validate_observations(&addition.contents)?;
            let not_found = || McpError::NotFound(addition.entity_name.clone());
            let id = self
                .name_index
                .get(&addition.entity_name)
                .ok_or_else(not_found)?;
            let entity = self
                .peek_entity(&addition.entity_name)
                .await?
                .ok_or_else(not_found)?;
            self.check_modify_permission(&entity, ctx, "add_observations")?;

            let observations = planned
                .entry(id)
                .or_insert_with(|| entity.observations.iter().cloned().collect());
            observations.extend(addition.contents.iter().cloned());
            if observations.len() > MAX_OBSERVATIONS {
                return Err(McpError::InvalidInput(format!(
                    "Entity '{}' would exceed {} observations",
                    addition.entity_name, MAX_OBSERVATIONS
                )));
            }
            targets.push((addition, id));
        }

        let mut results = Vec::new();
        for (addition, id) in targets {
            // Re-read: an earlier addition in this batch may have updated the same entity
            let mut memory = self
                .memory
                .store()
                .get(id)
                .await?
                .ok_or_else(|| McpError::NotFound(addition.entity_name.clone()))?;

            // Add new observations (skip duplicates)
            let mut added = Vec::new();
            for obs in &addition.contents {
                if !memory.observations.contains(obs) {
                    memory.observations.push(obs.clone());
                    added.push(obs.clone());
                }
            }

            if !added.is_empty() {
                // Update content text
                memory.content = aidb_core::MemoryContent::Text(memory.observations.join("\n"));
                memory.updated_at = chrono::Utc::now();
                memory.version += 1;

                let entity = memory_to_entity(&memory);
                self.memory.store().update(memory).await?;
                // Keep semantic search in step with the new observations
                if let Err(e) = self.index_entity_embedding(id, &entity).await {
                    tracing::warn!("Failed to re-embed entity '{}': {}", entity.name, e);
                }
                self.audit(
                    ctx,
                    "add_observations",
                    "entity",
                    &addition.entity_name,
                    true,
                    format!("{} observation(s) added", added.len()),
                );

                results.push(ObservationAddition {
                    entity_name: addition.entity_name,
                    contents: added,
                });
            }
        }

        // Invalidate cache if any observations were added
        if !results.is_empty() {
            self.invalidate_query_cache();
        }

        Ok(results)
    }

    /// Delete entities by name
    ///
    /// Missing and hidden entities are skipped alike; every visible one needs write access,
    /// checked before any is deleted.
    pub async fn delete_entities(
        &self,
        names: Vec<String>,
        ctx: &AgentContext,
    ) -> McpResult<Vec<String>> {
        check_batch("entities", names.len())?;

        let mut targets: Vec<(String, MemoryId)> = Vec::new();
        for name in names {
            if targets.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let Some(id) = self.name_index.get(&name) else {
                continue;
            };
            let Some(entity) = self.peek_entity(&name).await? else {
                // Indexed but gone from the store
                self.name_index.remove(&name);
                continue;
            };
            if !self.can_access(&entity, ctx) {
                self.audit_hidden(ctx, "delete_entities", &name);
                continue;
            }
            self.check_modify_permission(&entity, ctx, "delete_entities")?;
            targets.push((name, id));
        }

        let mut deleted = Vec::new();
        for (name, id) in targets {
            // Delete from store
            self.memory.store().delete(id).await?;

            // Remove from index
            self.name_index.remove(&name);

            // Remove from embedding index
            self.remove_entity_embedding(id);

            // Remove related relations (persisted)
            self.relations.remove_for_entity(&name)?;

            self.audit(ctx, "delete_entities", "entity", &name, true, String::new());
            deleted.push(name);
        }

        // Invalidate cache if any entities were deleted
        if !deleted.is_empty() {
            self.invalidate_query_cache();
        }

        Ok(deleted)
    }

    /// Delete observations from entities
    ///
    /// Missing and hidden entities are skipped alike; every visible one needs write access,
    /// checked before any is changed.
    pub async fn delete_observations(
        &self,
        deletions: Vec<ObservationDeletion>,
        ctx: &AgentContext,
    ) -> McpResult<()> {
        check_batch("observation deletions", deletions.len())?;

        let mut targets = Vec::new();
        for deletion in deletions {
            let id = match self.name_index.get(&deletion.entity_name) {
                Some(id) => id,
                None => continue,
            };
            let entity = match self.peek_entity(&deletion.entity_name).await? {
                Some(entity) => entity,
                None => continue,
            };
            if !self.can_access(&entity, ctx) {
                self.audit_hidden(ctx, "delete_observations", &deletion.entity_name);
                continue;
            }
            self.check_modify_permission(&entity, ctx, "delete_observations")?;
            targets.push((deletion, id));
        }

        let mut any_modified = false;
        for (deletion, id) in targets {
            let mut memory = match self.memory.store().get(id).await? {
                Some(m) => m,
                None => continue,
            };

            // Remove observations
            let original_len = memory.observations.len();
            memory
                .observations
                .retain(|o| !deletion.observations.contains(o));

            if memory.observations.len() != original_len {
                let removed = original_len - memory.observations.len();
                memory.content = aidb_core::MemoryContent::Text(memory.observations.join("\n"));
                memory.updated_at = chrono::Utc::now();
                memory.version += 1;

                let entity = memory_to_entity(&memory);
                self.memory.store().update(memory).await?;
                if let Err(e) = self.index_entity_embedding(id, &entity).await {
                    tracing::warn!("Failed to re-embed entity '{}': {}", entity.name, e);
                }
                self.audit(
                    ctx,
                    "delete_observations",
                    "entity",
                    &deletion.entity_name,
                    true,
                    format!("{} observation(s) removed", removed),
                );
                any_modified = true;
            }
        }

        // Invalidate cache if any observations were deleted
        if any_modified {
            self.invalidate_query_cache();
        }

        Ok(())
    }

    /// Delete relations
    ///
    /// A relation one of whose existing ends is hidden from the agent is skipped like a
    /// missing one. Otherwise removing it needs a trusted agent, the agent that created it,
    /// or write access to its source (to its target when the source no longer exists).
    /// Every relation is checked before any is removed.
    pub async fn delete_relations(
        &self,
        relations: Vec<GraphRelation>,
        ctx: &AgentContext,
    ) -> McpResult<()> {
        check_batch("relations", relations.len())?;

        let mut targets = Vec::new();
        for relation in relations {
            let Some(stored) =
                self.relations
                    .get(&relation.from, &relation.to, &relation.relation_type)
            else {
                continue;
            };
            if !ctx.is_trusted() {
                let from = self.peek_entity(&relation.from).await?;
                let to = self.peek_entity(&relation.to).await?;
                let hidden = [&from, &to]
                    .into_iter()
                    .flatten()
                    .any(|entity| !self.can_access(entity, ctx));
                if hidden {
                    self.audit_hidden(ctx, "delete_relations", &relation_label(&stored));
                    continue;
                }
                let is_creator = stored.created_by.as_deref() == Some(ctx.agent_id.as_str());
                if !is_creator {
                    if let Some(anchor) = from.or(to) {
                        self.check_modify_permission(&anchor, ctx, "delete_relations")?;
                    }
                }
            }
            targets.push(stored);
        }

        for stored in targets {
            self.relations.remove(&stored)?;
            self.audit(
                ctx,
                "delete_relations",
                "relation",
                &relation_label(&stored),
                true,
                String::new(),
            );
        }

        Ok(())
    }

    /// Every entity, without access checks or access tracking (for audits)
    pub async fn all_entities(&self) -> McpResult<Vec<GraphEntity>> {
        let mut entities = Vec::new();
        for name in self.name_index.all_names() {
            if let Some(entity) = self.peek_entity(&name).await? {
                entities.push(entity);
            }
        }
        Ok(entities)
    }

    /// Read entire graph (filtered by access)
    pub async fn read_graph(&self, ctx: &AgentContext) -> McpResult<KnowledgeGraph> {
        let mut entities = Vec::new();

        // Get all entities the agent may see
        for name in self.name_index.all_names() {
            if let Some(entity) = self.read_entity_for(&name, ctx).await? {
                entities.push(entity);
            }
        }

        // Only relations between visible entities: a relation to a hidden entity would
        // reveal that entity's name
        let entity_names: HashSet<_> = entities.iter().map(|e| e.name.clone()).collect();
        let relations = self
            .relations
            .all()
            .iter()
            .filter(|r| entity_names.contains(&r.from) && entity_names.contains(&r.to))
            .map(GraphRelation::from)
            .collect();

        Ok(KnowledgeGraph {
            entities,
            relations,
        })
    }

    /// Search entities by query (semantic-first with hard limit)
    ///
    /// Search strategy:
    /// 1. Semantic search (primary) - embedding-based similarity, returns scored results
    /// 2. Text search (backup) - only if semantic returns < 5 results
    /// 3. Merge, rank by score, return top 20
    ///
    /// This ensures vague queries return only the most relevant entities, not everything.
    pub async fn search_nodes(&self, query: &str, ctx: &AgentContext) -> McpResult<KnowledgeGraph> {
        const DEFAULT_LIMIT: usize = 20;
        const MIN_SEMANTIC_RESULTS: usize = 5;

        let cache_key = search_cache_key(query, ctx);

        // Check cache first; the hit is copied out so no lock is held across the await
        let cached_names = {
            let cache = self.query_cache.read();
            cache
                .peek(&cache_key)
                .filter(|cached| !cached.is_expired(self.cache_ttl))
                .map(|cached| cached.entity_names.clone())
        };
        if let Some(names) = cached_names {
            tracing::debug!("Query cache hit for: {}", normalize_query(query));
            return self.open_nodes(names, ctx).await;
        }

        tracing::debug!("Query cache miss for: {}", normalize_query(query));

        // 1. Semantic search first (primary) - returns (name, distance) tuples
        let mut scored_results: Vec<(String, f32)> = self.semantic_search(query, 30).await?;

        tracing::debug!("Semantic search found {} results", scored_results.len());

        // 2. If semantic returns too few, supplement with text search
        if scored_results.len() < MIN_SEMANTIC_RESULTS {
            let text_results = self.text_search(query, 15, ctx).await?;
            tracing::debug!("Text search backup found {} results", text_results.len());

            for (name, score) in text_results {
                // Only add if not already in results
                if !scored_results.iter().any(|(n, _)| n == &name) {
                    scored_results.push((name, score));
                }
            }
        }

        // 3. Sort by score (lower distance = more similar = better)
        scored_results.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

        // 4. Take top N, filtering by access control (without recording accesses to
        // entities the agent cannot see)
        let mut top_names: Vec<String> = Vec::new();
        for (name, _score) in scored_results {
            if top_names.len() >= DEFAULT_LIMIT {
                break;
            }
            if let Some(entity) = self.peek_entity(&name).await? {
                if self.can_access(&entity, ctx) {
                    top_names.push(name);
                }
            }
        }

        tracing::debug!(
            "Returning top {} results (limit: {})",
            top_names.len(),
            DEFAULT_LIMIT
        );

        // Cache the result
        self.query_cache
            .write()
            .put(cache_key, CachedQuery::new(top_names.clone()));

        // Open the top entities
        self.open_nodes(top_names, ctx).await
    }

    /// Text search helper - returns (name, score) tuples
    /// Score is assigned based on result position (first = best = lowest score)
    async fn text_search(
        &self,
        query: &str,
        limit: usize,
        ctx: &AgentContext,
    ) -> McpResult<Vec<(String, f32)>> {
        // Access control is per entity (below), so search the MCP scope directly; fetch
        // extra because some hits may be filtered out
        let search_query = MemoryQuery::text(query)
            .with_scopes(vec![self.default_scope])
            .with_limit(limit.saturating_mul(4));
        let results = self.memory.store().query(search_query).await?;

        // Assign scores based on position: 0.5, 0.52, 0.54, ...
        // This ensures text results rank after good semantic results (which have lower scores)
        let scored: Vec<(String, f32)> = results
            .into_iter()
            .map(|mem| memory_to_entity(&mem))
            .filter(|entity| self.can_access(entity, ctx))
            .take(limit)
            .enumerate()
            .map(|(i, entity)| (entity.name, 0.5 + (i as f32 * 0.02)))
            .collect();

        Ok(scored)
    }

    /// Open specific nodes by name (missing and hidden names are left out alike)
    pub async fn open_nodes(
        &self,
        names: Vec<String>,
        ctx: &AgentContext,
    ) -> McpResult<KnowledgeGraph> {
        check_batch("names", names.len())?;

        let mut entities = Vec::new();
        let mut entity_names = HashSet::new();
        for name in names {
            if entity_names.contains(&name) {
                continue;
            }
            if let Some(entity) = self.read_entity_for(&name, ctx).await? {
                entity_names.insert(entity.name.clone());
                entities.push(entity);
            }
        }

        // Get relations between these entities
        let relations: Vec<GraphRelation> = self
            .relations
            .all()
            .iter()
            .filter(|r| entity_names.contains(&r.from) && entity_names.contains(&r.to))
            .map(GraphRelation::from)
            .collect();

        Ok(KnowledgeGraph {
            entities,
            relations,
        })
    }

    /// Get statistics
    pub async fn get_stats(&self, ctx: &AgentContext) -> McpResult<GraphStats> {
        let graph = self.read_graph(ctx).await?;

        // Type breakdown
        let mut type_breakdown = HashMap::new();
        for entity in &graph.entities {
            *type_breakdown
                .entry(entity.entity_type.clone())
                .or_insert(0) += 1;
        }

        // Oldest/newest
        let oldest =
            graph
                .entities
                .iter()
                .min_by_key(|e| e.created_at)
                .map(|e| crate::types::EntityRef {
                    name: e.name.clone(),
                    created_at: e.created_at,
                });

        let newest =
            graph
                .entities
                .iter()
                .max_by_key(|e| e.created_at)
                .map(|e| crate::types::EntityRef {
                    name: e.name.clone(),
                    created_at: e.created_at,
                });

        // Access patterns
        let mut sorted: Vec<_> = graph.entities.clone();
        sorted.sort_by_key(|e| std::cmp::Reverse(e.last_accessed));

        let most_recent: Vec<_> = sorted
            .iter()
            .take(5)
            .map(|e| crate::types::AccessRecord {
                name: e.name.clone(),
                last_accessed: e.last_accessed,
            })
            .collect();

        let least_recent: Vec<_> = sorted
            .iter()
            .rev()
            .take(5)
            .map(|e| crate::types::AccessRecord {
                name: e.name.clone(),
                last_accessed: e.last_accessed,
            })
            .collect();

        // Average decay
        let avg_decay = if graph.entities.is_empty() {
            0.0
        } else {
            graph
                .entities
                .iter()
                .filter_map(|e| e.decay_score)
                .sum::<f32>()
                / graph.entities.len() as f32
        };

        Ok(GraphStats {
            entity_count: graph.entities.len(),
            relation_count: graph.relations.len(),
            type_breakdown,
            oldest,
            newest,
            access_patterns: crate::types::AccessPatterns {
                most_recent,
                least_recent,
            },
            average_decay_score: format!("{:.3}", avg_decay),
            index_status: crate::types::IndexStatus {
                indexed: self.name_index.len(),
                total: graph.entities.len(),
            },
        })
    }

    // === Permission rules (ownership + scope + trust) ===
    //
    // READ    trusted | owner | (not restricted & (global | granted scope | own session))
    // WRITE   trusted | (not global & (owner | (not restricted & (granted scope | own session))))
    // CREATE  trusted | (not global & (granted scope | own session))
    //
    // Trusted means trust >= TRUSTED_LEVEL. An entity is restricted for an agent whose trust
    // is below its `access.trust_required`, or whose role is listed in its
    // `access.roles_denied`. A granted scope is one listed in the agent's config `scopes`;
    // even listed, "global" is written only by trusted agents. An entity an agent may not
    // read is hidden: every tool answers for it exactly as for a missing entity.

    fn is_owner(entity: &GraphEntity, ctx: &AgentContext) -> bool {
        entity.created_by.as_deref() == Some(ctx.agent_id.as_str())
    }

    fn own_session_scope(ctx: &AgentContext) -> String {
        format!("session_{}", ctx.agent_id)
    }

    /// Whether the entity's access block shuts this agent out
    fn is_restricted(entity: &GraphEntity, ctx: &AgentContext) -> bool {
        let Some(access) = &entity.access else {
            return false;
        };
        access
            .trust_required
            .is_some_and(|required| ctx.trust_level < required)
            || access
                .roles_denied
                .as_ref()
                .is_some_and(|denied| denied.iter().any(|role| role == &ctx.role))
    }

    /// Whether the agent holds the entity's scope (granted in its config, or its own session)
    fn holds_scope(entity: &GraphEntity, ctx: &AgentContext) -> bool {
        ctx.scopes.contains(&entity.scope) || entity.scope == Self::own_session_scope(ctx)
    }

    /// Check if agent can access (read) an entity
    pub(crate) fn can_access(&self, entity: &GraphEntity, ctx: &AgentContext) -> bool {
        if ctx.is_trusted() || Self::is_owner(entity, ctx) {
            return true;
        }
        !Self::is_restricted(entity, ctx)
            && (entity.scope == "global" || Self::holds_scope(entity, ctx))
    }

    /// The write rules for an existing entity the agent can see
    fn write_permission(&self, entity: &GraphEntity, ctx: &AgentContext) -> McpResult<()> {
        // 1. Trusted agents can write anything
        if ctx.is_trusted() {
            return Ok(());
        }

        // 2. Global needs a trusted agent, even for an entity this agent created
        if entity.scope == "global" {
            return Err(global_write_denied(entity, ctx));
        }

        // 3. Owners write their entities; others need the entity's scope and no restriction
        if Self::is_owner(entity, ctx)
            || (!Self::is_restricted(entity, ctx) && Self::holds_scope(entity, ctx))
        {
            return Ok(());
        }

        Err(McpError::PermissionDenied(format!(
            "Cannot write entity '{}' (scope={}, your scopes={:?})",
            entity.name, entity.scope, ctx.scopes
        )))
    }

    /// NotFound for an entity the agent may not see, exactly as for a missing one, so a
    /// hidden name cannot be probed; the attempt is audited
    fn check_read_permission(
        &self,
        entity: &GraphEntity,
        ctx: &AgentContext,
        action: &str,
    ) -> McpResult<()> {
        if self.can_access(entity, ctx) {
            return Ok(());
        }
        self.audit_hidden(ctx, action, &entity.name);
        Err(McpError::NotFound(entity.name.clone()))
    }

    /// Write access to an existing entity: NotFound if it is hidden, PermissionDenied (and
    /// audited) if it is visible but not writable
    fn check_modify_permission(
        &self,
        entity: &GraphEntity,
        ctx: &AgentContext,
        action: &str,
    ) -> McpResult<()> {
        self.check_read_permission(entity, ctx, action)?;
        self.write_permission(entity, ctx).inspect_err(|err| {
            self.audit(ctx, action, "entity", &entity.name, false, err.to_string());
        })
    }

    /// Permission to create an entity in its (already determined) scope
    fn check_create_permission(
        &self,
        entity: &GraphEntity,
        ctx: &AgentContext,
        action: &str,
    ) -> McpResult<()> {
        let result = if ctx.is_trusted() {
            Ok(())
        } else if entity.scope == "global" {
            Err(global_write_denied(entity, ctx))
        } else if Self::holds_scope(entity, ctx) {
            Ok(())
        } else {
            Err(McpError::PermissionDenied(format!(
                "Cannot create entity '{}' in scope '{}' (your scopes={:?})",
                entity.name, entity.scope, ctx.scopes
            )))
        };
        result.inspect_err(|err| {
            self.audit(ctx, action, "entity", &entity.name, false, err.to_string());
        })
    }

    /// Record an attempt to change or link an entity the agent may not see
    fn audit_hidden(&self, ctx: &AgentContext, action: &str, resource_id: &str) {
        self.audit(
            ctx,
            action,
            "entity",
            resource_id,
            false,
            "not visible to this agent".to_string(),
        );
    }

    /// Record an MCP change or denial in the audit log
    ///
    /// Entries go to the store's audit column family, the same one the REST API's
    /// `/api/v1/audit` lists. A failure to write is logged, not returned.
    fn audit(
        &self,
        ctx: &AgentContext,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        allowed: bool,
        details: String,
    ) {
        let entry = StoredAuditEntry::new(
            ctx.agent_id.clone(),
            format!("mcp:{}", ctx.role),
            action.to_string(),
            resource_type.to_string(),
            resource_id.to_string(),
            if allowed { "allowed" } else { "denied" }.to_string(),
            Some(format!("MCP (trust {}): {}", ctx.trust_level, details)),
        );
        let store = AuditStore::new(Arc::clone(self.memory.store().kv()));
        if let Err(e) = store.log(&entry) {
            tracing::warn!("Failed to write MCP audit entry: {}", e);
        }
    }

    /// Determine scope for a new entity based on its type
    fn determine_scope(&self, entity: &GraphEntity, ctx: &AgentContext) -> String {
        match entity.entity_type.as_str() {
            // Global types - universal knowledge
            "Rule" | "Person" | "Identity" | "RuleCollection" | "BestPractice" => {
                "global".to_string()
            }

            // Project types - create project scope
            "Project" => entity.name.clone(),

            // Session types - ephemeral agent scope
            "Session" | "Thought" | "Cache" => Self::own_session_scope(ctx),

            // Default - the agent's first own scope; global for trusted agents or agents
            // without one (where only trusted agents may write)
            _ => ctx
                .scopes
                .iter()
                .find(|scope| *scope != "global")
                .filter(|_| !ctx.is_trusted())
                .or_else(|| ctx.scopes.first())
                .cloned()
                .unwrap_or_else(|| "global".to_string()),
        }
    }

    /// Embeddings the provider computed since start (stored ones are reused, not counted)
    pub fn embeddings_computed(&self) -> usize {
        self.embeddings_computed.load(Ordering::Relaxed)
    }

    /// The memory layer holding the entities, shared (for background maintenance)
    pub fn shared_memory(&self) -> Arc<MemoryLayer> {
        Arc::clone(&self.memory)
    }

    /// The memory layer holding the entities
    pub fn memory(&self) -> &MemoryLayer {
        &self.memory
    }

    /// The memory id an entity is stored under
    pub fn entity_id(&self, name: &str) -> Option<MemoryId> {
        self.name_index.get(name)
    }

    /// Read the audit trail of MCP changes and denials (newest first)
    pub fn audit_entries(&self, query: &AuditQuery) -> McpResult<(Vec<StoredAuditEntry>, u32)> {
        AuditStore::new(Arc::clone(self.memory.store().kv()))
            .list(query)
            .map_err(McpError::from)
    }

    /// Get a reference to the relation store (for auditing)
    pub fn relations(&self) -> &PersistentRelationStore {
        &self.relations
    }
}

/// The denial for an untrusted agent writing the global scope
fn global_write_denied(entity: &GraphEntity, ctx: &AgentContext) -> McpError {
    McpError::PermissionDenied(format!(
        "Cannot write entity '{}' in the global scope: that needs a trusted agent \
         (trust >= {} in ~/.aidb/config.toml), and agent '{}' has trust {}",
        entity.name,
        crate::types::TRUSTED_LEVEL,
        ctx.agent_id,
        ctx.trust_level
    ))
}

/// A relation as it appears in the audit log
fn relation_label(relation: &StoredRelation) -> String {
    format!(
        "{} -{}-> {}",
        relation.from, relation.relation_type, relation.to
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Create an in-memory test manager (uses mock embeddings, no API key needed)
    async fn create_test_manager() -> (KnowledgeGraphManager, TempDir) {
        let dir = TempDir::new().unwrap();
        // Use in_memory() for tests - it uses mock embeddings and doesn't need API key
        let manager = KnowledgeGraphManager::in_memory().await.unwrap();
        (manager, dir)
    }

    fn new_entity(name: &str, entity_type: &str) -> GraphEntity {
        GraphEntity {
            name: name.to_string(),
            entity_type: entity_type.to_string(),
            observations: vec!["original".to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        }
    }

    fn worker(agent_id: &str, scopes: &[&str]) -> AgentContext {
        AgentContext {
            agent_id: agent_id.to_string(),
            role: "worker".to_string(),
            project: "global".to_string(),
            trust_level: 1,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn assert_denied<T: std::fmt::Debug>(result: McpResult<T>) {
        match result {
            Err(McpError::PermissionDenied(_)) => {}
            other => panic!("expected a permission denial, got {:?}", other),
        }
    }

    fn relation(from: &str, to: &str) -> GraphRelation {
        GraphRelation {
            from: from.to_string(),
            to: to.to_string(),
            relation_type: "relates_to".to_string(),
        }
    }

    #[tokio::test]
    async fn test_stored_embeddings_are_reused_after_a_restart() {
        let dir = TempDir::new().unwrap();
        let ctx = AgentContext::admin();
        {
            let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
                .await
                .unwrap();
            manager
                .create_entities(
                    vec![new_entity("Rule_A", "Rule"), new_entity("Rule_B", "Rule")],
                    &ctx,
                )
                .await
                .unwrap();
            assert_eq!(manager.embeddings_computed(), 2);
        }

        // A new process finds both embeddings stored and computes none
        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();
        assert_eq!(manager.embeddings_computed(), 0);

        // Changing an entity's observations re-embeds just that entity
        manager
            .add_observations(
                vec![ObservationAddition {
                    entity_name: "Rule_A".to_string(),
                    contents: vec!["new fact".to_string()],
                }],
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(manager.embeddings_computed(), 1);

        // Deleting an entity drops its stored embedding
        let id = manager.entity_id("Rule_B").unwrap();
        assert!(manager.load_embedding(id).is_some());
        manager
            .delete_entities(vec!["Rule_B".to_string()], &ctx)
            .await
            .unwrap();
        assert!(manager.load_embedding(id).is_none());
    }

    #[test]
    fn test_embedding_provider_is_never_mocked_silently() {
        let section = |provider: &str, key: &str| crate::config::EmbeddingSection {
            provider: provider.to_string(),
            api_key: key.to_string(),
            ..Default::default()
        };
        assert!(embedding_service_from(&section("", "")).unwrap().is_none());
        assert!(embedding_service_from(&section("none", ""))
            .unwrap()
            .is_none());
        assert!(embedding_service_from(&section("mock/8", ""))
            .unwrap()
            .is_some());
        for (provider, key) in [
            ("openia/text-embedding-3-small", "k"),
            ("text-embedding-3-small", "k"),
            ("openai/text-embedding-3-small", ""),
        ] {
            assert!(
                embedding_service_from(&section(provider, key)).is_err(),
                "{} should be refused",
                provider
            );
        }
        // The default is no provider at all
        assert!(crate::config::EmbeddingSection::default()
            .provider
            .is_empty());
    }

    #[tokio::test]
    async fn test_untrusted_agents_cannot_write_global() {
        let (manager, _dir) = create_test_manager().await;
        let admin = AgentContext::admin();
        manager
            .create_entities(
                vec![new_entity("Rule_A", "Rule"), new_entity("Rule_B", "Rule")],
                &admin,
            )
            .await
            .unwrap();
        manager
            .create_relations(vec![relation("Rule_A", "Rule_B")], &admin)
            .await
            .unwrap();

        // Neither an anonymous agent nor a worker listing "global" among its scopes is trusted
        for ctx in [AgentContext::anonymous(), AgentContext::assistant()] {
            assert_denied(
                manager
                    .create_entities(vec![new_entity("Rule_Mine", "Rule")], &ctx)
                    .await,
            );
            assert_denied(
                manager
                    .add_observations(
                        vec![ObservationAddition {
                            entity_name: "Rule_A".to_string(),
                            contents: vec!["defaced".to_string()],
                        }],
                        &ctx,
                    )
                    .await,
            );
            assert_denied(
                manager
                    .delete_observations(
                        vec![ObservationDeletion {
                            entity_name: "Rule_A".to_string(),
                            observations: vec!["original".to_string()],
                        }],
                        &ctx,
                    )
                    .await,
            );
            assert_denied(
                manager
                    .delete_entities(vec!["Rule_A".to_string()], &ctx)
                    .await,
            );
            assert_denied(
                manager
                    .create_relations(vec![relation("Rule_A", "Rule_Mine")], &ctx)
                    .await,
            );
            assert_denied(
                manager
                    .delete_relations(vec![relation("Rule_A", "Rule_B")], &ctx)
                    .await,
            );
        }

        // Nothing changed
        assert!(manager.get_entity("Rule_Mine").await.unwrap().is_none());
        let rule = manager.get_entity("Rule_A").await.unwrap().unwrap();
        assert_eq!(rule.observations, vec!["original".to_string()]);
        assert!(manager.relations().exists("Rule_A", "Rule_B", "relates_to"));
    }

    #[tokio::test]
    async fn test_mutations_and_denials_are_audited() {
        let (manager, _dir) = create_test_manager().await;
        let admin = AgentContext::admin();
        manager
            .create_entities(vec![new_entity("Rule_A", "Rule")], &admin)
            .await
            .unwrap();
        manager
            .add_observations(
                vec![ObservationAddition {
                    entity_name: "Rule_A".to_string(),
                    contents: vec!["more".to_string()],
                }],
                &admin,
            )
            .await
            .unwrap();
        assert_denied(
            manager
                .delete_entities(vec!["Rule_A".to_string()], &AgentContext::anonymous())
                .await,
        );

        let (entries, total) = manager.audit_entries(&AuditQuery::default()).unwrap();
        assert_eq!(total, 3, "{:#?}", entries);
        let find = |action: &str| entries.iter().find(|e| e.action == action).unwrap();
        let created = find("create_entities");
        assert_eq!(created.resource_id, "Rule_A");
        assert_eq!(created.agent_id, "admin-agent");
        assert_eq!(created.result, "allowed");
        assert_eq!(find("add_observations").result, "allowed");
        let denied = find("delete_entities");
        assert_eq!(denied.result, "denied");
        assert_eq!(denied.agent_id, "anonymous");
        assert!(denied.details.as_deref().unwrap().contains("global"));
    }

    #[tokio::test]
    async fn test_workers_write_only_their_own_scopes() {
        let (manager, _dir) = create_test_manager().await;
        let alice = worker("alice", &["team_a"]);
        let bob = worker("bob", &["team_b"]);
        let carol = worker("carol", &["team_a"]);

        // A worker's default entity lands in its own scope, not in global
        let created = manager
            .create_entities(vec![new_entity("Note_A", "Note")], &alice)
            .await
            .unwrap();
        assert_eq!(created[0].scope, "team_a");

        // Bob shares no scope with it, so for him it does not exist: adding is NotFound and
        // deleting skips it, exactly as for a missing entity
        let add = |who: &str| {
            vec![ObservationAddition {
                entity_name: "Note_A".to_string(),
                contents: vec![format!("from {}", who)],
            }]
        };
        assert!(matches!(
            manager.add_observations(add("bob"), &bob).await,
            Err(McpError::NotFound(name)) if name == "Note_A"
        ));
        let deleted = manager
            .delete_entities(vec!["Note_A".to_string()], &bob)
            .await
            .unwrap();
        assert!(deleted.is_empty());
        assert!(manager.get_entity("Note_A").await.unwrap().is_some());

        // Carol shares team_a, so she may add to it; the owner may delete it
        manager
            .add_observations(add("carol"), &carol)
            .await
            .unwrap();
        manager
            .delete_entities(vec!["Note_A".to_string()], &alice)
            .await
            .unwrap();
        assert!(manager.get_entity("Note_A").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_denied_batch_changes_nothing() {
        let (manager, _dir) = create_test_manager().await;
        let alice = worker("alice", &["team_a"]);
        manager
            .create_entities(vec![new_entity("Note_A", "Note")], &alice)
            .await
            .unwrap();
        manager
            .create_entities(vec![new_entity("Rule_G", "Rule")], &AgentContext::admin())
            .await
            .unwrap();

        // The second name is denied, so the first must not be deleted either
        assert_denied(
            manager
                .delete_entities(vec!["Note_A".to_string(), "Rule_G".to_string()], &alice)
                .await,
        );
        assert!(manager.get_entity("Note_A").await.unwrap().is_some());

        // Same for a create batch with one global entity
        assert_denied(
            manager
                .create_entities(
                    vec![new_entity("Note_B", "Note"), new_entity("Rule_H", "Rule")],
                    &alice,
                )
                .await,
        );
        assert!(manager.get_entity("Note_B").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_trusted_agent_writes_every_scope() {
        let (manager, _dir) = create_test_manager().await;
        let alice = worker("alice", &["team_a"]);
        manager
            .create_entities(vec![new_entity("Note_A", "Note")], &alice)
            .await
            .unwrap();
        manager
            .delete_entities(vec!["Note_A".to_string()], &AgentContext::admin())
            .await
            .unwrap();
        assert!(manager.get_entity("Note_A").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_create_and_get_entity() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        let entity = GraphEntity {
            name: "Project_Test".to_string(),
            entity_type: "Project".to_string(),
            observations: vec!["Test project".to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        };

        let created = manager.create_entities(vec![entity], &ctx).await.unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].name, "Project_Test");
        // Verify ownership was set
        assert_eq!(created[0].created_by, Some("admin-agent".to_string()));
        // Verify scope was auto-determined (Project type gets its own scope)
        assert_eq!(created[0].scope, "Project_Test");

        let retrieved = manager.get_entity("Project_Test").await.unwrap();
        assert!(retrieved.is_some());
    }

    #[tokio::test]
    async fn test_skip_duplicate_entity() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        let entity = GraphEntity {
            name: "Project_Dup".to_string(),
            entity_type: "Project".to_string(),
            observations: vec!["First".to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        };

        manager
            .create_entities(vec![entity.clone()], &ctx)
            .await
            .unwrap();
        let created = manager.create_entities(vec![entity], &ctx).await.unwrap();
        assert_eq!(created.len(), 0);
    }

    #[tokio::test]
    async fn test_create_and_get_relations() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create entities first
        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "A".to_string(),
                        entity_type: "Entity".to_string(),
                        observations: vec![],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                    GraphEntity {
                        name: "B".to_string(),
                        entity_type: "Entity".to_string(),
                        observations: vec![],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                ],
                &ctx,
            )
            .await
            .unwrap();

        // Create relation
        let relations = manager
            .create_relations(
                vec![GraphRelation {
                    from: "A".to_string(),
                    to: "B".to_string(),
                    relation_type: "relates_to".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        assert_eq!(relations.len(), 1);

        // Open nodes should include relation
        let graph = manager
            .open_nodes(vec!["A".to_string(), "B".to_string()], &ctx)
            .await
            .unwrap();
        assert_eq!(graph.relations.len(), 1);
    }

    #[tokio::test]
    async fn test_add_observations() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Entity_Test".to_string(),
                    entity_type: "Entity".to_string(),
                    observations: vec!["First observation".to_string()],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: None,
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        manager
            .add_observations(
                vec![ObservationAddition {
                    entity_name: "Entity_Test".to_string(),
                    contents: vec!["Second observation".to_string()],
                }],
                &ctx,
            )
            .await
            .unwrap();

        let entity = manager.get_entity("Entity_Test").await.unwrap().unwrap();
        assert_eq!(entity.observations.len(), 2);
    }

    #[tokio::test]
    async fn test_delete_entity() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        manager
            .create_entities(
                vec![GraphEntity {
                    name: "ToDelete".to_string(),
                    entity_type: "Entity".to_string(),
                    observations: vec![],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: None,
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        manager
            .delete_entities(vec!["ToDelete".to_string()], &ctx)
            .await
            .unwrap();

        let entity = manager.get_entity("ToDelete").await.unwrap();
        assert!(entity.is_none());
    }

    #[tokio::test]
    async fn test_query_cache_hit() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create entities with searchable content
        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "Project_Alpha".to_string(),
                        entity_type: "Project".to_string(),
                        observations: vec!["Alpha project description".to_string()],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                    GraphEntity {
                        name: "Project_Beta".to_string(),
                        entity_type: "Project".to_string(),
                        observations: vec!["Beta project description".to_string()],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                ],
                &ctx,
            )
            .await
            .unwrap();

        // First search - cache miss
        let result1 = manager.search_nodes("Project", &ctx).await.unwrap();

        // Second search with same query - should hit cache
        let result2 = manager.search_nodes("Project", &ctx).await.unwrap();

        // Both should return the same entities
        assert_eq!(result1.entities.len(), result2.entities.len());

        // Query with different case should also hit cache (normalized)
        let result3 = manager.search_nodes("project", &ctx).await.unwrap();
        assert_eq!(result1.entities.len(), result3.entities.len());
    }

    #[tokio::test]
    async fn test_query_cache_invalidation_on_create() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create initial entity
        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Item_First".to_string(),
                    entity_type: "Item".to_string(),
                    observations: vec!["First item".to_string()],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: None,
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Search and cache result
        let result1 = manager.search_nodes("Item", &ctx).await.unwrap();
        assert_eq!(result1.entities.len(), 1);

        // Create another entity (should invalidate cache)
        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Item_Second".to_string(),
                    entity_type: "Item".to_string(),
                    observations: vec!["Second item".to_string()],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: None,
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Search again - should get fresh results (cache was invalidated)
        let result2 = manager.search_nodes("Item", &ctx).await.unwrap();
        assert_eq!(result2.entities.len(), 2);
    }

    #[tokio::test]
    async fn test_query_cache_invalidation_on_delete() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create entities with searchable content
        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "Temp_One".to_string(),
                        entity_type: "Temp".to_string(),
                        observations: vec!["Temporary item one".to_string()],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                    GraphEntity {
                        name: "Temp_Two".to_string(),
                        entity_type: "Temp".to_string(),
                        observations: vec!["Temporary item two".to_string()],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                ],
                &ctx,
            )
            .await
            .unwrap();

        // Search for content in observations and cache result
        let result1 = manager.search_nodes("Temporary", &ctx).await.unwrap();
        assert_eq!(result1.entities.len(), 2);

        // Delete an entity (should invalidate cache)
        manager
            .delete_entities(vec!["Temp_One".to_string()], &ctx)
            .await
            .unwrap();

        // Search again - should get fresh results
        let result2 = manager.search_nodes("Temporary", &ctx).await.unwrap();
        assert_eq!(result2.entities.len(), 1);
        assert_eq!(result2.entities[0].name, "Temp_Two");
    }

    #[test]
    fn test_normalize_query() {
        assert_eq!(normalize_query("  Hello   World  "), "hello world");
        assert_eq!(normalize_query("UPPERCASE"), "uppercase");
        assert_eq!(normalize_query("mixed CASE query"), "mixed case query");
    }

    #[tokio::test]
    async fn test_semantic_search_integration() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create entities with different names but semantically related content
        manager
            .create_entities(
                vec![
                    GraphEntity {
                        name: "Build_Server_SSH".to_string(),
                        entity_type: "Credential".to_string(),
                        observations: vec![
                            "SSH access to the build server".to_string(),
                            "host: build.example.com".to_string(),
                            "port: 22".to_string(),
                        ],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                    GraphEntity {
                        name: "Release_Checklist".to_string(),
                        entity_type: "Configuration".to_string(),
                        observations: vec![
                            "Steps to publish a release".to_string(),
                            "Run the tests, then tag the commit".to_string(),
                        ],
                        access: None,
                        created_at: None,
                        last_accessed: None,
                        decay_score: None,
                        created_by: None,
                        scope: "global".to_string(),
                    },
                ],
                &ctx,
            )
            .await
            .unwrap();

        // Verify entities are in HNSW index
        let uuid_count = manager.id_to_name.read().len();
        assert_eq!(uuid_count, 2, "Both entities should be indexed in HNSW");

        // Search using text search (should find by keyword)
        let text_result = manager.search_nodes("SSH", &ctx).await.unwrap();
        assert!(
            !text_result.entities.is_empty(),
            "Text search should find SSH entity"
        );

        // Verify HNSW index has entries
        let hnsw_len = manager.vector_index.as_ref().unwrap().len();
        assert_eq!(hnsw_len, 2, "HNSW should have 2 vectors indexed");
    }

    #[tokio::test]
    async fn test_embedding_cache_stats() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();

        // Create an entity (triggers embedding generation)
        manager
            .create_entities(
                vec![GraphEntity {
                    name: "Test_Embedding".to_string(),
                    entity_type: "Test".to_string(),
                    observations: vec!["Testing embedding cache".to_string()],
                    access: None,
                    created_at: None,
                    last_accessed: None,
                    decay_score: None,
                    created_by: None,
                    scope: "global".to_string(),
                }],
                &ctx,
            )
            .await
            .unwrap();

        // Check embedding service cache stats
        if let Some(ref emb_svc) = manager.embedding_service {
            let stats = emb_svc.cache_stats();
            assert!(stats.is_some(), "Embedding cache should be enabled");
            let cache_stats = stats.unwrap();
            // At least one miss from creating the entity
            assert!(cache_stats.misses >= 1, "Should have at least 1 cache miss");
        }
    }

    fn simple_entity(name: &str, observation: &str) -> GraphEntity {
        GraphEntity {
            name: name.to_string(),
            entity_type: "Lesson".to_string(),
            observations: vec![observation.to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: None,
            scope: "global".to_string(),
        }
    }

    #[tokio::test]
    async fn test_observation_changes_replace_the_vector() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();
        manager
            .create_entities(vec![simple_entity("Lesson_C", "original")], &ctx)
            .await
            .unwrap();
        let id = manager.entity_id("Lesson_C").unwrap();
        let index = manager.vector_index.as_ref().unwrap();
        let before = index.get(id.0).unwrap();

        manager
            .add_observations(
                vec![ObservationAddition {
                    entity_name: "Lesson_C".into(),
                    contents: vec!["more".into()],
                }],
                &ctx,
            )
            .await
            .unwrap();
        let after_add = index.get(id.0).unwrap();
        assert_ne!(before, after_add, "the embedding must follow the new text");
        assert_eq!(index.len(), 1, "replaced, not duplicated");

        manager
            .delete_observations(
                vec![ObservationDeletion {
                    entity_name: "Lesson_C".into(),
                    observations: vec!["more".into()],
                }],
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(
            index.get(id.0).unwrap(),
            before,
            "same text, same embedding"
        );
        assert_eq!(index.len(), 1);
    }

    #[tokio::test]
    async fn test_delete_removes_vector_and_stored_embedding() {
        let (manager, _dir) = create_test_manager().await;
        let ctx = AgentContext::admin();
        manager
            .create_entities(vec![simple_entity("Lesson_D", "bye")], &ctx)
            .await
            .unwrap();
        let id = manager.entity_id("Lesson_D").unwrap();
        assert!(manager.load_embedding(id).is_some());

        manager
            .delete_entities(vec!["Lesson_D".into()], &ctx)
            .await
            .unwrap();
        assert!(manager.vector_index.as_ref().unwrap().is_empty());
        assert!(manager.id_to_name.read().is_empty());
        assert!(manager.load_embedding(id).is_none());
    }

    #[tokio::test]
    async fn test_restart_does_not_duplicate_vectors() {
        let dir = TempDir::new().unwrap();
        let ctx = AgentContext::admin();
        {
            let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
                .await
                .unwrap();
            manager
                .create_entities(
                    vec![
                        simple_entity("Lesson_E", "e"),
                        simple_entity("Lesson_F", "f"),
                    ],
                    &ctx,
                )
                .await
                .unwrap();
        }
        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();
        assert_eq!(manager.vector_index.as_ref().unwrap().len(), 2);
        assert_eq!(manager.id_to_name.read().len(), 2);
    }

    /// Embeddings an earlier version stored by entity name (with a plaintext copy of the
    /// text) are reused once, moved to the id-keyed format, and removed
    #[tokio::test]
    async fn test_legacy_embeddings_are_reused_and_removed() {
        let dir = TempDir::new().unwrap();
        let ctx = AgentContext::admin();
        let mut legacy_key = LEGACY_EMBEDDING_PREFIX.to_vec();
        legacy_key.extend_from_slice(b"Lesson_Old");
        let (id, vector) = {
            let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
                .await
                .unwrap();
            manager
                .create_entities(vec![simple_entity("Lesson_Old", "kept")], &ctx)
                .await
                .unwrap();
            let id = manager.entity_id("Lesson_Old").unwrap();
            let stored = manager.load_embedding(id).unwrap();
            let entity = manager.get_entity("Lesson_Old").await.unwrap().unwrap();
            // Store it the way earlier versions did, instead of the current record
            let legacy = serde_json::json!({
                "model": stored.model,
                "text": embedding_text(&entity),
                "vector": stored.vector,
            });
            manager
                .memory()
                .store()
                .kv()
                .put(
                    cf::METADATA,
                    &legacy_key,
                    &serde_json::to_vec(&legacy).unwrap(),
                )
                .unwrap();
            manager.kv.delete(cf::INDEXES, &embedding_key(id)).unwrap();
            (id, stored.vector)
        };

        let manager = KnowledgeGraphManager::new_with_mock_embeddings(dir.path())
            .await
            .unwrap();
        assert_eq!(
            manager.embeddings_computed(),
            0,
            "the old embedding is reused"
        );
        assert_eq!(manager.load_embedding(id).unwrap().vector, vector);
        assert!(
            manager
                .memory()
                .store()
                .kv()
                .get(cf::METADATA, &legacy_key)
                .unwrap()
                .is_none(),
            "the old record, with its plaintext copy, is removed"
        );
        assert_eq!(manager.vector_index.as_ref().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_in_memory_manager_cleans_up_its_storage() {
        let path = {
            let manager = KnowledgeGraphManager::in_memory().await.unwrap();
            manager._temp_dir.as_ref().unwrap().path().to_path_buf()
        };
        assert!(!path.exists(), "temporary storage must be removed on drop");
    }

    /// Cached search results are filtered for one agent; another agent with other
    /// permissions must never be served that list
    #[tokio::test]
    async fn test_search_cache_is_per_agent() {
        let (manager, _dir) = create_test_manager().await;
        let admin = AgentContext::admin();
        let mut hidden = simple_entity("Project_Zeta", "zeta roadmap");
        hidden.entity_type = "Project".into(); // its own project scope: hidden from others
        manager
            .create_entities(
                vec![simple_entity("Lesson_Zeta", "zeta basics"), hidden],
                &admin,
            )
            .await
            .unwrap();

        let anon = AgentContext::anonymous();
        let anon_view = manager.search_nodes("zeta", &anon).await.unwrap();
        assert!(anon_view.entities.iter().any(|e| e.name == "Lesson_Zeta"));
        assert!(anon_view.entities.iter().all(|e| e.name != "Project_Zeta"));

        let admin_view = manager.search_nodes("zeta", &admin).await.unwrap();
        assert!(
            admin_view.entities.iter().any(|e| e.name == "Project_Zeta"),
            "the admin must not be served the anonymous agent's cached results"
        );
    }

    #[test]
    fn test_search_cache_key_depends_on_the_agent() {
        let worker_a = worker("alice", &["team_a", "team_b"]);
        let mut reordered = worker_a.clone();
        reordered.scopes.reverse();
        assert_eq!(
            search_cache_key("Zeta  ROADMAP", &worker_a),
            search_cache_key("zeta roadmap", &reordered)
        );
        assert_ne!(
            search_cache_key("zeta", &worker_a),
            search_cache_key("zeta", &worker("alice", &["team_a"]))
        );
        assert_ne!(
            search_cache_key("zeta", &worker_a),
            search_cache_key("zeta", &AgentContext::admin())
        );
    }

    #[tokio::test]
    async fn test_input_limits() {
        let (manager, _dir) = create_test_manager().await;
        let admin = AgentContext::admin();
        let huge = "x".repeat(MAX_OBSERVATION_LEN + 1);
        let mut entity = simple_entity("Big", "small");
        entity.observations.push(huge.clone());
        assert!(matches!(
            manager.create_entities(vec![entity], &admin).await,
            Err(McpError::InvalidInput(_))
        ));
        assert!(matches!(
            manager
                .create_entities(vec![simple_entity("  ", "x")], &admin)
                .await,
            Err(McpError::InvalidInput(_))
        ));
        let too_many: Vec<GraphEntity> = (0..=MAX_BATCH)
            .map(|i| simple_entity(&format!("E{}", i), "x"))
            .collect();
        assert!(matches!(
            manager.create_entities(too_many, &admin).await,
            Err(McpError::InvalidInput(_))
        ));

        // The observation limit counts what the entity already holds
        let mut full = simple_entity("Full", "o0");
        full.observations = (0..MAX_OBSERVATIONS).map(|i| format!("o{}", i)).collect();
        manager.create_entities(vec![full], &admin).await.unwrap();
        assert!(matches!(
            manager
                .add_observations(
                    vec![ObservationAddition {
                        entity_name: "Full".into(),
                        contents: vec!["one more".into()],
                    }],
                    &admin,
                )
                .await,
            Err(McpError::InvalidInput(_))
        ));
        // Re-adding observations it already has is fine
        manager
            .add_observations(
                vec![ObservationAddition {
                    entity_name: "Full".into(),
                    contents: vec!["o1".into()],
                }],
                &admin,
            )
            .await
            .unwrap();
        assert!(manager.get_entity("Big").await.unwrap().is_none());
    }
}
