//! Raft node implementation

use crate::error::ConsensusResult;
use crate::log::RaftLog;
use crate::messages::{AppendEntries, AppendEntriesResponse, RequestVote, RequestVoteResponse};
use crate::state::{LeaderState, NodeState, PersistentState};

/// Configuration for a Raft node
#[derive(Debug, Clone)]
pub struct RaftConfig {
    /// Node ID
    pub node_id: u64,
    /// IDs of all nodes in the cluster
    pub cluster: Vec<u64>,
    /// Election timeout range (min, max) in milliseconds
    pub election_timeout: (u64, u64),
    /// Heartbeat interval in milliseconds
    pub heartbeat_interval: u64,
}

impl Default for RaftConfig {
    fn default() -> Self {
        Self {
            node_id: 0,
            cluster: vec![0],
            election_timeout: (150, 300),
            heartbeat_interval: 50,
        }
    }
}

/// A Raft consensus node
#[derive(Debug)]
pub struct RaftNode {
    /// Configuration
    config: RaftConfig,
    /// Current state
    state: NodeState,
    /// Persistent state
    persistent: PersistentState,
    /// Log
    log: RaftLog,
    /// Leader state (only valid when leader)
    leader_state: Option<LeaderState>,
    /// Current leader ID
    leader_id: Option<u64>,
    /// Votes received in current election (only valid when candidate)
    votes_received: usize,
}

impl RaftNode {
    /// Create a new Raft node
    pub fn new(config: RaftConfig) -> Self {
        Self {
            config,
            state: NodeState::Follower,
            persistent: PersistentState::new(),
            log: RaftLog::new(),
            leader_state: None,
            leader_id: None,
            votes_received: 0,
        }
    }

    /// Get the node ID
    pub fn node_id(&self) -> u64 {
        self.config.node_id
    }

    /// Get current state
    pub fn state(&self) -> NodeState {
        self.state
    }

    /// Get current term
    pub fn current_term(&self) -> u64 {
        self.persistent.current_term
    }

    /// Check if this node is the leader
    pub fn is_leader(&self) -> bool {
        self.state == NodeState::Leader
    }

    /// Get the current leader ID
    pub fn leader_id(&self) -> Option<u64> {
        self.leader_id
    }

    /// Become a candidate and start election
    pub fn start_election(&mut self) {
        self.state = NodeState::Candidate;
        self.persistent.increment_term();
        self.persistent.vote_for(self.config.node_id);
        self.votes_received = 1; // Vote for self
    }

    /// Become the leader
    pub fn become_leader(&mut self) {
        self.state = NodeState::Leader;
        self.leader_id = Some(self.config.node_id);
        self.leader_state = Some(LeaderState::new(
            self.config.cluster.len(),
            self.log.last_index(),
        ));
    }

    /// Step down to follower
    pub fn become_follower(&mut self, term: u64, leader_id: Option<u64>) {
        self.state = NodeState::Follower;
        self.persistent.update_term(term);
        self.leader_id = leader_id;
        self.leader_state = None;
        self.votes_received = 0;
    }

    /// Propose a command (leader only)
    pub fn propose(&mut self, command: Vec<u8>) -> ConsensusResult<u64> {
        if !self.is_leader() {
            return Err(crate::error::ConsensusError::NotLeader);
        }

        let entry = crate::log::LogEntry::new(
            self.persistent.current_term,
            self.log.last_index() + 1,
            command,
        );
        self.log.append(entry);
        Ok(self.log.last_index())
    }

    /// Handle a RequestVote RPC
    ///
    /// Implements Raft voting rules:
    /// 1. Reply false if term < currentTerm
    /// 2. If votedFor is null or candidateId, and candidate's log is at
    ///    least as up-to-date as receiver's log, grant vote
    pub fn handle_request_vote(&mut self, request: &RequestVote) -> RequestVoteResponse {
        // Rule 1: Deny if request term is less than current term
        if request.term < self.persistent.current_term {
            return RequestVoteResponse::deny(self.persistent.current_term);
        }

        // If request term is greater, update term and become follower
        if request.term > self.persistent.current_term {
            self.become_follower(request.term, None);
        }

        // Check if we can vote for this candidate
        let can_vote = match self.persistent.voted_for {
            None => true,
            Some(id) => id == request.candidate_id,
        };

        if !can_vote {
            return RequestVoteResponse::deny(self.persistent.current_term);
        }

        // Check if candidate's log is at least as up-to-date
        // Log is up-to-date if:
        // - Last term is greater, OR
        // - Last term is same but log is at least as long
        let log_ok = request.last_log_term > self.log.last_term()
            || (request.last_log_term == self.log.last_term()
                && request.last_log_index >= self.log.last_index());

        if !log_ok {
            return RequestVoteResponse::deny(self.persistent.current_term);
        }

        // Grant vote
        self.persistent.vote_for(request.candidate_id);
        RequestVoteResponse::grant(self.persistent.current_term)
    }

    /// Handle an AppendEntries RPC
    ///
    /// Implements Raft log replication rules:
    /// 1. Reply false if term < currentTerm
    /// 2. Reply false if log doesn't contain an entry at prevLogIndex with prevLogTerm
    /// 3. If existing entry conflicts with new one, delete it and all following
    /// 4. Append any new entries not already in the log
    /// 5. Update commitIndex if leaderCommit > commitIndex
    pub fn handle_append_entries(&mut self, request: &AppendEntries) -> AppendEntriesResponse {
        // Rule 1: Deny if request term is less than current term
        if request.term < self.persistent.current_term {
            return AppendEntriesResponse::failure(
                self.persistent.current_term,
                self.log.last_index(),
            );
        }

        // If request term is greater or equal, update term and recognize leader
        if request.term >= self.persistent.current_term {
            self.become_follower(request.term, Some(request.leader_id));
        }

        // Rule 2: Check log consistency
        if request.prev_log_index > 0 {
            match self.log.get(request.prev_log_index) {
                Some(entry) if entry.term == request.prev_log_term => {
                    // Log matches at prev_log_index
                }
                _ => {
                    // Log doesn't contain entry at prevLogIndex with prevLogTerm
                    return AppendEntriesResponse::failure(
                        self.persistent.current_term,
                        self.log.last_index(),
                    );
                }
            }
        }

        // Rule 3 & 4: Append new entries (handling conflicts)
        for entry in &request.entries {
            if let Some(existing) = self.log.get(entry.index) {
                if existing.term != entry.term {
                    // Conflict: delete this entry and all following
                    self.log.truncate_from(entry.index);
                    self.log.append(entry.clone());
                }
                // If terms match, entry already exists, skip
            } else {
                // New entry
                self.log.append(entry.clone());
            }
        }

        // Rule 5: Update commit index
        if request.leader_commit > self.log.commit_index() {
            let new_commit = std::cmp::min(request.leader_commit, self.log.last_index());
            self.log.set_commit_index(new_commit);
        }

        AppendEntriesResponse::success(self.persistent.current_term, self.log.last_index())
    }

    /// Get a reference to the log
    pub fn log(&self) -> &RaftLog {
        &self.log
    }

    /// Get a mutable reference to the log (for testing)
    pub fn log_mut(&mut self) -> &mut RaftLog {
        &mut self.log
    }

    /// Get voted_for
    pub fn voted_for(&self) -> Option<u64> {
        self.persistent.voted_for
    }

    // ==================== Leader Election Methods ====================

    /// Create a RequestVote message to send to other nodes
    pub fn create_vote_request(&self) -> RequestVote {
        RequestVote::new(
            self.persistent.current_term,
            self.config.node_id,
            self.log.last_index(),
            self.log.last_term(),
        )
    }

    /// Process a vote response from another node
    ///
    /// Updates vote count if grant is for current term.
    /// Steps down to follower if response contains higher term.
    pub fn receive_vote(&mut self, _from: u64, response: &RequestVoteResponse) {
        // Step down if response contains higher term
        if response.term > self.persistent.current_term {
            self.become_follower(response.term, None);
            return;
        }

        // Ignore stale responses (from previous term)
        if response.term < self.persistent.current_term {
            return;
        }

        // Count granted votes for current term
        if response.vote_granted {
            self.votes_received += 1;
        }
    }

    /// Get number of votes received in current election
    pub fn votes_received(&self) -> usize {
        self.votes_received
    }

    /// Check if we have a quorum (majority) of votes
    pub fn has_quorum(&self) -> bool {
        let majority = (self.config.cluster.len() / 2) + 1;
        self.votes_received >= majority
    }

    /// Get the cluster size
    pub fn cluster_size(&self) -> usize {
        self.config.cluster.len()
    }

    // ==================== Heartbeat Mechanism Methods ====================

    /// Get the cluster index for a peer ID
    fn peer_index(&self, peer_id: u64) -> Option<usize> {
        self.config.cluster.iter().position(|&id| id == peer_id)
    }

    /// Create a heartbeat (empty AppendEntries) for a follower
    ///
    /// peer_index is the index in the cluster vector
    pub fn create_heartbeat(&self, peer_index: usize) -> AppendEntries {
        let leader_state = self.leader_state.as_ref().expect("must be leader");
        let prev_log_index = leader_state.next_index[peer_index].saturating_sub(1);
        let prev_log_term = self.log.get(prev_log_index).map(|e| e.term).unwrap_or(0);

        AppendEntries::heartbeat(
            self.persistent.current_term,
            self.config.node_id,
            prev_log_index,
            prev_log_term,
            self.log.commit_index(),
        )
    }

    /// Create an AppendEntries message with entries for a follower
    ///
    /// _peer_index is the index in the cluster vector (reserved for future use)
    pub fn create_append_entries(
        &self,
        _peer_index: usize,
        prev_log_index: u64,
        prev_log_term: u64,
    ) -> AppendEntries {
        // Collect entries starting from prev_log_index + 1
        let start_index = prev_log_index + 1;
        let mut entries = Vec::new();

        for i in start_index..=self.log.last_index() {
            if let Some(entry) = self.log.get(i) {
                entries.push(entry.clone());
            }
        }

        AppendEntries::new(
            self.persistent.current_term,
            self.config.node_id,
            prev_log_index,
            prev_log_term,
            entries,
            self.log.commit_index(),
        )
    }

    /// Handle an AppendEntriesResponse from a follower
    ///
    /// Updates match_index and next_index based on success/failure.
    /// Steps down to follower if response contains higher term.
    pub fn handle_append_response(&mut self, peer_id: u64, response: &AppendEntriesResponse) {
        // Step down if response contains higher term
        if response.term > self.persistent.current_term {
            self.become_follower(response.term, None);
            return;
        }

        // Ignore if not leader (might have stepped down)
        if !self.is_leader() {
            return;
        }

        let peer_index = match self.peer_index(peer_id) {
            Some(idx) => idx,
            None => return, // Unknown peer
        };

        let leader_state = self.leader_state.as_mut().expect("must be leader");

        if response.success {
            // Update match_index and next_index on success
            leader_state.match_index[peer_index] = response.match_index;
            leader_state.next_index[peer_index] = response.match_index + 1;
        } else {
            // Decrement next_index on failure (for log consistency)
            leader_state.next_index[peer_index] =
                leader_state.next_index[peer_index].saturating_sub(1).max(1);
        }
    }

    /// Advance commit_index based on majority replication
    ///
    /// Per Raft paper: If there exists an N such that N > commitIndex,
    /// a majority of matchIndex[i] >= N, and log[N].term == currentTerm:
    /// set commitIndex = N.
    pub fn advance_commit_index(&mut self) {
        if !self.is_leader() {
            return;
        }

        let leader_state = self.leader_state.as_ref().expect("must be leader");

        // Find the highest index replicated on a majority of servers
        // Start from current commit_index + 1 and go up
        for n in (self.log.commit_index() + 1)..=self.log.last_index() {
            // Check if entry at N is from current term
            if let Some(entry) = self.log.get(n) {
                if entry.term != self.persistent.current_term {
                    continue; // Only commit entries from current term
                }
            } else {
                continue;
            }

            // Count how many servers have replicated up to N
            // Leader counts itself
            let mut count = 1;
            for &match_idx in &leader_state.match_index {
                if match_idx >= n {
                    count += 1;
                }
            }

            // Check if majority
            let majority = (self.config.cluster.len() / 2) + 1;
            if count >= majority {
                self.log.set_commit_index(n);
            }
        }
    }

    /// Get next_index for a peer
    ///
    /// Returns None if peer is not in the cluster or not leader
    pub fn next_index(&self, peer_id: u64) -> Option<u64> {
        let leader_state = self.leader_state.as_ref()?;
        let peer_index = self.peer_index(peer_id)?;
        Some(leader_state.next_index[peer_index])
    }

    /// Get match_index for a peer
    ///
    /// Returns None if peer is not in the cluster or not leader
    pub fn match_index(&self, peer_id: u64) -> Option<u64> {
        let leader_state = self.leader_state.as_ref()?;
        let peer_index = self.peer_index(peer_id)?;
        Some(leader_state.match_index[peer_index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::LogEntry;

    fn create_test_node(node_id: u64) -> RaftNode {
        let config = RaftConfig {
            node_id,
            cluster: vec![1, 2, 3],
            ..Default::default()
        };
        RaftNode::new(config)
    }

    // ==================== RequestVote Tests ====================

    #[test]
    fn test_handle_request_vote_denies_stale_term() {
        let mut node = create_test_node(1);
        // Set node's term to 5
        node.persistent.current_term = 5;

        // Request from term 3 (stale)
        let request = RequestVote::new(3, 2, 10, 3);
        let response = node.handle_request_vote(&request);

        assert!(!response.vote_granted);
        assert_eq!(response.term, 5);
    }

    #[test]
    fn test_handle_request_vote_grants_to_first_candidate() {
        let mut node = create_test_node(1);
        // Node starts at term 0, no vote cast

        // Request from candidate 2 at term 1
        let request = RequestVote::new(1, 2, 0, 0);
        let response = node.handle_request_vote(&request);

        assert!(response.vote_granted);
        assert_eq!(response.term, 1);
        assert_eq!(node.voted_for(), Some(2));
    }

    #[test]
    fn test_handle_request_vote_denies_second_candidate_same_term() {
        let mut node = create_test_node(1);

        // First candidate gets vote
        let request1 = RequestVote::new(1, 2, 0, 0);
        let response1 = node.handle_request_vote(&request1);
        assert!(response1.vote_granted);

        // Second candidate in same term should be denied
        let request2 = RequestVote::new(1, 3, 0, 0);
        let response2 = node.handle_request_vote(&request2);
        assert!(!response2.vote_granted);
    }

    #[test]
    fn test_handle_request_vote_grants_to_same_candidate_again() {
        let mut node = create_test_node(1);

        // Candidate 2 gets vote
        let request1 = RequestVote::new(1, 2, 0, 0);
        let response1 = node.handle_request_vote(&request1);
        assert!(response1.vote_granted);

        // Same candidate 2 can request again
        let request2 = RequestVote::new(1, 2, 0, 0);
        let response2 = node.handle_request_vote(&request2);
        assert!(response2.vote_granted);
    }

    #[test]
    fn test_handle_request_vote_updates_term_on_higher_term() {
        let mut node = create_test_node(1);
        node.persistent.current_term = 3;

        // Request from higher term
        let request = RequestVote::new(5, 2, 0, 0);
        let response = node.handle_request_vote(&request);

        assert!(response.vote_granted);
        assert_eq!(node.current_term(), 5);
        assert_eq!(node.state(), NodeState::Follower);
    }

    #[test]
    fn test_handle_request_vote_denies_candidate_with_stale_log_term() {
        let mut node = create_test_node(1);
        // Add entry at term 5
        node.log.append(LogEntry::new(5, 1, vec![]));

        // Candidate has log at term 3 (older)
        let request = RequestVote::new(6, 2, 1, 3);
        let response = node.handle_request_vote(&request);

        assert!(!response.vote_granted);
    }

    #[test]
    fn test_handle_request_vote_denies_candidate_with_shorter_log() {
        let mut node = create_test_node(1);
        // Add two entries at term 5
        node.log.append(LogEntry::new(5, 1, vec![]));
        node.log.append(LogEntry::new(5, 2, vec![]));

        // Candidate has same term but shorter log
        let request = RequestVote::new(6, 2, 1, 5);
        let response = node.handle_request_vote(&request);

        assert!(!response.vote_granted);
    }

    #[test]
    fn test_handle_request_vote_grants_to_candidate_with_longer_log_same_term() {
        let mut node = create_test_node(1);
        // Add one entry at term 5
        node.log.append(LogEntry::new(5, 1, vec![]));

        // Candidate has same term but longer log
        let request = RequestVote::new(6, 2, 5, 5);
        let response = node.handle_request_vote(&request);

        assert!(response.vote_granted);
    }

    #[test]
    fn test_handle_request_vote_grants_to_candidate_with_newer_log_term() {
        let mut node = create_test_node(1);
        // Add entries at term 3
        node.log.append(LogEntry::new(3, 1, vec![]));
        node.log.append(LogEntry::new(3, 2, vec![]));

        // Candidate has newer term (even if shorter log)
        let request = RequestVote::new(5, 2, 1, 4);
        let response = node.handle_request_vote(&request);

        assert!(response.vote_granted);
    }

    // ==================== AppendEntries Tests ====================

    #[test]
    fn test_handle_append_entries_denies_stale_term() {
        let mut node = create_test_node(1);
        node.persistent.current_term = 5;

        let request = AppendEntries::heartbeat(3, 2, 0, 0, 0);
        let response = node.handle_append_entries(&request);

        assert!(!response.success);
        assert_eq!(response.term, 5);
    }

    #[test]
    fn test_handle_append_entries_accepts_heartbeat() {
        let mut node = create_test_node(1);

        let request = AppendEntries::heartbeat(1, 2, 0, 0, 0);
        let response = node.handle_append_entries(&request);

        assert!(response.success);
        assert_eq!(node.leader_id(), Some(2));
    }

    #[test]
    fn test_handle_append_entries_fails_on_log_mismatch() {
        let mut node = create_test_node(1);
        // Node has no entries

        // Leader claims there's an entry at index 5
        let request = AppendEntries::new(1, 2, 5, 3, vec![], 0);
        let response = node.handle_append_entries(&request);

        assert!(!response.success);
    }

    #[test]
    fn test_handle_append_entries_appends_new_entries() {
        let mut node = create_test_node(1);

        let entries = vec![
            LogEntry::new(1, 1, b"cmd1".to_vec()),
            LogEntry::new(1, 2, b"cmd2".to_vec()),
        ];
        let request = AppendEntries::new(1, 2, 0, 0, entries, 0);
        let response = node.handle_append_entries(&request);

        assert!(response.success);
        assert_eq!(node.log().last_index(), 2);
        assert_eq!(response.match_index, 2);
    }

    #[test]
    fn test_handle_append_entries_updates_commit_index() {
        let mut node = create_test_node(1);

        // First append some entries
        let entries = vec![
            LogEntry::new(1, 1, b"cmd1".to_vec()),
            LogEntry::new(1, 2, b"cmd2".to_vec()),
        ];
        let request1 = AppendEntries::new(1, 2, 0, 0, entries, 0);
        node.handle_append_entries(&request1);

        // Now send heartbeat with updated commit index
        let request2 = AppendEntries::heartbeat(1, 2, 2, 1, 2);
        let response = node.handle_append_entries(&request2);

        assert!(response.success);
        assert_eq!(node.log().commit_index(), 2);
    }

    #[test]
    fn test_handle_append_entries_updates_term_and_becomes_follower() {
        let mut node = create_test_node(1);
        node.become_leader();
        assert!(node.is_leader());

        // Receive AppendEntries from new leader with higher term
        let request = AppendEntries::heartbeat(5, 2, 0, 0, 0);
        let response = node.handle_append_entries(&request);

        assert!(response.success);
        assert_eq!(node.current_term(), 5);
        assert_eq!(node.state(), NodeState::Follower);
        assert_eq!(node.leader_id(), Some(2));
    }

    #[test]
    fn test_handle_append_entries_with_log_consistency_check() {
        let mut node = create_test_node(1);

        // First add an entry at index 1
        let entry1 = LogEntry::new(1, 1, b"cmd1".to_vec());
        node.log.append(entry1);

        // Now append at index 2, checking prev_log_index=1, prev_log_term=1
        let entries = vec![LogEntry::new(1, 2, b"cmd2".to_vec())];
        let request = AppendEntries::new(1, 2, 1, 1, entries, 0);
        let response = node.handle_append_entries(&request);

        assert!(response.success);
        assert_eq!(node.log().last_index(), 2);
    }

    #[test]
    fn test_handle_append_entries_fails_on_term_mismatch() {
        let mut node = create_test_node(1);

        // Add an entry at index 1 with term 2
        let entry1 = LogEntry::new(2, 1, b"cmd1".to_vec());
        node.log.append(entry1);

        // Leader claims entry at index 1 has term 1 (wrong!)
        let entries = vec![LogEntry::new(3, 2, b"cmd2".to_vec())];
        let request = AppendEntries::new(3, 2, 1, 1, entries, 0);
        let response = node.handle_append_entries(&request);

        assert!(!response.success);
    }

    // ==================== Leader Election Tests ====================

    #[test]
    fn test_create_vote_request_generates_correct_message() {
        let mut node = create_test_node(1);
        // Add some log entries
        node.log.append(LogEntry::new(3, 1, vec![]));
        node.log.append(LogEntry::new(5, 2, vec![]));

        // Start election (increments term)
        node.start_election();

        // Create vote request
        let request = node.create_vote_request();

        assert_eq!(request.term, 1); // Term should be 1 (0 + 1)
        assert_eq!(request.candidate_id, 1); // Node ID
        assert_eq!(request.last_log_index, 2); // Two entries
        assert_eq!(request.last_log_term, 5); // Last entry's term
    }

    #[test]
    fn test_create_vote_request_with_empty_log() {
        let mut node = create_test_node(2);
        node.start_election();

        let request = node.create_vote_request();

        assert_eq!(request.term, 1);
        assert_eq!(request.candidate_id, 2);
        assert_eq!(request.last_log_index, 0);
        assert_eq!(request.last_log_term, 0);
    }

    #[test]
    fn test_receive_vote_tracks_granted_votes() {
        let mut node = create_test_node(1);
        node.start_election();

        // Receive a vote grant
        let response = RequestVoteResponse::grant(1);
        node.receive_vote(2, &response);

        assert_eq!(node.votes_received(), 2); // Self-vote + 1 grant
    }

    #[test]
    fn test_receive_vote_ignores_denied_votes() {
        let mut node = create_test_node(1);
        node.start_election();

        // Receive a denied vote
        let response = RequestVoteResponse::deny(1);
        node.receive_vote(2, &response);

        assert_eq!(node.votes_received(), 1); // Only self-vote
    }

    #[test]
    fn test_receive_vote_steps_down_on_higher_term() {
        let mut node = create_test_node(1);
        node.start_election();
        assert_eq!(node.state(), NodeState::Candidate);

        // Receive response with higher term
        let response = RequestVoteResponse::deny(5);
        node.receive_vote(2, &response);

        assert_eq!(node.state(), NodeState::Follower);
        assert_eq!(node.current_term(), 5);
    }

    #[test]
    fn test_has_quorum_with_three_node_cluster() {
        let mut node = create_test_node(1);
        node.start_election();

        // 3-node cluster needs 2 votes for majority
        assert!(!node.has_quorum()); // Only self-vote (1)

        let response = RequestVoteResponse::grant(1);
        node.receive_vote(2, &response);

        assert!(node.has_quorum()); // Now have 2 votes
    }

    #[test]
    fn test_has_quorum_with_five_node_cluster() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3, 4, 5],
            ..Default::default()
        };
        let mut node = RaftNode::new(config);
        node.start_election();

        // 5-node cluster needs 3 votes for majority
        assert!(!node.has_quorum()); // 1 vote

        let response = RequestVoteResponse::grant(1);
        node.receive_vote(2, &response);
        assert!(!node.has_quorum()); // 2 votes

        node.receive_vote(3, &response);
        assert!(node.has_quorum()); // 3 votes - majority!
    }

    #[test]
    fn test_cluster_size() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3, 4, 5],
            ..Default::default()
        };
        let node = RaftNode::new(config);

        assert_eq!(node.cluster_size(), 5);
    }

    #[test]
    fn test_start_election_resets_vote_count() {
        let mut node = create_test_node(1);

        // First election
        node.start_election();
        let response = RequestVoteResponse::grant(1);
        node.receive_vote(2, &response);
        assert_eq!(node.votes_received(), 2);

        // Become follower and start new election
        node.become_follower(2, None);
        node.start_election();

        // Vote count should reset to 1 (self-vote only)
        assert_eq!(node.votes_received(), 1);
    }

    #[test]
    fn test_election_full_cycle_becomes_leader() {
        let mut node = create_test_node(1);

        // Start election
        node.start_election();
        assert_eq!(node.state(), NodeState::Candidate);

        // Receive majority votes
        let response = RequestVoteResponse::grant(1);
        node.receive_vote(2, &response);

        // Check quorum and become leader
        if node.has_quorum() {
            node.become_leader();
        }

        assert!(node.is_leader());
        assert_eq!(node.leader_id(), Some(1));
    }

    #[test]
    fn test_election_ignores_stale_term_responses() {
        let mut node = create_test_node(1);
        node.start_election(); // term = 1

        // Receive response for old term
        let response = RequestVoteResponse::grant(0);
        node.receive_vote(2, &response);

        // Should ignore stale response
        assert_eq!(node.votes_received(), 1); // Only self-vote
    }

    // ==================== Heartbeat Mechanism Tests ====================

    #[test]
    fn test_create_heartbeat_for_follower() {
        let mut node = create_test_node(1);
        node.become_leader();

        // Add an entry to the log
        node.propose(b"cmd1".to_vec()).unwrap();

        // Create heartbeat for follower at index 1 in cluster [1, 2, 3]
        let heartbeat = node.create_heartbeat(1); // index 1 corresponds to node 2

        assert_eq!(heartbeat.term, 0); // initial term is 0, become_leader doesn't increment
        assert_eq!(heartbeat.leader_id, 1);
        assert!(heartbeat.entries.is_empty());
    }

    #[test]
    fn test_create_append_entries_for_follower() {
        let mut node = create_test_node(1);
        node.become_leader();

        // Add entries to the log
        node.propose(b"cmd1".to_vec()).unwrap();
        node.propose(b"cmd2".to_vec()).unwrap();

        // Create AppendEntries for a follower that needs entries
        let ae = node.create_append_entries(1, 0, 0); // follower has no entries

        assert_eq!(ae.term, 0);
        assert_eq!(ae.leader_id, 1);
        assert_eq!(ae.prev_log_index, 0);
        assert_eq!(ae.prev_log_term, 0);
        assert_eq!(ae.entries.len(), 2); // Should include both entries
    }

    #[test]
    fn test_handle_append_response_success() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3],
            ..Default::default()
        };
        let mut node = RaftNode::new(config);
        node.become_leader();

        // Propose some commands
        node.propose(b"cmd1".to_vec()).unwrap();
        node.propose(b"cmd2".to_vec()).unwrap();

        // Follower 2 successfully replicated up to index 2
        let response = AppendEntriesResponse::success(0, 2);
        node.handle_append_response(2, &response);

        // Check match_index was updated
        assert_eq!(node.match_index(2), Some(2));
    }

    #[test]
    fn test_handle_append_response_failure_decrements_next_index() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3],
            ..Default::default()
        };
        let mut node = RaftNode::new(config);
        node.become_leader();

        // Propose some commands
        node.propose(b"cmd1".to_vec()).unwrap();
        node.propose(b"cmd2".to_vec()).unwrap();

        // Follower 2 failed - log mismatch
        let response = AppendEntriesResponse::failure(0, 0);
        node.handle_append_response(2, &response);

        // Check next_index was decremented
        assert_eq!(node.next_index(2), Some(1)); // Decremented from 3 to match_index + 1
    }

    #[test]
    fn test_handle_append_response_steps_down_on_higher_term() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3],
            ..Default::default()
        };
        let mut node = RaftNode::new(config);
        node.become_leader();
        assert!(node.is_leader());

        // Follower responds with higher term
        let response = AppendEntriesResponse::failure(5, 0);
        node.handle_append_response(2, &response);

        // Should step down
        assert_eq!(node.state(), NodeState::Follower);
        assert_eq!(node.current_term(), 5);
    }

    #[test]
    fn test_advance_commit_index_on_majority() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3],
            ..Default::default()
        };
        let mut node = RaftNode::new(config);
        node.become_leader();

        // Propose a command
        node.propose(b"cmd1".to_vec()).unwrap();

        // Initially commit_index is 0
        assert_eq!(node.log().commit_index(), 0);

        // Follower 2 replicates the entry
        let response = AppendEntriesResponse::success(0, 1);
        node.handle_append_response(2, &response);

        // Now we have 2 nodes with entry 1 (leader + follower 2)
        // Majority in 3-node cluster is 2, so we can commit
        node.advance_commit_index();

        assert_eq!(node.log().commit_index(), 1);
    }

    #[test]
    fn test_advance_commit_index_requires_majority() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3, 4, 5],
            ..Default::default()
        };
        let mut node = RaftNode::new(config);
        node.become_leader();

        // Propose a command
        node.propose(b"cmd1".to_vec()).unwrap();

        // Only follower 2 replicates (2/5 = not majority)
        let response = AppendEntriesResponse::success(0, 1);
        node.handle_append_response(2, &response);
        node.advance_commit_index();

        assert_eq!(node.log().commit_index(), 0); // Still 0, no majority

        // Follower 3 replicates (3/5 = majority)
        node.handle_append_response(3, &response);
        node.advance_commit_index();

        assert_eq!(node.log().commit_index(), 1); // Now committed
    }

    #[test]
    fn test_advance_commit_index_only_commits_current_term_entries() {
        let config = RaftConfig {
            node_id: 1,
            cluster: vec![1, 2, 3],
            ..Default::default()
        };
        let mut node = RaftNode::new(config);

        // Add entry from term 0 (before becoming leader)
        node.log_mut().append(LogEntry::new(0, 1, b"old".to_vec()));

        // Now become leader (doesn't increment term in our simple impl)
        node.become_leader();

        // Both followers replicate the old entry
        let response = AppendEntriesResponse::success(0, 1);
        node.handle_append_response(2, &response);
        node.handle_append_response(3, &response);

        // In real Raft, we only commit entries from current term
        // For this test, we're checking the entry's term matches leader's term
        node.advance_commit_index();

        // Entry term (0) matches current term (0), so it should be committed
        assert_eq!(node.log().commit_index(), 1);
    }

    #[test]
    fn test_get_next_index_returns_none_for_unknown_peer() {
        let mut node = create_test_node(1);
        node.become_leader();

        // Node 99 is not in the cluster
        assert_eq!(node.next_index(99), None);
    }

    #[test]
    fn test_get_match_index_returns_none_for_unknown_peer() {
        let mut node = create_test_node(1);
        node.become_leader();

        // Node 99 is not in the cluster
        assert_eq!(node.match_index(99), None);
    }

    #[test]
    fn test_leader_state_initialized_correctly() {
        let mut node = create_test_node(1);

        // Add some entries before becoming leader
        node.log_mut().append(LogEntry::new(1, 1, b"cmd".to_vec()));
        node.log_mut().append(LogEntry::new(1, 2, b"cmd".to_vec()));

        node.become_leader();

        // next_index should be last_log_index + 1 = 3 for all followers
        assert_eq!(node.next_index(2), Some(3));
        assert_eq!(node.next_index(3), Some(3));

        // match_index should be 0 for all followers initially
        assert_eq!(node.match_index(2), Some(0));
        assert_eq!(node.match_index(3), Some(0));
    }
}
