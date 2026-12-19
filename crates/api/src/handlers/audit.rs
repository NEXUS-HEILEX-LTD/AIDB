//! Audit log API handlers

use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use aidb_memory::{AuditQuery as StoreAuditQuery, StoredAuditEntry};

use crate::error::ApiError;
use crate::middleware::AuditReader;
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct AuditLogEntry {
    pub id: String,
    pub timestamp: String,
    pub agent_id: String,
    pub agent_name: String,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub result: String, // "allowed", "denied"
    pub details: Option<String>,
}

impl From<StoredAuditEntry> for AuditLogEntry {
    fn from(stored: StoredAuditEntry) -> Self {
        Self {
            id: stored.id,
            timestamp: stored.timestamp,
            agent_id: stored.agent_id,
            agent_name: stored.agent_name,
            action: stored.action,
            resource_type: stored.resource_type,
            resource_id: stored.resource_id,
            result: stored.result,
            details: stored.details,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ListAuditLogsResponse {
    pub entries: Vec<AuditLogEntry>,
    pub total: u32,
    pub page: u32,
    pub per_page: u32,
}

#[derive(Debug, Deserialize)]
pub struct AuditLogQuery {
    pub agent_id: Option<String>,
    pub action: Option<String>,
    pub result: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

/// Largest page the audit route returns
pub const MAX_PER_PAGE: u32 = 500;

pub async fn list_audit_logs(
    State(state): State<Arc<AppState>>,
    _caller: AuditReader,
    Query(query): Query<AuditLogQuery>,
) -> Result<Json<ListAuditLogsResponse>, ApiError> {
    let page = query.page.unwrap_or(1);
    // Larger pages are clamped: each entry is read and serialized
    let per_page = query.per_page.unwrap_or(50).min(MAX_PER_PAGE);
    if page == 0 {
        return Err(ApiError::bad_request(
            "page must be at least 1 (pages are numbered from 1)",
        ));
    }
    if per_page == 0 {
        return Err(ApiError::bad_request("per_page must be at least 1"));
    }
    // Widen before multiplying: (page - 1) * per_page can exceed u32::MAX
    let offset = (page as usize - 1).saturating_mul(per_page as usize);

    let store_query = StoreAuditQuery {
        agent_id: query.agent_id,
        action: query.action,
        result: query.result,
        from: query.from,
        to: query.to,
        limit: Some(per_page as usize),
        offset: Some(offset),
    };

    let (entries, total) = state
        .audit_store
        .list(&store_query)
        .map_err(|e| ApiError::internal(format!("Failed to list audit logs: {}", e)))?;

    let entries: Vec<AuditLogEntry> = entries.into_iter().map(Into::into).collect();

    Ok(Json(ListAuditLogsResponse {
        entries,
        total,
        page,
        per_page,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestApp;
    use axum::http::StatusCode;

    #[tokio::test]
    async fn test_list_audit_logs_rejects_page_and_per_page_zero() {
        let t = TestApp::new().await;

        // page=0 used to underflow `page - 1`: a panic in debug builds, a huge offset in release
        let (status, body) = t.send("GET", "/api/v1/audit?page=0", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("page"));

        let (status, body) = t.send("GET", "/api/v1/audit?per_page=0", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("per_page"));
    }

    #[tokio::test]
    async fn test_list_audit_logs_offset_does_not_overflow() {
        let t = TestApp::new().await;

        // (page - 1) * per_page is far beyond u32 here
        let (status, body) = t
            .send(
                "GET",
                "/api/v1/audit?page=4294967295&per_page=4294967295",
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["entries"], serde_json::json!([]));
        // Huge pages are clamped
        assert_eq!(body["per_page"], MAX_PER_PAGE);
    }

    #[tokio::test]
    async fn test_list_audit_logs_pages_from_one() {
        let t = TestApp::new().await;
        let state = Arc::clone(&t.state);
        for i in 0..3 {
            let entry = StoredAuditEntry::new(
                format!("agent-{}", i),
                "Agent".to_string(),
                "read".to_string(),
                "memory".to_string(),
                format!("mem-{}", i),
                "allowed".to_string(),
                None,
            );
            state.audit_store.log(&entry).unwrap();
        }

        let (status, body) = t.send("GET", "/api/v1/audit?page=2&per_page=2", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["entries"].as_array().unwrap().len(), 1);
        assert_eq!(body["total"], 3);
        assert_eq!(body["page"], 2);
        assert_eq!(body["per_page"], 2);
    }

    #[test]
    fn test_audit_log_entry_serializes() {
        let entry = AuditLogEntry {
            id: "audit-1".to_string(),
            timestamp: "2025-01-01T00:00:00Z".to_string(),
            agent_id: "agent-1".to_string(),
            agent_name: "Test Agent".to_string(),
            action: "read".to_string(),
            resource_type: "memory".to_string(),
            resource_id: "mem-1".to_string(),
            result: "allowed".to_string(),
            details: Some("Test details".to_string()),
        };

        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains("Test Agent"));
        assert!(json.contains("allowed"));
    }

    #[test]
    fn test_list_audit_logs_response_serializes() {
        let response = ListAuditLogsResponse {
            entries: vec![],
            total: 0,
            page: 1,
            per_page: 50,
        };
        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("entries"));
        assert!(json.contains("total"));
    }
}
