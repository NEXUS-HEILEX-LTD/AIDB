//! Embedding memories and queries with an `aidb-embedding` provider

use async_trait::async_trait;

use aidb_embedding::{EmbeddingConfig, EmbeddingService};
use aidb_query::TextEmbedder;

/// A [`TextEmbedder`] backed by an embedding service (OpenAI, Cohere, Voyage or mock)
pub struct ServiceEmbedder {
    service: EmbeddingService,
}

impl ServiceEmbedder {
    /// Build an embedder from a "provider/model" spec, such as "openai/text-embedding-3-small"
    /// or "mock/384". Fails on an invalid spec or a missing key instead of falling back to
    /// the mock provider.
    pub fn from_spec(model_spec: &str, api_key: &str) -> Result<Self, String> {
        let config =
            EmbeddingConfig::try_unified(model_spec, api_key).map_err(|e| e.to_string())?;
        let service = EmbeddingService::new(config).map_err(|e| e.to_string())?;
        Ok(Self { service })
    }

    /// Vector dimensions the provider produces (the memory store's vector index must match)
    pub fn dimensions(&self) -> usize {
        self.service.dimensions()
    }

    /// The provider's model id
    pub fn model_id(&self) -> &str {
        self.service.model_id()
    }
}

#[async_trait]
impl TextEmbedder for ServiceEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        self.service.embed(text).await.map_err(|e| e.to_string())
    }
}
