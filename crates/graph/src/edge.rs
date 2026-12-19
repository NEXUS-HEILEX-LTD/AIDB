//! Edge types and utilities for the graph index

use serde::{Deserialize, Serialize};

use aidb_core::MemoryId;

/// A directed edge in the graph
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GraphEdge {
    /// Source node (memory ID)
    pub from: MemoryId,
    /// Target node (memory ID)
    pub to: MemoryId,
    /// Relationship type (e.g., "related_to", "derived_from")
    pub relation_type: String,
    /// Edge weight (for weighted traversals)
    pub weight: i32,
    /// Additional metadata
    pub metadata: serde_json::Value,
}

impl GraphEdge {
    /// Create a new edge
    pub fn new(from: MemoryId, to: MemoryId, relation_type: impl Into<String>) -> Self {
        Self {
            from,
            to,
            relation_type: relation_type.into(),
            weight: 1,
            metadata: serde_json::Value::Null,
        }
    }

    /// Set edge weight
    pub fn with_weight(mut self, weight: i32) -> Self {
        self.weight = weight;
        self
    }

    /// Set metadata
    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }
}

/// Direction for graph traversal
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    /// Follow outgoing edges (from → to)
    #[default]
    Outgoing,
    /// Follow incoming edges (to → from)
    Incoming,
    /// Follow both directions
    Both,
}

/// Configuration for graph traversal
#[derive(Debug, Clone)]
pub struct TraversalConfig {
    /// Starting node
    pub start: MemoryId,
    /// Direction to traverse
    pub direction: Direction,
    /// Maximum depth (0 = unlimited)
    pub max_depth: usize,
    /// Maximum nodes to visit
    pub max_nodes: usize,
    /// Filter by relation type (None = all types)
    pub relation_filter: Option<String>,
    /// Include start node in results
    pub include_start: bool,
}

impl TraversalConfig {
    pub fn new(start: MemoryId) -> Self {
        Self {
            start,
            direction: Direction::Outgoing,
            max_depth: 3,
            max_nodes: 1000,
            relation_filter: None,
            include_start: false,
        }
    }

    pub fn with_direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    pub fn with_max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    pub fn with_max_nodes(mut self, nodes: usize) -> Self {
        self.max_nodes = nodes;
        self
    }

    pub fn with_relation(mut self, relation: impl Into<String>) -> Self {
        self.relation_filter = Some(relation.into());
        self
    }

    pub fn include_start(mut self, include: bool) -> Self {
        self.include_start = include;
        self
    }
}

/// Result of a graph traversal
#[derive(Debug, Clone)]
pub struct TraversalResult {
    /// Node ID
    pub node: MemoryId,
    /// Depth from start node
    pub depth: usize,
    /// Path from start (list of edges)
    pub path: Vec<GraphEdge>,
}

impl TraversalResult {
    pub fn new(node: MemoryId, depth: usize, path: Vec<GraphEdge>) -> Self {
        Self { node, depth, path }
    }
}
