//! AIDB server: the parts of the `aidb` command that are tested on their own
//!
//! - [`data`]: store statistics, export and import (`aidb stats`, `aidb export`,
//!   `aidb import`);
//! - [`tls`]: loading the certificate and key `aidb start --tls-cert --tls-key` serves with.

pub mod data;
pub mod tls;
