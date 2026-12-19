//! AIDB MCP server: an assistant's knowledge graph, stored in AIDB
//!
//! It offers the nine tools of the MCP reference memory server under the same names
//! (`create_entities`, `search_nodes`, `read_graph` and so on), plus `get_stats` and
//! `audit_graph`, and checks every call against the agent's trust level and scopes.

pub mod auditor;
pub mod config;
pub mod convert;
pub mod error;
pub mod graph_manager;
pub mod migration;
pub mod name_index;
pub mod relation_store;
pub mod repair;
pub mod server;
pub mod tools;
pub mod types;

pub use auditor::{Auditor, OrphanRelation};
pub use config::{config_path, load_config, load_config_from_path, AidbConfig};
pub use convert::*;
pub use error::{McpError, McpResult};
pub use graph_manager::KnowledgeGraphManager;
pub use name_index::NameIndex;
pub use relation_store::{PersistentRelationStore, RelationStore, StoredRelation};
pub use repair::{repair_mcp_store, McpRepairReport};
pub use types::*;

/// Old default data directories of aidb-mcp (the platform data directory's `aidb-mcp` folder),
/// kept while the new default `~/.aidb/mcp` does not exist
pub fn legacy_data_dirs() -> Vec<std::path::PathBuf> {
    dirs::data_dir()
        .map(|dir| dir.join("aidb-mcp"))
        .into_iter()
        .collect()
}
