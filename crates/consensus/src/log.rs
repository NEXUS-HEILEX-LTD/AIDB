//! Raft log implementation

use serde::{Deserialize, Serialize};

/// A log entry in the Raft log
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LogEntry {
    /// Term when entry was received
    pub term: u64,
    /// Index in the log
    pub index: u64,
    /// Command to apply to state machine
    pub command: Vec<u8>,
}

impl LogEntry {
    /// Create a new log entry
    pub fn new(term: u64, index: u64, command: Vec<u8>) -> Self {
        Self {
            term,
            index,
            command,
        }
    }
}

/// The Raft log
#[derive(Debug, Default)]
pub struct RaftLog {
    /// Log entries
    entries: Vec<LogEntry>,
    /// Index of last committed entry
    commit_index: u64,
    /// Index of last applied entry
    last_applied: u64,
}

impl RaftLog {
    /// Create a new empty log
    pub fn new() -> Self {
        Self::default()
    }

    /// Append an entry to the log
    pub fn append(&mut self, entry: LogEntry) {
        self.entries.push(entry);
    }

    /// Get an entry by index
    pub fn get(&self, index: u64) -> Option<&LogEntry> {
        if index == 0 {
            return None;
        }
        self.entries.get((index - 1) as usize)
    }

    /// Get the last log index
    pub fn last_index(&self) -> u64 {
        self.entries.len() as u64
    }

    /// Get the last log term
    pub fn last_term(&self) -> u64 {
        self.entries.last().map(|e| e.term).unwrap_or(0)
    }

    /// Get the commit index
    pub fn commit_index(&self) -> u64 {
        self.commit_index
    }

    /// Set the commit index
    pub fn set_commit_index(&mut self, index: u64) {
        self.commit_index = index;
    }

    /// Get entries to apply
    pub fn entries_to_apply(&self) -> &[LogEntry] {
        let start = self.last_applied as usize;
        let end = self.commit_index as usize;
        if start < end && end <= self.entries.len() {
            &self.entries[start..end]
        } else {
            &[]
        }
    }

    /// Mark entries as applied
    pub fn mark_applied(&mut self, up_to: u64) {
        self.last_applied = up_to;
    }

    /// Truncate log from index (delete this entry and all following)
    pub fn truncate_from(&mut self, from_index: u64) {
        if from_index == 0 || from_index > self.entries.len() as u64 {
            return;
        }
        self.entries.truncate((from_index - 1) as usize);
        // Adjust commit_index if necessary
        if self.commit_index >= from_index {
            self.commit_index = from_index.saturating_sub(1);
        }
        if self.last_applied >= from_index {
            self.last_applied = from_index.saturating_sub(1);
        }
    }
}
