//! AIDB Graph Index
//!
//! A prototype of an in-memory graph index. Nothing in AIDB uses it yet: MemQL's FOLLOW walks
//! the relations stored on each memory, and the MCP server has its own relation store.
//!
//! Features:
//! - Directed edges with relation types
//! - Adjacency list representation
//! - Graph traversal (BFS, DFS)
//! - Edge filtering by type
//! - Thread-safe operations

pub mod edge;
pub mod index;

pub use edge::*;
pub use index::*;
