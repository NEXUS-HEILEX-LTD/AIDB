//! Embedding providers - local and remote implementations
//!
//! Supports multiple providers through a unified interface:
//! - OpenAI: text-embedding-3-small, text-embedding-3-large, text-embedding-ada-002
//! - Cohere: embed-english-v3.0, embed-multilingual-v3.0, embed-english-light-v3.0
//! - Voyage AI: voyage-3, voyage-3-lite, voyage-code-3
//! - Mock: For testing without API calls
//!
//! # Unified API
//!
//! ```no_run
//! use aidb_embedding::EmbeddingConfig;
//!
//! // OpenAI
//! let config = EmbeddingConfig::unified("openai/text-embedding-3-small", "sk-...");
//!
//! // Cohere
//! let config = EmbeddingConfig::unified("cohere/embed-english-v3.0", "co-...");
//!
//! // Voyage AI
//! let config = EmbeddingConfig::unified("voyage/voyage-3", "pa-...");
//! ```

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::error::{EmbeddingError, EmbeddingResult};

/// Trait for embedding providers
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Generate embedding for a single text
    async fn embed(&self, text: &str) -> EmbeddingResult<Vec<f32>>;

    /// Generate embeddings for multiple texts (batch)
    async fn embed_batch(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vec<f32>>>;

    /// Get the dimensionality of embeddings
    fn dimensions(&self) -> usize;

    /// Get the model identifier
    fn model_id(&self) -> &str;

    /// Get maximum tokens per request
    fn max_tokens(&self) -> usize;
}

/// Available provider types
///
/// `Debug` is implemented by hand so API keys are never written to logs.
#[derive(Clone, Serialize, Deserialize)]
pub enum ProviderType {
    /// Mock provider for testing (deterministic embeddings)
    Mock { dimensions: usize },
    /// OpenAI API
    OpenAI {
        api_key: String,
        model: String,
        dimensions: Option<usize>,
    },
    /// Cohere API
    Cohere { api_key: String, model: String },
    /// Voyage AI API
    Voyage { api_key: String, model: String },
    /// Local model (future: candle/onnx)
    Local { model_path: String },
}

impl std::fmt::Debug for ProviderType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const REDACTED: &str = "<redacted>";
        match self {
            ProviderType::Mock { dimensions } => f
                .debug_struct("Mock")
                .field("dimensions", dimensions)
                .finish(),
            ProviderType::OpenAI {
                model, dimensions, ..
            } => f
                .debug_struct("OpenAI")
                .field("api_key", &REDACTED)
                .field("model", model)
                .field("dimensions", dimensions)
                .finish(),
            ProviderType::Cohere { model, .. } => f
                .debug_struct("Cohere")
                .field("api_key", &REDACTED)
                .field("model", model)
                .finish(),
            ProviderType::Voyage { model, .. } => f
                .debug_struct("Voyage")
                .field("api_key", &REDACTED)
                .field("model", model)
                .finish(),
            ProviderType::Local { model_path } => f
                .debug_struct("Local")
                .field("model_path", model_path)
                .finish(),
        }
    }
}

/// HTTP client shared by the remote providers.
///
/// Without timeouts a stalled connection would block the caller forever (the MCP
/// server handles requests one at a time, so it would hang).
fn http_client() -> EmbeddingResult<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| EmbeddingError::config(format!("Failed to build HTTP client: {}", e)))
}

impl Default for ProviderType {
    fn default() -> Self {
        Self::Mock { dimensions: 768 }
    }
}

// ============================================================================
// Mock Provider (for testing)
// ============================================================================

/// Mock embedding provider that generates deterministic embeddings
/// based on content hash. Useful for testing without external dependencies.
pub struct MockProvider {
    dimensions: usize,
}

impl MockProvider {
    pub fn new(dimensions: usize) -> Self {
        Self { dimensions }
    }

    /// Generate deterministic embedding from text hash
    fn hash_to_embedding(&self, text: &str) -> Vec<f32> {
        let hash = blake3::hash(text.as_bytes());
        let hash_bytes = hash.as_bytes();

        let mut embedding = Vec::with_capacity(self.dimensions);

        // Generate embedding values from hash bytes
        for i in 0..self.dimensions {
            let byte_idx = i % 32;
            let value = hash_bytes[byte_idx] as f32 / 255.0;
            // Map to [-1, 1] range
            embedding.push(value * 2.0 - 1.0);
        }

        // Normalize to unit length
        let norm: f32 = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in &mut embedding {
                *v /= norm;
            }
        }

        embedding
    }
}

#[async_trait]
impl EmbeddingProvider for MockProvider {
    async fn embed(&self, text: &str) -> EmbeddingResult<Vec<f32>> {
        if text.is_empty() {
            return Err(EmbeddingError::invalid_input("Empty text"));
        }
        debug!("MockProvider: embedding {} chars", text.len());
        Ok(self.hash_to_embedding(text))
    }

    async fn embed_batch(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vec<f32>>> {
        let mut results = Vec::with_capacity(texts.len());
        for text in texts {
            results.push(self.embed(text).await?);
        }
        Ok(results)
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn model_id(&self) -> &str {
        "mock-embedding-v1"
    }

    fn max_tokens(&self) -> usize {
        8192
    }
}

// ============================================================================
// OpenAI Provider
// ============================================================================

/// OpenAI embedding provider
pub struct OpenAIProvider {
    client: reqwest::Client,
    api_key: String,
    model: String,
    dimensions: usize,
}

impl OpenAIProvider {
    pub fn new(api_key: String, model: String, dimensions: Option<usize>) -> EmbeddingResult<Self> {
        if api_key.is_empty() {
            return Err(EmbeddingError::config("API key is required"));
        }

        let client = http_client()?;

        // Default dimensions based on model
        let dims = dimensions.unwrap_or(match model.as_str() {
            "text-embedding-3-small" => 1536,
            "text-embedding-3-large" => 3072,
            "text-embedding-ada-002" => 1536,
            _ => 1536,
        });

        Ok(Self {
            client,
            api_key,
            model,
            dimensions: dims,
        })
    }
}

#[derive(Serialize)]
struct OpenAIRequest {
    model: String,
    input: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
}

#[derive(Deserialize)]
struct OpenAIResponse {
    data: Vec<OpenAIEmbedding>,
    usage: OpenAIUsage,
}

#[derive(Deserialize)]
struct OpenAIEmbedding {
    embedding: Vec<f32>,
    index: usize,
}

#[derive(Deserialize)]
struct OpenAIUsage {
    total_tokens: u32,
}

#[derive(Deserialize)]
struct OpenAIError {
    error: OpenAIErrorDetail,
}

#[derive(Deserialize)]
struct OpenAIErrorDetail {
    message: String,
}

#[async_trait]
impl EmbeddingProvider for OpenAIProvider {
    async fn embed(&self, text: &str) -> EmbeddingResult<Vec<f32>> {
        let results = self.embed_batch(&[text]).await?;
        results
            .into_iter()
            .next()
            .ok_or_else(|| EmbeddingError::generation("No embedding returned"))
    }

    async fn embed_batch(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        for text in texts {
            if text.is_empty() {
                return Err(EmbeddingError::invalid_input("Empty text in batch"));
            }
        }

        let request = OpenAIRequest {
            model: self.model.clone(),
            input: texts.iter().map(|s| s.to_string()).collect(),
            dimensions: Some(self.dimensions),
        };

        debug!(
            "OpenAI embedding request: {} texts, model={}",
            texts.len(),
            self.model
        );

        let response = self
            .client
            .post("https://api.openai.com/v1/embeddings")
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .map_err(|e| EmbeddingError::network(e.to_string()))?;

        let status = response.status().as_u16();

        if status == 429 {
            // Rate limited
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .unwrap_or(60);
            return Err(EmbeddingError::rate_limit(retry_after));
        }

        if !response.status().is_success() {
            let error: OpenAIError = response
                .json()
                .await
                .map_err(|e| EmbeddingError::network(e.to_string()))?;
            return Err(EmbeddingError::api(status, error.error.message));
        }

        let result: OpenAIResponse = response
            .json()
            .await
            .map_err(|e| EmbeddingError::network(e.to_string()))?;

        debug!(
            "OpenAI embedding response: {} embeddings, {} tokens",
            result.data.len(),
            result.usage.total_tokens
        );

        // Sort by index to maintain order
        let mut embeddings: Vec<_> = result.data.into_iter().collect();
        embeddings.sort_by_key(|e| e.index);

        Ok(embeddings.into_iter().map(|e| e.embedding).collect())
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn model_id(&self) -> &str {
        &self.model
    }

    fn max_tokens(&self) -> usize {
        8191 // OpenAI limit
    }
}

// ============================================================================
// Cohere Provider
// ============================================================================

/// Cohere embedding provider
pub struct CohereProvider {
    client: reqwest::Client,
    api_key: String,
    model: String,
    dimensions: usize,
}

impl CohereProvider {
    pub fn new(api_key: String, model: String) -> EmbeddingResult<Self> {
        if api_key.is_empty() {
            return Err(EmbeddingError::config("API key is required"));
        }

        let client = http_client()?;

        // Dimensions based on model
        let dims = match model.as_str() {
            "embed-english-v3.0" | "embed-multilingual-v3.0" => 1024,
            "embed-english-light-v3.0" | "embed-multilingual-light-v3.0" => 384,
            "embed-english-v2.0" => 4096,
            _ => 1024, // Default for v3 models
        };

        Ok(Self {
            client,
            api_key,
            model,
            dimensions: dims,
        })
    }
}

#[derive(Serialize)]
struct CohereRequest {
    model: String,
    texts: Vec<String>,
    input_type: String,
    truncate: String,
}

#[derive(Deserialize)]
struct CohereResponse {
    embeddings: Vec<Vec<f32>>,
}

#[derive(Deserialize)]
struct CohereError {
    message: String,
}

#[async_trait]
impl EmbeddingProvider for CohereProvider {
    async fn embed(&self, text: &str) -> EmbeddingResult<Vec<f32>> {
        let results = self.embed_batch(&[text]).await?;
        results
            .into_iter()
            .next()
            .ok_or_else(|| EmbeddingError::generation("No embedding returned"))
    }

    async fn embed_batch(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        for text in texts {
            if text.is_empty() {
                return Err(EmbeddingError::invalid_input("Empty text in batch"));
            }
        }

        let request = CohereRequest {
            model: self.model.clone(),
            texts: texts.iter().map(|s| s.to_string()).collect(),
            input_type: "search_document".to_string(),
            truncate: "END".to_string(),
        };

        debug!(
            "Cohere embedding request: {} texts, model={}",
            texts.len(),
            self.model
        );

        let response = self
            .client
            .post("https://api.cohere.com/v1/embed")
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .map_err(|e| EmbeddingError::network(e.to_string()))?;

        let status = response.status().as_u16();

        if status == 429 {
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .unwrap_or(60);
            return Err(EmbeddingError::rate_limit(retry_after));
        }

        if !response.status().is_success() {
            let error: CohereError = response
                .json()
                .await
                .map_err(|e| EmbeddingError::network(e.to_string()))?;
            return Err(EmbeddingError::api(status, error.message));
        }

        let result: CohereResponse = response
            .json()
            .await
            .map_err(|e| EmbeddingError::network(e.to_string()))?;

        debug!(
            "Cohere embedding response: {} embeddings",
            result.embeddings.len()
        );

        Ok(result.embeddings)
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn model_id(&self) -> &str {
        &self.model
    }

    fn max_tokens(&self) -> usize {
        512 // Cohere limit per text
    }
}

// ============================================================================
// Voyage AI Provider
// ============================================================================

/// Voyage AI embedding provider
pub struct VoyageProvider {
    client: reqwest::Client,
    api_key: String,
    model: String,
    dimensions: usize,
}

impl VoyageProvider {
    pub fn new(api_key: String, model: String) -> EmbeddingResult<Self> {
        if api_key.is_empty() {
            return Err(EmbeddingError::config("API key is required"));
        }

        let client = http_client()?;

        // Dimensions based on model
        let dims = match model.as_str() {
            "voyage-3" => 1024,
            "voyage-3-lite" => 512,
            "voyage-code-3" => 1024,
            "voyage-large-2" => 1536,
            "voyage-2" => 1024,
            "voyage-code-2" => 1536,
            _ => 1024, // Default
        };

        Ok(Self {
            client,
            api_key,
            model,
            dimensions: dims,
        })
    }
}

#[derive(Serialize)]
struct VoyageRequest {
    model: String,
    input: Vec<String>,
    input_type: Option<String>,
}

#[derive(Deserialize)]
struct VoyageResponse {
    data: Vec<VoyageEmbedding>,
}

#[derive(Deserialize)]
struct VoyageEmbedding {
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
struct VoyageError {
    detail: String,
}

#[async_trait]
impl EmbeddingProvider for VoyageProvider {
    async fn embed(&self, text: &str) -> EmbeddingResult<Vec<f32>> {
        let results = self.embed_batch(&[text]).await?;
        results
            .into_iter()
            .next()
            .ok_or_else(|| EmbeddingError::generation("No embedding returned"))
    }

    async fn embed_batch(&self, texts: &[&str]) -> EmbeddingResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        for text in texts {
            if text.is_empty() {
                return Err(EmbeddingError::invalid_input("Empty text in batch"));
            }
        }

        let request = VoyageRequest {
            model: self.model.clone(),
            input: texts.iter().map(|s| s.to_string()).collect(),
            input_type: Some("document".to_string()),
        };

        debug!(
            "Voyage embedding request: {} texts, model={}",
            texts.len(),
            self.model
        );

        let response = self
            .client
            .post("https://api.voyageai.com/v1/embeddings")
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .map_err(|e| EmbeddingError::network(e.to_string()))?;

        let status = response.status().as_u16();

        if status == 429 {
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .unwrap_or(60);
            return Err(EmbeddingError::rate_limit(retry_after));
        }

        if !response.status().is_success() {
            let error: VoyageError = response
                .json()
                .await
                .map_err(|e| EmbeddingError::network(e.to_string()))?;
            return Err(EmbeddingError::api(status, error.detail));
        }

        let result: VoyageResponse = response
            .json()
            .await
            .map_err(|e| EmbeddingError::network(e.to_string()))?;

        debug!(
            "Voyage embedding response: {} embeddings",
            result.data.len()
        );

        Ok(result.data.into_iter().map(|e| e.embedding).collect())
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn model_id(&self) -> &str {
        &self.model
    }

    fn max_tokens(&self) -> usize {
        16000 // Voyage has high token limits
    }
}

// ============================================================================
// Provider Factory
// ============================================================================

/// Create an embedding provider from configuration
pub fn create_provider(
    provider_type: &ProviderType,
) -> EmbeddingResult<Box<dyn EmbeddingProvider>> {
    match provider_type {
        ProviderType::Mock { dimensions } => Ok(Box::new(MockProvider::new(*dimensions))),
        ProviderType::OpenAI {
            api_key,
            model,
            dimensions,
        } => Ok(Box::new(OpenAIProvider::new(
            api_key.clone(),
            model.clone(),
            *dimensions,
        )?)),
        ProviderType::Cohere { api_key, model } => Ok(Box::new(CohereProvider::new(
            api_key.clone(),
            model.clone(),
        )?)),
        ProviderType::Voyage { api_key, model } => Ok(Box::new(VoyageProvider::new(
            api_key.clone(),
            model.clone(),
        )?)),
        ProviderType::Local { model_path: _ } => {
            warn!("Local embedding not yet implemented, using mock");
            // TODO: Implement candle-based local embedding
            Ok(Box::new(MockProvider::new(768)))
        }
    }
}

/// Parse a unified model specification like "openai/text-embedding-3-small"
/// Returns (provider_name, model_name)
pub fn parse_model_spec(spec: &str) -> EmbeddingResult<(&str, &str)> {
    let parts: Vec<&str> = spec.splitn(2, '/').collect();
    if parts.len() != 2 {
        return Err(EmbeddingError::config(format!(
            "Invalid model spec '{}'. Expected format: 'provider/model' (e.g., 'openai/text-embedding-3-small')",
            spec
        )));
    }
    Ok((parts[0], parts[1]))
}

/// Create a provider from unified model specification
pub fn create_provider_from_spec(
    model_spec: &str,
    api_key: &str,
) -> EmbeddingResult<Box<dyn EmbeddingProvider>> {
    let (provider, model) = parse_model_spec(model_spec)?;

    let provider_type = match provider.to_lowercase().as_str() {
        "openai" => ProviderType::OpenAI {
            api_key: api_key.to_string(),
            model: model.to_string(),
            dimensions: None,
        },
        "cohere" => ProviderType::Cohere {
            api_key: api_key.to_string(),
            model: model.to_string(),
        },
        "voyage" | "voyageai" => ProviderType::Voyage {
            api_key: api_key.to_string(),
            model: model.to_string(),
        },
        "mock" => ProviderType::Mock {
            dimensions: model.parse().unwrap_or(768),
        },
        _ => {
            return Err(EmbeddingError::config(format!(
                "Unknown provider '{}'. Supported: openai, cohere, voyage, mock",
                provider
            )));
        }
    };

    create_provider(&provider_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mock_provider() {
        let provider = MockProvider::new(768);

        // Test single embedding
        let embedding = provider.embed("Hello, world!").await.unwrap();
        assert_eq!(embedding.len(), 768);

        // Verify normalization (unit length)
        let norm: f32 = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.0001);

        // Test determinism (same input = same output)
        let embedding2 = provider.embed("Hello, world!").await.unwrap();
        assert_eq!(embedding, embedding2);

        // Different input = different output
        let embedding3 = provider.embed("Different text").await.unwrap();
        assert_ne!(embedding, embedding3);
    }

    #[tokio::test]
    async fn test_mock_provider_batch() {
        let provider = MockProvider::new(384);

        let texts = vec!["First", "Second", "Third"];
        let embeddings = provider.embed_batch(&texts).await.unwrap();

        assert_eq!(embeddings.len(), 3);
        for emb in &embeddings {
            assert_eq!(emb.len(), 384);
        }

        // All different
        assert_ne!(embeddings[0], embeddings[1]);
        assert_ne!(embeddings[1], embeddings[2]);
    }

    #[tokio::test]
    async fn test_empty_input_error() {
        let provider = MockProvider::new(768);

        let result = provider.embed("").await;
        assert!(result.is_err());
    }

    #[test]
    fn test_debug_output_redacts_api_keys() {
        let providers = [
            ProviderType::OpenAI {
                api_key: "sk-super-secret".into(),
                model: "text-embedding-3-small".into(),
                dimensions: None,
            },
            ProviderType::Cohere {
                api_key: "sk-super-secret".into(),
                model: "embed-english-v3.0".into(),
            },
            ProviderType::Voyage {
                api_key: "sk-super-secret".into(),
                model: "voyage-3".into(),
            },
        ];
        for provider in providers {
            let out = format!("{:?}", provider);
            assert!(!out.contains("sk-super-secret"), "{}", out);
            assert!(out.contains("redacted"), "{}", out);
        }
    }

    #[test]
    fn test_parse_model_spec() {
        // Valid specs
        let (provider, model) = parse_model_spec("openai/text-embedding-3-small").unwrap();
        assert_eq!(provider, "openai");
        assert_eq!(model, "text-embedding-3-small");

        let (provider, model) = parse_model_spec("cohere/embed-english-v3.0").unwrap();
        assert_eq!(provider, "cohere");
        assert_eq!(model, "embed-english-v3.0");

        let (provider, model) = parse_model_spec("voyage/voyage-3").unwrap();
        assert_eq!(provider, "voyage");
        assert_eq!(model, "voyage-3");

        let (provider, model) = parse_model_spec("mock/768").unwrap();
        assert_eq!(provider, "mock");
        assert_eq!(model, "768");

        // Invalid specs
        assert!(parse_model_spec("invalid").is_err());
        assert!(parse_model_spec("").is_err());
    }

    #[test]
    fn test_create_provider_from_spec_mock() {
        // Mock provider should work without API key
        let provider = create_provider_from_spec("mock/512", "").unwrap();
        assert_eq!(provider.dimensions(), 512);
        assert_eq!(provider.model_id(), "mock-embedding-v1");
    }

    #[test]
    fn test_create_provider_from_spec_openai() {
        let provider =
            create_provider_from_spec("openai/text-embedding-3-small", "sk-test").unwrap();
        assert_eq!(provider.model_id(), "text-embedding-3-small");
        assert_eq!(provider.dimensions(), 1536);
    }

    #[test]
    fn test_create_provider_from_spec_cohere() {
        let provider = create_provider_from_spec("cohere/embed-english-v3.0", "co-test").unwrap();
        assert_eq!(provider.model_id(), "embed-english-v3.0");
        assert_eq!(provider.dimensions(), 1024);
    }

    #[test]
    fn test_create_provider_from_spec_voyage() {
        let provider = create_provider_from_spec("voyage/voyage-3", "pa-test").unwrap();
        assert_eq!(provider.model_id(), "voyage-3");
        assert_eq!(provider.dimensions(), 1024);
    }

    #[test]
    fn test_create_provider_from_spec_unknown() {
        let result = create_provider_from_spec("unknown/model", "key");
        assert!(result.is_err());
    }

    #[test]
    fn test_cohere_provider_dimensions() {
        let provider = CohereProvider::new("test-key".into(), "embed-english-v3.0".into()).unwrap();
        assert_eq!(provider.dimensions(), 1024);

        let provider =
            CohereProvider::new("test-key".into(), "embed-english-light-v3.0".into()).unwrap();
        assert_eq!(provider.dimensions(), 384);
    }

    #[test]
    fn test_voyage_provider_dimensions() {
        let provider = VoyageProvider::new("test-key".into(), "voyage-3".into()).unwrap();
        assert_eq!(provider.dimensions(), 1024);

        let provider = VoyageProvider::new("test-key".into(), "voyage-3-lite".into()).unwrap();
        assert_eq!(provider.dimensions(), 512);

        let provider = VoyageProvider::new("test-key".into(), "voyage-code-3".into()).unwrap();
        assert_eq!(provider.dimensions(), 1024);
    }

    #[test]
    fn test_provider_empty_api_key_error() {
        assert!(OpenAIProvider::new("".into(), "model".into(), None).is_err());
        assert!(CohereProvider::new("".into(), "model".into()).is_err());
        assert!(VoyageProvider::new("".into(), "model".into()).is_err());
    }
}
