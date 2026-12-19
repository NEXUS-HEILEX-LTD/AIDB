//! The MCP protocol: JSON-RPC 2.0 messages over stdio
//!
//! [`handle_message`] answers one message. Requests (with an `id`) get exactly one response;
//! notifications (without an `id`) never get one. A tool that fails answers a normal result
//! with `isError: true`, so the model sees the reason; protocol problems (unknown methods or
//! tools) are JSON-RPC errors.

use std::sync::Arc;

use serde::Serialize;
use serde_json::{json, Value};

use crate::auditor::Auditor;
use crate::error::{McpError, McpResult};
use crate::graph_manager::KnowledgeGraphManager;
use crate::tools::{
    handle_add_observations, handle_create_entities, handle_create_relations,
    handle_delete_entities, handle_delete_observations, handle_delete_relations, handle_get_stats,
    handle_open_nodes, handle_read_graph, handle_search_nodes, AddObservationsInput,
    CreateEntitiesInput, CreateRelationsInput, DeleteEntitiesInput, DeleteObservationsInput,
    DeleteRelationsInput, OpenNodesInput, SearchNodesInput,
};
use crate::types::AgentContext;

/// The MCP protocol version this server speaks
pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// MCP Tool definition
#[derive(Debug, Clone, Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// The tools this server offers, as `tools/list` returns them
pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "create_entities".to_string(),
            description: "Create entities (RBAC enforced)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entities": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "entityType": { "type": "string" },
                                "observations": { "type": "array", "items": { "type": "string" } },
                                "access": {
                                    "type": "object",
                                    "properties": {
                                        "project": { "type": "string" },
                                        "roles_denied": { "type": "array", "items": { "type": "string" } },
                                        "trust_required": { "type": "number" }
                                    }
                                }
                            },
                            "required": ["name", "entityType", "observations"]
                        }
                    }
                },
                "required": ["entities"]
            }),
        },
        ToolDefinition {
            name: "create_relations".to_string(),
            description: "Create relations (RBAC enforced)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "relations": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "from": { "type": "string" },
                                "to": { "type": "string" },
                                "relationType": { "type": "string" }
                            },
                            "required": ["from", "to", "relationType"]
                        }
                    }
                },
                "required": ["relations"]
            }),
        },
        ToolDefinition {
            name: "add_observations".to_string(),
            description: "Add observations (RBAC enforced)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "observations": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "entityName": { "type": "string" },
                                "contents": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["entityName", "contents"]
                        }
                    }
                },
                "required": ["observations"]
            }),
        },
        ToolDefinition {
            name: "delete_entities".to_string(),
            description: "Delete entities (RBAC enforced)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entityNames": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["entityNames"]
            }),
        },
        ToolDefinition {
            name: "delete_observations".to_string(),
            description: "Delete observations (RBAC enforced)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "deletions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "entityName": { "type": "string" },
                                "observations": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["entityName", "observations"]
                        }
                    }
                },
                "required": ["deletions"]
            }),
        },
        ToolDefinition {
            name: "delete_relations".to_string(),
            description: "Delete relations (RBAC enforced)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "relations": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "from": { "type": "string" },
                                "to": { "type": "string" },
                                "relationType": { "type": "string" }
                            },
                            "required": ["from", "to", "relationType"]
                        }
                    }
                },
                "required": ["relations"]
            }),
        },
        ToolDefinition {
            name: "read_graph".to_string(),
            description: "Read knowledge graph (RBAC filtered)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDefinition {
            name: "search_nodes".to_string(),
            description: "Search nodes by meaning (when an embedding provider is configured) \
                          and by keyword; returns at most 20 entities (RBAC filtered)"
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "projection": {
                        "type": "string",
                        "enum": ["minimal", "summary", "full"],
                        "description": "How much of each entity to return (default summary)"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Most entities to return"
                    }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "open_nodes".to_string(),
            description: "Open specific nodes (RBAC filtered)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "names": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["names"]
            }),
        },
        ToolDefinition {
            name: "audit_graph".to_string(),
            description: "Check the graph's health: relations to missing entities, entities \
                          whose names differ only in case, entities without observations, and \
                          entities whose decay score is cold. With fix=true (trusted agents \
                          only), removes the dangling relations."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "fix": {
                        "type": "boolean",
                        "description": "Remove relations to missing entities (default false)"
                    }
                }
            }),
        },
        ToolDefinition {
            name: "get_stats".to_string(),
            description:
                "Get entity statistics: count, type breakdown, oldest/newest, access patterns"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
    ]
}

fn response(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// A JSON-RPC parse error, for a line that is not JSON
pub fn parse_error(message: &str) -> Value {
    error(&Value::Null, -32700, &format!("Parse error: {}", message))
}

/// Parse a tool's arguments
fn arguments<T: serde::de::DeserializeOwned>(arguments: Value) -> McpResult<T> {
    serde_json::from_value(arguments).map_err(|e| McpError::InvalidInput(e.to_string()))
}

/// Run the `audit_graph` tool
async fn audit_graph(
    manager: Arc<KnowledgeGraphManager>,
    arguments: Value,
    ctx: &AgentContext,
) -> McpResult<String> {
    let fix = arguments
        .get("fix")
        .and_then(|f| f.as_bool())
        .unwrap_or(false);
    if fix && !ctx.is_trusted() {
        return Err(McpError::PermissionDenied(
            "Fixing the graph needs a trusted agent (trust >= 2)".to_string(),
        ));
    }
    let report = Auditor::new(&manager).report(ctx, fix).await?;
    serde_json::to_string_pretty(&report).map_err(|e| McpError::Serialization(e.to_string()))
}

/// Run one tool; None for an unknown tool name
async fn call_tool(
    manager: &Arc<KnowledgeGraphManager>,
    name: &str,
    args: Value,
    ctx: AgentContext,
) -> Option<McpResult<String>> {
    let manager = Arc::clone(manager);
    Some(match name {
        "create_entities" => match arguments::<CreateEntitiesInput>(args) {
            Ok(input) => handle_create_entities(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "create_relations" => match arguments::<CreateRelationsInput>(args) {
            Ok(input) => handle_create_relations(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "add_observations" => match arguments::<AddObservationsInput>(args) {
            Ok(input) => handle_add_observations(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "delete_entities" => match arguments::<DeleteEntitiesInput>(args) {
            Ok(input) => handle_delete_entities(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "delete_observations" => match arguments::<DeleteObservationsInput>(args) {
            Ok(input) => handle_delete_observations(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "delete_relations" => match arguments::<DeleteRelationsInput>(args) {
            Ok(input) => handle_delete_relations(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "read_graph" => handle_read_graph(manager, ctx).await,
        "search_nodes" => match arguments::<SearchNodesInput>(args) {
            Ok(input) => handle_search_nodes(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "open_nodes" => match arguments::<OpenNodesInput>(args) {
            Ok(input) => handle_open_nodes(manager, input, ctx).await,
            Err(e) => Err(e),
        },
        "get_stats" => handle_get_stats(manager, ctx).await,
        "audit_graph" => audit_graph(manager, args, &ctx).await,
        _ => return None,
    })
}

/// Answer one JSON-RPC message from the client, or None for a notification
pub async fn handle_message(
    manager: &Arc<KnowledgeGraphManager>,
    ctx: &AgentContext,
    message: &Value,
) -> Option<Value> {
    let method = message.get("method").and_then(|m| m.as_str()).unwrap_or("");
    // Notifications carry no id and must never be answered, whatever their method
    let Some(id) = message.get("id").cloned() else {
        tracing::debug!("Notification: {}", method);
        return None;
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);

    Some(match method {
        "initialize" => response(
            &id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "aidb-mcp", "version": env!("CARGO_PKG_VERSION")}
            }),
        ),
        "ping" => response(&id, json!({})),
        "tools/list" => response(&id, json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(manager, name, args, ctx.clone()).await {
                Some(Ok(text)) => {
                    response(&id, json!({"content": [{"type": "text", "text": text}]}))
                }
                // The tool ran and failed: a result the model can read, not a protocol error
                Some(Err(e)) => response(
                    &id,
                    json!({"content": [{"type": "text", "text": e.to_string()}], "isError": true}),
                ),
                None => error(&id, -32602, &format!("Unknown tool: {}", name)),
            }
        }
        _ => error(&id, -32601, &format!("Method not found: {}", method)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn manager() -> Arc<KnowledgeGraphManager> {
        Arc::new(KnowledgeGraphManager::in_memory().await.unwrap())
    }

    #[tokio::test]
    async fn test_ping_and_initialize() {
        let manager = manager().await;
        let ctx = AgentContext::admin();
        let pong = handle_message(
            &manager,
            &ctx,
            &json!({"jsonrpc": "2.0", "id": 7, "method": "ping"}),
        )
        .await
        .unwrap();
        assert_eq!(pong["id"], 7);
        assert_eq!(pong["result"], json!({}));
        let init = handle_message(
            &manager,
            &ctx,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
    }

    #[tokio::test]
    async fn test_notifications_are_never_answered() {
        let manager = manager().await;
        let ctx = AgentContext::admin();
        for method in [
            "notifications/initialized",
            "notifications/cancelled",
            "made/up",
        ] {
            let message = json!({"jsonrpc": "2.0", "method": method});
            assert!(
                handle_message(&manager, &ctx, &message).await.is_none(),
                "{}",
                method
            );
        }
        // Requests for unknown methods still get an error
        let unknown = handle_message(
            &manager,
            &ctx,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "made/up"}),
        )
        .await
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn test_tool_failures_are_results_with_is_error() {
        let manager = manager().await;
        let call = |name: &str, arguments: Value| {
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": name, "arguments": arguments}})
        };
        // A permission denial
        let denied = handle_message(
            &manager,
            &AgentContext::anonymous(),
            &call(
                "create_entities",
                json!({"entities": [
                {"name": "Rule_X", "entityType": "Rule", "observations": ["o"]}]}),
            ),
        )
        .await
        .unwrap();
        assert!(denied.get("error").is_none(), "{}", denied);
        assert_eq!(denied["result"]["isError"], true);
        assert!(denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Permission denied"));

        // Bad arguments
        let bad = handle_message(
            &manager,
            &AgentContext::admin(),
            &call("open_nodes", json!({})),
        )
        .await
        .unwrap();
        assert_eq!(bad["result"]["isError"], true);

        // An unknown tool is a protocol error
        let unknown = handle_message(
            &manager,
            &AgentContext::admin(),
            &call("teleport", json!({})),
        )
        .await
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32602);
    }

    #[test]
    fn test_search_nodes_advertises_projection_and_limit() {
        let tools = tool_definitions();
        let search = tools.iter().find(|t| t.name == "search_nodes").unwrap();
        let properties = &search.input_schema["properties"];
        assert!(properties.get("projection").is_some());
        assert!(properties.get("limit").is_some());
        assert!(tools.iter().any(|t| t.name == "audit_graph"));
    }
}
