//! Raft state machine

/// Raft node state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeState {
    /// Follower state - passive, receives updates from leader
    #[default]
    Follower,
    /// Candidate state - actively seeking votes
    Candidate,
    /// Leader state - handles all client requests
    Leader,
}

/// Persistent state on all servers
#[derive(Debug, Clone, Default)]
pub struct PersistentState {
    /// Latest term server has seen
    pub current_term: u64,
    /// CandidateId that received vote in current term
    pub voted_for: Option<u64>,
}

impl PersistentState {
    /// Create new persistent state
    pub fn new() -> Self {
        Self::default()
    }

    /// Increment term and clear vote
    pub fn increment_term(&mut self) {
        self.current_term += 1;
        self.voted_for = None;
    }

    /// Update term if newer
    pub fn update_term(&mut self, term: u64) {
        if term > self.current_term {
            self.current_term = term;
            self.voted_for = None;
        }
    }

    /// Record a vote
    pub fn vote_for(&mut self, candidate_id: u64) {
        self.voted_for = Some(candidate_id);
    }
}

/// Volatile state on leaders
#[derive(Debug, Clone, Default)]
pub struct LeaderState {
    /// For each server, index of next log entry to send
    pub next_index: Vec<u64>,
    /// For each server, index of highest log entry known to be replicated
    pub match_index: Vec<u64>,
}

impl LeaderState {
    /// Initialize leader state for a cluster
    pub fn new(cluster_size: usize, last_log_index: u64) -> Self {
        Self {
            next_index: vec![last_log_index + 1; cluster_size],
            match_index: vec![0; cluster_size],
        }
    }
}
