//! AIDB MCP Server Binary
//!
//! Serves a knowledge graph stored in AIDB.
//! Speaks MCP over stdio, offering tools (no resources or prompts).

use std::env;
use std::io::{self, BufRead, Write};
use std::sync::Arc;

use serde_json::Value;

use aidb_mcp::{AgentContext, KnowledgeGraphManager};

/// Write one JSON-RPC message to stdout; false once the client is gone (stdout closed)
fn send(message: &Value) -> bool {
    let line = match serde_json::to_string(message) {
        Ok(line) => line,
        Err(e) => {
            eprintln!("Failed to encode a response: {}", e);
            return true;
        }
    };
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{}", line)
        .and_then(|_| stdout.flush())
        .is_ok()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize tracing to stderr (stdout is for MCP protocol)
    tracing_subscriber::fmt().with_writer(io::stderr).init();

    // AIDB_DATA_DIR, else ~/.aidb/mcp; the old default (the platform data directory's
    // aidb-mcp folder) is kept while ~/.aidb/mcp does not exist
    let resolved = aidb_storage::resolve_data_dir_from_env(
        None,
        aidb_storage::default_mcp_data_dir(),
        &aidb_mcp::legacy_data_dirs(),
    );
    if let Some(notice) = &resolved.notice {
        eprintln!("NOTICE: {}", notice);
    }
    let data_dir = resolved.path;

    // Load config file for agent trust/scope enforcement
    let app_config = aidb_mcp::config::load_config();

    // Agent identification from env (identity only, not trust!)
    // AGENT_TYPE: a role such as admin or assistant (used for config lookup fallback)
    // AGENT_ID: unique instance identifier (defaults to type + process id)
    let agent_type = env::var("AGENT_TYPE").unwrap_or_else(|_| "anonymous".to_string());
    let agent_id =
        env::var("AGENT_ID").unwrap_or_else(|_| format!("{}-{}", agent_type, std::process::id()));

    // Look up agent in config file (enforced trust, not honor-based)
    // Fallback chain: agent_id -> agent_type -> "default" -> anonymous
    let agent_config = app_config.agents.get_agent(&agent_id, &agent_type);
    let agent_trust = agent_config.trust;
    let agent_scopes = agent_config.scopes;

    eprintln!("AIDB MCP Server starting...");
    eprintln!("  Data directory: {:?}", data_dir);
    eprintln!(
        "  Agent: {} (type={}, trust={}, scopes={:?})",
        agent_id, agent_type, agent_trust, agent_scopes
    );

    // Initialize manager
    let manager = Arc::new(KnowledgeGraphManager::new(&data_dir).await?);

    // Hourly: refresh decay scores and tiers, and purge expired entities
    aidb_memory::spawn_cleanup(
        manager.shared_memory(),
        std::time::Duration::from_secs(3600),
    );

    eprintln!("AIDB MCP Server ready.");

    // MCP protocol loop
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let input = match line {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Error reading input: {}", e);
                continue;
            }
        };

        if input.trim().is_empty() {
            continue;
        }

        // Parse JSON-RPC request
        let request: Value = match serde_json::from_str(&input) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Invalid JSON: {}", e);
                if !send(&aidb_mcp::server::parse_error(&e.to_string())) {
                    break;
                }
                continue;
            }
        };

        // Agent context from config (enforced, not honor-based)
        let ctx = AgentContext {
            agent_id: agent_id.clone(),
            role: agent_type.clone(),
            project: "global".to_string(),
            trust_level: agent_trust,
            scopes: agent_scopes.clone(),
        };

        if let Some(response) = aidb_mcp::server::handle_message(&manager, &ctx, &request).await {
            if !send(&response) {
                // The client closed its end: stop instead of failing on every write
                break;
            }
        }
    }

    Ok(())
}
