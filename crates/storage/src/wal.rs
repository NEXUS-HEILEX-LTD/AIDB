//! Write-Ahead Log (WAL) - Append-only log engine
//!
//! The WAL is the source of truth for all writes. It provides:
//! - Durability: All writes are fsynced before acknowledgment
//! - Recovery: Can replay log to reconstruct state
//! - Ordering: Monotonic sequence numbers for consistency

pub mod entry;
pub mod reader;
pub mod segment;
pub mod writer;

pub use entry::*;
pub use reader::*;
pub use segment::*;
pub use writer::*;
