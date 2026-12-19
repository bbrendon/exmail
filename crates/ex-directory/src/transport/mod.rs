//! Mail routing configuration shared by the transport (`ex-smtp`) and the shell: Send Connectors and how the
//! transport picks one for a recipient domain.

pub mod config;
pub mod connector;
pub mod protocollog;
pub mod receive;
pub mod remotedomain;
pub mod rules;
pub mod tracking;

pub use connector::{
    AddressSpace, AuthMechanism, QueueKey, Route, SendConnector, TlsAuthLevel, find_best_connector,
    queue_key,
};
