//! Conversion between knowledge graph types and AIDB types

use aidb_core::{AgentId, MemoryBuilder, MemoryObject, ScopeId};
use chrono::{TimeZone, Utc};

use crate::types::{AccessControl, GraphEntity, GraphRelation};

/// Convert an entity to an AIDB MemoryObject
pub fn entity_to_memory(
    entity: GraphEntity,
    scope_id: ScopeId,
    created_by: AgentId,
) -> MemoryObject {
    let mut builder = MemoryBuilder::new(scope_id, created_by)
        .text(entity.observations.join("\n"))
        .entity_type(&entity.entity_type)
        .entity_name(&entity.name);

    for obs in &entity.observations {
        builder = builder.observation(obs);
    }

    let mut memory = builder.build();

    // Set timestamps if provided
    if let Some(ts) = entity.created_at {
        if let Some(dt) = Utc.timestamp_millis_opt(ts).single() {
            memory.created_at = dt;
        }
    }

    if let Some(ts) = entity.last_accessed {
        if let Some(dt) = Utc.timestamp_millis_opt(ts).single() {
            memory.last_accessed = dt;
        }
    }

    if let Some(score) = entity.decay_score {
        memory.decay_score = score;
    }

    // Store access control, ownership, and scope in metadata
    let mut metadata = serde_json::json!({
        "scope": entity.scope,
    });

    if let Some(owner) = &entity.created_by {
        metadata["created_by"] = serde_json::json!(owner);
    }

    if let Some(access) = entity.access {
        metadata["access"] = serde_json::json!({
            "trust_required": access.trust_required,
            "project": access.project,
            "roles_denied": access.roles_denied,
        });
    }

    memory.metadata = metadata;

    memory
}

/// Convert an AIDB MemoryObject to an entity
pub fn memory_to_entity(memory: &MemoryObject) -> GraphEntity {
    let access = memory.metadata.get("access").map(|a| AccessControl {
        trust_required: a
            .get("trust_required")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32),
        project: a
            .get("project")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        roles_denied: a.get("roles_denied").and_then(|v| {
            v.as_array().map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
        }),
    });

    // Read ownership from metadata
    let created_by = memory
        .metadata
        .get("created_by")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // Read scope from metadata (default to "global")
    let scope = memory
        .metadata
        .get("scope")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "global".to_string());

    GraphEntity {
        name: memory.entity_name.clone(),
        entity_type: memory.entity_type.clone(),
        observations: memory.observations.clone(),
        access,
        created_at: Some(memory.created_at.timestamp_millis()),
        last_accessed: Some(memory.last_accessed.timestamp_millis()),
        decay_score: Some(memory.decay_score),
        created_by,
        scope,
    }
}

/// Convert a relation to an AIDB Edge
pub fn relation_to_edge(
    relation: &GraphRelation,
    target_id: aidb_core::MemoryId,
) -> aidb_core::Edge {
    aidb_core::Edge::new(&relation.relation_type, target_id)
}

/// Convert an AIDB Edge to a relation
pub fn edge_to_relation(from_name: &str, to_name: &str, edge: &aidb_core::Edge) -> GraphRelation {
    GraphRelation {
        from: from_name.to_string(),
        to: to_name.to_string(),
        relation_type: edge.relation_type.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::{AgentId, ScopeId};

    #[test]
    fn test_entity_to_memory_object() {
        let entity = GraphEntity {
            name: "Rule_WriteTests".to_string(),
            entity_type: "Rule".to_string(),
            observations: vec!["Write a test for every fix".to_string()],
            access: None,
            created_at: Some(1702857600000),
            last_accessed: Some(1702857600000),
            decay_score: Some(0.9),
            created_by: Some("admin".to_string()),
            scope: "global".to_string(),
        };

        let scope = ScopeId::new();
        let agent = AgentId::new();
        let memory = entity_to_memory(entity.clone(), scope, agent);

        assert_eq!(memory.entity_name, "Rule_WriteTests");
        assert_eq!(memory.entity_type, "Rule");
        assert_eq!(memory.observations.len(), 1);
        assert_eq!(
            memory.metadata.get("scope").unwrap().as_str().unwrap(),
            "global"
        );
        assert_eq!(
            memory.metadata.get("created_by").unwrap().as_str().unwrap(),
            "admin"
        );
    }

    #[test]
    fn test_memory_object_to_entity() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mut memory = aidb_core::MemoryObject::text(scope, agent, "Test content");
        memory.entity_name = "Project_AIDB".to_string();
        memory.entity_type = "Project".to_string();
        memory.observations = vec!["An AI database".to_string()];

        let entity = memory_to_entity(&memory);

        assert_eq!(entity.name, "Project_AIDB");
        assert_eq!(entity.entity_type, "Project");
        assert_eq!(entity.observations.len(), 1);
    }

    #[test]
    fn test_round_trip_conversion() {
        let original = GraphEntity {
            name: "Decision_UsePostgres".to_string(),
            entity_type: "Decision".to_string(),
            observations: vec![
                "PostgreSQL chosen for main database".to_string(),
                "Better JSONB support than MySQL".to_string(),
            ],
            access: Some(AccessControl {
                trust_required: Some(1),
                project: Some("global".to_string()),
                roles_denied: None,
            }),
            created_at: Some(1702857600000),
            last_accessed: Some(1702944000000),
            decay_score: Some(0.85),
            created_by: Some("assistant-agent".to_string()),
            scope: "Project_AIDB".to_string(),
        };

        let scope = ScopeId::new();
        let agent = AgentId::new();

        let memory = entity_to_memory(original.clone(), scope, agent);
        let converted = memory_to_entity(&memory);

        assert_eq!(converted.name, original.name);
        assert_eq!(converted.entity_type, original.entity_type);
        assert_eq!(converted.observations, original.observations);
        assert_eq!(converted.created_by, original.created_by);
        assert_eq!(converted.scope, original.scope);
    }
}
