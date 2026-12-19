//! Embedding service - main interface for embedding generation

use std::sync::Arc;

use tracing::{debug, info};

use aidb_core::Vector;

use crate::cache::{CacheStats, EmbeddingCache};
use crate::error::{EmbeddingError, EmbeddingResult};
use crate::provider::{create_provider, EmbeddingProvider, ProviderType};

/// Configuration for the embedding service
#[derive(Debug, Clone)]
pub struct EmbeddingConfig {
    /// Provider type to use
    pub provider: ProviderType,
    /// Enable caching
    pub cache_enabled: bool,
    /// Maximum cache entries
    pub cache_max_entries: usize,
    /// Maximum batch size for embedding requests
    pub max_batch_size: usize,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            provider: ProviderType::Mock { dimensions: 768 },
            cache_enabled: true,
            cache_max_entries: 10_000,
            max_batch_size: 100,
        }
    }
}

impl EmbeddingConfig {
    /// Create config from unified model specification
    ///
    /// # Format
    /// `provider/model` where provider is one of: openai, cohere, voyage, mock
    ///
    /// # Examples
    /// ```no_run
    /// use aidb_embedding::EmbeddingConfig;
    ///
    /// // OpenAI
    /// let config = EmbeddingConfig::unified("openai/text-embedding-3-small", "sk-...");
    ///
    /// // Cohere
    /// let config = EmbeddingConfig::unified("cohere/embed-english-v3.0", "co-...");
    ///
    /// // Voyage AI
    /// let config = EmbeddingConfig::unified("voyage/voyage-3", "pa-...");
    ///
    /// // Mock (for testing, model is dimensions)
    /// let config = EmbeddingConfig::unified("mock/768", "");
    /// ```
    ///
    /// # Supported Models
    ///
    /// ## OpenAI
    /// - `text-embedding-3-small` (1536 dims, recommended)
    /// - `text-embedding-3-large` (3072 dims)
    /// - `text-embedding-ada-002` (1536 dims, legacy)
    ///
    /// ## Cohere
    /// - `embed-english-v3.0` (1024 dims, recommended)
    /// - `embed-multilingual-v3.0` (1024 dims)
    /// - `embed-english-light-v3.0` (384 dims, faster)
    ///
    /// ## Voyage AI
    /// - `voyage-3` (1024 dims, recommended)
    /// - `voyage-3-lite` (512 dims, faster)
    /// - `voyage-code-3` (1024 dims, code-optimized)
    pub fn unified(model_spec: impl Into<String>, api_key: impl Into<String>) -> Self {
        let spec = model_spec.into();
        let key = api_key.into();

        // Parse provider/model format
        let parts: Vec<&str> = spec.splitn(2, '/').collect();
        if parts.len() != 2 {
            // Fallback to mock if invalid format
            tracing::warn!("Invalid model spec '{}', using mock provider", spec);
            return Self::mock(768);
        }

        let (provider, model) = (parts[0], parts[1]);

        let provider_type = match provider.to_lowercase().as_str() {
            "openai" => ProviderType::OpenAI {
                api_key: key,
                model: model.to_string(),
                dimensions: None,
            },
            "cohere" => ProviderType::Cohere {
                api_key: key,
                model: model.to_string(),
            },
            "voyage" | "voyageai" => ProviderType::Voyage {
                api_key: key,
                model: model.to_string(),
            },
            "mock" => ProviderType::Mock {
                dimensions: model.parse().unwrap_or(768),
            },
            _ => {
                tracing::warn!("Unknown provider '{}', using mock", provider);
                ProviderType::Mock { dimensions: 768 }
            }
        };

        Self {
            provider: provider_type,
            ..Default::default()
        }
    }

    /// Create config from a "provider/model" spec, failing instead of falling back to the
    /// mock provider
    ///
    /// Providers: `openai`, `cohere`, `voyage` (or `voyageai`), and `mock/<dimensions>` for
    /// tests. Real providers need a non-empty `api_key`.
    pub fn try_unified(model_spec: &str, api_key: &str) -> EmbeddingResult<Self> {
        let (provider, model) = model_spec.split_once('/').ok_or_else(|| {
            EmbeddingError::ProviderInit(format!(
                "Invalid model spec {:?}: expected provider/model, such as \
                 openai/text-embedding-3-small",
                model_spec
            ))
        })?;
        if model.trim().is_empty() {
            return Err(EmbeddingError::ProviderInit(format!(
                "Model spec {:?} names no model",
                model_spec
            )));
        }
        let provider = provider.to_lowercase();
        if provider == "mock" {
            let dimensions = model
                .parse::<usize>()
                .ok()
                .filter(|d| *d > 0)
                .ok_or_else(|| {
                    EmbeddingError::ProviderInit(format!(
                        "Mock spec {:?} needs a dimension count, such as mock/384",
                        model_spec
                    ))
                })?;
            return Ok(Self::mock(dimensions));
        }
        if !["openai", "cohere", "voyage", "voyageai"].contains(&provider.as_str()) {
            return Err(EmbeddingError::ProviderInit(format!(
                "Unknown embedding provider {:?}: use openai, cohere, voyage or mock",
                provider
            )));
        }
        if api_key.trim().is_empty() {
            return Err(EmbeddingError::ProviderInit(format!(
                "The {} embedding provider needs an API key",
                provider
            )));
        }
        Ok(Self::unified(model_spec, api_key))
    }

    /// Create config with OpenAI provider
    pub fn openai(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: ProviderType::OpenAI {
                api_key: api_key.into(),
                model: model.into(),
                dimensions: None,
            },
            ..Default::default()
        }
    }

    /// Create config with Cohere provider
    pub fn cohere(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: ProviderType::Cohere {
                api_key: api_key.into(),
                model: model.into(),
            },
            ..Default::default()
        }
    }

    /// Create config with Voyage AI provider
    pub fn voyage(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: ProviderType::Voyage {
                api_key: api_key.into(),
                model: model.into(),
            },
            ..Default::default()
        }
    }

    /// Create config with mock provider (for testing)
    pub fn mock(dimensions: usize) -> Self {
        Self {
            provider: ProviderType::Mock { dimensions },
            ..Default::default()
        }
    }

    /// Set cache enabled
    pub fn with_cache(mut self, enabled: bool) -> Self {
        self.cache_enabled = enabled;
        self
    }

    /// Set max cache entries
    pub fn with_cache_size(mut self, max_entries: usize) -> Self {
        self.cache_max_entries = max_entries;
        self
    }

    /// Set max batch size
    pub fn with_batch_size(mut self, size: usize) -> Self {
        self.max_batch_size = size;
        self
    }
}

/// Main embedding service
pub struct EmbeddingService {
    provider: Box<dyn EmbeddingProvider>,
    cache: Option<Arc<EmbeddingCache>>,
    config: EmbeddingConfig,
}

impl EmbeddingService {
    /// Create a new embedding service
    pub fn new(config: EmbeddingConfig) -> EmbeddingResult<Self> {
        let provider = create_provider(&config.provider)?;

        let cache = if config.cache_enabled {
            Some(Arc::new(EmbeddingCache::new(config.cache_max_entries)))
        } else {
            None
        };

        info!(
            "Embedding service initialized: provider={}, dimensions={}, cache={}",
            provider.model_id(),
            provider.dimensions(),
            config.cache_enabled
        );

        Ok(Self {
            provider,
            cache,
            config,
        })
    }

    /// Create a service around a custom provider implementation
    pub fn with_provider(provider: Box<dyn EmbeddingProvider>, config: EmbeddingConfig) -> Self {
        let cache = if config.cache_enabled {
            Some(Arc::new(EmbeddingCache::new(config.cache_max_entries)))
        } else {
            None
        };
        Self {
            provider,
            cache,
            config,
        }
    }

    /// Embed a single text
    pub async fn embed(&self, text: &str) -> EmbeddingResult<Vec<f32>> {
        // Check cache first
        if let Some(ref cache) = self.cache {
            if let Some(embedding) = cache.get(text) {
                return Ok(embedding);
            }
        }

        // Generate embedding
        let embedding = self.provider.embed(text).await?;
        self.validate_embedding(&embedding)?;

        // Store in cache
        if let Some(ref cache) = self.cache {
            cache.put(text, embedding.clone());
        }

        Ok(embedding)
    }

    /// Embed multiple texts (batch)
    pub async fn embed_batch(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        // Separate cached and uncached
        let mut results: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        let mut uncached_indices: Vec<usize> = Vec::new();
        let mut uncached_texts: Vec<&str> = Vec::new();

        if let Some(ref cache) = self.cache {
            for (i, text) in texts.iter().enumerate() {
                if let Some(embedding) = cache.get(text) {
                    results[i] = Some(embedding);
                } else {
                    uncached_indices.push(i);
                    uncached_texts.push(text);
                }
            }
        } else {
            uncached_indices = (0..texts.len()).collect();
            uncached_texts = texts.to_vec();
        }

        debug!(
            "Batch embed: {} total, {} cached, {} to compute",
            texts.len(),
            texts.len() - uncached_texts.len(),
            uncached_texts.len()
        );

        // Generate embeddings for uncached texts in batches
        if !uncached_texts.is_empty() {
            let mut computed_embeddings = Vec::new();

            for chunk in uncached_texts.chunks(self.config.max_batch_size.max(1)) {
                let batch_results = self.provider.embed_batch(chunk).await?;
                // A short or long response would shift every later embedding onto the
                // wrong text (and into the cache under the wrong key).
                if batch_results.len() != chunk.len() {
                    return Err(EmbeddingError::generation(format!(
                        "Provider returned {} embeddings for {} inputs",
                        batch_results.len(),
                        chunk.len()
                    )));
                }
                for embedding in &batch_results {
                    self.validate_embedding(embedding)?;
                }
                computed_embeddings.extend(batch_results);
            }

            // Store in cache and results
            for (idx, embedding) in uncached_indices.iter().zip(computed_embeddings) {
                if let Some(ref cache) = self.cache {
                    cache.put(texts[*idx], embedding.clone());
                }
                results[*idx] = Some(embedding);
            }
        }

        // Unwrap all results
        results
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                r.ok_or_else(|| {
                    EmbeddingError::internal(format!("Missing embedding for index {}", i))
                })
            })
            .collect()
    }

    /// Reject embeddings with the wrong dimensionality or non-finite values
    fn validate_embedding(&self, embedding: &[f32]) -> EmbeddingResult<()> {
        let expected = self.provider.dimensions();
        if embedding.len() != expected {
            return Err(EmbeddingError::generation(format!(
                "Provider returned a {}-dimensional embedding, expected {}",
                embedding.len(),
                expected
            )));
        }
        if embedding.iter().any(|v| !v.is_finite()) {
            return Err(EmbeddingError::generation(
                "Provider returned an embedding with NaN or infinite values",
            ));
        }
        Ok(())
    }

    /// Embed text and return as Vector (for aidb-core compatibility)
    pub async fn embed_to_vector(&self, text: &str) -> EmbeddingResult<Vector> {
        let embedding = self.embed(text).await?;
        Ok(Vector::new(embedding))
    }

    /// Embed batch and return as Vectors
    pub async fn embed_batch_to_vectors(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vector>> {
        let embeddings = self.embed_batch(texts).await?;
        Ok(embeddings.into_iter().map(Vector::new).collect())
    }

    /// Get embedding dimensions
    pub fn dimensions(&self) -> usize {
        self.provider.dimensions()
    }

    /// Get model ID
    pub fn model_id(&self) -> &str {
        self.provider.model_id()
    }

    /// Get cache statistics
    pub fn cache_stats(&self) -> Option<CacheStats> {
        self.cache.as_ref().map(|c| c.stats())
    }

    /// Clear the cache
    pub fn clear_cache(&self) {
        if let Some(ref cache) = self.cache {
            cache.clear();
        }
    }
}

/// Convenience function to create a mock embedding service for testing
pub fn mock_embedding_service(dimensions: usize) -> EmbeddingResult<EmbeddingService> {
    EmbeddingService::new(EmbeddingConfig::mock(dimensions))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Provider whose batch responses are built by a test-supplied function
    struct ScriptedProvider {
        dimensions: usize,
        single: Vec<f32>,
        batch: fn(&[&str]) -> Vec<Vec<f32>>,
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for ScriptedProvider {
        async fn embed(&self, _text: &str) -> EmbeddingResult<Vec<f32>> {
            Ok(self.single.clone())
        }
        async fn embed_batch(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vec<f32>>> {
            Ok((self.batch)(texts))
        }
        fn dimensions(&self) -> usize {
            self.dimensions
        }
        fn model_id(&self) -> &str {
            "scripted"
        }
        fn max_tokens(&self) -> usize {
            1000
        }
    }

    fn scripted(single: Vec<f32>, batch: fn(&[&str]) -> Vec<Vec<f32>>) -> EmbeddingService {
        EmbeddingService::with_provider(
            Box::new(ScriptedProvider {
                dimensions: 4,
                single,
                batch,
            }),
            EmbeddingConfig::default(),
        )
    }

    #[tokio::test]
    async fn test_short_batch_response_is_rejected_not_misaligned() {
        // Drops the first embedding of every batch
        let service = scripted(vec![0.0; 4], |texts| {
            texts.iter().skip(1).map(|_| vec![1.0; 4]).collect()
        });
        assert!(service.embed_batch(&["a", "b", "c"]).await.is_err());
        // Nothing may have been cached under the wrong text
        assert_eq!(service.cache_stats().unwrap().entries, 0);
    }

    #[tokio::test]
    async fn test_long_batch_response_is_rejected() {
        // Returns one embedding more than requested
        let service = scripted(vec![0.0; 4], |texts| {
            (0..=texts.len()).map(|_| vec![1.0; 4]).collect()
        });
        assert!(service.embed_batch(&["a", "b"]).await.is_err());
        assert_eq!(service.cache_stats().unwrap().entries, 0);
    }

    #[tokio::test]
    async fn test_wrong_dimension_is_rejected() {
        let service = scripted(vec![0.0; 3], |texts| {
            texts.iter().map(|_| vec![0.0; 3]).collect()
        });
        assert!(service.embed("x").await.is_err());
        assert!(service.embed_batch(&["x"]).await.is_err());
    }

    #[tokio::test]
    async fn test_non_finite_embedding_is_rejected() {
        let service = scripted(vec![f32::NAN, 0.0, 0.0, 0.0], |texts| {
            texts
                .iter()
                .map(|_| vec![0.0, f32::INFINITY, 0.0, 0.0])
                .collect()
        });
        assert!(service.embed("x").await.is_err());
        assert!(service.embed_batch(&["x", "y"]).await.is_err());
        assert_eq!(service.cache_stats().unwrap().entries, 0);
    }

    #[tokio::test]
    async fn test_zero_batch_size_does_not_panic() {
        let config = EmbeddingConfig::mock(8).with_batch_size(0);
        let service = EmbeddingService::new(config).unwrap();
        let out = service.embed_batch(&["a", "b"]).await.unwrap();
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn test_config_debug_redacts_api_key() {
        let config = EmbeddingConfig::openai("sk-super-secret", "text-embedding-3-small");
        let out = format!("{:?}", config);
        assert!(!out.contains("sk-super-secret"), "{}", out);
    }

    #[test]
    fn test_try_unified_refuses_bad_specs_instead_of_mocking() {
        for (spec, key) in [
            ("text-embedding-3-small", "key"),
            ("openia/text-embedding-3-small", "key"),
            ("openai/", "key"),
            ("openai/text-embedding-3-small", ""),
            ("mock/zero", ""),
            ("mock/0", ""),
        ] {
            assert!(
                EmbeddingConfig::try_unified(spec, key).is_err(),
                "{} should be refused",
                spec
            );
        }
        let mock = EmbeddingConfig::try_unified("mock/384", "").unwrap();
        assert!(matches!(
            mock.provider,
            ProviderType::Mock { dimensions: 384 }
        ));
        let openai = EmbeddingConfig::try_unified("openai/text-embedding-3-small", "k").unwrap();
        assert!(matches!(openai.provider, ProviderType::OpenAI { .. }));
    }

    #[tokio::test]
    async fn test_service_embed() {
        let service = EmbeddingService::new(EmbeddingConfig::mock(384)).unwrap();

        let embedding = service.embed("Hello, world!").await.unwrap();
        assert_eq!(embedding.len(), 384);
    }

    #[tokio::test]
    async fn test_service_cache() {
        let service = EmbeddingService::new(EmbeddingConfig::mock(384).with_cache(true)).unwrap();

        // First call - miss
        service.embed("test").await.unwrap();

        // Second call - hit
        service.embed("test").await.unwrap();

        let stats = service.cache_stats().unwrap();
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.misses, 1);
    }

    #[tokio::test]
    async fn test_service_batch() {
        let service = EmbeddingService::new(EmbeddingConfig::mock(256)).unwrap();

        let texts = vec!["One", "Two", "Three", "Four"];
        let embeddings = service.embed_batch(&texts).await.unwrap();

        assert_eq!(embeddings.len(), 4);
        for emb in &embeddings {
            assert_eq!(emb.len(), 256);
        }
    }

    #[tokio::test]
    async fn test_service_to_vector() {
        let service = EmbeddingService::new(EmbeddingConfig::mock(768)).unwrap();

        let vector = service.embed_to_vector("test").await.unwrap();
        assert_eq!(vector.values.len(), 768);
    }

    #[tokio::test]
    async fn test_batch_with_cache() {
        let service = EmbeddingService::new(EmbeddingConfig::mock(128).with_cache(true)).unwrap();

        // Pre-cache some
        service.embed("a").await.unwrap();
        service.embed("c").await.unwrap();

        // Batch with mix of cached/uncached
        let texts = vec!["a", "b", "c", "d"];
        let embeddings = service.embed_batch(&texts).await.unwrap();

        assert_eq!(embeddings.len(), 4);

        let stats = service.cache_stats().unwrap();
        // Initial: 2 misses (a, c)
        // Batch: 2 hits (a, c), 2 misses (b, d)
        assert_eq!(stats.hits, 2);
        assert_eq!(stats.misses, 4);
    }

    #[test]
    fn test_unified_config_mock() {
        let config = EmbeddingConfig::unified("mock/512", "");
        match config.provider {
            ProviderType::Mock { dimensions } => assert_eq!(dimensions, 512),
            _ => panic!("Expected Mock provider"),
        }
    }

    #[test]
    fn test_unified_config_openai() {
        let config = EmbeddingConfig::unified("openai/text-embedding-3-small", "sk-test");
        match config.provider {
            ProviderType::OpenAI { api_key, model, .. } => {
                assert_eq!(api_key, "sk-test");
                assert_eq!(model, "text-embedding-3-small");
            }
            _ => panic!("Expected OpenAI provider"),
        }
    }

    #[test]
    fn test_unified_config_cohere() {
        let config = EmbeddingConfig::unified("cohere/embed-english-v3.0", "co-test");
        match config.provider {
            ProviderType::Cohere { api_key, model } => {
                assert_eq!(api_key, "co-test");
                assert_eq!(model, "embed-english-v3.0");
            }
            _ => panic!("Expected Cohere provider"),
        }
    }

    #[test]
    fn test_unified_config_voyage() {
        let config = EmbeddingConfig::unified("voyage/voyage-3", "pa-test");
        match config.provider {
            ProviderType::Voyage { api_key, model } => {
                assert_eq!(api_key, "pa-test");
                assert_eq!(model, "voyage-3");
            }
            _ => panic!("Expected Voyage provider"),
        }
    }

    #[test]
    fn test_unified_config_invalid_fallback() {
        // Invalid format should fallback to mock
        let config = EmbeddingConfig::unified("invalid", "key");
        match config.provider {
            ProviderType::Mock { dimensions } => assert_eq!(dimensions, 768),
            _ => panic!("Expected Mock fallback"),
        }
    }

    #[tokio::test]
    async fn test_unified_service_works() {
        // Test that unified config actually creates working service
        let config = EmbeddingConfig::unified("mock/256", "");
        let service = EmbeddingService::new(config).unwrap();

        let embedding = service.embed("test").await.unwrap();
        assert_eq!(embedding.len(), 256);
    }
}
