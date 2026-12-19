//! Memory operations beyond create/read/update/delete: relations, promotion, TTL and recall

use std::collections::HashSet;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};

use aidb_core::{Capability, CapabilityToken, Edge, MemoryId, MemoryObject, ScopeId};
use aidb_memory::{MemoryQuery, ScopeStore};
use aidb_policy::Action;
use aidb_query::ScopeRef;

use crate::enforce::Enforcer;
use crate::error::{ApiError, ApiResult};
use crate::handlers::memory::{parse_scope_id, parse_ttl, MemoryResponse};
use crate::middleware::AuthenticatedAgent;
use crate::state::AppState;

/// Read a memory the caller may read (404 if missing, 403 if out of reach)
async fn readable(
    state: &AppState,
    auth: &AuthenticatedAgent,
    token: &CapabilityToken,
    id: MemoryId,
) -> ApiResult<MemoryObject> {
    let memory = state
        .memory
        .get(token, id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Memory {} not found", id)))?;
    Enforcer::load(state, auth)?.check(Action::Read, memory.scope_id)?;
    Ok(memory)
}

// ============ Relations ============

#[derive(Debug, Deserialize)]
pub struct AddRelationRequest {
    pub relation_type: String,
    pub target_id: MemoryId,
    #[serde(default)]
    pub weight: Option<f32>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct OutgoingRelation {
    pub relation_type: String,
    pub target_id: MemoryId,
    pub weight: Option<f32>,
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct IncomingRelation {
    pub relation_type: String,
    pub source_id: MemoryId,
}

#[derive(Debug, Serialize)]
pub struct RelationsResponse {
    pub id: MemoryId,
    /// Relations stored on this memory
    pub outgoing: Vec<OutgoingRelation>,
    /// Relations from other memories the caller can read
    pub incoming: Vec<IncomingRelation>,
}

#[derive(Debug, Deserialize)]
pub struct RemoveRelationQuery {
    /// Only remove relations of this type (default: every relation to the target)
    pub relation_type: Option<String>,
}

fn outgoing(memory: &MemoryObject) -> Vec<OutgoingRelation> {
    memory
        .relations
        .iter()
        .map(|edge| OutgoingRelation {
            relation_type: edge.relation_type.clone(),
            target_id: edge.target_id,
            weight: edge.weight,
            metadata: edge.metadata.clone(),
        })
        .collect()
}

async fn relations_response(
    state: &AppState,
    token: &CapabilityToken,
    memory: &MemoryObject,
) -> ApiResult<RelationsResponse> {
    let readable = state
        .memory
        .recall(token, MemoryQuery::all().with_limit(usize::MAX))
        .await?;
    let incoming = readable
        .iter()
        .flat_map(|source| {
            source
                .relations
                .iter()
                .filter(|edge| edge.target_id == memory.id)
                .map(|edge| IncomingRelation {
                    relation_type: edge.relation_type.clone(),
                    source_id: source.id,
                })
        })
        .collect();
    Ok(RelationsResponse {
        id: memory.id,
        outgoing: outgoing(memory),
        incoming,
    })
}

/// Store a changed memory as the next version
async fn save(
    state: &AppState,
    token: &CapabilityToken,
    mut memory: MemoryObject,
) -> ApiResult<MemoryObject> {
    memory.version += 1;
    memory.updated_at = chrono::Utc::now();
    state.memory.update(token, memory.clone()).await?;
    Ok(memory)
}

/// `GET /api/v1/memories/:id/relations`: a memory's relations in both directions
pub async fn list_relations(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path(id): Path<MemoryId>,
) -> ApiResult<Json<RelationsResponse>> {
    let token = auth.to_capability_token();
    let memory = readable(&state, &auth, &token, id).await?;
    Ok(Json(relations_response(&state, &token, &memory).await?))
}

/// `POST /api/v1/memories/:id/relations`: relate this memory to another
///
/// The relation is stored on this (source) memory, so the caller needs to update it, and to
/// read the target. Adding a relation that already exists changes nothing.
pub async fn add_relation(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path(id): Path<MemoryId>,
    Json(req): Json<AddRelationRequest>,
) -> ApiResult<(StatusCode, Json<RelationsResponse>)> {
    let relation_type = req.relation_type.trim().to_string();
    if relation_type.is_empty() {
        return Err(ApiError::bad_request("relation_type must not be empty"));
    }
    if req.target_id == id {
        return Err(ApiError::bad_request("A memory cannot relate to itself"));
    }
    let token = auth.to_capability_token();
    let mut memory = readable(&state, &auth, &token, id).await?;
    Enforcer::load(&state, &auth)?.check(Action::Update, memory.scope_id)?;
    let target = readable(&state, &auth, &token, req.target_id).await?;
    if target.deleted {
        return Err(ApiError::not_found(format!(
            "Memory {} not found",
            target.id
        )));
    }

    let exists = memory
        .relations
        .iter()
        .any(|e| e.relation_type == relation_type && e.target_id == target.id);
    if !exists {
        let mut edge = Edge::new(relation_type, target.id);
        edge.weight = req.weight;
        edge.metadata = req.metadata;
        memory.relations.push(edge);
        memory = save(&state, &token, memory).await?;
    }
    Ok((
        StatusCode::CREATED,
        Json(relations_response(&state, &token, &memory).await?),
    ))
}

/// `DELETE /api/v1/memories/:id/relations/:target_id[?relation_type=…]`
pub async fn remove_relation(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path((id, target_id)): Path<(MemoryId, MemoryId)>,
    Query(query): Query<RemoveRelationQuery>,
) -> ApiResult<Json<RelationsResponse>> {
    let token = auth.to_capability_token();
    let mut memory = readable(&state, &auth, &token, id).await?;
    Enforcer::load(&state, &auth)?.check(Action::Update, memory.scope_id)?;

    let before = memory.relations.len();
    memory.relations.retain(|edge| {
        !(edge.target_id == target_id
            && query
                .relation_type
                .as_deref()
                .is_none_or(|t| t == edge.relation_type))
    });
    if memory.relations.len() == before {
        return Err(ApiError::not_found(format!(
            "Memory {} has no such relation to {}",
            id, target_id
        )));
    }
    let memory = save(&state, &token, memory).await?;
    Ok(Json(relations_response(&state, &token, &memory).await?))
}

// ============ Promote ============

#[derive(Debug, Deserialize)]
pub struct PromoteRequest {
    /// An ancestor of the memory's scope: its team, org or "global"
    pub target_scope_id: String,
}

/// `POST /api/v1/memories/:id/promote`: copy a memory up the hierarchy
///
/// The copy goes to an ancestor of the memory's scope (from an agent scope to its team, org
/// or Global), relates back to the original with "promoted_from", and starts at version 1.
/// Needs the promote capability (or an admin one) and write access to the target, so only
/// admins promote to Global.
pub async fn promote_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path(id): Path<MemoryId>,
    Json(req): Json<PromoteRequest>,
) -> ApiResult<(StatusCode, Json<MemoryResponse>)> {
    let token = auth.to_capability_token();
    if !token.has_capability(Capability::Promote) && !token.has_admin_capability() {
        return Err(ApiError::forbidden(
            "Promoting a memory needs the promote capability",
        ));
    }
    let source = readable(&state, &auth, &token, id).await?;
    if source.deleted {
        return Err(ApiError::not_found(format!("Memory {} not found", id)));
    }

    let target = parse_scope_id(&req.target_scope_id)?;
    let target_key = ScopeStore::key_for(target);
    if state.scope_store.get(&target_key)?.is_none() {
        return Err(ApiError::not_found(format!(
            "Scope {} not found",
            req.target_scope_id
        )));
    }
    let ancestors = state
        .scope_store
        .ancestors(&ScopeStore::key_for(source.scope_id))?;
    if !ancestors.iter().any(|scope| scope.id == target_key) {
        return Err(ApiError::bad_request(format!(
            "Scope {} is not above the memory's scope: promote to its team, org or global",
            req.target_scope_id
        )));
    }
    Enforcer::load(&state, &auth)?.check(Action::Write, target)?;

    let now = chrono::Utc::now();
    let mut promoted = source.clone();
    promoted.id = MemoryId::new();
    promoted.scope_id = target;
    promoted.created_by = token.agent_id;
    promoted.version = 1;
    promoted.created_at = now;
    promoted.updated_at = now;
    promoted.access_count = 0;
    promoted
        .relations
        .push(Edge::new("promoted_from", source.id));
    let promoted_id = state.memory.remember_as(&token, promoted).await?;
    let stored = state
        .memory
        .store()
        .get(promoted_id)
        .await?
        .ok_or_else(|| ApiError::internal("Failed to retrieve the promoted memory"))?;
    Ok((StatusCode::CREATED, Json(stored.into())))
}

// ============ TTL ============

#[derive(Debug, Deserialize)]
pub struct TtlRequest {
    /// Seconds from now until the memory expires; null removes the expiry
    pub ttl_seconds: Option<i64>,
}

/// `PUT /api/v1/memories/:id/ttl`: set or clear when a memory expires
///
/// The expiry cleanup purges expired memories for good.
pub async fn set_ttl(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Path(id): Path<MemoryId>,
    Json(req): Json<TtlRequest>,
) -> ApiResult<Json<MemoryResponse>> {
    let token = auth.to_capability_token();
    let mut memory = readable(&state, &auth, &token, id).await?;
    Enforcer::load(&state, &auth)?.check(Action::Update, memory.scope_id)?;
    memory.expires_at = match req.ttl_seconds {
        Some(ttl) => Some(chrono::Utc::now() + parse_ttl(ttl)?),
        None => None,
    };
    let memory = save(&state, &token, memory).await?;
    Ok(Json(memory.into()))
}

// ============ Recall ============

#[derive(Debug, Deserialize)]
pub struct RecallRequest {
    /// What to look for
    pub query: String,
    /// Scopes to search: "private", "team", "org", "global" or scope ids (default: every
    /// scope the caller can read)
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Most results to return (default 10, at most 1000)
    #[serde(default)]
    pub limit: Option<usize>,
    /// "auto" (default: semantic when an embedding provider is configured, else keyword),
    /// "text" or "vector"
    #[serde(default)]
    pub mode: Option<String>,
    /// Lowest similarity to return in vector mode, 0 to 1 (default 0)
    #[serde(default)]
    pub min_score: Option<f32>,
}

#[derive(Debug, Serialize)]
pub struct ScoredMemory {
    #[serde(flatten)]
    pub memory: MemoryResponse,
    /// Relevance: cosine similarity in vector mode, the share of query words found in text mode
    pub score: f32,
}

#[derive(Debug, Serialize)]
pub struct RecallResponse {
    /// "vector" or "text": how the results were found
    pub mode: String,
    pub results: Vec<ScoredMemory>,
}

/// Words of a text, lowercased, split on anything but letters and digits
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Cosine similarity of two vectors (0 when either is empty or zero)
pub(crate) fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    let (na, nb) = (norm(a), norm(b));
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

#[derive(Debug, Deserialize)]
pub struct SearchRequest {
    /// Text to search for by meaning
    pub query: String,
    /// Most results (default 10)
    #[serde(default)]
    pub k: Option<usize>,
    /// Lowest cosine similarity to return, 0 to 1 (default 0)
    #[serde(default)]
    pub threshold: Option<f32>,
    /// Only this scope: a scope id, "global", "private", "team" or "org"
    #[serde(default)]
    pub scope_id: Option<String>,
}

/// `POST /api/v1/memories/search`: vector similarity search
///
/// Embeds the query with the server's embedding provider and answers the nearest memories
/// the caller may read, as recall does in vector mode. Without a provider it answers 400.
pub async fn search_memories(
    state: State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Json(req): Json<SearchRequest>,
) -> ApiResult<Json<RecallResponse>> {
    if let Some(threshold) = req.threshold {
        if !(0.0..=1.0).contains(&threshold) {
            return Err(ApiError::bad_request("threshold must be between 0 and 1"));
        }
    }
    let recall = RecallRequest {
        query: req.query,
        scopes: req.scope_id.into_iter().collect(),
        limit: req.k,
        mode: Some("vector".to_string()),
        min_score: req.threshold,
    };
    recall_memories(state, auth, Json(recall)).await
}

/// `POST /api/v1/memories/recall`: the most relevant memories across the caller's scopes
pub async fn recall_memories(
    State(state): State<Arc<AppState>>,
    auth: AuthenticatedAgent,
    Json(req): Json<RecallRequest>,
) -> ApiResult<Json<RecallResponse>> {
    if req.query.trim().is_empty() {
        return Err(ApiError::bad_request("query must not be empty"));
    }
    let limit = req.limit.unwrap_or(10).clamp(1, 1000);
    let token = auth.to_capability_token();

    // Named scopes resolve against the caller's chain
    let mut scopes: Vec<ScopeId> = Vec::new();
    for scope in &req.scopes {
        let reference = ScopeRef::parse(scope).map_err(|e| ApiError::bad_request(e.to_string()))?;
        if let Some(id) = reference.resolve(&token.scope_chain) {
            scopes.push(id);
        }
    }
    if !req.scopes.is_empty() && scopes.is_empty() {
        return Ok(Json(RecallResponse {
            mode: "text".to_string(),
            results: Vec::new(),
        }));
    }

    let mode = match req.mode.as_deref().unwrap_or("auto") {
        "auto" if state.embedder.is_some() => "vector",
        "auto" | "text" => "text",
        "vector" => "vector",
        other => {
            return Err(ApiError::bad_request(format!(
                "Unknown mode {:?}: use auto, text or vector",
                other
            )))
        }
    };

    let (query, query_vector) = if mode == "vector" {
        let embedder = state.embedder.as_ref().ok_or_else(|| {
            ApiError::bad_request(
                "Vector recall needs an embedding provider; start the server with \
                 AIDB_EMBEDDING_MODEL set, or use mode \"text\"",
            )
        })?;
        let vector = embedder
            .embed(&req.query)
            .await
            .map_err(|e| ApiError::internal(format!("Embedding the query failed: {}", e)))?;
        (
            MemoryQuery::vector(aidb_core::Vector::new(vector.clone()))
                .with_min_score(req.min_score.unwrap_or(0.0))
                .with_limit(limit * 4),
            Some(vector),
        )
    } else {
        (MemoryQuery::text(&req.query).with_limit(usize::MAX), None)
    };
    let query = if scopes.is_empty() {
        query
    } else {
        query.with_scopes(scopes)
    };

    let enforcer = Enforcer::load(&state, &auth)?;
    let query_words: HashSet<String> = words(&req.query).into_iter().collect();
    let mut results: Vec<ScoredMemory> = state
        .memory
        .recall(&token, query)
        .await?
        .into_iter()
        .filter(|m| enforcer.can_list(m))
        .map(|memory| {
            let score = match &query_vector {
                Some(vector) => memory
                    .embeddings
                    .iter()
                    .map(|e| cosine(vector, &e.values))
                    .fold(0.0, f32::max),
                None => {
                    let found: HashSet<String> = memory
                        .as_text()
                        .map(|t| words(t).into_iter().collect())
                        .unwrap_or_default();
                    let hits = query_words.iter().filter(|w| found.contains(*w)).count();
                    hits as f32 / query_words.len().max(1) as f32
                }
            };
            ScoredMemory {
                memory: memory.into(),
                score,
            }
        })
        .collect();
    results.sort_by(|a, b| b.score.total_cmp(&a.score));
    results.truncate(limit);
    Ok(Json(RecallResponse {
        mode: mode.to_string(),
        results,
    }))
}

#[cfg(test)]
mod tests {
    use crate::test_util::TestApp;
    use axum::http::StatusCode;
    use serde_json::{json, Value};

    async fn create(t: &TestApp, token: &str, scope: &str, content: &str) -> Value {
        let body = json!({"scope_id": scope, "content": content});
        let (status, memory) = t
            .send_as(Some(token), "POST", "/api/v1/memories", Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{}", memory);
        memory
    }

    fn id(value: &Value) -> &str {
        value["id"].as_str().unwrap()
    }

    #[tokio::test]
    async fn test_relations_can_be_added_listed_followed_and_removed() {
        let t = TestApp::new().await;
        let a = create(&t, &t.admin, "global", "design doc").await;
        let b = create(&t, &t.admin, "global", "review notes").await;
        let a_uri = format!("/api/v1/memories/{}/relations", id(&a));

        let relation = json!({"relation_type": "related_to", "target_id": b["id"]});
        let (status, relations) = t.send("POST", &a_uri, Some(relation.clone())).await;
        assert_eq!(status, StatusCode::CREATED, "{}", relations);
        assert_eq!(relations["outgoing"][0]["target_id"], b["id"]);
        // Adding it again changes nothing
        let (_, again) = t.send("POST", &a_uri, Some(relation)).await;
        assert_eq!(again["outgoing"].as_array().unwrap().len(), 1);

        let b_uri = format!("/api/v1/memories/{}/relations", id(&b));
        let (_, incoming) = t.send("GET", &b_uri, None).await;
        assert_eq!(incoming["incoming"][0]["source_id"], a["id"]);

        // FOLLOW now has something to traverse
        let follow = json!({"query": format!("FOLLOW 'related_to' FROM {}", id(&a))});
        let (status, found) = t.send("POST", "/api/v1/query", Some(follow)).await;
        assert_eq!(status, StatusCode::OK, "{}", found);
        assert_eq!(found["results"][0]["id"], b["id"]);

        let remove = format!("{}/{}", a_uri, id(&b));
        let (status, after) = t.send("DELETE", &remove, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(after["outgoing"].as_array().unwrap().is_empty());
        let (status, _) = t.send("DELETE", &remove, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // An agent cannot relate memories in Global, which it can only read
        let (_, token) = t.create_agent("reader", None, &["read", "write"]).await;
        let relation = json!({"relation_type": "related_to", "target_id": b["id"]});
        let (status, _) = t
            .send_as(Some(&token), "POST", &a_uri, Some(relation))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_promote_copies_a_memory_up_the_hierarchy() {
        let t = TestApp::new().await;
        let org = json!({"name": "Org", "scope_type": "org", "parent_id": "global"});
        let (_, org) = t.send("POST", "/api/v1/scopes", Some(org)).await;
        let team = json!({"name": "Team", "scope_type": "team", "parent_id": org["id"]});
        let (_, team) = t.send("POST", "/api/v1/scopes", Some(team)).await;
        let team_id = team["id"].as_str().unwrap();
        let (_, other) = t
            .send(
                "POST",
                "/api/v1/scopes",
                Some(json!({"name": "Other", "scope_type": "org", "parent_id": "global"})),
            )
            .await;

        let (agent_id, token) = t
            .create_agent("lead", Some(team_id), &["read", "write", "promote"])
            .await;
        let (_, agent) = t
            .send("GET", &format!("/api/v1/agents/{}", agent_id), None)
            .await;
        let private = agent["scope_id"].as_str().unwrap();
        let memory = create(&t, &token, private, "a lesson worth sharing").await;
        let promote = format!("/api/v1/memories/{}/promote", id(&memory));

        let (status, copy) = t
            .send_as(
                Some(&token),
                "POST",
                &promote,
                Some(json!({"target_scope_id": team_id})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{}", copy);
        assert_eq!(copy["scope_id"], team["id"]);
        assert_eq!(copy["content"], "a lesson worth sharing");
        assert_ne!(copy["id"], memory["id"]);
        let relations = format!("/api/v1/memories/{}/relations", id(&copy));
        let (_, relations) = t.send_as(Some(&token), "GET", &relations, None).await;
        assert_eq!(relations["outgoing"][0]["relation_type"], "promoted_from");
        assert_eq!(relations["outgoing"][0]["target_id"], memory["id"]);

        // Global needs an admin; a scope off the memory's chain is refused
        let to_global = Some(json!({"target_scope_id": "global"}));
        let (status, _) = t
            .send_as(Some(&token), "POST", &promote, to_global.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = t.send("POST", &promote, to_global).await;
        assert_eq!(status, StatusCode::CREATED, "admins may promote to global");
        let elsewhere = Some(json!({"target_scope_id": other["id"]}));
        let (status, _) = t.send("POST", &promote, elsewhere).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Without the promote capability
        let (_, plain) = t
            .create_agent("plain", Some(team_id), &["read", "write"])
            .await;
        let mine = create(&t, &plain, team_id, "team memory").await;
        let (status, _) = t
            .send_as(
                Some(&plain),
                "POST",
                &format!("/api/v1/memories/{}/promote", id(&mine)),
                Some(json!({"target_scope_id": org["id"]})),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_ttl_can_be_set_on_create_changed_and_cleared() {
        let t = TestApp::new().await;
        let body = json!({"scope_id": "global", "content": "short-lived", "ttl_seconds": 60});
        let (status, memory) = t.send("POST", "/api/v1/memories", Some(body)).await;
        assert_eq!(status, StatusCode::OK);
        let created = memory["created_at"].as_i64().unwrap();
        let expires = memory["expires_at"].as_i64().unwrap();
        assert!((expires - created - 60).abs() <= 2, "{}", memory);

        let ttl = format!("/api/v1/memories/{}/ttl", id(&memory));
        let (status, memory) = t
            .send("PUT", &ttl, Some(json!({"ttl_seconds": 3600})))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(memory["expires_at"].as_i64().unwrap() >= expires + 3500);
        let (_, memory) = t
            .send("PUT", &ttl, Some(json!({"ttl_seconds": null})))
            .await;
        assert!(memory["expires_at"].is_null());
        let (status, _) = t.send("PUT", &ttl, Some(json!({"ttl_seconds": 0}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_structured_memories_and_unsupported_modalities() {
        let t = TestApp::new().await;
        let body = json!({"scope_id": "global", "modality": "structured",
                          "content": "{\"theme\": \"dark\", \"size\": 14}"});
        let (status, memory) = t.send("POST", "/api/v1/memories", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{}", memory);
        assert_eq!(memory["modality"], "Structured");
        let content: Value = serde_json::from_str(memory["content"].as_str().unwrap()).unwrap();
        assert_eq!(content["theme"], "dark");

        let uri = format!("/api/v1/memories/{}", id(&memory));
        let (status, _) = t
            .send("PUT", &uri, Some(json!({"content": "not json"})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        for (modality, content) in [("structured", "{broken"), ("image", "x")] {
            let body = json!({"scope_id": "global", "modality": modality, "content": content});
            let (status, _) = t.send("POST", "/api/v1/memories", Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{}", modality);
        }
    }

    #[tokio::test]
    async fn test_recall_ranks_by_relevance_within_the_callers_scopes() {
        let t = TestApp::new().await;
        let (agent_id, token) = t.create_agent("me", None, &["read", "write"]).await;
        let (_, agent) = t
            .send("GET", &format!("/api/v1/agents/{}", agent_id), None)
            .await;
        let private = agent["scope_id"].as_str().unwrap();
        create(&t, &token, private, "I prefer dark mode.").await;
        create(&t, &token, private, "My editor uses a dark theme").await;
        create(&t, &t.admin, "global", "Office opens at nine").await;

        let recall =
            |body: Value| t.send_as(Some(&token), "POST", "/api/v1/memories/recall", Some(body));
        let (status, found) = recall(json!({"query": "dark mode"})).await;
        assert_eq!(status, StatusCode::OK, "{}", found);
        assert_eq!(found["mode"], "text");
        assert_eq!(found["results"][0]["content"], "I prefer dark mode.");
        assert_eq!(found["results"][0]["score"], 1.0);
        assert_eq!(found["results"].as_array().unwrap().len(), 2);

        let (_, global_only) = recall(json!({"query": "dark", "scopes": ["global"]})).await;
        assert!(global_only["results"].as_array().unwrap().is_empty());
        let (_, limited) = recall(json!({"query": "dark", "limit": 1})).await;
        assert_eq!(limited["results"].as_array().unwrap().len(), 1);

        // Vector recall needs an embedding provider
        let (status, _) = recall(json!({"query": "dark", "mode": "vector"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = recall(json!({"query": "dark", "scopes": ["nowhere"]})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// One-hot 768-dimensional "topics": money words, food words, anything else
    struct TopicEmbedder;

    #[async_trait::async_trait]
    impl aidb_query::TextEmbedder for TopicEmbedder {
        async fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
            let text = text.to_lowercase();
            let axis = if ["budget", "money", "finance"]
                .iter()
                .any(|w| text.contains(w))
            {
                0
            } else if ["lunch", "food"].iter().any(|w| text.contains(w)) {
                1
            } else {
                2
            };
            let mut vector = vec![0.0; 768];
            vector[axis] = 1.0;
            Ok(vector)
        }
    }

    #[tokio::test]
    async fn test_vector_search_with_an_embedding_provider() {
        let t = TestApp::with_embedder(std::sync::Arc::new(TopicEmbedder)).await;
        let budget = create(&t, &t.admin, "global", "Q3 budget review").await;
        let lunch = create(&t, &t.admin, "global", "Team lunch on Friday").await;
        assert_eq!(budget["embedded"], true);

        let search = |body: Value| t.send("POST", "/api/v1/memories/search", Some(body));
        let (status, found) = search(json!({"query": "money planning", "threshold": 0.9})).await;
        assert_eq!(status, StatusCode::OK, "{}", found);
        assert_eq!(found["mode"], "vector");
        assert_eq!(found["results"].as_array().unwrap().len(), 1);
        assert_eq!(found["results"][0]["id"], budget["id"]);
        assert_eq!(found["results"][0]["score"], 1.0);

        // Recall defaults to vector mode with a provider
        let (_, recalled) = t
            .send(
                "POST",
                "/api/v1/memories/recall",
                Some(json!({"query": "finance"})),
            )
            .await;
        assert_eq!(recalled["mode"], "vector");
        assert_eq!(recalled["results"][0]["id"], budget["id"]);

        // SIMILAR_TO in the query language uses the same provider
        let query = json!({"query":
            "SELECT * FROM memories WHERE SIMILAR_TO(content, 'money', threshold=0.9)"});
        let (status, results) = t.send("POST", "/api/v1/query", Some(query)).await;
        assert_eq!(status, StatusCode::OK, "{}", results);
        assert_eq!(results["count"], 1);
        assert_eq!(results["results"][0]["id"], budget["id"]);

        // Changing the text re-embeds it
        let uri = format!("/api/v1/memories/{}", id(&lunch));
        let (_, changed) = t
            .send(
                "PUT",
                &uri,
                Some(json!({"content": "Money for the team lunch"})),
            )
            .await;
        assert_eq!(changed["embedded"], true);
        let (_, found) = search(json!({"query": "finance", "threshold": 0.9})).await;
        assert_eq!(found["results"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn test_vector_search_without_a_provider_is_refused() {
        let t = TestApp::new().await;
        let memory = create(&t, &t.admin, "global", "not embedded").await;
        assert_eq!(memory["embedded"], false);
        let (status, body) = t
            .send(
                "POST",
                "/api/v1/memories/search",
                Some(json!({"query": "x"})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}", body);
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("embedding provider"));
        let (status, _) = t
            .send(
                "POST",
                "/api/v1/memories/search",
                Some(json!({"query": "x", "threshold": 2.0})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
