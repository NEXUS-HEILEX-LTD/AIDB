//! Regression tests for HNSW input handling.

use aidb_vector::*;
use uuid::Uuid;

fn config(m: usize) -> HnswConfig {
    HnswConfig {
        m,
        m0: 2 * m.max(1),
        dimensions: 4,
        ..Default::default()
    }
}

#[test]
fn reinserting_an_id_keeps_a_single_node() {
    let index = HnswIndex::new(config(16));
    let id = Uuid::new_v4();
    index
        .insert(Uuid::new_v4(), vec![0.0, 1.0, 0.0, 0.0])
        .unwrap();
    index.insert(id, vec![1.0, 0.0, 0.0, 0.0]).unwrap();
    index.insert(id, vec![0.9, 0.1, 0.0, 0.0]).unwrap();
    assert_eq!(index.len(), 2);
    assert_eq!(index.get(id), Some(vec![0.9, 0.1, 0.0, 0.0]));
}

#[test]
fn non_finite_vectors_are_rejected() {
    let index = HnswIndex::new(config(16));
    let result = index.insert(Uuid::new_v4(), vec![f32::NAN, 0.0, 0.0, 0.0]);
    assert!(result.is_err(), "NaN vector accepted");
    let result = index.insert(Uuid::new_v4(), vec![f32::NEG_INFINITY, 0.0, 0.0, 0.0]);
    assert!(result.is_err(), "infinite vector accepted");
    assert!(index.is_empty());
}

#[test]
fn single_link_config_does_not_panic() {
    let result = std::panic::catch_unwind(|| {
        let index = HnswIndex::new(config(1));
        for i in 0..10 {
            index
                .insert(Uuid::new_v4(), vec![i as f32, 1.0, 0.0, 0.0])
                .unwrap();
        }
        index.len()
    });
    assert_eq!(result.expect("m=1 insert panicked"), 10);
}
