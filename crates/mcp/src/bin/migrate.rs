//! Import a knowledge graph from a JSONL file into the MCP server's store
//!
//! The file holds one JSON object per line, as the MCP reference memory server
//! (`@modelcontextprotocol/server-memory`) writes in its `memory.jsonl`:
//!
//! ```text
//! {"type":"entity","name":"Project_X","entityType":"Project","observations":["Uses Rust"]}
//! {"type":"relation","from":"Project_X","to":"Alice","relationType":"owned_by"}
//! ```
//!
//! Entities may also carry `access`, `created_at`, `last_accessed` and `decay_score`. Those
//! without `access` are imported for trusted agents only (`trust_required` 2).
//!
//! Usage: migrate <jsonl_path> [data_dir] [--apply] [--merge] [--include-ephemeral]
//!                [--allow-parse-errors] [--report FILE]
//!
//! Without --apply it only validates: it reports new entities, entities already stored,
//! conflicts, names repeated in the input, ephemeral entities and dangling relations, and
//! writes nothing. --report writes the report as JSON.
//!
//! data_dir defaults to $AIDB_DATA_DIR, else ~/.aidb/mcp (the MCP server's store).

use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::Arc;

use aidb_mcp::migration::{apply_migration, plan_migration, MigrationReport};
use aidb_mcp::{
    AccessControl, AgentContext, GraphEntity, GraphRelation, KnowledgeGraphManager, TRUSTED_LEVEL,
};

/// Print a validation report
fn print_report(report: &MigrationReport) {
    println!();
    println!("=== Validation Report ===");
    println!(
        "Parsed: {} entities, {} relations, {} unreadable lines",
        report.parsed_entities,
        report.parsed_relations,
        report.parse_errors.len()
    );
    println!("New entities:            {}", report.new_entities);
    println!(
        "Already stored, same:    {}",
        report.identical_entities.len()
    );
    println!("Conflicts:               {}", report.conflicts.len());
    for conflict in report.conflicts.iter().take(20) {
        println!(
            "  {}: stored as {}, incoming {}; {} new and {} missing observations",
            conflict.name,
            conflict.existing_type,
            conflict.incoming_type,
            conflict.new_observations,
            conflict.missing_observations
        );
    }
    println!(
        "Repeated in the input:   {}",
        report.duplicates_in_input.len()
    );
    println!(
        "Ephemeral (skipped):     {}",
        report.ephemeral_entities.len()
    );
    println!(
        "Over the limits (skipped): {}",
        report.invalid_entities.len()
    );
    for invalid in report.invalid_entities.iter().take(20) {
        println!("  {:?}: {}", invalid.name, invalid.reason);
    }
    println!("New relations:           {}", report.new_relations);
    println!("Already stored relations: {}", report.existing_relations);
    println!(
        "Dangling relations:      {}",
        report.dangling_relations.len()
    );
    for dangling in report.dangling_relations.iter().take(20) {
        println!(
            "  {} -{}-> {} (missing {})",
            dangling.from,
            dangling.relation_type,
            dangling.to,
            match (dangling.missing_from, dangling.missing_to) {
                (true, true) => "both ends",
                (true, false) => "source",
                _ => "target",
            }
        );
    }
}
use serde::Deserialize;

/// JSONL record wrapper (has "type" field to distinguish entities from relations)
#[derive(Debug, Deserialize)]
struct JsonlRecord {
    #[serde(rename = "type")]
    record_type: String,

    // Entity fields
    name: Option<String>,
    #[serde(rename = "entityType")]
    entity_type: Option<String>,
    observations: Option<Vec<String>>,
    access: Option<AccessControl>,
    created_at: Option<i64>,
    last_accessed: Option<i64>,
    decay_score: Option<f32>,

    // Relation fields
    from: Option<String>,
    to: Option<String>,
    #[serde(rename = "relationType")]
    relation_type: Option<String>,
}

impl JsonlRecord {
    fn into_entity(self) -> Option<GraphEntity> {
        if self.record_type != "entity" {
            return None;
        }

        Some(GraphEntity {
            name: self.name?,
            entity_type: self.entity_type?,
            observations: self.observations.unwrap_or_default(),
            access: self.access,
            created_at: self.created_at,
            last_accessed: self.last_accessed,
            decay_score: self.decay_score,
            created_by: None,            // Will be set during create_entities
            scope: "global".to_string(), // Will be auto-determined based on entity type
        })
    }

    fn into_relation(self) -> Option<GraphRelation> {
        if self.record_type != "relation" {
            return None;
        }

        Some(GraphRelation {
            from: self.from?,
            to: self.to?,
            relation_type: self.relation_type?,
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize tracing
    tracing_subscriber::fmt().with_env_filter("info").init();

    // Parse arguments
    // Positional arguments: <jsonl_path> [data_dir]; flags anywhere
    let all_args: Vec<String> = env::args().collect();
    let flag = |name: &str| all_args.iter().any(|a| a == name);
    let apply = flag("--apply");
    let merge = flag("--merge");
    let include_ephemeral = flag("--include-ephemeral");
    let allow_parse_errors = flag("--allow-parse-errors");
    let report_path = all_args
        .iter()
        .position(|a| a == "--report")
        .and_then(|i| all_args.get(i + 1))
        .map(PathBuf::from);
    let args: Vec<String> = all_args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && (*i == 0 || all_args[i - 1] != "--report"))
        .map(|(_, a)| a.clone())
        .collect();

    let Some(jsonl_path) = args.get(1).map(PathBuf::from) else {
        eprintln!("Usage: migrate <memory.jsonl> [data_dir] [--apply] [--merge]");
        eprintln!("               [--include-ephemeral] [--allow-parse-errors] [--report FILE]");
        std::process::exit(2);
    };

    // The target argument, else AIDB_DATA_DIR, else ~/.aidb/mcp (where aidb-mcp reads); the
    // old default ~/.aidb/data is kept while ~/.aidb/mcp does not exist
    let legacy: Vec<PathBuf> = dirs::home_dir()
        .map(|home| home.join(".aidb/data"))
        .into_iter()
        .collect();
    let resolved = aidb_storage::resolve_data_dir_from_env(
        args.get(2).map(PathBuf::from),
        aidb_storage::default_mcp_data_dir(),
        &legacy,
    );
    if let Some(notice) = &resolved.notice {
        eprintln!("NOTICE: {}", notice);
    }
    let data_dir = resolved.path;

    println!("=== Knowledge Graph Import ===");
    println!("Source: {:?}", jsonl_path);
    println!("Target: {:?}", data_dir);
    println!();

    // Verify source exists
    if !jsonl_path.exists() {
        eprintln!("ERROR: Source file does not exist: {:?}", jsonl_path);
        std::process::exit(1);
    }

    // Create data directory if needed
    if !data_dir.exists() {
        std::fs::create_dir_all(&data_dir)?;
        println!("Created data directory: {:?}", data_dir);
    }

    // Parse JSONL file
    println!("Parsing JSONL file...");
    let file = File::open(&jsonl_path)?;
    let reader = BufReader::new(file);

    let mut entities: Vec<GraphEntity> = Vec::new();
    let mut relations: Vec<GraphRelation> = Vec::new();
    let mut parse_errors = 0;
    let mut parse_error_lines: Vec<String> = Vec::new();

    for (line_num, line_result) in reader.lines().enumerate() {
        let line = match line_result {
            Ok(l) => l,
            Err(e) => {
                eprintln!("Line {}: Read error: {}", line_num + 1, e);
                parse_errors += 1;
                continue;
            }
        };

        if line.trim().is_empty() {
            continue;
        }

        let record: JsonlRecord = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Line {}: Parse error: {}", line_num + 1, e);
                parse_error_lines.push(format!("Line {}: {}", line_num + 1, e));
                eprintln!("  Content: {}...", &line[..line.len().min(100)]);
                parse_errors += 1;
                continue;
            }
        };

        match record.record_type.as_str() {
            "entity" => {
                if let Some(entity) = record.into_entity() {
                    entities.push(entity);
                }
            }
            "relation" => {
                if let Some(relation) = record.into_relation() {
                    relations.push(relation);
                }
            }
            other => {
                eprintln!("Line {}: Unknown record type: {}", line_num + 1, other);
            }
        }
    }

    println!(
        "Parsed {} entities, {} relations ({} errors)",
        entities.len(),
        relations.len(),
        parse_errors
    );
    println!();

    if parse_errors > 0 && apply && !allow_parse_errors {
        eprintln!(
            "ERROR: {} lines could not be parsed. Fix them, or rerun with --allow-parse-errors \
             to import the rest.",
            parse_errors
        );
        std::process::exit(1);
    }

    // Apply default access control to entities without it
    println!("Restricting entities without access rules to trusted agents...");
    let mut access_applied = 0;
    for entity in &mut entities {
        if entity.access.is_none() {
            entity.access = Some(AccessControl {
                trust_required: Some(TRUSTED_LEVEL),
                project: Some("global".to_string()),
                roles_denied: None,
            });
            access_applied += 1;
        }
    }
    println!("Applied access control to {} entities", access_applied);
    println!();

    // Initialize AIDB
    println!("Opening AIDB at {:?}...", data_dir);
    let manager = Arc::new(KnowledgeGraphManager::new(&data_dir).await?);
    let ctx = AgentContext {
        agent_id: "migrate".to_string(),
        ..AgentContext::admin()
    };

    // Validate against what the store holds
    let (mut report, plan) =
        plan_migration(&manager, entities, relations, include_ephemeral).await?;
    report.parse_errors = parse_error_lines;
    print_report(&report);

    if apply {
        apply_migration(&manager, plan, merge, &ctx, &mut report).await?;
        println!();
        println!("=== Applied ===");
        println!("Imported entities:  {}", report.imported_entities);
        println!("Imported relations: {}", report.imported_relations);
        if merge {
            println!("Merged entities:    {}", report.merged_entities);
        }
    } else {
        println!();
        println!("Validation only: nothing was written. Rerun with --apply to import the new");
        println!("entities and relations (add --merge to add new observations to entities that");
        println!("exist with the same type, --include-ephemeral to import Session, Thought and");
        println!("Cache entities).");
    }

    if let Some(path) = report_path {
        std::fs::write(&path, serde_json::to_string_pretty(&report)?)?;
        println!("Report written to {:?}", path);
    }

    Ok(())
}
