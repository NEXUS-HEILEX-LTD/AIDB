//! Distance metrics for vector similarity
//!
//! Supports:
//! - Euclidean (L2)
//! - Cosine
//! - Dot product
//! - Manhattan (L1)

use serde::{Deserialize, Serialize};

/// Distance metric for similarity computation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DistanceMetric {
    /// Euclidean distance (L2 norm)
    #[default]
    Euclidean,
    /// Cosine similarity (1 - cosine)
    Cosine,
    /// Negative dot product (for maximizing similarity)
    DotProduct,
    /// Manhattan distance (L1 norm)
    Manhattan,
}

impl DistanceMetric {
    /// Compute distance between two vectors
    #[inline]
    pub fn compute(&self, a: &[f32], b: &[f32]) -> f32 {
        debug_assert_eq!(a.len(), b.len(), "Vector dimensions must match");

        match self {
            DistanceMetric::Euclidean => euclidean_distance(a, b),
            DistanceMetric::Cosine => cosine_distance(a, b),
            DistanceMetric::DotProduct => negative_dot_product(a, b),
            DistanceMetric::Manhattan => manhattan_distance(a, b),
        }
    }

    /// Check if lower distance means more similar
    pub fn is_lower_better(&self) -> bool {
        true // All metrics are normalized so lower = more similar
    }
}

/// Euclidean (L2) distance
#[inline]
fn euclidean_distance(a: &[f32], b: &[f32]) -> f32 {
    euclidean_distance_squared(a, b).sqrt()
}

/// Squared Euclidean distance (faster, preserves ordering)
#[inline]
pub fn euclidean_distance_squared(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| {
            let diff = x - y;
            diff * diff
        })
        .sum()
}

/// Cosine distance (1 - cosine_similarity)
#[inline]
fn cosine_distance(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();

    if norm_a == 0.0 || norm_b == 0.0 {
        return 1.0; // Maximum distance for zero vectors
    }

    1.0 - (dot / (norm_a * norm_b))
}

/// Negative dot product (so lower = more similar)
#[inline]
fn negative_dot_product(a: &[f32], b: &[f32]) -> f32 {
    -a.iter().zip(b.iter()).map(|(x, y)| x * y).sum::<f32>()
}

/// Manhattan (L1) distance
#[inline]
fn manhattan_distance(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| (x - y).abs()).sum()
}

/// Normalize a vector to unit length
pub fn normalize(v: &mut [f32]) {
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// Compute dot product
#[inline]
pub fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_euclidean_distance() {
        let a = vec![0.0, 0.0, 0.0];
        let b = vec![1.0, 0.0, 0.0];
        assert!((euclidean_distance(&a, &b) - 1.0).abs() < 1e-6);

        let c = vec![1.0, 1.0, 1.0];
        let d = vec![2.0, 2.0, 2.0];
        assert!((euclidean_distance(&c, &d) - 3.0_f32.sqrt()).abs() < 1e-6);
    }

    #[test]
    fn test_cosine_distance() {
        let a = vec![1.0, 0.0];
        let b = vec![1.0, 0.0];
        assert!(cosine_distance(&a, &b).abs() < 1e-6); // Same direction = 0 distance

        let c = vec![1.0, 0.0];
        let d = vec![0.0, 1.0];
        assert!((cosine_distance(&c, &d) - 1.0).abs() < 1e-6); // Orthogonal = 1 distance

        let e = vec![1.0, 0.0];
        let f = vec![-1.0, 0.0];
        assert!((cosine_distance(&e, &f) - 2.0).abs() < 1e-6); // Opposite = 2 distance
    }

    #[test]
    fn test_normalize() {
        let mut v = vec![3.0, 4.0];
        normalize(&mut v);
        assert!((v[0] - 0.6).abs() < 1e-6);
        assert!((v[1] - 0.8).abs() < 1e-6);
    }
}
