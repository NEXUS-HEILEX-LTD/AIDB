//! MemoryObject - The universal data container for AIDB
//!
//! Every piece of content stored in the database is a MemoryObject,
//! regardless of modality (text, image, audio, video, embedding, structured).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::agent::AgentId;
use super::scope::ScopeId;
use super::vector::Vector;

/// Unique identifier for a memory object
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MemoryId(pub Uuid);

impl MemoryId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for MemoryId {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Uuid> for MemoryId {
    fn from(id: Uuid) -> Self {
        Self(id)
    }
}

impl std::fmt::Display for MemoryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Content modality - the type of data stored
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Modality {
    /// Plain text content
    Text,
    /// Image data (PNG, JPEG, etc.)
    Image,
    /// Audio data (WAV, MP3, etc.)
    Audio,
    /// Video data (MP4, WebM, etc.)
    Video,
    /// Raw embedding vector (no source content)
    Embedding,
    /// Structured JSON data
    Structured,
}

impl Modality {
    /// Returns true if this modality typically requires blob storage
    pub fn is_blob(&self) -> bool {
        matches!(self, Modality::Image | Modality::Audio | Modality::Video)
    }

    /// Returns true if this modality should be auto-embedded
    pub fn should_embed(&self) -> bool {
        matches!(
            self,
            Modality::Text | Modality::Image | Modality::Audio | Modality::Video
        )
    }
}

/// Reference to content stored in blob storage
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobRef {
    /// Storage tier where blob resides
    pub tier: StorageTier,
    /// Unique blob identifier
    pub blob_id: Uuid,
    /// Content hash for integrity
    pub hash: [u8; 32],
    /// Size in bytes
    pub size: u64,
    /// MIME type
    pub mime_type: String,
}

/// Storage tier for tiered blob storage
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StorageTier {
    /// Hot tier - NVMe, fastest access
    Hot,
    /// Warm tier - SSD, balanced
    Warm,
    /// Cold tier - Object storage (S3), cheapest
    Cold,
}

/// Compression tier for memory decay lifecycle
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub enum CompressionTier {
    /// Cold tier - index stub only, original archived
    Cold = 0,
    /// Warm tier - summarized content
    Warm = 1,
    /// Hot tier - full content
    #[default]
    Hot = 2,
}

impl CompressionTier {
    /// Check if this tier has full content
    pub fn has_full_content(&self) -> bool {
        matches!(self, CompressionTier::Hot)
    }

    /// Check if this tier needs summarization
    pub fn needs_summarization(&self) -> bool {
        matches!(self, CompressionTier::Hot)
    }
}

/// A relation edge to another memory object
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    /// Relation type (e.g., "extracted_from", "related_to", "replied_to")
    pub relation_type: String,
    /// Target memory object
    pub target_id: MemoryId,
    /// Optional weight/strength of relation
    pub weight: Option<f32>,
    /// Optional metadata about the relation
    pub metadata: Option<serde_json::Value>,
}

impl Edge {
    pub fn new(relation_type: impl Into<String>, target_id: MemoryId) -> Self {
        Self {
            relation_type: relation_type.into(),
            target_id,
            weight: None,
            metadata: None,
        }
    }

    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = Some(weight);
        self
    }
}

/// The universal data container for all memory
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryObject {
    /// Unique identifier
    pub id: MemoryId,
    /// Scope this memory belongs to
    pub scope_id: ScopeId,
    /// Content modality
    pub modality: Modality,
    /// Inline content (for text/structured) or blob reference
    pub content: MemoryContent,
    /// Vector embeddings for similarity search
    pub embeddings: Vec<Vector>,
    /// Arbitrary metadata
    pub metadata: serde_json::Value,
    /// Graph relations to other objects
    pub relations: Vec<Edge>,
    /// Agent that created this memory
    pub created_by: AgentId,
    /// Creation timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Last update timestamp
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// Version for optimistic concurrency
    pub version: u64,
    /// Soft-delete flag
    pub deleted: bool,
    /// Optional TTL
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,

    // === Decay fields ===
    /// Last time this memory was accessed/retrieved
    pub last_accessed: chrono::DateTime<chrono::Utc>,
    /// Number of times this memory has been accessed
    pub access_count: u64,
    /// Computed decay score (0.0 = forgotten, 1.0 = fresh)
    pub decay_score: f32,
    /// Current compression tier
    pub compression_tier: CompressionTier,
    /// Flag indicating this memory needs summarization
    pub needs_summarization: bool,
    /// Reference to original content if this memory was compressed
    pub original_content_ref: Option<BlobRef>,

    // === Knowledge graph fields, used by the MCP server ===
    /// Entity type (e.g., "Project", "Rule", "Decision")
    pub entity_type: String,
    /// Human-readable entity name (e.g., "Project_AIDB")
    pub entity_name: String,
    /// Observations (facts about this entity)
    pub observations: Vec<String>,
}

/// Content storage - either inline or in blob storage
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MemoryContent {
    /// Inline text content
    Text(String),
    /// Inline structured data
    Structured(serde_json::Value),
    /// Inline embedding (no source)
    Embedding(Vector),
    /// Reference to blob storage
    Blob(BlobRef),
    /// No content (metadata-only entry)
    Empty,
}

impl MemoryObject {
    /// Create a new text memory
    pub fn text(scope_id: ScopeId, created_by: AgentId, content: impl Into<String>) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: MemoryId::new(),
            scope_id,
            modality: Modality::Text,
            content: MemoryContent::Text(content.into()),
            embeddings: Vec::new(),
            metadata: serde_json::Value::Null,
            relations: Vec::new(),
            created_by,
            created_at: now,
            updated_at: now,
            version: 1,
            deleted: false,
            expires_at: None,
            // Decay fields
            last_accessed: now,
            access_count: 0,
            decay_score: 1.0,
            compression_tier: CompressionTier::Hot,
            needs_summarization: false,
            original_content_ref: None,
            // Knowledge graph fields
            entity_type: String::new(),
            entity_name: String::new(),
            observations: Vec::new(),
        }
    }

    /// Create a new structured memory
    pub fn structured(scope_id: ScopeId, created_by: AgentId, data: serde_json::Value) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: MemoryId::new(),
            scope_id,
            modality: Modality::Structured,
            content: MemoryContent::Structured(data),
            embeddings: Vec::new(),
            metadata: serde_json::Value::Null,
            relations: Vec::new(),
            created_by,
            created_at: now,
            updated_at: now,
            version: 1,
            deleted: false,
            expires_at: None,
            // Decay fields
            last_accessed: now,
            access_count: 0,
            decay_score: 1.0,
            compression_tier: CompressionTier::Hot,
            needs_summarization: false,
            original_content_ref: None,
            // Knowledge graph fields
            entity_type: String::new(),
            entity_name: String::new(),
            observations: Vec::new(),
        }
    }

    /// Create a new blob memory
    pub fn blob(
        scope_id: ScopeId,
        created_by: AgentId,
        modality: Modality,
        blob_ref: BlobRef,
    ) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: MemoryId::new(),
            scope_id,
            modality,
            content: MemoryContent::Blob(blob_ref),
            embeddings: Vec::new(),
            metadata: serde_json::Value::Null,
            relations: Vec::new(),
            created_by,
            created_at: now,
            updated_at: now,
            version: 1,
            deleted: false,
            expires_at: None,
            // Decay fields
            last_accessed: now,
            access_count: 0,
            decay_score: 1.0,
            compression_tier: CompressionTier::Hot,
            needs_summarization: false,
            original_content_ref: None,
            // Knowledge graph fields
            entity_type: String::new(),
            entity_name: String::new(),
            observations: Vec::new(),
        }
    }

    /// Add an embedding to this memory
    pub fn with_embedding(mut self, embedding: Vector) -> Self {
        self.embeddings.push(embedding);
        self
    }

    /// Add metadata to this memory
    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }

    /// Add a relation to another memory
    pub fn with_relation(mut self, edge: Edge) -> Self {
        self.relations.push(edge);
        self
    }

    /// Set expiration time
    pub fn with_ttl(mut self, duration: chrono::Duration) -> Self {
        self.expires_at = Some(chrono::Utc::now() + duration);
        self
    }

    /// Check if memory is expired
    pub fn is_expired(&self) -> bool {
        if let Some(expires_at) = self.expires_at {
            chrono::Utc::now() > expires_at
        } else {
            false
        }
    }

    /// Get text content if this is a text memory
    pub fn as_text(&self) -> Option<&str> {
        match &self.content {
            MemoryContent::Text(s) => Some(s),
            _ => None,
        }
    }

    /// Get structured content if this is a structured memory
    pub fn as_structured(&self) -> Option<&serde_json::Value> {
        match &self.content {
            MemoryContent::Structured(v) => Some(v),
            _ => None,
        }
    }

    /// Get blob reference if this is a blob memory
    pub fn as_blob(&self) -> Option<&BlobRef> {
        match &self.content {
            MemoryContent::Blob(b) => Some(b),
            _ => None,
        }
    }
}

/// Builder for creating memories with common patterns
#[derive(Debug)]
pub struct MemoryBuilder {
    scope_id: ScopeId,
    created_by: AgentId,
    modality: Modality,
    content: MemoryContent,
    embeddings: Vec<Vector>,
    metadata: serde_json::Value,
    relations: Vec<Edge>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    // Knowledge graph fields
    entity_type: String,
    entity_name: String,
    observations: Vec<String>,
}

impl MemoryBuilder {
    pub fn new(scope_id: ScopeId, created_by: AgentId) -> Self {
        Self {
            scope_id,
            created_by,
            modality: Modality::Text,
            content: MemoryContent::Empty,
            embeddings: Vec::new(),
            metadata: serde_json::Value::Null,
            relations: Vec::new(),
            expires_at: None,
            // Knowledge graph fields
            entity_type: String::new(),
            entity_name: String::new(),
            observations: Vec::new(),
        }
    }

    pub fn text(mut self, content: impl Into<String>) -> Self {
        self.modality = Modality::Text;
        self.content = MemoryContent::Text(content.into());
        self
    }

    pub fn structured(mut self, data: serde_json::Value) -> Self {
        self.modality = Modality::Structured;
        self.content = MemoryContent::Structured(data);
        self
    }

    pub fn blob(mut self, modality: Modality, blob_ref: BlobRef) -> Self {
        self.modality = modality;
        self.content = MemoryContent::Blob(blob_ref);
        self
    }

    pub fn embedding(mut self, vector: Vector) -> Self {
        self.embeddings.push(vector);
        self
    }

    pub fn metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }

    pub fn relation(mut self, edge: Edge) -> Self {
        self.relations.push(edge);
        self
    }

    pub fn ttl(mut self, duration: chrono::Duration) -> Self {
        self.expires_at = Some(chrono::Utc::now() + duration);
        self
    }

    /// Set the knowledge graph entity type
    pub fn entity_type(mut self, entity_type: impl Into<String>) -> Self {
        self.entity_type = entity_type.into();
        self
    }

    /// Set the knowledge graph entity name
    pub fn entity_name(mut self, name: impl Into<String>) -> Self {
        self.entity_name = name.into();
        self
    }

    /// Add an observation about the entity
    pub fn observation(mut self, obs: impl Into<String>) -> Self {
        self.observations.push(obs.into());
        self
    }

    pub fn build(self) -> MemoryObject {
        let now = chrono::Utc::now();
        MemoryObject {
            id: MemoryId::new(),
            scope_id: self.scope_id,
            modality: self.modality,
            content: self.content,
            embeddings: self.embeddings,
            metadata: self.metadata,
            relations: self.relations,
            created_by: self.created_by,
            created_at: now,
            updated_at: now,
            version: 1,
            deleted: false,
            expires_at: self.expires_at,
            // Decay fields
            last_accessed: now,
            access_count: 0,
            decay_score: 1.0,
            compression_tier: CompressionTier::Hot,
            needs_summarization: false,
            original_content_ref: None,
            // Knowledge graph fields
            entity_type: self.entity_type,
            entity_name: self.entity_name,
            observations: self.observations,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_memory_object_text() {
        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "Hello, world!");

        assert_eq!(memory.modality, Modality::Text);
        assert_eq!(memory.as_text(), Some("Hello, world!"));
        assert_eq!(memory.version, 1);
        assert!(!memory.deleted);
    }

    #[test]
    fn test_memory_builder() {
        let scope = ScopeId::new();
        let agent = AgentId::new();
        let other_memory = MemoryId::new();

        let memory = MemoryBuilder::new(scope, agent)
            .text("Test content")
            .embedding(Vector::new(vec![1.0, 2.0, 3.0]))
            .metadata(serde_json::json!({"key": "value"}))
            .relation(Edge::new("related_to", other_memory))
            .build();

        assert_eq!(memory.embeddings.len(), 1);
        assert_eq!(memory.relations.len(), 1);
        assert_eq!(memory.metadata["key"], "value");
    }

    #[test]
    fn test_memory_ttl() {
        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory =
            MemoryObject::text(scope, agent, "Ephemeral").with_ttl(chrono::Duration::seconds(-1));

        assert!(memory.is_expired());
    }

    #[test]
    fn test_memory_id_ord() {
        // Test that MemoryId implements Ord correctly
        let id1 = MemoryId::new();
        let id2 = MemoryId::new();
        let id3 = MemoryId::new();

        // Create a vector and sort it
        let mut ids = [id3, id1, id2];
        ids.sort();

        // After sorting, should be in deterministic order
        assert_eq!(ids.len(), 3);

        // Verify ordering is consistent
        assert!(ids[0] <= ids[1]);
        assert!(ids[1] <= ids[2]);

        // Test comparison operators
        let id_a = MemoryId::new();
        let id_b = id_a; // Same ID

        assert_eq!(id_a.cmp(&id_b), std::cmp::Ordering::Equal);
        assert!(id_a == id_b);
        assert!(id_a <= id_b);
        assert!(id_a >= id_b);
    }

    #[test]
    fn test_memory_id_sort_by_key() {
        // Test the specific use case: sorting MemoryObjects by id
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mem1 = MemoryObject::text(scope, agent, "First");
        let mem2 = MemoryObject::text(scope, agent, "Second");
        let mem3 = MemoryObject::text(scope, agent, "Third");

        let mut memories = [mem3.clone(), mem1.clone(), mem2.clone()];

        // This is the exact operation used in query executor
        memories.sort_by_key(|m| m.id);

        // Should not panic and should produce sorted result
        assert_eq!(memories.len(), 3);

        // Verify they are sorted by ID
        assert!(memories[0].id <= memories[1].id);
        assert!(memories[1].id <= memories[2].id);
    }

    #[test]
    fn test_memory_id_dedup_by_key() {
        // Test dedup_by_key which also requires Ord
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mem1 = MemoryObject::text(scope, agent, "First");
        let mem1_clone = mem1.clone(); // Same ID

        let mut memories = vec![mem1.clone(), mem1_clone];

        // Sort first (required for dedup_by_key)
        memories.sort_by_key(|m| m.id);
        memories.dedup_by_key(|m| m.id);

        // Should have only one element after dedup
        assert_eq!(memories.len(), 1);
    }

    #[test]
    fn test_compression_tier_ordering() {
        // Test that compression tiers can be compared
        assert!(CompressionTier::Hot > CompressionTier::Warm);
        assert!(CompressionTier::Warm > CompressionTier::Cold);

        // Test default
        assert_eq!(CompressionTier::default(), CompressionTier::Hot);
    }

    #[test]
    fn test_memory_object_decay_fields() {
        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "Test content");

        // New decay fields should have sensible defaults
        assert_eq!(memory.access_count, 0);
        assert!(memory.decay_score >= 0.0 && memory.decay_score <= 1.0);
        assert_eq!(memory.compression_tier, CompressionTier::Hot);
        assert!(!memory.needs_summarization);
        assert!(memory.original_content_ref.is_none());

        // last_accessed should be close to created_at
        let diff = memory.last_accessed - memory.created_at;
        assert!(diff.num_seconds().abs() < 1);
    }

    #[test]
    fn test_memory_object_entity_fields() {
        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = MemoryObject::text(scope, agent, "Test content");

        // Knowledge graph fields should have defaults
        assert_eq!(memory.entity_type, "");
        assert_eq!(memory.entity_name, "");
        assert!(memory.observations.is_empty());
    }

    #[test]
    fn test_memory_object_entity_builder() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let memory = MemoryBuilder::new(scope, agent)
            .text("User preference")
            .entity_type("Rule")
            .entity_name("Rule_DarkMode")
            .observation("User prefers dark mode")
            .observation("Set in settings on 2025-12-17")
            .build();

        assert_eq!(memory.entity_type, "Rule");
        assert_eq!(memory.entity_name, "Rule_DarkMode");
        assert_eq!(memory.observations.len(), 2);
        assert_eq!(memory.observations[0], "User prefers dark mode");
    }
}
