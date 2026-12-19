//! Raft RPC message types
//!
//! Implements the RequestVote and AppendEntries RPCs as defined in the Raft paper.

use serde::{Deserialize, Serialize};

use crate::log::LogEntry;

/// RequestVote RPC request
/// Sent by candidates to gather votes during elections.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestVote {
    /// Candidate's term
    pub term: u64,
    /// Candidate requesting vote
    pub candidate_id: u64,
    /// Index of candidate's last log entry
    pub last_log_index: u64,
    /// Term of candidate's last log entry
    pub last_log_term: u64,
}

/// RequestVote RPC response
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestVoteResponse {
    /// Current term, for candidate to update itself
    pub term: u64,
    /// True means candidate received vote
    pub vote_granted: bool,
}

/// AppendEntries RPC request
/// Sent by leaders to replicate log entries and as heartbeats.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppendEntries {
    /// Leader's term
    pub term: u64,
    /// Leader's ID so followers can redirect clients
    pub leader_id: u64,
    /// Index of log entry immediately preceding new ones
    pub prev_log_index: u64,
    /// Term of prev_log_index entry
    pub prev_log_term: u64,
    /// Log entries to store (empty for heartbeat)
    pub entries: Vec<LogEntry>,
    /// Leader's commit index
    pub leader_commit: u64,
}

/// AppendEntries RPC response
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppendEntriesResponse {
    /// Current term, for leader to update itself
    pub term: u64,
    /// True if follower contained entry matching prev_log_index and prev_log_term
    pub success: bool,
    /// The index of the last entry the follower has (for fast backup)
    pub match_index: u64,
}

impl RequestVote {
    /// Create a new RequestVote request
    pub fn new(term: u64, candidate_id: u64, last_log_index: u64, last_log_term: u64) -> Self {
        Self {
            term,
            candidate_id,
            last_log_index,
            last_log_term,
        }
    }
}

impl RequestVoteResponse {
    /// Create a response granting the vote
    pub fn grant(term: u64) -> Self {
        Self {
            term,
            vote_granted: true,
        }
    }

    /// Create a response denying the vote
    pub fn deny(term: u64) -> Self {
        Self {
            term,
            vote_granted: false,
        }
    }
}

impl AppendEntries {
    /// Create a new AppendEntries request
    pub fn new(
        term: u64,
        leader_id: u64,
        prev_log_index: u64,
        prev_log_term: u64,
        entries: Vec<LogEntry>,
        leader_commit: u64,
    ) -> Self {
        Self {
            term,
            leader_id,
            prev_log_index,
            prev_log_term,
            entries,
            leader_commit,
        }
    }

    /// Create a heartbeat (AppendEntries with no entries)
    pub fn heartbeat(
        term: u64,
        leader_id: u64,
        prev_log_index: u64,
        prev_log_term: u64,
        leader_commit: u64,
    ) -> Self {
        Self::new(
            term,
            leader_id,
            prev_log_index,
            prev_log_term,
            vec![],
            leader_commit,
        )
    }

    /// Check if this is a heartbeat (no entries)
    pub fn is_heartbeat(&self) -> bool {
        self.entries.is_empty()
    }
}

impl AppendEntriesResponse {
    /// Create a success response
    pub fn success(term: u64, match_index: u64) -> Self {
        Self {
            term,
            success: true,
            match_index,
        }
    }

    /// Create a failure response
    pub fn failure(term: u64, match_index: u64) -> Self {
        Self {
            term,
            success: false,
            match_index,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ==================== RequestVote Tests ====================

    #[test]
    fn test_request_vote_creation() {
        let rv = RequestVote::new(5, 2, 10, 4);
        assert_eq!(rv.term, 5);
        assert_eq!(rv.candidate_id, 2);
        assert_eq!(rv.last_log_index, 10);
        assert_eq!(rv.last_log_term, 4);
    }

    #[test]
    fn test_request_vote_serialization() {
        let rv = RequestVote::new(5, 2, 10, 4);
        let bytes = bincode::serialize(&rv).expect("serialize");
        let deserialized: RequestVote = bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(rv, deserialized);
    }

    #[test]
    fn test_request_vote_response_grant() {
        let resp = RequestVoteResponse::grant(5);
        assert_eq!(resp.term, 5);
        assert!(resp.vote_granted);
    }

    #[test]
    fn test_request_vote_response_deny() {
        let resp = RequestVoteResponse::deny(5);
        assert_eq!(resp.term, 5);
        assert!(!resp.vote_granted);
    }

    #[test]
    fn test_request_vote_response_serialization() {
        let resp = RequestVoteResponse::grant(5);
        let bytes = bincode::serialize(&resp).expect("serialize");
        let deserialized: RequestVoteResponse = bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(resp, deserialized);
    }

    // ==================== AppendEntries Tests ====================

    #[test]
    fn test_append_entries_creation() {
        let entry = LogEntry::new(5, 11, b"command".to_vec());
        let ae = AppendEntries::new(5, 1, 10, 4, vec![entry.clone()], 9);

        assert_eq!(ae.term, 5);
        assert_eq!(ae.leader_id, 1);
        assert_eq!(ae.prev_log_index, 10);
        assert_eq!(ae.prev_log_term, 4);
        assert_eq!(ae.entries.len(), 1);
        assert_eq!(ae.leader_commit, 9);
    }

    #[test]
    fn test_append_entries_heartbeat() {
        let hb = AppendEntries::heartbeat(5, 1, 10, 4, 9);

        assert_eq!(hb.term, 5);
        assert_eq!(hb.leader_id, 1);
        assert!(hb.entries.is_empty());
        assert!(hb.is_heartbeat());
    }

    #[test]
    fn test_append_entries_is_heartbeat() {
        let entry = LogEntry::new(5, 11, b"cmd".to_vec());
        let ae_with_entries = AppendEntries::new(5, 1, 10, 4, vec![entry], 9);
        let ae_heartbeat = AppendEntries::heartbeat(5, 1, 10, 4, 9);

        assert!(!ae_with_entries.is_heartbeat());
        assert!(ae_heartbeat.is_heartbeat());
    }

    #[test]
    fn test_append_entries_serialization() {
        let entry = LogEntry::new(5, 11, b"cmd".to_vec());
        let ae = AppendEntries::new(5, 1, 10, 4, vec![entry], 9);

        let bytes = bincode::serialize(&ae).expect("serialize");
        let deserialized: AppendEntries = bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(ae, deserialized);
    }

    #[test]
    fn test_append_entries_response_success() {
        let resp = AppendEntriesResponse::success(5, 15);
        assert_eq!(resp.term, 5);
        assert!(resp.success);
        assert_eq!(resp.match_index, 15);
    }

    #[test]
    fn test_append_entries_response_failure() {
        let resp = AppendEntriesResponse::failure(5, 8);
        assert_eq!(resp.term, 5);
        assert!(!resp.success);
        assert_eq!(resp.match_index, 8);
    }

    #[test]
    fn test_append_entries_response_serialization() {
        let resp = AppendEntriesResponse::success(5, 15);
        let bytes = bincode::serialize(&resp).expect("serialize");
        let deserialized: AppendEntriesResponse =
            bincode::deserialize(&bytes).expect("deserialize");
        assert_eq!(resp, deserialized);
    }

    // ==================== Edge Cases ====================

    #[test]
    fn test_request_vote_term_zero() {
        // Term 0 is valid (initial state)
        let rv = RequestVote::new(0, 1, 0, 0);
        assert_eq!(rv.term, 0);
    }

    #[test]
    fn test_append_entries_empty_entries() {
        let ae = AppendEntries::new(5, 1, 10, 4, vec![], 9);
        assert!(ae.entries.is_empty());
        assert!(ae.is_heartbeat());
    }

    #[test]
    fn test_append_entries_multiple_entries() {
        let entries = vec![
            LogEntry::new(5, 11, b"cmd1".to_vec()),
            LogEntry::new(5, 12, b"cmd2".to_vec()),
            LogEntry::new(5, 13, b"cmd3".to_vec()),
        ];
        let ae = AppendEntries::new(5, 1, 10, 4, entries, 9);

        assert_eq!(ae.entries.len(), 3);
        assert!(!ae.is_heartbeat());
    }

    #[test]
    fn test_large_term_values() {
        let rv = RequestVote::new(u64::MAX, 1, u64::MAX, u64::MAX);
        assert_eq!(rv.term, u64::MAX);

        let resp = RequestVoteResponse::grant(u64::MAX);
        assert_eq!(resp.term, u64::MAX);
    }
}
