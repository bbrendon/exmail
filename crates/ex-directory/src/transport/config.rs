//! `TransportConfig`: the organization-wide transport settings (`TransportConfigContainer`).
//!
//! The values a new organization has are those of the lab
//! (`Get-TransportConfig`, analysis/live/config-server.txt).

use ex_store::{Loaded, Shape};
use ex_store::Store;
use serde::{Deserialize, Serialize};

const KEY: &str = "transport_config";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransportConfig {
    /// Bytes; `None`: Unlimited.
    pub max_receive_size: Option<u64>,
    pub max_send_size: Option<u64>,
    /// `None`: Unlimited.
    pub max_recipient_envelope_limit: Option<u32>,
    /// `IPRange`s as shown.
    pub internal_smtp_servers: Vec<String>,
    pub rfc2231_encoding_enabled: bool,
    pub external_postmaster_address: Option<String>,
    /// Seconds.
    pub max_dumpster_time: u64,
    pub open_domain_routing_enabled: bool,
    /// `JournalingReportNdrTo`: where undeliverable journal reports go and the sender of every report; `None` is the null
    /// address `<>` (the default).
    #[serde(default)]
    pub journaling_report_ndr_to: Option<String>,
}

impl Default for TransportConfig {
    fn default() -> Self {
        TransportConfig {
            max_receive_size: Some(ex_store::DEFAULT_ORG_MESSAGE_SIZE),
            max_send_size: Some(ex_store::DEFAULT_ORG_MESSAGE_SIZE),
            max_recipient_envelope_limit: Some(500),
            internal_smtp_servers: Vec::new(),
            rfc2231_encoding_enabled: false,
            external_postmaster_address: None,
            max_dumpster_time: 7 * 86400,
            open_domain_routing_enabled: false,
            journaling_report_ndr_to: None,
        }
    }
}

pub async fn load(store: &Store) -> ex_store::Result<TransportConfig> {
    Ok(match store.dir_meta(KEY).await? {
        Some(json) => serde_json::from_str(&json)
            .map_err(|e| ex_store::Error::Invalid(format!("transport config: {e}")))?,
        None => TransportConfig::default(),
    })
}

/// The configuration, to be changed and given to [`save`].
pub async fn edit(store: &Store) -> ex_store::Result<Loaded<TransportConfig>> {
    Ok(Loaded::read(load(store).await?))
}

/// Replaces the whole configuration (a first write; a writer that read it first uses [`save_changes`]).
pub async fn save(store: &Store, c: &TransportConfig) -> ex_store::Result<()> {
    let json = serde_json::to_string(c).map_err(|e| ex_store::Error::Invalid(e.to_string()))?;
    store.set_dir_meta(KEY, Some(&json)).await
}

pub async fn save_changes(store: &Store, c: &Loaded<TransportConfig>) -> ex_store::Result<()> {
    store.save_dir_meta(KEY, c, Shape::Record(&[]), None).await.map(drop)
}
