//! Shared types for the Exchange-compatible server: configuration and the protocol map.

pub mod config;
pub mod ids;
pub mod managed_resources;
pub mod protocol;

pub use config::Config;
pub use protocol::Protocol;
