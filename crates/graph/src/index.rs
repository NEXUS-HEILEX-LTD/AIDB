//! Graph index implementation with adjacency list representation

use std::collections::{HashMap, HashSet, VecDeque};

use parking_lot::RwLock;
use tracing::debug;

use aidb_core::MemoryId;

use crate::edge::{Direction, GraphEdge, TraversalConfig, TraversalResult};

/// Graph index using adjacency list representation
pub struct GraphIndex {
    /// Outgoing edges: from_id -> Vec<(to_id, edge)>
    outgoing: RwLock<HashMap<MemoryId, Vec<GraphEdge>>>,
    /// Incoming edges: to_id -> Vec<(from_id, edge)>
    incoming: RwLock<HashMap<MemoryId, Vec<GraphEdge>>>,
}

impl GraphIndex {
    /// Create a new empty graph index
    pub fn new() -> Self {
        Self {
            outgoing: RwLock::new(HashMap::new()),
            incoming: RwLock::new(HashMap::new()),
        }
    }

    /// Add an edge to the graph
    pub fn add_edge(&self, edge: GraphEdge) {
        let from = edge.from;
        let to = edge.to;

        // Add to outgoing
        self.outgoing
            .write()
            .entry(from)
            .or_default()
            .push(edge.clone());

        // Add to incoming
        self.incoming.write().entry(to).or_default().push(edge);

        debug!("Added edge: {:?} -> {:?}", from, to);
    }

    /// Remove an edge from the graph
    pub fn remove_edge(&self, from: MemoryId, to: MemoryId, relation_type: Option<&str>) {
        // Remove from outgoing
        if let Some(edges) = self.outgoing.write().get_mut(&from) {
            edges.retain(|e| {
                e.to != to
                    || relation_type
                        .map(|rt| e.relation_type != rt)
                        .unwrap_or(false)
            });
        }

        // Remove from incoming
        if let Some(edges) = self.incoming.write().get_mut(&to) {
            edges.retain(|e| {
                e.from != from
                    || relation_type
                        .map(|rt| e.relation_type != rt)
                        .unwrap_or(false)
            });
        }
    }

    /// Remove all edges for a node
    pub fn remove_node(&self, node: MemoryId) {
        // Get all connected nodes
        let outgoing_targets: Vec<MemoryId> = self
            .outgoing
            .read()
            .get(&node)
            .map(|edges| edges.iter().map(|e| e.to).collect())
            .unwrap_or_default();

        let incoming_sources: Vec<MemoryId> = self
            .incoming
            .read()
            .get(&node)
            .map(|edges| edges.iter().map(|e| e.from).collect())
            .unwrap_or_default();

        // Remove from outgoing
        self.outgoing.write().remove(&node);

        // Remove from incoming
        self.incoming.write().remove(&node);

        // Remove references from other nodes
        for target in outgoing_targets {
            if let Some(edges) = self.incoming.write().get_mut(&target) {
                edges.retain(|e| e.from != node);
            }
        }

        for source in incoming_sources {
            if let Some(edges) = self.outgoing.write().get_mut(&source) {
                edges.retain(|e| e.to != node);
            }
        }
    }

    /// Get outgoing edges for a node
    pub fn get_outgoing(&self, node: MemoryId) -> Vec<GraphEdge> {
        self.outgoing.read().get(&node).cloned().unwrap_or_default()
    }

    /// Get incoming edges for a node
    pub fn get_incoming(&self, node: MemoryId) -> Vec<GraphEdge> {
        self.incoming.read().get(&node).cloned().unwrap_or_default()
    }

    /// Get edges in specified direction
    pub fn get_edges(&self, node: MemoryId, direction: Direction) -> Vec<GraphEdge> {
        match direction {
            Direction::Outgoing => self.get_outgoing(node),
            Direction::Incoming => self.get_incoming(node),
            Direction::Both => {
                let mut edges = self.get_outgoing(node);
                edges.extend(self.get_incoming(node));
                edges
            }
        }
    }

    /// Get neighbors of a node
    pub fn get_neighbors(&self, node: MemoryId, direction: Direction) -> Vec<MemoryId> {
        let edges = self.get_edges(node, direction);
        let mut seen = HashSet::new();
        edges
            .iter()
            .map(|e| if e.from == node { e.to } else { e.from })
            .filter(|id| seen.insert(*id))
            .collect()
    }

    /// BFS traversal from a starting node
    pub fn traverse_bfs(&self, config: TraversalConfig) -> Vec<TraversalResult> {
        let mut results = Vec::new();
        let mut visited: HashSet<MemoryId> = HashSet::new();
        let mut queue: VecDeque<(MemoryId, usize, Vec<GraphEdge>)> = VecDeque::new();

        // Start node
        visited.insert(config.start);
        if config.include_start {
            results.push(TraversalResult::new(config.start, 0, Vec::new()));
        }
        queue.push_back((config.start, 0, Vec::new()));

        while let Some((current, depth, path)) = queue.pop_front() {
            // Check depth limit
            if config.max_depth > 0 && depth >= config.max_depth {
                continue;
            }

            // Check node limit
            if results.len() >= config.max_nodes {
                break;
            }

            // Get edges
            let edges = self.get_edges(current, config.direction);

            for edge in edges {
                // Filter by relation type
                if let Some(ref filter) = config.relation_filter {
                    if &edge.relation_type != filter {
                        continue;
                    }
                }

                // Get neighbor node
                let neighbor = if edge.from == current {
                    edge.to
                } else {
                    edge.from
                };

                // Skip if already visited
                if visited.contains(&neighbor) {
                    continue;
                }

                visited.insert(neighbor);

                // Build path
                let mut new_path = path.clone();
                new_path.push(edge);

                // Add result
                results.push(TraversalResult::new(neighbor, depth + 1, new_path.clone()));

                // Add to queue for further exploration
                queue.push_back((neighbor, depth + 1, new_path));
            }
        }

        results
    }

    /// DFS traversal from a starting node
    pub fn traverse_dfs(&self, config: TraversalConfig) -> Vec<TraversalResult> {
        let mut results = Vec::new();
        let mut visited: HashSet<MemoryId> = HashSet::new();

        if config.include_start {
            results.push(TraversalResult::new(config.start, 0, Vec::new()));
        }

        self.dfs_recursive(
            config.start,
            0,
            Vec::new(),
            &config,
            &mut visited,
            &mut results,
        );

        results
    }

    fn dfs_recursive(
        &self,
        current: MemoryId,
        depth: usize,
        path: Vec<GraphEdge>,
        config: &TraversalConfig,
        visited: &mut HashSet<MemoryId>,
        results: &mut Vec<TraversalResult>,
    ) {
        visited.insert(current);

        // Check depth limit
        if config.max_depth > 0 && depth >= config.max_depth {
            return;
        }

        // Check node limit
        if results.len() >= config.max_nodes {
            return;
        }

        // Get edges
        let edges = self.get_edges(current, config.direction);

        for edge in edges {
            // Filter by relation type
            if let Some(ref filter) = config.relation_filter {
                if &edge.relation_type != filter {
                    continue;
                }
            }

            // Get neighbor node
            let neighbor = if edge.from == current {
                edge.to
            } else {
                edge.from
            };

            // Skip if already visited
            if visited.contains(&neighbor) {
                continue;
            }

            // Build path
            let mut new_path = path.clone();
            new_path.push(edge);

            // Add result
            results.push(TraversalResult::new(neighbor, depth + 1, new_path.clone()));

            // Recurse
            self.dfs_recursive(neighbor, depth + 1, new_path, config, visited, results);
        }
    }

    /// Find shortest path between two nodes (BFS-based)
    pub fn shortest_path(&self, from: MemoryId, to: MemoryId) -> Option<Vec<GraphEdge>> {
        if from == to {
            return Some(Vec::new());
        }

        let mut visited: HashSet<MemoryId> = HashSet::new();
        let mut queue: VecDeque<(MemoryId, Vec<GraphEdge>)> = VecDeque::new();

        visited.insert(from);
        queue.push_back((from, Vec::new()));

        while let Some((current, path)) = queue.pop_front() {
            let edges = self.get_outgoing(current);

            for edge in edges {
                if visited.contains(&edge.to) {
                    continue;
                }

                let mut new_path = path.clone();
                new_path.push(edge.clone());

                if edge.to == to {
                    return Some(new_path);
                }

                visited.insert(edge.to);
                queue.push_back((edge.to, new_path));
            }
        }

        None
    }

    /// Get statistics about the graph
    pub fn stats(&self) -> GraphStats {
        let outgoing = self.outgoing.read();
        let incoming = self.incoming.read();

        let node_count = {
            let mut nodes: HashSet<MemoryId> = HashSet::new();
            nodes.extend(outgoing.keys());
            nodes.extend(incoming.keys());
            nodes.len()
        };

        let edge_count: usize = outgoing.values().map(|v| v.len()).sum();

        GraphStats {
            node_count,
            edge_count,
        }
    }
}

impl Default for GraphIndex {
    fn default() -> Self {
        Self::new()
    }
}

/// Graph statistics
#[derive(Debug, Clone)]
pub struct GraphStats {
    pub node_count: usize,
    pub edge_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_edge() {
        let graph = GraphIndex::new();
        let a = MemoryId::new();
        let b = MemoryId::new();

        graph.add_edge(GraphEdge::new(a, b, "test"));

        let outgoing = graph.get_outgoing(a);
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].to, b);

        let incoming = graph.get_incoming(b);
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].from, a);
    }

    #[test]
    fn test_remove_node() {
        let graph = GraphIndex::new();
        let a = MemoryId::new();
        let b = MemoryId::new();
        let c = MemoryId::new();

        graph.add_edge(GraphEdge::new(a, b, "test"));
        graph.add_edge(GraphEdge::new(b, c, "test"));

        graph.remove_node(b);

        assert!(graph.get_outgoing(b).is_empty());
        assert!(graph.get_incoming(b).is_empty());
        assert!(graph.get_outgoing(a).is_empty());
        assert!(graph.get_incoming(c).is_empty());
    }

    #[test]
    fn test_bfs_traversal() {
        let graph = GraphIndex::new();
        let a = MemoryId::new();
        let b = MemoryId::new();
        let c = MemoryId::new();

        graph.add_edge(GraphEdge::new(a, b, "test"));
        graph.add_edge(GraphEdge::new(b, c, "test"));

        let config = TraversalConfig::new(a).with_max_depth(10);
        let results = graph.traverse_bfs(config);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].node, b);
        assert_eq!(results[0].depth, 1);
        assert_eq!(results[1].node, c);
        assert_eq!(results[1].depth, 2);
    }

    #[test]
    fn test_depth_limit() {
        let graph = GraphIndex::new();
        let a = MemoryId::new();
        let b = MemoryId::new();
        let c = MemoryId::new();

        graph.add_edge(GraphEdge::new(a, b, "test"));
        graph.add_edge(GraphEdge::new(b, c, "test"));

        let config = TraversalConfig::new(a).with_max_depth(1);
        let results = graph.traverse_bfs(config);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].node, b);
    }

    #[test]
    fn test_relation_filter() {
        let graph = GraphIndex::new();
        let a = MemoryId::new();
        let b = MemoryId::new();
        let c = MemoryId::new();

        graph.add_edge(GraphEdge::new(a, b, "type_a"));
        graph.add_edge(GraphEdge::new(a, c, "type_b"));

        let config = TraversalConfig::new(a).with_relation("type_a");
        let results = graph.traverse_bfs(config);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].node, b);
    }

    #[test]
    fn test_shortest_path() {
        let graph = GraphIndex::new();
        let a = MemoryId::new();
        let b = MemoryId::new();
        let c = MemoryId::new();
        let d = MemoryId::new();

        // a -> b -> c -> d
        // a -> d (shorter)
        graph.add_edge(GraphEdge::new(a, b, "test"));
        graph.add_edge(GraphEdge::new(b, c, "test"));
        graph.add_edge(GraphEdge::new(c, d, "test"));
        graph.add_edge(GraphEdge::new(a, d, "test"));

        let path = graph.shortest_path(a, d).unwrap();
        assert_eq!(path.len(), 1); // Direct path a -> d
    }

    #[test]
    fn test_bidirectional_traversal() {
        let graph = GraphIndex::new();
        let a = MemoryId::new();
        let b = MemoryId::new();
        let c = MemoryId::new();

        graph.add_edge(GraphEdge::new(a, b, "test"));
        graph.add_edge(GraphEdge::new(c, b, "test"));

        // From b, find both a (incoming) and none outgoing
        let config = TraversalConfig::new(b).with_direction(Direction::Both);
        let results = graph.traverse_bfs(config);

        // Should find a and c (both point to b)
        assert_eq!(results.len(), 2);
    }
}
