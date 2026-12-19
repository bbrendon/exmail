//! The Receive connector settings that apply to a connection.
//!
//! Client Frontend, 465 by Client Proxy. The connectors are read when a connection is accepted, so `Set-ReceiveConnector`
//! takes effect for the next connection, as it does in Exchange after the configuration cache reloads. While the
//! connectors were never changed, the built-in limits (equal to the default connectors) apply to what tests and callers
//! set in [`Limits`]; the throttling settings of the default connectors apply in any case.

use crate::{Limits, Mode};
use ex_directory::transport::receive::{self, Listener, Mapping, ReceiveConnector};
use ex_http::AppState;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What to do with a connection once the connector is known.
pub(crate) struct Admission {
    pub limits: Limits,
    /// Counts the connection against the connector until the session ends.
    pub guard: Option<ConnGuard>,
    /// A reply that refuses the connection (`421 4.3.2 ...`): sent instead of the banner, then the socket closes.
    pub refuse: Option<String>,
    /// The session behaviour the matched connector asks for (`listeners::mode_of`); `None` when no connector matched.
    pub mode: Option<Mode>,
}

/// The port of Exchange's default connector that a `[listen]` listener stands for, whatever port it is bound to.
pub(crate) fn fixed_port(mode: Mode) -> u16 {
    receive::listener_port(match mode {
        Mode::Relay => Listener::Relay,
        Mode::Submission => Listener::Submission,
        Mode::Submissions => Listener::Submissions,
    })
}

/// Picks the connector of a connection on `port` and applies its settings; `None` when Exchange does not listen (all the
/// connectors of the port are disabled, or, on a connector listener (`bound_only`), none is bound to it any more).
pub(crate) async fn admit(state: &AppState, port: u16, bound_only: bool, base: Limits, local: IpAddr, peer: IpAddr, gate: &Arc<Gate>) -> Option<Admission> {
    let stored = match receive::stored(&state.store).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "receive connectors unreadable, using the built-in limits");
            None
        }
    };
    let customized = stored.is_some();
    let all = stored.unwrap_or_else(|| receive::defaults(&state.config.hostname));
    let c = match receive::map_connection(&all, port, local, peer) {
        Mapping::Connector(c) => c,
        Mapping::NotListening => return None,
        Mapping::Unbound if bound_only => return None,
        Mapping::NoMatch => {
            let refuse = Some("421 4.3.2 Service not available".to_owned());
            return Some(Admission { limits: Limits { gate: Some(gate.clone()), ..base }, guard: None, refuse, mode: None });
        }
        Mapping::Unbound => return Some(Admission { limits: Limits { gate: Some(gate.clone()), ..base }, guard: None, refuse: None, mode: None }),
    };
    let mode = Some(crate::listeners::mode_of(c));
    let mut limits = if customized { from_connector(c, base) } else { base };
    limits.require_tls = c.require_tls;
    limits.enable_auth_gssapi = c.enable_auth_gssapi;
    limits.fqdn = c.fqdn.clone();
    limits.gate = Some(gate.clone());
    // The session's protocol log is opened with `ReceiveConnector.Id` and `ProtocolLoggingLevel`.
    limits.protocol_log = c.protocol_logging_verbose.then(|| crate::ProtocolLogTarget {
        connector_id: format!("{}\\{}", receive::machine_name(&state.config.hostname), c.name),
        role: ex_directory::transport::protocollog::Role::of_connector(&c.transport_role),
    });
    if !customized && !limits.default_throttling {
        return Some(Admission { limits, guard: None, refuse: None, mode });
    }
    limits.message_rate_limit = c.message_rate_limit;
    limits.message_rate_source = c.message_rate_source;
    let (guard, over_total, over_source) = gate.add(c, peer.to_canonical());
    let server = &state.config.hostname;
    let refuse = if over_total {
        Some(format!("421 4.3.2 The maximum number of concurrent server connections has exceeded a limit, closing transmission channel ({server})"))
    } else if over_source {
        Some(format!("421 4.3.2 The maximum number of concurrent server connections has exceeded a per-source limit, closing transmission channel ({server})"))
    } else {
        None
    };
    Some(Admission { limits, guard: Some(guard), refuse, mode })
}

/// The protocol limits of one connector.
fn from_connector(c: &ReceiveConnector, base: Limits) -> Limits {
    let max_recipients = c.max_recipients_per_message as usize;
    Limits {
        max_message_size: usize::try_from(c.max_message_size).unwrap_or(usize::MAX),
        max_header_size: usize::try_from(c.max_header_size).unwrap_or(usize::MAX),
        max_recipients_relay: max_recipients,
        max_recipients_submission: max_recipients,
        idle_timeout: Duration::from_secs(c.connection_inactivity_timeout),
        session_timeout: Duration::from_secs(c.connection_timeout),
        max_auth_failures: c.max_logon_failures,
        max_protocol_errors: c.max_protocol_errors.unwrap_or(0),
        tarpit: Duration::from_secs(c.tarpit_interval),
        banner: c.banner.clone(),
        auth_mechanism: Some(c.auth_mechanism),
        permission_groups: Some(c.permission_groups),
        permissions: Some(c.initial_permissions()),
        size_mode: c.size_enabled,
        ..base
    }
}

/// Connection counts per connector and the message rate per client address.
#[derive(Debug, Default)]
pub struct Gate {
    conns: Mutex<HashMap<String, Table>>,
    rate: Mutex<HashMap<IpAddr, Bucket>>,
}

#[derive(Debug, Default)]
struct Table {
    total: u32,
    per_ip: HashMap<IpAddr, u32>,
}

#[derive(Debug)]
struct Bucket {
    tokens: u32,
    reset: Instant,
}

/// Held for the life of a session; the connection leaves the connector's table when it drops.
pub(crate) struct ConnGuard {
    gate: Arc<Gate>,
    connector: String,
    ip: IpAddr,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let mut conns = self.gate.conns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = conns.get_mut(&self.connector) {
            t.total = t.total.saturating_sub(1);
            if let Some(n) = t.per_ip.get_mut(&self.ip) {
                *n -= 1;
                if *n == 0 {
                    t.per_ip.remove(&self.ip);
                }
            }
        }
    }
}

/// `TokenRateLimiter.IsIdle`: a minute since the last reset.
const WINDOW: Duration = Duration::from_secs(60);

impl Gate {
    /// Counts a new connection; the count includes it. Returns whether the connector's total and per-source limits are
    /// exceeded.
    fn add(self: &Arc<Self>, c: &ReceiveConnector, ip: IpAddr) -> (ConnGuard, bool, bool) {
        let (total, from_ip) = {
            let mut conns = self.conns.lock().unwrap_or_else(|e| e.into_inner());
            let t = conns.entry(c.name.clone()).or_default();
            t.total += 1;
            let n = t.per_ip.entry(ip).or_insert(0);
            *n += 1;
            (t.total, *n)
        };
        let (over_total, over_source) = thresholds(c, from_ip, total);
        (ConnGuard { gate: self.clone(), connector: c.name.clone(), ip }, over_total, over_source)
    }

    /// Whether the message of `ip` is over the rate limit (messages per minute). A port of `TokenRateLimiter`: every
    /// call takes a token, the first token over the limit in a window that is a minute old starts a new window.
    pub(crate) fn throttled(&self, ip: IpAddr, limit: Option<u32>) -> bool {
        let limit = limit.map_or(i64::from(i32::MAX), i64::from);
        let now = Instant::now();
        let mut rate = self.rate.lock().unwrap_or_else(|e| e.into_inner());
        if rate.len() > 1024 {
            rate.retain(|_, b| now.duration_since(b.reset) < WINDOW);
        }
        let b = rate.entry(ip.to_canonical()).or_insert(Bucket { tokens: 0, reset: now });
        b.tokens = b.tokens.saturating_add(1);
        if i64::from(b.tokens) <= limit {
            return false;
        }
        if now.duration_since(b.reset) >= WINDOW {
            *b = Bucket { tokens: 1, reset: now };
            return false;
        }
        true
    }
}

/// `(max connections exceeded, per-source limit exceeded)` for a connection that is the `from_ip`-th of its client and
/// the `total`-th of the connector (both counting the new one).
fn thresholds(c: &ReceiveConnector, from_ip: u32, total: u32) -> (bool, bool) {
    let over_total = c.max_inbound_connection.is_some_and(|m| total > m);
    let mut over_source = c.max_inbound_connection_per_source.is_some_and(|m| from_ip > m);
    let pct = c.max_inbound_connection_percentage_per_source;
    if !over_source && pct < 100 {
        if pct == 0 {
            over_source = true;
        } else if let Some(max) = c.max_inbound_connection {
            let avail = f64::from(max) - f64::from(total);
            over_source = f64::from(from_ip) > (avail * f64::from(pct) / 100.0).ceil();
        }
    }
    (over_total, over_source)
}

#[cfg(test)]
mod unit {
    use super::*;

    fn conn(max: Option<u32>, per: Option<u32>, pct: u32) -> ReceiveConnector {
        let mut c = ReceiveConnector::new("c", "x.test");
        c.max_inbound_connection = max;
        c.max_inbound_connection_per_source = per;
        c.max_inbound_connection_percentage_per_source = pct;
        c
    }

    #[test]
    fn thresholds_follow_the_stub() {
        // Total: strictly more than the maximum.
        assert_eq!(thresholds(&conn(Some(2), None, 100), 1, 2), (false, false));
        assert_eq!(thresholds(&conn(Some(2), None, 100), 1, 3), (true, false));
        // Per source.
        assert_eq!(thresholds(&conn(None, Some(1), 100), 2, 2), (false, true));
        // Percentage of the free connections, rounded up: 10 max, 8 in use, 2 free, 50% = 1.
        assert_eq!(thresholds(&conn(Some(10), None, 50), 1, 8), (false, false));
        assert_eq!(thresholds(&conn(Some(10), None, 50), 2, 8), (false, true));
        // 0 percent: always; without a total limit the percentage cannot be evaluated.
        assert_eq!(thresholds(&conn(None, None, 0), 1, 1), (false, true));
        assert_eq!(thresholds(&conn(None, None, 50), 9, 9), (false, false));
    }

    #[test]
    fn rate_limiter_counts_a_window() {
        let g = Gate::default();
        let ip: IpAddr = "10.0.0.1".parse().unwrap();
        assert!(!g.throttled(ip, Some(2)));
        assert!(!g.throttled(ip, Some(2)));
        assert!(g.throttled(ip, Some(2)));
        // Another client has its own tokens; a limit of 0 throttles always; unlimited never.
        assert!(!g.throttled("10.0.0.2".parse().unwrap(), Some(2)));
        assert!(g.throttled("10.0.0.3".parse().unwrap(), Some(0)));
        assert!(!g.throttled("10.0.0.4".parse().unwrap(), None));
    }
}
