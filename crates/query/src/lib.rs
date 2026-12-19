//! AIDB Query Planner
//!
//! Unified query planner that compiles different query types
//! (SQL+AI, vector search, graph traversal) into execution plans.

pub mod error;
pub mod executor;
pub mod parser;
pub mod plan;

pub use error::*;
pub use executor::*;
pub use parser::*;
pub use plan::*;
// parser and plan both define CompareOp; the crate root exposes the parser's (query AST)
// one, and the plan's stays available as plan::CompareOp
pub use parser::CompareOp;
