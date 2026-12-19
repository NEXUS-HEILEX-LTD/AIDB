//! HNSW benchmarks: insert and k-nearest-neighbour search latency
//!
//! The design's targets: a vector recall with k=10 under 10 ms, and remember() (which
//! inserts into the index) under 5 ms. Run with `cargo bench -p aidb-vector`. The index size
//! is AIDB_BENCH_VECTORS (default 10 000) vectors of 768 dimensions, cosine distance, the
//! memory store's defaults. Recall@10 against an exact search is printed once per size, so
//! a speed-up that costs accuracy shows.

use std::collections::HashSet;
use std::hint::black_box;

use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use uuid::Uuid;

use aidb_vector::{DistanceMetric, HnswConfig, HnswIndex};

const DIMENSIONS: usize = 768;
const K: usize = 10;

fn index_size() -> usize {
    std::env::var("AIDB_BENCH_VECTORS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000)
}

fn random_vector(rng: &mut StdRng) -> Vec<f32> {
    (0..DIMENSIONS).map(|_| rng.gen_range(-1.0..1.0)).collect()
}

fn config() -> HnswConfig {
    HnswConfig {
        dimensions: DIMENSIONS,
        metric: DistanceMetric::Cosine,
        ..HnswConfig::default()
    }
}

/// An index of `size` random vectors, with the vectors themselves for exact search
fn build(size: usize, rng: &mut StdRng) -> (HnswIndex, Vec<(Uuid, Vec<f32>)>) {
    let index = HnswIndex::new(config());
    let mut vectors = Vec::with_capacity(size);
    for _ in 0..size {
        let id = Uuid::new_v4();
        let vector = random_vector(rng);
        index.insert(id, vector.clone()).unwrap();
        vectors.push((id, vector));
    }
    (index, vectors)
}

fn cosine_distance(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    1.0 - dot / (norm(a) * norm(b))
}

/// Share of the true 10 nearest neighbours the index finds, over `queries` random queries
fn recall_at_k(
    index: &HnswIndex,
    vectors: &[(Uuid, Vec<f32>)],
    queries: usize,
    rng: &mut StdRng,
) -> f64 {
    let mut found = 0;
    for _ in 0..queries {
        let query = random_vector(rng);
        let mut exact: Vec<(f32, Uuid)> = vectors
            .iter()
            .map(|(id, v)| (cosine_distance(&query, v), *id))
            .collect();
        exact.sort_by(|a, b| a.0.total_cmp(&b.0));
        let truth: HashSet<Uuid> = exact.iter().take(K).map(|(_, id)| *id).collect();
        found += index
            .search(&query, K)
            .iter()
            .filter(|r| truth.contains(&r.id))
            .count();
    }
    found as f64 / (queries * K) as f64
}

fn hnsw_benchmarks(c: &mut Criterion) {
    let size = index_size();
    let mut rng = StdRng::seed_from_u64(42);
    let (index, vectors) = build(size, &mut rng);
    eprintln!(
        "HNSW {} x {}d: recall@{} = {:.3} over 50 queries",
        size,
        DIMENSIONS,
        K,
        recall_at_k(&index, &vectors, 50, &mut rng)
    );

    let mut group = c.benchmark_group("hnsw");

    group.bench_with_input(BenchmarkId::new("search_k10", size), &index, |b, index| {
        b.iter_batched(
            || random_vector(&mut rng),
            |query| black_box(index.search(&query, K)),
            BatchSize::SmallInput,
        )
    });

    let mut insert_rng = StdRng::seed_from_u64(7);
    group.bench_with_input(BenchmarkId::new("insert", size), &index, |b, index| {
        b.iter_batched(
            || (Uuid::new_v4(), random_vector(&mut insert_rng)),
            |(id, vector)| index.insert(id, vector).unwrap(),
            BatchSize::SmallInput,
        )
    });

    group.finish();
}

criterion_group!(benches, hnsw_benchmarks);
criterion_main!(benches);
