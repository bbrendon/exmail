//! The SMTP receive and send protocol logs of the transport: which log directory a session writes to and what the
//! rows say. The files, the format and the retention are `ex_directory::transport::protocollog`.
//!
//! A receive connector logs under its transport service (`Logs\FrontEnd\ProtocolLog`
//! for a Front End Transport connector, `Logs\Hub\ProtocolLog` for a hub one), Send connectors under `Hub`.

use ex_directory::transport::protocollog::{self, Kind, Limits, LogSession, ProtocolLog, Role};
use ex_http::AppState;
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

/// What a receive session needs to open its log: the connector's id (`<SERVER>\<name>`, the `Identity`) and the
/// service it belongs to. Present only when the connector's `ProtocolLoggingLevel` is `Verbose`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub connector_id: String,
    pub role: Role,
}

/// The log of a directory. One writer per directory, so that rows of concurrent sessions do not interleave.
pub(crate) fn log(state: &AppState, role: Role, kind: Kind) -> Arc<ProtocolLog> {
    static LOGS: OnceLock<Mutex<HashMap<PathBuf, Arc<ProtocolLog>>>> = OnceLock::new();
    let dir = protocollog::default_dir(&state.config.data_dir, role, kind);
    LOGS.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(dir.clone())
        .or_insert_with(|| ProtocolLog::open(dir, kind, Limits::default()))
        .clone()
}

/// The session of a receive connection (`RECV` log); inert without a target.
pub(crate) fn receive_session(state: &AppState, target: Option<&Target>, remote: SocketAddr, local: SocketAddr) -> LogSession {
    match target {
        Some(t) => log(state, t.role, Kind::Receive).session(&t.connector_id, protocollog::next_session_id(), Some(remote), Some(local), true),
        None => LogSession::off(),
    }
}

/// The session of an outbound connection (`SEND` log) of a Send connector; its local end is learned on connect.
pub(crate) fn send_session(state: &AppState, connector: Option<&ex_directory::transport::SendConnector>, remote: SocketAddr) -> LogSession {
    match connector {
        Some(c) if c.protocol_logging_verbose => log(state, Role::Hub, Kind::Send).session(&c.name, protocollog::next_session_id(), Some(remote), None, true),
        _ => LogSession::off(),
    }
}

/// Flushes every log of this process (tests, shutdown).
#[cfg(test)]
pub(crate) fn flush_all(state: &AppState) {
    for role in [Role::FrontEnd, Role::Hub] {
        for kind in [Kind::Receive, Kind::Send] {
            if protocollog::default_dir(&state.config.data_dir, role, kind).exists() {
                log(state, role, kind).flush();
            }
        }
    }
}

/// `Util.FormatTlsSuccessResult` for a negotiated rustls session: Schannel's names of the protocol and algorithms.
/// `version` is `TLS1_2` / `TLS1_3`, `cipher` the suite name (`TLS_AES_256_GCM_SHA384`,
/// `TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384`, ...).
pub(crate) fn tls_line(version: &str, cipher: &str, server: bool) -> String {
    let side = if server { "SERVER" } else { "CLIENT" };
    let proto = if version == "TLS1_3" { "SP_PROT_TLS1_3" } else { "SP_PROT_TLS1_2" };
    let (bulk, bits) = if cipher.contains("AES_256") {
        ("CALG_AES_256", 256)
    } else if cipher.contains("AES_128") {
        ("CALG_AES_128", 128)
    } else {
        ("CALG_CHACHA20_POLY1305", 256)
    };
    // AEAD suites have no separate MAC; Schannel reports the hash of the suite with strength 0.
    let mac = if cipher.ends_with("SHA384") { "CALG_SHA_384" } else { "CALG_SHA_256" };
    format!(
        "TLS protocol {proto}_{side} negotiation succeeded using bulk encryption algorithm {bulk} with strength {bits} bits, MAC hash algorithm {mac} with strength 0 bits and key exchange algorithm CALG_ECDH_EPHEM with strength 256 bits"
    )
}

/// [`tls_line`] of a client session (the outbound connection).
pub(crate) fn client_tls_line(c: &tokio_rustls::rustls::ClientConnection) -> String {
    use tokio_rustls::rustls::ProtocolVersion;
    let version = if c.protocol_version() == Some(ProtocolVersion::TLSv1_3) { "TLS1_3" } else { "TLS1_2" };
    let cipher = c.negotiated_cipher_suite().map_or_else(String::new, |s| format!("{:?}", s.suite()));
    tls_line(version, &cipher, false)
}

/// `SmtpInSessionUtils.FormatTimeSpan`: `0.00:00:05`.
pub(crate) fn time_span(d: std::time::Duration) -> String {
    let s = d.as_secs();
    format!("{}.{:02}:{:02}:{:02}", s / 86400, s / 3600 % 24, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn tls_row_uses_schannel_names() {
        assert_eq!(
            tls_line("TLS1_2", "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384", true),
            "TLS protocol SP_PROT_TLS1_2_SERVER negotiation succeeded using bulk encryption algorithm CALG_AES_256 with strength 256 bits, MAC hash algorithm CALG_SHA_384 with strength 0 bits and key exchange algorithm CALG_ECDH_EPHEM with strength 256 bits"
        );
        assert!(tls_line("TLS1_3", "TLS_AES_128_GCM_SHA256", false).starts_with("TLS protocol SP_PROT_TLS1_3_CLIENT negotiation succeeded using bulk encryption algorithm CALG_AES_128 with strength 128 bits, MAC hash algorithm CALG_SHA_256"));
    }

    #[test]
    fn tarpit_interval_is_a_timespan() {
        assert_eq!(time_span(std::time::Duration::from_secs(5)), "0.00:00:05");
        assert_eq!(time_span(std::time::Duration::from_secs(90_061)), "1.01:01:01");
    }
}
