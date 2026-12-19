//! Tiered Blob Storage
//!
//! Multi-tier storage for large objects:
//! - Hot: Local NVMe/SSD for frequently accessed blobs
//! - Warm: Local HDD or network storage for less frequent
//! - Cold: Object storage (S3-compatible) for archival
//!
//! Automatic tier management based on access patterns.

pub mod hot;
pub mod manager;
pub mod tier;

pub use hot::*;
pub use manager::*;
pub use tier::*;
