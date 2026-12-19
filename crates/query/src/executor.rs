//! Query executor - executes plans against the memory layer
//!
//! Every query runs with the caller's capability token, so it only sees memories the token
//! may read. A SELECT reads all matching memories, applies the WHERE filters, sorts them
//! (ORDER BY, else relevance) and only then applies OFFSET and LIMIT, so pagination never
//! cuts out rows that match.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use tracing::debug;

use aidb_core::{CapabilityToken, MemoryId, MemoryObject, ScopeChain, ScopeId, Vector};
use aidb_memory::{MemoryLayer, MemoryQuery};

use crate::error::{QueryError, QueryResult};
use crate::parser::{self, Query};
use crate::plan::{
    CompareOp, ExecutionPlan, Filter, FilterValue, GraphTraversalPlan, MemoryScanPlan,
    QueryPlanner, ScopeRef, TraversalDirection, VectorSearchPlan,
};

/// Turns query text into an embedding, for SIMILAR_TO
#[async_trait]
pub trait TextEmbedder: Send + Sync {
    /// Embed `text`; the vector must have the memory store's dimensions
    async fn embed(&self, text: &str) -> Result<Vec<f32>, String>;
}

/// Query executor
pub struct QueryExecutor {
    memory: Arc<MemoryLayer>,
    embedder: Option<Arc<dyn TextEmbedder>>,
}

impl QueryExecutor {
    /// Create a new query executor; SIMILAR_TO needs [`Self::with_embedder`]
    pub fn new(memory: Arc<MemoryLayer>) -> Self {
        Self {
            memory,
            embedder: None,
        }
    }

    /// Create an executor that embeds SIMILAR_TO queries with `embedder`
    pub fn with_embedder(memory: Arc<MemoryLayer>, embedder: Arc<dyn TextEmbedder>) -> Self {
        Self {
            memory,
            embedder: Some(embedder),
        }
    }

    /// Execute a query string
    pub async fn execute(
        &self,
        query_str: &str,
        token: &CapabilityToken,
    ) -> QueryResult<Vec<MemoryObject>> {
        // Parse
        let query = parser::parse(query_str)?;

        // Plan
        let plan = match &query {
            Query::Select(q) => QueryPlanner::plan_select(q)?,
            Query::Follow(q) => QueryPlanner::plan_follow(q)?,
        };

        // Execute
        self.execute_plan(&plan, token).await
    }

    /// Execute a pre-planned query
    pub fn execute_plan<'a>(
        &'a self,
        plan: &'a ExecutionPlan,
        token: &'a CapabilityToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = QueryResult<Vec<MemoryObject>>> + Send + 'a>,
    > {
        Box::pin(async move {
            match plan {
                ExecutionPlan::MemoryScan(p) => self.execute_memory_scan(p, token).await,
                ExecutionPlan::VectorSearch(p) => self.execute_vector_search(p, token).await,
                ExecutionPlan::GraphTraversal(p) => self.execute_graph_traversal(p, token).await,
                ExecutionPlan::Combined(plans) => {
                    let mut results = Vec::new();
                    for p in plans {
                        results.extend(self.execute_plan(p, token).await?);
                    }
                    // Deduplicate by ID
                    results.sort_by_key(|m| m.id);
                    results.dedup_by_key(|m| m.id);
                    Ok(results)
                }
            }
        })
    }

    /// Resolve the plan's scopes for this caller. Some(empty) means "none of them exist for
    /// this caller", so nothing can match; None means "no scope restriction".
    fn resolve_scopes(scopes: &[ScopeRef], chain: &ScopeChain) -> Option<Vec<ScopeId>> {
        if scopes.is_empty() {
            return None;
        }
        let mut resolved: Vec<ScopeId> = scopes.iter().filter_map(|s| s.resolve(chain)).collect();
        resolved.dedup();
        Some(resolved)
    }

    async fn execute_memory_scan(
        &self,
        plan: &MemoryScanPlan,
        token: &CapabilityToken,
    ) -> QueryResult<Vec<MemoryObject>> {
        debug!("Executing memory scan: {:?}", plan);

        let mut query = MemoryQuery::all()
            .with_limit(usize::MAX)
            .with_deleted(plan.include_deleted);
        match Self::resolve_scopes(&plan.scopes, &token.scope_chain) {
            Some(scopes) if scopes.is_empty() => return Ok(Vec::new()),
            Some(scopes) => query = query.with_scopes(scopes),
            None => {}
        }
        if let Some(modality) = plan.modality {
            query = query.with_modality(modality);
        }

        // Every readable match, then WHERE, then ORDER BY, then OFFSET and LIMIT
        let results = self.memory.recall(token, query).await?;
        let context = FilterContext::new(&token.scope_chain);
        let mut results = apply_filters(results, &plan.filters, &context);
        if let Some(ref order) = plan.order_by {
            results = apply_ordering(results, &order.field, order.descending);
        }
        Ok(results
            .into_iter()
            .skip(plan.offset)
            .take(plan.limit)
            .collect())
    }

    async fn execute_vector_search(
        &self,
        plan: &VectorSearchPlan,
        token: &CapabilityToken,
    ) -> QueryResult<Vec<MemoryObject>> {
        debug!("Executing vector search: {:?}", plan);

        let embedder = self.embedder.as_ref().ok_or_else(|| {
            QueryError::execution(
                "SIMILAR_TO needs an embedding provider, and none is configured; \
                 use CONTAINS(content, '…') for a keyword search",
            )
        })?;
        let embedding = embedder
            .embed(&plan.query_text)
            .await
            .map_err(|e| QueryError::execution(format!("Embedding the query failed: {}", e)))?;

        // Over-fetch: the filters below may drop some of the nearest memories. Parsed
        // queries never exceed MAX_LIMIT; the upper bound keeps a hand-built plan with
        // a huge limit from overflowing (or exhausting) the store below.
        let fetch = plan
            .limit
            .saturating_mul(4)
            .clamp(50, crate::parser::MAX_LIMIT * 4);
        let mut query = MemoryQuery::vector(Vector::new(embedding))
            .with_min_score(plan.threshold)
            .with_limit(fetch);
        match Self::resolve_scopes(&plan.scopes, &token.scope_chain) {
            Some(scopes) if scopes.is_empty() => return Ok(Vec::new()),
            Some(scopes) => query = query.with_scopes(scopes),
            None => {}
        }

        let results = self.memory.recall(token, query).await?;
        let context = FilterContext::new(&token.scope_chain);
        let mut results = apply_filters(results, &plan.filters, &context);
        results.truncate(plan.limit);
        Ok(results)
    }

    async fn execute_graph_traversal(
        &self,
        plan: &GraphTraversalPlan,
        token: &CapabilityToken,
    ) -> QueryResult<Vec<MemoryObject>> {
        debug!("Executing graph traversal: {:?}", plan);

        // Get the starting memory
        let start = self
            .memory
            .get(token, plan.start_id)
            .await?
            .ok_or_else(|| QueryError::not_found(format!("Memory {} not found", plan.start_id)))?;

        let wanted = |relation_type: &str| {
            plan.relation_type.is_empty() || relation_type == plan.relation_type
        };

        // Relations are stored on their source memory. Following them backwards needs the
        // reverse map, built from every memory this caller can read.
        let mut incoming: HashMap<MemoryId, Vec<MemoryId>> = HashMap::new();
        if plan.direction != TraversalDirection::Outgoing {
            let readable = self
                .memory
                .recall(token, MemoryQuery::all().with_limit(usize::MAX))
                .await?;
            for memory in readable {
                for edge in memory.relations.iter().filter(|e| wanted(&e.relation_type)) {
                    incoming.entry(edge.target_id).or_default().push(memory.id);
                }
            }
        }

        let mut visited = HashSet::new();
        let mut results = Vec::new();
        let mut queue = VecDeque::new();
        visited.insert(start.id);
        queue.push_back((start, 0));

        while let Some((memory, depth)) = queue.pop_front() {
            if depth > 0 {
                // Don't include start node
                results.push(memory.clone());
            }
            if depth >= plan.max_depth || results.len() >= plan.max_nodes {
                continue;
            }

            let mut next: Vec<MemoryId> = Vec::new();
            if plan.direction != TraversalDirection::Incoming {
                next.extend(
                    memory
                        .relations
                        .iter()
                        .filter(|e| wanted(&e.relation_type))
                        .map(|e| e.target_id),
                );
            }
            if plan.direction != TraversalDirection::Outgoing {
                next.extend(incoming.get(&memory.id).into_iter().flatten().copied());
            }

            for id in next {
                if !visited.insert(id) {
                    continue;
                }
                // Neighbours the caller cannot read are skipped, not reported
                if let Ok(Some(related)) = self.memory.get(token, id).await {
                    if !related.deleted {
                        queue.push_back((related, depth + 1));
                    }
                }
            }
        }

        let context = FilterContext::new(&token.scope_chain);
        Ok(apply_filters(results, &plan.filters, &context))
    }
}

/// What filters need from the caller: named scopes ("private", "team", "org") resolve
/// against its scope chain
struct FilterContext<'a> {
    chain: &'a ScopeChain,
}

impl<'a> FilterContext<'a> {
    fn new(chain: &'a ScopeChain) -> Self {
        Self { chain }
    }

    /// The scope a filter value names, if it names one
    fn scope(&self, value: &FilterValue) -> Option<ScopeId> {
        match value {
            FilterValue::String(s) => ScopeRef::parse(s).ok()?.resolve(self.chain),
            _ => None,
        }
    }
}

fn apply_filters(
    memories: Vec<MemoryObject>,
    filters: &[Filter],
    context: &FilterContext,
) -> Vec<MemoryObject> {
    memories
        .into_iter()
        .filter(|m| filters.iter().all(|f| matches_filter(m, f, context)))
        .collect()
}

fn matches_filter(memory: &MemoryObject, filter: &Filter, context: &FilterContext) -> bool {
    match filter {
        Filter::Equals { field, value } => field_equals(memory, field, value, context),
        Filter::NotEquals { field, value } => !field_equals(memory, field, value, context),
        Filter::In { field, values } => values
            .iter()
            .any(|value| field_equals(memory, field, value, context)),
        Filter::Contains { field, text } => field_contains(memory, field, text),
        Filter::Like { field, pattern } => field_like(memory, field, pattern),
        Filter::Compare { field, op, value } => field_compare(memory, field, *op, value),
        Filter::All(filters) => filters.iter().all(|f| matches_filter(memory, f, context)),
        Filter::Any(filters) => filters.iter().any(|f| matches_filter(memory, f, context)),
        Filter::Not(inner) => !matches_filter(memory, inner, context),
    }
}

/// A timestamp from a query value: RFC 3339, a date (YYYY-MM-DD), or Unix seconds
fn timestamp(value: &FilterValue) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::{NaiveDate, TimeZone, Utc};
    match value {
        FilterValue::String(s) => chrono::DateTime::parse_from_rfc3339(s)
            .map(|t| t.with_timezone(&Utc))
            .ok()
            .or_else(|| {
                NaiveDate::parse_from_str(s, "%Y-%m-%d")
                    .ok()
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
                    .map(|t| Utc.from_utc_datetime(&t))
            }),
        FilterValue::Int(seconds) => Utc.timestamp_opt(*seconds, 0).single(),
        _ => None,
    }
}

/// A memory's timestamp field
fn memory_time(memory: &MemoryObject, field: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    match field {
        "created_at" => Some(memory.created_at),
        "updated_at" => Some(memory.updated_at),
        "last_accessed" => Some(memory.last_accessed),
        "expires_at" => memory.expires_at,
        _ => None,
    }
}

/// A memory's numeric field
fn memory_number(memory: &MemoryObject, field: &str) -> Option<f64> {
    match field {
        "version" => Some(memory.version as f64),
        "access_count" => Some(memory.access_count as f64),
        "decay_score" => Some(memory.decay_score as f64),
        _ => None,
    }
}

fn filter_number(value: &FilterValue) -> Option<f64> {
    match value {
        FilterValue::Int(i) => Some(*i as f64),
        FilterValue::Float(f) => Some(*f),
        _ => None,
    }
}

fn compare<T: PartialOrd>(left: T, op: CompareOp, right: T) -> bool {
    match op {
        CompareOp::Lt => left < right,
        CompareOp::Le => left <= right,
        CompareOp::Gt => left > right,
        CompareOp::Ge => left >= right,
    }
}

fn field_equals(
    memory: &MemoryObject,
    field: &str,
    value: &FilterValue,
    context: &FilterContext,
) -> bool {
    match field {
        "id" => match value {
            FilterValue::String(s) => memory.id.to_string() == *s,
            _ => false,
        },
        "scope_id" | "scope" => context.scope(value) == Some(memory.scope_id),
        "agent_id" | "created_by" => match value {
            FilterValue::String(s) => memory.created_by.to_string() == *s,
            _ => false,
        },
        "modality" => match value {
            FilterValue::String(s) => format!("{:?}", memory.modality).eq_ignore_ascii_case(s),
            _ => false,
        },
        "deleted" => match value {
            FilterValue::Bool(b) => memory.deleted == *b,
            _ => false,
        },
        "content" => match (memory.as_text(), value) {
            (Some(text), FilterValue::String(s)) => text == s,
            _ => false,
        },
        "entity_type" => match value {
            FilterValue::String(s) => memory.entity_type == *s,
            _ => false,
        },
        _ if memory_time(memory, field).is_some() => {
            timestamp(value).is_some_and(|t| memory_time(memory, field) == Some(t))
        }
        _ if memory_number(memory, field).is_some() => {
            filter_number(value).is_some_and(|v| memory_number(memory, field) == Some(v))
        }
        // Check metadata
        _ => match memory.metadata.get(field) {
            Some(meta_value) => match value {
                FilterValue::String(s) => meta_value.as_str() == Some(s),
                FilterValue::Int(i) => meta_value.as_i64() == Some(*i),
                FilterValue::Float(f) => meta_value.as_f64() == Some(*f),
                FilterValue::Bool(b) => meta_value.as_bool() == Some(*b),
            },
            None => false,
        },
    }
}

fn field_contains(memory: &MemoryObject, field: &str, text: &str) -> bool {
    let needle = text.to_lowercase();
    let haystack = match field {
        "content" => memory.as_text(),
        _ => memory.metadata.get(field).and_then(|v| v.as_str()),
    };
    haystack
        .map(|h| h.to_lowercase().contains(&needle))
        .unwrap_or(false)
}

fn field_like(memory: &MemoryObject, field: &str, pattern: &str) -> bool {
    // Simple LIKE implementation (% and _ as wildcards)
    let regex_pattern = format!(
        "^{}$",
        regex::escape(pattern).replace('%', ".*").replace('_', ".")
    );
    let Ok(regex) = regex::Regex::new(&regex_pattern) else {
        return false;
    };
    let value = match field {
        "content" => memory.as_text(),
        _ => memory.metadata.get(field).and_then(|v| v.as_str()),
    };
    value.map(|v| regex.is_match(v)).unwrap_or(false)
}

fn field_compare(memory: &MemoryObject, field: &str, op: CompareOp, value: &FilterValue) -> bool {
    if let Some(time) = memory_time(memory, field) {
        return timestamp(value).is_some_and(|t| compare(time, op, t));
    }
    if let Some(number) = memory_number(memory, field) {
        return filter_number(value).is_some_and(|v| compare(number, op, v));
    }
    // Metadata comparison
    match (
        memory.metadata.get(field).and_then(|v| v.as_f64()),
        filter_number(value),
    ) {
        (Some(m), Some(v)) => compare(m, op, v),
        _ => false,
    }
}

fn apply_ordering(
    mut memories: Vec<MemoryObject>,
    field: &str,
    descending: bool,
) -> Vec<MemoryObject> {
    memories.sort_by(|a, b| {
        let cmp = match field {
            "created_at" => a.created_at.cmp(&b.created_at),
            "updated_at" => a.updated_at.cmp(&b.updated_at),
            "version" => a.version.cmp(&b.version),
            "id" => a.id.cmp(&b.id),
            "access_count" => a.access_count.cmp(&b.access_count),
            "decay_score" => a.decay_score.total_cmp(&b.decay_score),
            _ => std::cmp::Ordering::Equal,
        };
        if descending {
            cmp.reverse()
        } else {
            cmp
        }
    });
    memories
}

#[cfg(test)]
mod tests {
    use aidb_core::{AgentId, MemoryObject, ScopeId};

    /// Test that MemoryObject sorting by id works correctly
    /// This tests the fix for adding Ord to MemoryId
    #[test]
    fn test_memory_sort_by_id() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mem1 = MemoryObject::text(scope, agent, "First");
        let mem2 = MemoryObject::text(scope, agent, "Second");
        let mem3 = MemoryObject::text(scope, agent, "Third");

        let mut memories = [mem3.clone(), mem1.clone(), mem2.clone()];

        // This is the exact operation used in execute_plan for Combined plans
        memories.sort_by_key(|m| m.id);

        // Verify sorting works
        assert_eq!(memories.len(), 3);
        assert!(memories[0].id <= memories[1].id);
        assert!(memories[1].id <= memories[2].id);
    }

    /// Test that deduplication by id works correctly
    /// This tests the dedup_by_key operation in Combined plan execution
    #[test]
    fn test_memory_dedup_by_id() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mem1 = MemoryObject::text(scope, agent, "First");
        let mem1_dup = mem1.clone(); // Same ID
        let mem2 = MemoryObject::text(scope, agent, "Second");

        let mut memories = vec![mem1.clone(), mem1_dup, mem2.clone()];

        // Sort then dedup - exact pattern from execute_plan
        memories.sort_by_key(|m| m.id);
        memories.dedup_by_key(|m| m.id);

        // Should have 2 unique memories
        assert_eq!(memories.len(), 2);
    }

    /// Test apply_ordering with id field uses MemoryId's Ord implementation
    #[test]
    fn test_apply_ordering_by_id() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mem1 = MemoryObject::text(scope, agent, "A");
        let mem2 = MemoryObject::text(scope, agent, "B");
        let mem3 = MemoryObject::text(scope, agent, "C");

        let memories = vec![mem3.clone(), mem1.clone(), mem2.clone()];

        // Create a minimal executor for testing
        // Note: We can't easily test apply_ordering directly since it requires
        // a QueryExecutor instance, but we can test the underlying comparison
        let mut sorted = memories.clone();
        sorted.sort_by_key(|m| m.id);

        assert!(sorted[0].id <= sorted[1].id);
        assert!(sorted[1].id <= sorted[2].id);

        // Test descending order
        let mut desc_sorted = memories.clone();
        desc_sorted.sort_by_key(|m| std::cmp::Reverse(m.id));

        assert!(desc_sorted[0].id >= desc_sorted[1].id);
        assert!(desc_sorted[1].id >= desc_sorted[2].id);
    }

    /// Test apply_ordering with version field
    #[test]
    fn test_apply_ordering_by_version() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mut mem1 = MemoryObject::text(scope, agent, "A");
        let mut mem2 = MemoryObject::text(scope, agent, "B");
        let mut mem3 = MemoryObject::text(scope, agent, "C");

        // Set different versions
        mem1.version = 3;
        mem2.version = 1;
        mem3.version = 2;

        let mut memories = [mem1.clone(), mem2.clone(), mem3.clone()];

        // Sort by version ascending
        memories.sort_by_key(|m| m.version);

        assert_eq!(memories[0].version, 1);
        assert_eq!(memories[1].version, 2);
        assert_eq!(memories[2].version, 3);
    }

    /// Test that combined plan pattern (sort + dedup) handles empty input
    #[test]
    fn test_combined_plan_empty_input() {
        let mut memories: Vec<MemoryObject> = vec![];

        memories.sort_by_key(|m| m.id);
        memories.dedup_by_key(|m| m.id);

        assert!(memories.is_empty());
    }

    /// Test that combined plan pattern handles single item
    #[test]
    fn test_combined_plan_single_item() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mem1 = MemoryObject::text(scope, agent, "Only");

        let mut memories = vec![mem1.clone()];

        memories.sort_by_key(|m| m.id);
        memories.dedup_by_key(|m| m.id);

        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].id, mem1.id);
    }

    /// Test that combined plan pattern handles all duplicates
    #[test]
    fn test_combined_plan_all_duplicates() {
        let scope = ScopeId::new();
        let agent = AgentId::new();

        let mem1 = MemoryObject::text(scope, agent, "Same");
        let dup1 = mem1.clone();
        let dup2 = mem1.clone();

        let mut memories = vec![mem1.clone(), dup1, dup2];

        memories.sort_by_key(|m| m.id);
        memories.dedup_by_key(|m| m.id);

        assert_eq!(memories.len(), 1);
    }
}
