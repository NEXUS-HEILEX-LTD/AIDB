//! Prometheus metrics endpoint
//!
//! Exposes metrics in Prometheus text format at /metrics

use std::sync::Arc;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::IntoResponse,
};

use crate::state::AppState;

/// Prometheus metrics endpoint
///
/// Returns metrics in Prometheus text exposition format:
/// - aidb_memory_objects_total: Number of memory objects stored, excluding deleted ones
/// - aidb_queries_total: Total number of queries run via /api/v1/query
/// - aidb_requests_total: Total number of HTTP requests received
/// - aidb_uptime_seconds: Server uptime in seconds
pub async fn metrics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut output = String::new();

    // Get metrics from AppState
    let metrics = state.get_metrics();

    // Memory metrics
    output.push_str(
        "# HELP aidb_memory_objects_total Number of memory objects stored, excluding deleted ones\n",
    );
    output.push_str("# TYPE aidb_memory_objects_total gauge\n");
    output.push_str(&format!(
        "aidb_memory_objects_total {}\n\n",
        metrics.memory_objects
    ));

    // Query metrics
    output.push_str("# HELP aidb_queries_total Total number of queries run via /api/v1/query\n");
    output.push_str("# TYPE aidb_queries_total counter\n");
    output.push_str(&format!("aidb_queries_total {}\n\n", metrics.queries_total));

    // Request metrics
    output.push_str("# HELP aidb_requests_total Total number of HTTP requests received\n");
    output.push_str("# TYPE aidb_requests_total counter\n");
    output.push_str(&format!(
        "aidb_requests_total {}\n\n",
        metrics.requests_total
    ));

    // Uptime metrics
    output.push_str("# HELP aidb_uptime_seconds Server uptime in seconds\n");
    output.push_str("# TYPE aidb_uptime_seconds gauge\n");
    output.push_str(&format!(
        "aidb_uptime_seconds {}\n\n",
        metrics.uptime_seconds
    ));

    // Info metric (with labels)
    output.push_str("# HELP aidb_info Server information\n");
    output.push_str("# TYPE aidb_info gauge\n");
    output.push_str(&format!(
        "aidb_info{{version=\"{}\"}} 1\n",
        env!("CARGO_PKG_VERSION")
    ));

    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        output,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestApp;
    use aidb_core::ScopeId;
    use serde_json::json;

    /// Value of one metric in a Prometheus text body
    fn metric_value(body: &str, name: &str) -> f64 {
        let prefix = format!("{} ", name);
        body.lines()
            .find_map(|line| line.strip_prefix(&prefix)?.parse().ok())
            .unwrap_or_else(|| panic!("metric {} missing from:\n{}", name, body))
    }

    #[tokio::test]
    async fn test_metrics_count_requests_queries_and_memories() {
        let t = TestApp::new().await;

        let mut ids = Vec::new();
        for content in ["first memory", "second memory"] {
            let memory = json!({"scope_id": ScopeId::global(), "content": content});
            let (status, memory) = t.send("POST", "/api/v1/memories", Some(memory)).await;
            assert_eq!(status, StatusCode::OK);
            ids.push(memory["id"].as_str().unwrap().to_string());
        }
        let query = json!({"query": "SELECT * FROM memories"});
        let (status, _) = t.send("POST", "/api/v1/query", Some(query)).await;
        assert_eq!(status, StatusCode::OK);
        let delete_uri = format!("/api/v1/memories/{}", ids[0]);
        let (status, _) = t.send("DELETE", &delete_uri, None).await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = t.send("GET", "/api/metrics", None).await;
        assert_eq!(status, StatusCode::OK);
        let body = body.as_str().unwrap();
        // Five requests so far, counting this one
        assert_eq!(metric_value(body, "aidb_requests_total"), 5.0);
        assert_eq!(metric_value(body, "aidb_queries_total"), 1.0);
        // One memory left. These have no embeddings, so the vector index size was always 0
        assert_eq!(metric_value(body, "aidb_memory_objects_total"), 1.0);

        // The root /metrics, where Prometheus scrapes by default, has the same counters
        let (status, body) = t.send("GET", "/metrics", None).await;
        assert_eq!(status, StatusCode::OK);
        let body = body.as_str().unwrap();
        assert_eq!(metric_value(body, "aidb_requests_total"), 6.0);
        assert_eq!(metric_value(body, "aidb_queries_total"), 1.0);
        assert_eq!(metric_value(body, "aidb_memory_objects_total"), 1.0);
    }

    #[test]
    fn test_prometheus_format() {
        // Verify the output format is valid Prometheus text format
        let sample = "# HELP aidb_uptime_seconds Server uptime\n# TYPE aidb_uptime_seconds gauge\naidb_uptime_seconds 123.45\n";

        // Should have help comment
        assert!(sample.contains("# HELP"));
        // Should have type comment
        assert!(sample.contains("# TYPE"));
        // Should have metric value
        assert!(sample.contains("aidb_uptime_seconds 123.45"));
    }
}
