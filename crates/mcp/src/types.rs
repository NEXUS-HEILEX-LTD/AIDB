//! Knowledge graph types
//!
//! Entities and relations use the JSON field names of the MCP reference memory server.

use serde::{Deserialize, Serialize};

/// A knowledge graph entity, stored as an AIDB MemoryObject
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEntity {
    pub name: String,
    #[serde(rename = "entityType")]
    pub entity_type: String,
    pub observations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<AccessControl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_accessed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decay_score: Option<f32>,
    /// Owner's agent_id - who created this entity
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Scope this entity belongs to: "global", "Project_X", "session_agent-id"
    #[serde(default = "default_scope")]
    pub scope: String,
}

fn default_scope() -> String {
    "global".to_string()
}

/// A directed relation between two entities
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphRelation {
    pub from: String,
    pub to: String,
    #[serde(rename = "relationType")]
    pub relation_type: String,
}

/// Access control metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessControl {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust_required: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles_denied: Option<Vec<String>>,
}

/// Trust level from which an agent is trusted: it may write the global scope and reach every
/// scope. Trust levels come from `~/.aidb/config.toml`.
pub const TRUSTED_LEVEL: u32 = 2;

/// Agent context for RBAC
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentContext {
    pub agent_id: String,
    pub role: String,
    pub project: String,
    pub trust_level: u32,
    /// Scopes this agent can access (loaded from config)
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl AgentContext {
    /// Whether this agent is trusted (trust level of at least [`TRUSTED_LEVEL`])
    pub fn is_trusted(&self) -> bool {
        self.trust_level >= TRUSTED_LEVEL
    }

    /// Create anonymous agent context
    pub fn anonymous() -> Self {
        Self {
            agent_id: "anonymous".to_string(),
            role: "anonymous".to_string(),
            project: "public".to_string(),
            trust_level: 0,
            scopes: vec![],
        }
    }

    /// Create an admin agent context (trusted)
    pub fn admin() -> Self {
        Self {
            agent_id: "admin-agent".to_string(),
            role: "admin".to_string(),
            project: "global".to_string(),
            trust_level: 2,
            scopes: vec!["global".to_string()],
        }
    }

    /// Create an assistant agent context (trust level 1)
    pub fn assistant() -> Self {
        Self {
            agent_id: "assistant-agent".to_string(),
            role: "assistant".to_string(),
            project: "global".to_string(),
            trust_level: 1,
            scopes: vec!["global".to_string(), "assistant_notes".to_string()],
        }
    }
}

/// Observation addition request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservationAddition {
    #[serde(rename = "entityName")]
    pub entity_name: String,
    pub contents: Vec<String>,
}

/// Observation deletion request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservationDeletion {
    #[serde(rename = "entityName")]
    pub entity_name: String,
    pub observations: Vec<String>,
}

/// Graph response (entities + relations)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeGraph {
    pub entities: Vec<GraphEntity>,
    pub relations: Vec<GraphRelation>,
}

/// Statistics response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphStats {
    pub entity_count: usize,
    pub relation_count: usize,
    pub type_breakdown: std::collections::HashMap<String, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest: Option<EntityRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest: Option<EntityRef>,
    pub access_patterns: AccessPatterns,
    pub average_decay_score: String,
    pub index_status: IndexStatus,
}

/// Entity reference (name + timestamp)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityRef {
    pub name: String,
    pub created_at: Option<i64>,
}

/// Access patterns in stats
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessPatterns {
    pub most_recent: Vec<AccessRecord>,
    pub least_recent: Vec<AccessRecord>,
}

/// Access record
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessRecord {
    pub name: String,
    pub last_accessed: Option<i64>,
}

/// Index status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStatus {
    pub indexed: usize,
    pub total: usize,
}

/// Projection level for search results
/// Controls how much data is returned per entity to reduce token usage
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Projection {
    /// Name + type only (~50 tokens per entity)
    Minimal,
    /// Name + type + first observation (~150 tokens per entity)
    #[default]
    Summary,
    /// Everything (~500+ tokens per entity)
    Full,
}

/// Projected entity - reduced representation based on projection level
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectedEntity {
    pub name: String,
    #[serde(rename = "entityType")]
    pub entity_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observations: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decay_score: Option<f32>,
}

impl ProjectedEntity {
    /// Create a projected entity from a full GraphEntity based on projection level
    pub fn from_entity(entity: &GraphEntity, projection: Projection) -> Self {
        match projection {
            Projection::Minimal => Self {
                name: entity.name.clone(),
                entity_type: entity.entity_type.clone(),
                summary: None,
                observations: None,
                decay_score: None,
            },
            Projection::Summary => Self {
                name: entity.name.clone(),
                entity_type: entity.entity_type.clone(),
                summary: entity.observations.first().cloned(),
                observations: None,
                decay_score: entity.decay_score,
            },
            Projection::Full => Self {
                name: entity.name.clone(),
                entity_type: entity.entity_type.clone(),
                summary: entity.observations.first().cloned(),
                observations: Some(entity.observations.clone()),
                decay_score: entity.decay_score,
            },
        }
    }
}

/// Graph response with projected entities (for search_nodes with projection)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectedGraph {
    pub entities: Vec<ProjectedEntity>,
    pub relations: Vec<GraphRelation>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_entity_serialization() {
        let entity = GraphEntity {
            name: "Project_AIDB".to_string(),
            entity_type: "Project".to_string(),
            observations: vec!["A database for AI".to_string()],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: None,
            created_by: Some("admin".to_string()),
            scope: "global".to_string(),
        };

        let json = serde_json::to_string(&entity).unwrap();
        assert!(json.contains("Project_AIDB"));
        assert!(json.contains("\"scope\":\"global\""));

        let parsed: GraphEntity = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.name, "Project_AIDB");
        assert_eq!(parsed.scope, "global");
    }

    #[test]
    fn test_relation_serialization() {
        let relation = GraphRelation {
            from: "Project_AIDB".to_string(),
            to: "Alice".to_string(),
            relation_type: "owned_by".to_string(),
        };

        let json = serde_json::to_string(&relation).unwrap();
        assert!(json.contains("owned_by"));
    }

    #[test]
    fn test_agent_context_default() {
        let ctx = AgentContext::anonymous();
        assert_eq!(ctx.role, "anonymous");
        assert_eq!(ctx.trust_level, 0);
    }

    #[test]
    fn test_projection_default() {
        let projection: Projection = Default::default();
        assert_eq!(projection, Projection::Summary);
    }

    #[test]
    fn test_projection_serialization() {
        assert_eq!(
            serde_json::to_string(&Projection::Minimal).unwrap(),
            "\"minimal\""
        );
        assert_eq!(
            serde_json::to_string(&Projection::Summary).unwrap(),
            "\"summary\""
        );
        assert_eq!(
            serde_json::to_string(&Projection::Full).unwrap(),
            "\"full\""
        );

        let parsed: Projection = serde_json::from_str("\"minimal\"").unwrap();
        assert_eq!(parsed, Projection::Minimal);
    }

    #[test]
    fn test_projected_entity_from_entity() {
        let entity = GraphEntity {
            name: "Test_Entity".to_string(),
            entity_type: "Test".to_string(),
            observations: vec![
                "First observation".to_string(),
                "Second observation".to_string(),
            ],
            access: None,
            created_at: None,
            last_accessed: None,
            decay_score: Some(0.85),
            created_by: None,
            scope: "global".to_string(),
        };

        // Minimal projection
        let minimal = ProjectedEntity::from_entity(&entity, Projection::Minimal);
        assert_eq!(minimal.name, "Test_Entity");
        assert_eq!(minimal.entity_type, "Test");
        assert!(minimal.summary.is_none());
        assert!(minimal.observations.is_none());
        assert!(minimal.decay_score.is_none());

        // Summary projection
        let summary = ProjectedEntity::from_entity(&entity, Projection::Summary);
        assert_eq!(summary.name, "Test_Entity");
        assert_eq!(summary.summary, Some("First observation".to_string()));
        assert!(summary.observations.is_none());
        assert_eq!(summary.decay_score, Some(0.85));

        // Full projection
        let full = ProjectedEntity::from_entity(&entity, Projection::Full);
        assert_eq!(full.name, "Test_Entity");
        assert_eq!(
            full.observations,
            Some(vec![
                "First observation".to_string(),
                "Second observation".to_string(),
            ])
        );
    }
}
