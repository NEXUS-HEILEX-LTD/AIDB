//! Application state for the API

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use aidb_memory::{AgentStore, AuditStore, MemoryLayer, PolicyStore, ScopeStore};
use aidb_query::{QueryExecutor, TextEmbedder};

/// Metrics collected by the API
#[derive(Debug, Clone)]
pub struct ApiMetrics {
    /// Number of memory objects stored, excluding deleted ones
    pub memory_objects: u64,
    /// Total queries run through the query endpoint
    pub queries_total: u64,
    /// Total HTTP requests received
    pub requests_total: u64,
    /// Server uptime in seconds
    pub uptime_seconds: f64,
}

/// Application state shared across handlers
#[derive(Clone)]
pub struct AppState {
    /// Memory layer for storage operations
    pub memory: Arc<MemoryLayer>,
    /// Query executor for query operations
    pub query_executor: Arc<QueryExecutor>,
    /// Agent store for persistent agent management
    pub agent_store: Arc<AgentStore>,
    /// Policy store for persistent policy management
    pub policy_store: Arc<PolicyStore>,
    /// Scope store for persistent scope management
    pub scope_store: Arc<ScopeStore>,
    /// Audit store for persistent audit logging
    pub audit_store: Arc<AuditStore>,
    /// Embeds memory text and search queries, when an embedding provider is configured
    pub embedder: Option<Arc<dyn TextEmbedder>>,
    /// Server start time for uptime calculation
    start_time: Instant,
    /// Total queries counter
    queries_total: Arc<AtomicU64>,
    /// Total requests counter
    requests_total: Arc<AtomicU64>,
}

impl AppState {
    /// Create a new application state
    pub fn new(memory: Arc<MemoryLayer>) -> Self {
        let query_executor = Arc::new(QueryExecutor::new(memory.clone()));
        // Share the KvStore from MemoryStore for AgentStore, PolicyStore, and ScopeStore
        let kv = Arc::clone(memory.store().kv());
        let agent_store = Arc::new(AgentStore::new(Arc::clone(&kv)));
        let policy_store = Arc::new(PolicyStore::new(Arc::clone(&kv)));
        let scope_store = Arc::new(ScopeStore::new(Arc::clone(&kv)));
        let audit_store = Arc::new(AuditStore::new(kv));
        // Initialize default scopes
        let _ = scope_store.init_defaults();
        // Index the tokens of agents stored before the token index existed, so they can
        // still sign in
        if let Err(e) = agent_store.rebuild_token_index() {
            tracing::warn!("Failed to rebuild the agent token index: {}", e);
        }
        Self {
            memory,
            query_executor,
            agent_store,
            policy_store,
            scope_store,
            audit_store,
            embedder: None,
            start_time: Instant::now(),
            queries_total: Arc::new(AtomicU64::new(0)),
            requests_total: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Create the application state with an embedder: new and changed text memories are
    /// embedded, and vector search, recall and SIMILAR_TO become available. The memory
    /// store's vector dimensions must match the embedder's.
    pub fn with_embedder(memory: Arc<MemoryLayer>, embedder: Arc<dyn TextEmbedder>) -> Self {
        let mut state = Self::new(Arc::clone(&memory));
        state.query_executor =
            Arc::new(QueryExecutor::with_embedder(memory, Arc::clone(&embedder)));
        state.embedder = Some(embedder);
        state
    }

    /// Increment the query counter (called by the query endpoint)
    pub fn inc_queries(&self) {
        self.queries_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the request counter (called by the router's middleware for every request)
    pub fn inc_requests(&self) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Get current metrics
    pub fn get_metrics(&self) -> ApiMetrics {
        let store_stats = self.memory.store().stats();
        ApiMetrics {
            memory_objects: store_stats.total as u64,
            queries_total: self.queries_total.load(Ordering::Relaxed),
            requests_total: self.requests_total.load(Ordering::Relaxed),
            uptime_seconds: self.start_time.elapsed().as_secs_f64(),
        }
    }
}
