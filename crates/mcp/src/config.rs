//! Configuration for AIDB MCP server
//!
//! Loads configuration from `~/.aidb/config.toml` with support for
//! environment variable interpolation in values.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;

/// Main AIDB configuration
#[derive(Debug, Deserialize, Default)]
pub struct AidbConfig {
    /// Embedding configuration
    #[serde(default)]
    pub embedding: EmbeddingSection,
    /// Agent trust/scope configuration
    #[serde(default)]
    pub agents: AgentsSection,
}

/// Individual agent configuration
#[derive(Debug, Clone, Deserialize, Default)]
pub struct AgentConfig {
    /// Trust level (0 = anonymous, 1 = limited, 2 = trusted). Agents with trust 2 or more are
    /// trusted: only they may write the global scope, and they reach every scope.
    #[serde(default)]
    pub trust: u32,
    /// Scopes this agent can access
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// Agents section - maps agent IDs to their configuration
#[derive(Debug, Deserialize, Default)]
pub struct AgentsSection {
    /// Map of agent_id -> AgentConfig
    #[serde(flatten)]
    pub agents: HashMap<String, AgentConfig>,
}

impl AgentsSection {
    /// Get agent config by ID, with fallback chain: agent_id -> agent_type -> "default"
    pub fn get_agent(&self, agent_id: &str, agent_type: &str) -> AgentConfig {
        // Try exact agent_id match first
        if let Some(cfg) = self.agents.get(agent_id) {
            return cfg.clone();
        }
        // Try agent_type as fallback
        if let Some(cfg) = self.agents.get(agent_type) {
            return cfg.clone();
        }
        // Try "default" as final fallback
        if let Some(cfg) = self.agents.get("default") {
            return cfg.clone();
        }
        // Return anonymous defaults if nothing configured
        AgentConfig::default()
    }
}

/// Embedding provider configuration
#[derive(Debug, Deserialize)]
pub struct EmbeddingSection {
    /// Provider specification in format "provider/model"
    /// Examples: "openai/text-embedding-3-small", "cohere/embed-english-v3.0", "mock/768".
    /// Empty (the default) or "none": no embeddings, keyword search only. An invalid
    /// provider is an error at startup, not a silent switch to mock embeddings.
    #[serde(default = "default_provider")]
    pub provider: String,

    /// API key for the embedding provider
    /// Supports environment variable interpolation: "${OPENAI_API_KEY}"
    #[serde(default)]
    pub api_key: String,

    /// Enable embedding cache
    #[serde(default = "default_cache_enabled")]
    pub cache_enabled: bool,

    /// Maximum cache entries
    #[serde(default = "default_cache_max_entries")]
    pub cache_max_entries: usize,

    /// Maximum batch size for embedding requests
    #[serde(default = "default_max_batch_size")]
    pub max_batch_size: usize,
}

impl Default for EmbeddingSection {
    fn default() -> Self {
        Self {
            provider: default_provider(),
            api_key: String::new(),
            cache_enabled: default_cache_enabled(),
            cache_max_entries: default_cache_max_entries(),
            max_batch_size: default_max_batch_size(),
        }
    }
}

/// No provider by default: search_nodes uses keyword search until one is configured
fn default_provider() -> String {
    String::new()
}

fn default_cache_enabled() -> bool {
    true
}

fn default_cache_max_entries() -> usize {
    10_000
}

fn default_max_batch_size() -> usize {
    100
}

/// Load configuration from `~/.aidb/config.toml`
///
/// Returns default configuration if the file doesn't exist.
/// Interpolates environment variables in the format `${VAR_NAME}`.
pub fn load_config() -> AidbConfig {
    let config_path = config_path();

    if !config_path.exists() {
        tracing::info!("No config file at {:?}, using defaults", config_path);
        return AidbConfig::default();
    }

    let content = match std::fs::read_to_string(&config_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Failed to read config file {:?}: {}", config_path, e);
            return AidbConfig::default();
        }
    };

    let mut config: AidbConfig = match toml::from_str(&content) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Failed to parse config file {:?}: {}", config_path, e);
            return AidbConfig::default();
        }
    };

    // Interpolate environment variables in api_key
    config.embedding.api_key = interpolate_env(&config.embedding.api_key);

    tracing::info!(
        "Loaded config: provider={}, cache={}",
        config.embedding.provider,
        config.embedding.cache_enabled
    );

    config
}

/// Load configuration from a specific path (for testing)
pub fn load_config_from_path(path: &std::path::Path) -> AidbConfig {
    if !path.exists() {
        return AidbConfig::default();
    }

    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return AidbConfig::default(),
    };

    let mut config: AidbConfig = match toml::from_str(&content) {
        Ok(c) => c,
        Err(_) => return AidbConfig::default(),
    };

    config.embedding.api_key = interpolate_env(&config.embedding.api_key);
    config
}

/// Get the default config file path
pub fn config_path() -> PathBuf {
    dirs::home_dir()
        .expect("No home directory found")
        .join(".aidb")
        .join("config.toml")
}

/// Replace `${VAR_NAME}` patterns with environment variable values
///
/// If the environment variable is not set, replaces with empty string.
pub fn interpolate_env(s: &str) -> String {
    let re = regex::Regex::new(r"\$\{([^}]+)\}").unwrap();
    re.replace_all(s, |caps: &regex::Captures| {
        std::env::var(&caps[1]).unwrap_or_default()
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_default_config() {
        let config = AidbConfig::default();
        assert_eq!(config.embedding.provider, "");
        assert!(config.embedding.cache_enabled);
        assert_eq!(config.embedding.cache_max_entries, 10_000);
        assert_eq!(config.embedding.max_batch_size, 100);
    }

    #[test]
    fn test_load_config_from_toml() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
[embedding]
provider = "openai/text-embedding-3-small"
api_key = "sk-test-key"
cache_enabled = false
cache_max_entries = 5000
max_batch_size = 50
"#
        )
        .unwrap();

        let config = load_config_from_path(file.path());
        assert_eq!(config.embedding.provider, "openai/text-embedding-3-small");
        assert_eq!(config.embedding.api_key, "sk-test-key");
        assert!(!config.embedding.cache_enabled);
        assert_eq!(config.embedding.cache_max_entries, 5000);
        assert_eq!(config.embedding.max_batch_size, 50);
    }

    #[test]
    fn test_load_config_partial() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
[embedding]
provider = "cohere/embed-english-v3.0"
"#
        )
        .unwrap();

        let config = load_config_from_path(file.path());
        assert_eq!(config.embedding.provider, "cohere/embed-english-v3.0");
        // Defaults for unspecified fields
        assert!(config.embedding.cache_enabled);
        assert_eq!(config.embedding.cache_max_entries, 10_000);
    }

    #[test]
    fn test_interpolate_env_single_var() {
        std::env::set_var("TEST_API_KEY_123", "secret-value");
        let result = interpolate_env("${TEST_API_KEY_123}");
        assert_eq!(result, "secret-value");
        std::env::remove_var("TEST_API_KEY_123");
    }

    #[test]
    fn test_interpolate_env_multiple_vars() {
        std::env::set_var("TEST_VAR_A", "hello");
        std::env::set_var("TEST_VAR_B", "world");
        let result = interpolate_env("${TEST_VAR_A}-${TEST_VAR_B}");
        assert_eq!(result, "hello-world");
        std::env::remove_var("TEST_VAR_A");
        std::env::remove_var("TEST_VAR_B");
    }

    #[test]
    fn test_interpolate_env_missing_var() {
        let result = interpolate_env("${NONEXISTENT_VAR_XYZ}");
        assert_eq!(result, "");
    }

    #[test]
    fn test_interpolate_env_no_vars() {
        let result = interpolate_env("plain-string");
        assert_eq!(result, "plain-string");
    }

    #[test]
    fn test_load_config_with_env_interpolation() {
        std::env::set_var("TEST_EMBEDDING_KEY", "interpolated-key");

        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
[embedding]
provider = "voyage/voyage-3"
api_key = "${{TEST_EMBEDDING_KEY}}"
"#
        )
        .unwrap();

        let config = load_config_from_path(file.path());
        assert_eq!(config.embedding.provider, "voyage/voyage-3");
        assert_eq!(config.embedding.api_key, "interpolated-key");

        std::env::remove_var("TEST_EMBEDDING_KEY");
    }

    #[test]
    fn test_load_missing_file() {
        let config = load_config_from_path(std::path::Path::new("/nonexistent/path/config.toml"));
        assert_eq!(config.embedding.provider, "");
    }

    #[test]
    fn test_agents_section_parsing() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
[embedding]
provider = "mock/768"

[agents.admin-agent]
trust = 2
scopes = ["global"]

[agents.assistant-agent]
trust = 1
scopes = ["global", "assistant_notes"]

[agents.default]
trust = 0
scopes = []
"#
        )
        .unwrap();

        let config = load_config_from_path(file.path());

        // Test admin agent
        let admin = config.agents.get_agent("admin-agent", "admin");
        assert_eq!(admin.trust, 2);
        assert_eq!(admin.scopes, vec!["global"]);

        // Test assistant agent
        let assistant = config.agents.get_agent("assistant-agent", "assistant");
        assert_eq!(assistant.trust, 1);
        assert_eq!(assistant.scopes, vec!["global", "assistant_notes"]);

        // Test fallback to default
        let unknown = config.agents.get_agent("unknown-agent", "unknown");
        assert_eq!(unknown.trust, 0);
        assert!(unknown.scopes.is_empty());
    }

    #[test]
    fn test_agents_fallback_to_type() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
[agents.admin]
trust = 2
scopes = ["global"]

[agents.assistant]
trust = 1
scopes = ["global", "assistant_notes"]
"#
        )
        .unwrap();

        let config = load_config_from_path(file.path());

        // Should fall back to "admin" type when specific ID not found
        let agent = config.agents.get_agent("some-admin-instance-123", "admin");
        assert_eq!(agent.trust, 2);
        assert_eq!(agent.scopes, vec!["global"]);

        // Should fall back to "assistant" type
        let assistant = config
            .agents
            .get_agent("some-assistant-instance-456", "assistant");
        assert_eq!(assistant.trust, 1);
    }

    #[test]
    fn test_agents_default_when_unconfigured() {
        let config = AidbConfig::default();

        // With no agents configured, should return default (anonymous)
        let agent = config.agents.get_agent("any-agent", "any-type");
        assert_eq!(agent.trust, 0);
        assert!(agent.scopes.is_empty());
    }
}
