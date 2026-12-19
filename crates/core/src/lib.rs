//! AIDB Core - Fundamental types for the AI-native database
//!
//! This crate defines the core abstractions:
//! - MemoryObject: The universal data container
//! - Scope: Hierarchical memory tiers (Agent → Team → Org → Global)
//! - Agent: Entity with identity and capabilities
//! - Modality: Data type classification

mod error;
mod types;

pub use error::*;
pub use types::*;
