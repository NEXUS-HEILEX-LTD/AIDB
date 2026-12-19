//! AIDB Embedding Layer - Auto-vectorization for memory content
//!
//! This crate provides embedding generation for AIDB, supporting:
//! - Multiple embedding providers (local and remote)
//! - Automatic caching to avoid re-embedding identical content
//! - Batch embedding for efficiency
//! - Configurable dimensions and models
//!
//! # Architecture
//!
//! ```text
//! Memory Layer
//!     ↓
//! Embedding Layer (this crate)
//!     ├── Provider Selection
//!     ├── Cache Check
//!     └── Vector Generation
//!         ↓
//! Vector Layer (HNSW indexing)
//! ```
//!
//! # Example
//!
//! ```no_run
//! use aidb_embedding::{EmbeddingService, EmbeddingConfig, ProviderType};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Create embedding service with mock provider (for testing)
//! let config = EmbeddingConfig::default();
//! let service = EmbeddingService::new(config)?;
//!
//! // Embed text
//! let vector = service.embed("Hello, world!").await?;
//! println!("Embedding dimensions: {}", vector.len());
//!
//! // Batch embed
//! let vectors = service.embed_batch(&["First", "Second", "Third"]).await?;
//! # Ok(())
//! # }
//! ```

mod cache;
mod error;
mod provider;
mod service;

pub use cache::EmbeddingCache;
pub use error::{EmbeddingError, EmbeddingResult};
pub use provider::{
    create_provider, create_provider_from_spec, parse_model_spec, CohereProvider,
    EmbeddingProvider, MockProvider, OpenAIProvider, ProviderType, VoyageProvider,
};
pub use service::{mock_embedding_service, EmbeddingConfig, EmbeddingService};

use aidb_core::Vector;

/// Re-export Vector for convenience
pub type Embedding = Vector;
