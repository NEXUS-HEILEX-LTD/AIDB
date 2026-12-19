//! AIDB Consensus Layer
//!
//! A prototype of the Raft state machine. Nothing in AIDB uses it yet, and it can't run a
//! cluster: it keeps its state in memory and has no networking and no timers. It covers:
//! - Roles and terms (Follower/Candidate/Leader)
//! - Voting and counting votes
//! - Appending entries and resolving log conflicts
//! - Tracking the commit index

mod error;
mod log;
mod messages;
mod node;
mod state;

pub use error::*;
pub use log::*;
pub use messages::*;
pub use node::*;
pub use state::*;
