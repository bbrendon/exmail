//! Mail routing configuration shared by the transport (`ex-smtp`) and the shell: Send Connectors and how the
//! transport picks one for a recipient domain.

pub mod accepteddomain;
pub mod config;
pub mod connector;
mod dsn_short;
pub mod journal;
pub mod protocollog;
pub mod receive;
pub mod remotedomain;
pub mod report;
pub mod rules;
pub mod tracking;

pub use connector::{
    AddressSpace, AuthMechanism, QueueKey, Route, SendConnector, TlsAuthLevel, find_best_connector,
    queue_key,
};
