//! Vector types for embedding storage and similarity search

use serde::{Deserialize, Serialize};

/// A dense vector embedding
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Vector {
    /// The embedding values
    pub values: Vec<f32>,
    /// Dimensionality
    pub dim: usize,
    /// Optional model identifier that produced this embedding
    pub model: Option<String>,
}

impl Vector {
    pub fn new(values: Vec<f32>) -> Self {
        let dim = values.len();
        Self {
            values,
            dim,
            model: None,
        }
    }

    pub fn with_model(values: Vec<f32>, model: impl Into<String>) -> Self {
        let dim = values.len();
        Self {
            values,
            dim,
            model: Some(model.into()),
        }
    }

    /// Compute L2 (Euclidean) distance to another vector
    pub fn l2_distance(&self, other: &Vector) -> f32 {
        debug_assert_eq!(self.dim, other.dim, "Vector dimensions must match");
        self.values
            .iter()
            .zip(other.values.iter())
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>()
            .sqrt()
    }

    /// Compute cosine similarity to another vector
    pub fn cosine_similarity(&self, other: &Vector) -> f32 {
        debug_assert_eq!(self.dim, other.dim, "Vector dimensions must match");

        let dot: f32 = self
            .values
            .iter()
            .zip(other.values.iter())
            .map(|(a, b)| a * b)
            .sum();

        let norm_a: f32 = self.values.iter().map(|x| x.powi(2)).sum::<f32>().sqrt();
        let norm_b: f32 = other.values.iter().map(|x| x.powi(2)).sum::<f32>().sqrt();

        if norm_a == 0.0 || norm_b == 0.0 {
            return 0.0;
        }

        dot / (norm_a * norm_b)
    }

    /// Compute dot product with another vector
    pub fn dot(&self, other: &Vector) -> f32 {
        debug_assert_eq!(self.dim, other.dim, "Vector dimensions must match");
        self.values
            .iter()
            .zip(other.values.iter())
            .map(|(a, b)| a * b)
            .sum()
    }

    /// Normalize to unit length
    pub fn normalize(&mut self) {
        let norm: f32 = self.values.iter().map(|x| x.powi(2)).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in &mut self.values {
                *v /= norm;
            }
        }
    }

    /// Return normalized copy
    pub fn normalized(&self) -> Self {
        let mut copy = self.clone();
        copy.normalize();
        copy
    }
}

/// Distance metric for vector comparison
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DistanceMetric {
    /// Euclidean (L2) distance
    L2,
    /// Cosine similarity (converted to distance)
    Cosine,
    /// Dot product (for normalized vectors)
    DotProduct,
}

impl DistanceMetric {
    /// Compute distance between two vectors using this metric
    pub fn compute(&self, a: &Vector, b: &Vector) -> f32 {
        match self {
            DistanceMetric::L2 => a.l2_distance(b),
            DistanceMetric::Cosine => 1.0 - a.cosine_similarity(b),
            DistanceMetric::DotProduct => -a.dot(b), // Negative for min-heap ordering
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vector_distance() {
        let a = Vector::new(vec![1.0, 0.0, 0.0]);
        let b = Vector::new(vec![0.0, 1.0, 0.0]);

        // L2 distance
        let dist = a.l2_distance(&b);
        assert!((dist - std::f32::consts::SQRT_2).abs() < 0.001);

        // Cosine similarity (orthogonal vectors)
        let sim = a.cosine_similarity(&b);
        assert!(sim.abs() < 0.001);
    }

    #[test]
    fn test_normalize() {
        let mut v = Vector::new(vec![3.0, 4.0]);
        v.normalize();

        let norm: f32 = v.values.iter().map(|x| x.powi(2)).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.001);
    }
}
