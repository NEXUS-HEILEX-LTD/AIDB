//! Consensus error types

use thiserror::Error;

/// Consensus errors
#[derive(Error, Debug)]
pub enum ConsensusError {
    /// Not the leader
    #[error("Not the leader")]
    NotLeader,

    /// Network error
    #[error("Network error: {0}")]
    Network(String),

    /// Storage error
    #[error("Storage error: {0}")]
    Storage(String),

    /// Timeout
    #[error("Operation timed out")]
    Timeout,

    /// Invalid state
    #[error("Invalid state: {0}")]
    InvalidState(String),
}

/// Result type for consensus operations
pub type ConsensusResult<T> = Result<T, ConsensusError>;
