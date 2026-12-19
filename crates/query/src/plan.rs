//! Query execution plan representation

use aidb_core::{MemoryId, Modality, ScopeChain, ScopeId};

use crate::error::{QueryError, QueryResult};
use crate::parser::{Condition, FollowDirection, FollowQuery, OrderBy, SelectQuery};

/// A scope named in a query: a scope id, or a name relative to the caller's scope chain
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRef {
    /// A scope id ("global" is the global scope)
    Id(ScopeId),
    /// "private" (or "agent"), "team" or "org": the caller's own scope of that kind
    Named(String),
}

impl ScopeRef {
    /// Parse a scope from a query: "private", "agent", "team", "org", "global" or a UUID
    pub fn parse(text: &str) -> QueryResult<Self> {
        match text.to_lowercase().as_str() {
            "global" => Ok(ScopeRef::Id(ScopeId::global())),
            "private" | "agent" => Ok(ScopeRef::Named("private".to_string())),
            "team" => Ok(ScopeRef::Named("team".to_string())),
            "org" => Ok(ScopeRef::Named("org".to_string())),
            _ => uuid::Uuid::parse_str(text)
                .map(|id| ScopeRef::Id(ScopeId(id)))
                .map_err(|_| {
                    QueryError::syntax(format!(
                        "Unknown scope '{}': use private, team, org, global or a scope id",
                        text
                    ))
                }),
        }
    }

    /// The scope this refers to for a caller with `chain`, or None if the caller has no
    /// scope of that kind (an agent outside any team has no "team")
    pub fn resolve(&self, chain: &ScopeChain) -> Option<ScopeId> {
        match self {
            ScopeRef::Id(id) => Some(*id),
            ScopeRef::Named(name) => match name.as_str() {
                "private" => chain.agent_scope,
                "team" => chain.team_scope,
                "org" => chain.org_scope,
                _ => None,
            },
        }
    }
}

/// Fields ORDER BY can sort on
pub const ORDER_FIELDS: [&str; 6] = [
    "created_at",
    "updated_at",
    "version",
    "id",
    "decay_score",
    "access_count",
];

/// Execution plan for a query
#[derive(Debug, Clone)]
pub enum ExecutionPlan {
    /// Memory scan with filters
    MemoryScan(MemoryScanPlan),
    /// Vector similarity search
    VectorSearch(VectorSearchPlan),
    /// Graph traversal
    GraphTraversal(GraphTraversalPlan),
    /// Combined plans (e.g., vector search + filter)
    Combined(Vec<ExecutionPlan>),
}

/// Plan for scanning memories with filters
#[derive(Debug, Clone)]
pub struct MemoryScanPlan {
    /// Scopes to search
    pub scopes: Vec<ScopeRef>,
    /// Text search query
    pub text_query: Option<String>,
    /// Modality filter
    pub modality: Option<Modality>,
    /// Post-fetch filters
    pub filters: Vec<Filter>,
    /// Order by
    pub order_by: Option<OrderBy>,
    /// Limit
    pub limit: usize,
    /// Offset
    pub offset: usize,
    /// Include deleted
    pub include_deleted: bool,
}

impl Default for MemoryScanPlan {
    fn default() -> Self {
        Self {
            scopes: Vec::new(),
            text_query: None,
            modality: None,
            filters: Vec::new(),
            order_by: None,
            limit: 100,
            offset: 0,
            include_deleted: false,
        }
    }
}

/// Plan for vector similarity search
#[derive(Debug, Clone)]
pub struct VectorSearchPlan {
    /// Query text to embed
    pub query_text: String,
    /// Field to search (usually "content" or "embedding")
    pub field: String,
    /// Similarity threshold
    pub threshold: f32,
    /// Scopes to search
    pub scopes: Vec<ScopeRef>,
    /// Additional filters
    pub filters: Vec<Filter>,
    /// Limit
    pub limit: usize,
}

impl VectorSearchPlan {
    pub fn new(query_text: impl Into<String>, threshold: f32) -> Self {
        Self {
            query_text: query_text.into(),
            field: "content".to_string(),
            threshold,
            scopes: Vec::new(),
            filters: Vec::new(),
            limit: 10,
        }
    }
}

/// Plan for graph traversal
#[derive(Debug, Clone)]
pub struct GraphTraversalPlan {
    /// Starting node
    pub start_id: MemoryId,
    /// Relation type to follow
    pub relation_type: String,
    /// Direction
    pub direction: TraversalDirection,
    /// Maximum depth
    pub max_depth: usize,
    /// Filters on traversed nodes
    pub filters: Vec<Filter>,
    /// Maximum nodes to return
    pub max_nodes: usize,
}

/// Traversal direction (mirrors graph crate)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalDirection {
    Outgoing,
    Incoming,
    Both,
}

impl From<FollowDirection> for TraversalDirection {
    fn from(dir: FollowDirection) -> Self {
        match dir {
            FollowDirection::Outgoing => TraversalDirection::Outgoing,
            FollowDirection::Incoming => TraversalDirection::Incoming,
            FollowDirection::Both => TraversalDirection::Both,
        }
    }
}

/// Post-fetch filter
#[derive(Debug, Clone)]
pub enum Filter {
    /// Field equals value
    Equals { field: String, value: FilterValue },
    /// Field not equals value
    NotEquals { field: String, value: FilterValue },
    /// Field equals one of the values
    In {
        field: String,
        values: Vec<FilterValue>,
    },
    /// Field contains text
    Contains { field: String, text: String },
    /// Field matches pattern
    Like { field: String, pattern: String },
    /// Comparison
    Compare {
        field: String,
        op: CompareOp,
        value: FilterValue,
    },
    /// Every filter matches
    All(Vec<Filter>),
    /// At least one filter matches
    Any(Vec<Filter>),
    /// The filter does not match
    Not(Box<Filter>),
}

/// Comparison operators
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Lt,
    Le,
    Gt,
    Ge,
}

/// Filter value types
#[derive(Debug, Clone)]
pub enum FilterValue {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

/// Query planner - converts parsed queries to execution plans
pub struct QueryPlanner;

impl QueryPlanner {
    /// Plan a SELECT query
    pub fn plan_select(query: &SelectQuery) -> QueryResult<ExecutionPlan> {
        let mut plan = MemoryScanPlan::default();

        if let Some(order) = &query.order_by {
            if !ORDER_FIELDS.contains(&order.field.as_str()) {
                return Err(QueryError::syntax(format!(
                    "Cannot ORDER BY {}: use one of {}",
                    order.field,
                    ORDER_FIELDS.join(", ")
                )));
            }
        }

        // A top-level SIMILAR_TO makes this a vector search
        let similar: Vec<&Condition> = query
            .conditions
            .iter()
            .filter(|c| matches!(c, Condition::SimilarTo { .. }))
            .collect();
        if similar.len() > 1 {
            return Err(QueryError::syntax("Only one SIMILAR_TO per query"));
        }
        if let Some(Condition::SimilarTo {
            field,
            query: q,
            threshold,
        }) = similar.first()
        {
            let mut vector_plan = VectorSearchPlan::new(q.clone(), *threshold);
            vector_plan.field = field.clone();
            for other in &query.conditions {
                if matches!(other, Condition::SimilarTo { .. }) {
                    continue;
                }
                if let Some(scopes) = Self::scope_condition(other)? {
                    vector_plan.scopes.extend(scopes);
                    continue;
                }
                vector_plan.filters.push(Self::condition_to_filter(other)?);
            }
            if let Some(limit) = query.limit {
                vector_plan.limit = limit;
            }
            return Ok(ExecutionPlan::VectorSearch(vector_plan));
        }

        // Otherwise a scan of the readable memories: filtered, then ordered, then paginated
        for condition in &query.conditions {
            if let Some(scopes) = Self::scope_condition(condition)? {
                plan.scopes.extend(scopes);
                continue;
            }
            match condition {
                Condition::Equals { field, value } if field == "modality" => {
                    let name = value.as_string().unwrap_or_default();
                    plan.modality = Some(parse_modality(name).ok_or_else(|| {
                        QueryError::syntax(format!("Unknown modality '{}'", name))
                    })?);
                }
                other => plan.filters.push(Self::condition_to_filter(other)?),
            }
        }

        plan.order_by = query.order_by.clone();
        plan.limit = query.limit.unwrap_or(100);
        plan.offset = query.offset.unwrap_or(0);

        Ok(ExecutionPlan::MemoryScan(plan))
    }

    /// The scopes a top-level `scope = …` or `scope IN (…)` condition selects
    fn scope_condition(condition: &Condition) -> QueryResult<Option<Vec<ScopeRef>>> {
        let is_scope = |field: &str| field == "scope" || field == "scope_id";
        let scope_of = |value: &crate::parser::Value| match value {
            crate::parser::Value::String(s) => ScopeRef::parse(s),
            crate::parser::Value::Uuid(u) => Ok(ScopeRef::Id(ScopeId(*u))),
            other => Err(QueryError::syntax(format!("Not a scope: {:?}", other))),
        };
        match condition {
            Condition::Equals { field, value } if is_scope(field) => {
                Ok(Some(vec![scope_of(value)?]))
            }
            Condition::In { field, values } if is_scope(field) => Ok(Some(
                values.iter().map(scope_of).collect::<QueryResult<_>>()?,
            )),
            _ => Ok(None),
        }
    }

    /// Plan a FOLLOW query
    pub fn plan_follow(query: &FollowQuery) -> QueryResult<ExecutionPlan> {
        let filters = query
            .conditions
            .iter()
            .map(Self::condition_to_filter)
            .collect::<QueryResult<Vec<_>>>()?;

        Ok(ExecutionPlan::GraphTraversal(GraphTraversalPlan {
            start_id: query.start_id,
            relation_type: query.relation_type.clone(),
            direction: query.direction.into(),
            max_depth: query.max_depth,
            filters,
            max_nodes: 1000,
        }))
    }

    /// Convert a condition to a post-fetch filter
    fn condition_to_filter(condition: &Condition) -> QueryResult<Filter> {
        let all = |terms: &[Condition]| -> QueryResult<Vec<Filter>> {
            terms.iter().map(Self::condition_to_filter).collect()
        };
        Ok(match condition {
            Condition::Equals { field, value } => Filter::Equals {
                field: field.clone(),
                value: Self::value_to_filter_value(value),
            },
            Condition::NotEquals { field, value } => Filter::NotEquals {
                field: field.clone(),
                value: Self::value_to_filter_value(value),
            },
            Condition::In { field, values } => Filter::In {
                field: field.clone(),
                values: values.iter().map(Self::value_to_filter_value).collect(),
            },
            Condition::Contains { field, text } => Filter::Contains {
                field: field.clone(),
                text: text.clone(),
            },
            Condition::Like { field, pattern } => Filter::Like {
                field: field.clone(),
                pattern: pattern.clone(),
            },
            Condition::Compare { field, op, value } => Filter::Compare {
                field: field.clone(),
                op: match op {
                    crate::parser::CompareOp::Lt => CompareOp::Lt,
                    crate::parser::CompareOp::Le => CompareOp::Le,
                    crate::parser::CompareOp::Gt => CompareOp::Gt,
                    crate::parser::CompareOp::Ge => CompareOp::Ge,
                },
                value: Self::value_to_filter_value(value),
            },
            Condition::And(terms) => Filter::All(all(terms)?),
            Condition::Or(terms) => Filter::Any(all(terms)?),
            Condition::Not(inner) => Filter::Not(Box::new(Self::condition_to_filter(inner)?)),
            Condition::SimilarTo { .. } => {
                return Err(QueryError::syntax(
                    "SIMILAR_TO must be a top-level condition (not inside OR or NOT)",
                ))
            }
        })
    }

    fn value_to_filter_value(value: &crate::parser::Value) -> FilterValue {
        match value {
            crate::parser::Value::String(s) => FilterValue::String(s.clone()),
            crate::parser::Value::Int(i) => FilterValue::Int(*i),
            crate::parser::Value::Float(f) => FilterValue::Float(*f),
            crate::parser::Value::Bool(b) => FilterValue::Bool(*b),
            crate::parser::Value::Null => FilterValue::String("null".to_string()),
            crate::parser::Value::Uuid(u) => FilterValue::String(u.to_string()),
        }
    }
}

/// Parse modality string to enum
fn parse_modality(s: &str) -> Option<Modality> {
    match s.to_lowercase().as_str() {
        "text" => Some(Modality::Text),
        "image" => Some(Modality::Image),
        "audio" => Some(Modality::Audio),
        "video" => Some(Modality::Video),
        "embedding" => Some(Modality::Embedding),
        "structured" => Some(Modality::Structured),
        _ => None,
    }
}
