//! HNSW (Hierarchical Navigable Small World) Index
//!
//! An efficient approximate nearest neighbor search algorithm.
//! Based on the paper "Efficient and robust approximate nearest neighbor search
//! using Hierarchical Navigable Small World graphs" by Malkov & Yashunin.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use parking_lot::RwLock;
use rand::Rng;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::distance::DistanceMetric;

/// Hard cap on node levels. With the standard level multiplier the
/// probability of exceeding this is astronomically small; the cap bounds the
/// per-node connection lists even for an extreme random draw.
const MAX_LEVEL: usize = 16;

/// Configuration for HNSW index
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HnswConfig {
    /// Maximum number of connections per node at each layer
    pub m: usize,
    /// Maximum connections at layer 0 (usually 2*M)
    pub m0: usize,
    /// Size of dynamic candidate list during construction
    pub ef_construction: usize,
    /// Size of dynamic candidate list during search
    pub ef_search: usize,
    /// Distance metric to use
    pub metric: DistanceMetric,
    /// Vector dimensionality
    pub dimensions: usize,
    /// Maximum elements (for pre-allocation)
    pub max_elements: usize,
}

impl Default for HnswConfig {
    fn default() -> Self {
        Self {
            m: 16,
            m0: 32,
            ef_construction: 200,
            ef_search: 50,
            metric: DistanceMetric::Euclidean,
            dimensions: 768, // Common embedding size
            max_elements: 1_000_000,
        }
    }
}

/// A node in the HNSW graph
#[derive(Debug, Clone)]
struct HnswNode {
    /// Unique identifier
    id: Uuid,
    /// The vector data
    vector: Vec<f32>,
    /// Connections at each level
    /// Level 0 is the base layer with most connections
    connections: Vec<Vec<Uuid>>,
    /// Maximum level this node appears at
    max_level: usize,
}

/// Entry in the search candidate list
#[derive(Debug, Clone)]
struct Candidate {
    id: Uuid,
    distance: f32,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.distance == other.distance
    }
}

impl Eq for Candidate {}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse order for min-heap behavior
        other
            .distance
            .partial_cmp(&self.distance)
            .unwrap_or(Ordering::Equal)
    }
}

/// Wrapper for max-heap behavior
#[derive(Debug, Clone)]
struct MaxCandidate(Candidate);

impl PartialEq for MaxCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.0.distance == other.0.distance
    }
}

impl Eq for MaxCandidate {}

impl PartialOrd for MaxCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MaxCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0
            .distance
            .partial_cmp(&other.0.distance)
            .unwrap_or(Ordering::Equal)
    }
}

/// Search result
#[derive(Debug, Clone)]
pub struct SearchResult {
    /// ID of the found vector
    pub id: Uuid,
    /// Distance from query
    pub distance: f32,
}

/// HNSW Index
pub struct HnswIndex {
    /// Configuration
    config: HnswConfig,
    /// All nodes in the index
    nodes: RwLock<HashMap<Uuid, HnswNode>>,
    /// Entry point for search (node at highest level)
    entry_point: RwLock<Option<Uuid>>,
    /// Current maximum level in the graph
    max_level: AtomicU64,
    /// Level multiplier for random level generation
    level_mult: f64,
    /// Number of vectors in the index
    count: AtomicU64,
}

impl HnswIndex {
    /// Create a new HNSW index
    pub fn new(mut config: HnswConfig) -> Self {
        // A fan-out of 1 makes the level multiplier infinite (ln 1 == 0) and a
        // fan-out of 0 leaves new nodes unconnected, so clamp both to the
        // smallest graph that still works.
        config.m = config.m.max(2);
        config.m0 = config.m0.max(config.m);
        let level_mult = 1.0 / (config.m as f64).ln();

        Self {
            config,
            nodes: RwLock::new(HashMap::new()),
            entry_point: RwLock::new(None),
            max_level: AtomicU64::new(0),
            level_mult,
            count: AtomicU64::new(0),
        }
    }

    /// Number of vectors in the index
    pub fn len(&self) -> usize {
        self.count.load(AtomicOrdering::Relaxed) as usize
    }

    /// Check if index is empty
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Generate random level for a new node
    fn random_level(&self) -> usize {
        let mut rng = rand::thread_rng();
        // gen() is in [0, 1); 1 - r is in (0, 1], so ln() is finite.
        let r: f64 = 1.0 - rng.gen::<f64>();
        let level = (-r.ln() * self.level_mult).floor();
        if level.is_finite() && level >= 0.0 {
            (level as usize).min(MAX_LEVEL)
        } else {
            0
        }
    }

    /// Get maximum connections for a level
    fn max_connections(&self, level: usize) -> usize {
        if level == 0 {
            self.config.m0
        } else {
            self.config.m
        }
    }

    /// Insert a vector into the index.
    ///
    /// Inserting an `id` that is already present replaces its vector.
    pub fn insert(&self, id: Uuid, vector: Vec<f32>) -> Result<(), String> {
        if vector.len() != self.config.dimensions {
            return Err(format!(
                "Vector dimension mismatch: expected {}, got {}",
                self.config.dimensions,
                vector.len()
            ));
        }
        if vector.iter().any(|v| !v.is_finite()) {
            return Err("Vector contains NaN or infinite values".to_string());
        }

        let node_level = self.random_level();
        let mut new_node = HnswNode {
            id,
            vector: vector.clone(),
            connections: vec![Vec::new(); node_level + 1],
            max_level: node_level,
        };

        // Lock nodes for writing
        let mut nodes = self.nodes.write();

        // Re-inserting an existing id replaces it: unlink the old node first so
        // the graph never holds two versions of it (or a self-loop) and the
        // element count stays exact.
        self.remove_locked(&mut nodes, id);

        // Get entry point
        let entry_point_id = *self.entry_point.read();

        if entry_point_id.is_none() {
            // First node in the index
            nodes.insert(id, new_node);
            *self.entry_point.write() = Some(id);
            self.max_level
                .store(node_level as u64, AtomicOrdering::Relaxed);
            self.count.fetch_add(1, AtomicOrdering::Relaxed);
            return Ok(());
        }

        let entry_point_id = entry_point_id.unwrap();
        let current_max_level = self.max_level.load(AtomicOrdering::Relaxed) as usize;

        // Find entry point for insertion
        let mut current_id = entry_point_id;

        // Traverse from top level down to node_level + 1, finding closest neighbor
        for level in (node_level + 1..=current_max_level).rev() {
            current_id = self.search_layer_single(&nodes, &vector, current_id, level);
        }

        // For levels node_level down to 0, find and connect to neighbors
        for level in (0..=node_level.min(current_max_level)).rev() {
            let neighbors = self.search_layer(
                &nodes,
                &vector,
                vec![current_id],
                self.config.ef_construction,
                level,
            );

            // Select M best neighbors
            let m = self.max_connections(level);
            let selected: Vec<Uuid> = neighbors.into_iter().take(m).map(|c| c.id).collect();

            // Connect new node to selected neighbors
            new_node.connections[level] = selected.clone();

            // Add bidirectional connections
            for &neighbor_id in &selected {
                if let Some(neighbor) = nodes.get_mut(&neighbor_id) {
                    if neighbor.connections.len() > level {
                        neighbor.connections[level].push(id);

                        // Prune if too many connections
                        if neighbor.connections[level].len() > m {
                            // Keep only the closest M neighbors
                            // Copy data we need to avoid borrow issues
                            let neighbor_vec = neighbor.vector.clone();
                            let conn_ids: Vec<_> = neighbor.connections[level].clone();

                            // Calculate distances outside of mutable borrow
                            let mut conn_dists: Vec<_> = conn_ids
                                .iter()
                                .filter_map(|&conn_id| {
                                    if conn_id == id {
                                        Some((
                                            conn_id,
                                            self.config.metric.compute(&neighbor_vec, &vector),
                                        ))
                                    } else {
                                        nodes.get(&conn_id).map(|n| {
                                            (
                                                conn_id,
                                                self.config
                                                    .metric
                                                    .compute(&neighbor_vec, &n.vector),
                                            )
                                        })
                                    }
                                })
                                .collect();

                            conn_dists
                                .sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal));

                            // Re-borrow mutably to update
                            if let Some(neighbor) = nodes.get_mut(&neighbor_id) {
                                neighbor.connections[level] =
                                    conn_dists.into_iter().take(m).map(|(id, _)| id).collect();
                            }
                        }
                    }
                }
            }

            if !selected.is_empty() {
                current_id = selected[0];
            }
        }

        // Insert the new node
        nodes.insert(id, new_node);

        // Update entry point if this node has higher level
        if node_level > current_max_level {
            *self.entry_point.write() = Some(id);
            self.max_level
                .store(node_level as u64, AtomicOrdering::Relaxed);
        }

        self.count.fetch_add(1, AtomicOrdering::Relaxed);
        Ok(())
    }

    /// Search for single nearest neighbor at a level
    fn search_layer_single(
        &self,
        nodes: &HashMap<Uuid, HnswNode>,
        query: &[f32],
        entry_id: Uuid,
        level: usize,
    ) -> Uuid {
        let mut current_id = entry_id;
        let mut current_dist = nodes
            .get(&current_id)
            .map(|n| self.config.metric.compute(query, &n.vector))
            .unwrap_or(f32::MAX);

        loop {
            let mut changed = false;

            if let Some(node) = nodes.get(&current_id) {
                if level < node.connections.len() {
                    for &neighbor_id in &node.connections[level] {
                        if let Some(neighbor) = nodes.get(&neighbor_id) {
                            let dist = self.config.metric.compute(query, &neighbor.vector);
                            if dist < current_dist {
                                current_dist = dist;
                                current_id = neighbor_id;
                                changed = true;
                            }
                        }
                    }
                }
            }

            if !changed {
                break;
            }
        }

        current_id
    }

    /// Search for ef nearest neighbors at a level
    fn search_layer(
        &self,
        nodes: &HashMap<Uuid, HnswNode>,
        query: &[f32],
        entry_points: Vec<Uuid>,
        ef: usize,
        level: usize,
    ) -> Vec<Candidate> {
        let mut visited: HashSet<Uuid> = HashSet::new();
        let mut candidates: BinaryHeap<Candidate> = BinaryHeap::new(); // min-heap
        let mut results: BinaryHeap<MaxCandidate> = BinaryHeap::new(); // max-heap

        for &ep_id in &entry_points {
            if let Some(node) = nodes.get(&ep_id) {
                let dist = self.config.metric.compute(query, &node.vector);
                visited.insert(ep_id);
                candidates.push(Candidate {
                    id: ep_id,
                    distance: dist,
                });
                results.push(MaxCandidate(Candidate {
                    id: ep_id,
                    distance: dist,
                }));
            }
        }

        while let Some(current) = candidates.pop() {
            // Check if we should stop
            if let Some(worst) = results.peek() {
                if current.distance > worst.0.distance && results.len() >= ef {
                    break;
                }
            }

            if let Some(node) = nodes.get(&current.id) {
                if level < node.connections.len() {
                    for &neighbor_id in &node.connections[level] {
                        if visited.contains(&neighbor_id) {
                            continue;
                        }
                        visited.insert(neighbor_id);

                        if let Some(neighbor) = nodes.get(&neighbor_id) {
                            let dist = self.config.metric.compute(query, &neighbor.vector);

                            let should_add = results.len() < ef || {
                                results.peek().map(|w| dist < w.0.distance).unwrap_or(true)
                            };

                            if should_add {
                                candidates.push(Candidate {
                                    id: neighbor_id,
                                    distance: dist,
                                });
                                results.push(MaxCandidate(Candidate {
                                    id: neighbor_id,
                                    distance: dist,
                                }));

                                if results.len() > ef {
                                    results.pop();
                                }
                            }
                        }
                    }
                }
            }
        }

        // Convert results to sorted vector
        let mut result_vec: Vec<Candidate> = results.into_iter().map(|mc| mc.0).collect();
        result_vec.sort_by(|a, b| {
            a.distance
                .partial_cmp(&b.distance)
                .unwrap_or(Ordering::Equal)
        });
        result_vec
    }

    /// Search for k nearest neighbors
    pub fn search(&self, query: &[f32], k: usize) -> Vec<SearchResult> {
        if query.len() != self.config.dimensions || query.iter().any(|v| !v.is_finite()) {
            return Vec::new();
        }

        let nodes = self.nodes.read();
        let entry_point_id = match *self.entry_point.read() {
            Some(id) => id,
            None => return Vec::new(),
        };

        let max_level = self.max_level.load(AtomicOrdering::Relaxed) as usize;

        // Navigate from top to level 1
        let mut current_id = entry_point_id;
        for level in (1..=max_level).rev() {
            current_id = self.search_layer_single(&nodes, query, current_id, level);
        }

        // Search at level 0 with ef_search candidates
        let candidates = self.search_layer(
            &nodes,
            query,
            vec![current_id],
            self.config.ef_search.max(k),
            0,
        );

        // Return top k results
        candidates
            .into_iter()
            .take(k)
            .map(|c| SearchResult {
                id: c.id,
                distance: c.distance,
            })
            .collect()
    }

    /// Delete a vector from the index
    pub fn delete(&self, id: Uuid) -> bool {
        let mut nodes = self.nodes.write();
        self.remove_locked(&mut nodes, id)
    }

    /// Remove a node while the caller holds the `nodes` write lock.
    fn remove_locked(&self, nodes: &mut HashMap<Uuid, HnswNode>, id: Uuid) -> bool {
        let node = match nodes.remove(&id) {
            Some(node) => node,
            None => return false,
        };

        // Remove connections from neighbors
        for (level, connections) in node.connections.iter().enumerate() {
            for &neighbor_id in connections {
                if let Some(neighbor) = nodes.get_mut(&neighbor_id) {
                    if level < neighbor.connections.len() {
                        neighbor.connections[level].retain(|&x| x != id);
                    }
                }
            }
        }

        // Update entry point if necessary
        let was_entry = *self.entry_point.read() == Some(id);
        if was_entry {
            match nodes.values().max_by_key(|n| n.max_level) {
                Some(top) => {
                    *self.entry_point.write() = Some(top.id);
                    self.max_level
                        .store(top.max_level as u64, AtomicOrdering::Relaxed);
                }
                None => {
                    *self.entry_point.write() = None;
                    self.max_level.store(0, AtomicOrdering::Relaxed);
                }
            }
        }

        self.count.fetch_sub(1, AtomicOrdering::Relaxed);
        true
    }

    /// Get a vector by ID
    pub fn get(&self, id: Uuid) -> Option<Vec<f32>> {
        self.nodes.read().get(&id).map(|n| n.vector.clone())
    }

    /// Check if ID exists
    pub fn contains(&self, id: Uuid) -> bool {
        self.nodes.read().contains_key(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_insert_and_search() {
        let config = HnswConfig {
            dimensions: 4,
            m: 4,
            m0: 8,
            ef_construction: 50,
            ef_search: 20,
            ..Default::default()
        };

        let index = HnswIndex::new(config);

        // Insert some vectors
        let v1 = vec![1.0, 0.0, 0.0, 0.0];
        let v2 = vec![0.0, 1.0, 0.0, 0.0];
        let v3 = vec![0.0, 0.0, 1.0, 0.0];
        let v4 = vec![0.9, 0.1, 0.0, 0.0]; // Close to v1

        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();
        let id3 = Uuid::new_v4();
        let id4 = Uuid::new_v4();

        index.insert(id1, v1.clone()).unwrap();
        index.insert(id2, v2).unwrap();
        index.insert(id3, v3).unwrap();
        index.insert(id4, v4).unwrap();

        assert_eq!(index.len(), 4);

        // Search for vector close to v1
        let query = vec![0.95, 0.05, 0.0, 0.0];
        let results = index.search(&query, 2);

        assert_eq!(results.len(), 2);
        // id4 should be closest, then id1
        assert!(results[0].id == id4 || results[0].id == id1);
    }

    #[test]
    fn test_delete() {
        let config = HnswConfig {
            dimensions: 4,
            m: 4,
            m0: 8,
            ..Default::default()
        };

        let index = HnswIndex::new(config);

        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();

        index.insert(id1, vec![1.0, 0.0, 0.0, 0.0]).unwrap();
        index.insert(id2, vec![0.0, 1.0, 0.0, 0.0]).unwrap();

        assert_eq!(index.len(), 2);
        assert!(index.contains(id1));

        index.delete(id1);

        assert_eq!(index.len(), 1);
        assert!(!index.contains(id1));
        assert!(index.contains(id2));
    }

    /// Regression: re-inserting an id inflated `len()` and dropped its edges.
    #[test]
    fn test_reinsert_replaces_vector() {
        let config = HnswConfig {
            dimensions: 2,
            m: 4,
            m0: 8,
            ..Default::default()
        };
        let index = HnswIndex::new(config);
        let ids: Vec<Uuid> = (0..20).map(|_| Uuid::new_v4()).collect();
        for (i, id) in ids.iter().enumerate() {
            index.insert(*id, vec![i as f32, 0.0]).unwrap();
        }
        index.insert(ids[0], vec![10.5, 0.0]).unwrap();
        index.insert(ids[0], vec![12.5, 0.0]).unwrap();

        assert_eq!(index.len(), 20);
        assert_eq!(index.get(ids[0]), Some(vec![12.5, 0.0]));
        let top = index.search(&[12.5, 0.0], 1);
        assert_eq!(top[0].id, ids[0]);
        assert!(top[0].distance < 1e-6);
        // No node may link to itself
        for (id, node) in index.nodes.read().iter() {
            for level in &node.connections {
                assert!(!level.contains(id));
            }
        }
    }

    #[test]
    fn test_rejects_non_finite_vectors() {
        let index = HnswIndex::new(HnswConfig {
            dimensions: 2,
            ..Default::default()
        });
        assert!(index.insert(Uuid::new_v4(), vec![f32::NAN, 0.0]).is_err());
        assert!(index
            .insert(Uuid::new_v4(), vec![f32::INFINITY, 0.0])
            .is_err());
        assert!(index.is_empty());
        assert!(index.search(&[f32::NAN, 0.0], 3).is_empty());
    }

    #[test]
    fn test_degenerate_m_does_not_explode() {
        let index = HnswIndex::new(HnswConfig {
            dimensions: 2,
            m: 1,
            m0: 2,
            ..Default::default()
        });
        for i in 0..50 {
            index.insert(Uuid::new_v4(), vec![i as f32, 1.0]).unwrap();
        }
        assert_eq!(index.len(), 50);
    }

    #[test]
    fn test_zero_fan_out_is_clamped() {
        let index = HnswIndex::new(HnswConfig {
            dimensions: 2,
            m: 0,
            m0: 0,
            ..Default::default()
        });
        let ids: Vec<Uuid> = (0..40).map(|_| Uuid::new_v4()).collect();
        for (i, id) in ids.iter().enumerate() {
            index.insert(*id, vec![i as f32, 0.0]).unwrap();
        }
        // Every node must be reachable: each one is its own nearest neighbour
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(index.search(&[i as f32, 0.0], 1)[0].id, *id);
        }
    }

    #[test]
    fn test_delete_entry_point_keeps_index_searchable() {
        let index = HnswIndex::new(HnswConfig {
            dimensions: 2,
            m: 4,
            m0: 8,
            ..Default::default()
        });
        let ids: Vec<Uuid> = (0..30).map(|_| Uuid::new_v4()).collect();
        for (i, id) in ids.iter().enumerate() {
            index.insert(*id, vec![i as f32, 0.0]).unwrap();
        }
        for id in &ids[..29] {
            index.delete(*id);
        }
        assert_eq!(index.len(), 1);
        assert_eq!(index.search(&[0.0, 0.0], 5)[0].id, ids[29]);
        index.delete(ids[29]);
        assert!(index.is_empty());
        assert!(index.search(&[0.0, 0.0], 5).is_empty());
        index.insert(Uuid::new_v4(), vec![1.0, 1.0]).unwrap();
        assert_eq!(index.search(&[1.0, 1.0], 1).len(), 1);
    }
}
