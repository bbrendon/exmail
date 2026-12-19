//! Listeners for the bindings of Receive connectors beyond the fixed `[listen]` ones.
//!
//! The transport service listens on the `Bindings` of every enabled Receive connector of its role
//! (`Util.BindingsFromReceiveConnectors`, `SmtpInServer.ProcessReceiveConnectors`) and follows connector changes without a
//! restart: `ReceiveConnectorConfiguration.Builder` registers for AD change notifications of the local server's connectors
//! (`RegisterForLocalServerReceiveConnectorNotifications`), the reload hands the new bindings to `TcpListener.SetBindings`.
//! The cmdlets of exmail run in another process, so the stored connectors are read again every `poll` interval instead.
//!
//! What this task does not listen on: the ports the `[listen]` listeners stand for (25, 587, 465: see `receive::admit`), and
//! the two connectors that only carry Exchange's internal hop between the Front End and the Hub Transport service ("Default
//! <server>" on 2525 and "Outbound Proxy Frontend <server>" on 717): exmail is one process, nothing proxies to them.

use crate::{Limits, receive};
use ex_directory::transport::receive::{
    self as rc, ReceiveConnector, machine_name, parse_binding,
};
use ex_http::AppState;
use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::{AbortHandle, JoinSet};

/// The ports of the `[listen]` listeners (Default Frontend, Client Frontend, Client Proxy).
const FIXED_PORTS: [u16; 3] = [25, 587, 465];

/// How often a running server reads the connectors again (`serve_connectors`).
pub const POLL_INTERVAL: Duration = Duration::from_secs(10);

/// The endpoints the stored connectors need a listener on.
pub fn endpoints(all: &[ReceiveConnector], hostname: &str) -> Vec<SocketAddr> {
    let m = machine_name(hostname);
    let hop = [format!("Default {m}"), format!("Outbound Proxy Frontend {m}")];
    let mut set: BTreeSet<SocketAddr> = BTreeSet::new();
    for c in all.iter().filter(|c| c.enabled && !hop.iter().any(|h| h.eq_ignore_ascii_case(&c.name))) {
        for b in &c.bindings {
            let Ok((ip, port)) = parse_binding(b) else { continue };
            if port != 0 && !FIXED_PORTS.contains(&port) {
                set.insert(SocketAddr::new(ip, port));
            }
        }
    }
    let wild = |a: &SocketAddr| {
        let any = if a.is_ipv4() { IpAddr::V4(Ipv4Addr::UNSPECIFIED) } else { IpAddr::V6(Ipv6Addr::UNSPECIFIED) };
        SocketAddr::new(any, a.port())
    };
    set.iter().filter(|a| a.ip().is_unspecified() || !set.contains(&wild(a))).copied().collect()
}

/// Binds one endpoint. An IPv6 socket takes IPv6 only, so `0.0.0.0:p` and `[::]:p` can both be bound (Windows' default,
/// which Exchange's `TcpListener.CreateListenSocket` relies on).
fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if addr.is_ipv6() {
        s.set_only_v6(true)?;
    }
    s.set_reuse_address(true)?;
    s.set_nonblocking(true)?;
    s.bind(&addr.into())?;
    s.listen(1024)?;
    TcpListener::from_std(s.into())
}

/// Keeps one listener per endpoint of the stored connectors until `stop`: listeners of new bindings open, those of removed or
/// disabled ones close (sessions already running go on), unchanged ones stay. A binding that cannot be opened is logged and
/// tried again at the next change of the connectors, as `TcpListener.SetBindings(invokeDelegateOnFailure: false)` does on a
/// reload. Each connection is mapped to its connector by the local endpoint and the client address (`receive::admit`).
pub async fn serve_connectors(state: AppState, poll: Duration, mut stop: tokio::sync::watch::Receiver<bool>) -> anyhow::Result<()> {
    let gate = Arc::new(receive::Gate::default());
    let mut open: HashMap<SocketAddr, AbortHandle> = HashMap::new();
    let mut set: JoinSet<SocketAddr> = JoinSet::new();
    let mut seen: Option<Option<Vec<ReceiveConnector>>> = None;
    let mut tick = tokio::time::interval(poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            Some(done) = set.join_next() => {
                // An accept loop ended (socket error): the endpoint is no longer served until the next change.
                if let Ok(addr) = done {
                    open.remove(&addr);
                }
                continue;
            }
            _ = crate::stopped(&mut stop) => {
                set.shutdown().await;
                return Ok(());
            }
        }
        let stored = match rc::stored(&state.store).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "receive connectors unreadable, keeping the current listeners");
                continue;
            }
        };
        if seen.as_ref() == Some(&stored) {
            continue;
        }
        // While the connectors were never changed, the defaults apply: they have no binding outside `[listen]`.
        let want = stored.as_deref().map(|all| endpoints(all, &state.config.hostname)).unwrap_or_default();
        seen = Some(stored);
        let gone: Vec<SocketAddr> = open.keys().filter(|a| !want.contains(a)).copied().collect();
        for addr in gone {
            if let Some(h) = open.remove(&addr) {
                h.abort();
                tracing::info!(%addr, "SMTP receive connector binding closed");
            }
        }
        while open.len() < set.len() {
            if let Some(Ok(addr)) = set.join_next().await {
                open.remove(&addr);
            }
        }
        for addr in want {
            if open.contains_key(&addr) {
                continue;
            }
            match bind(addr) {
                Ok(l) => {
                    tracing::info!(%addr, "SMTP listening (receive connector binding)");
                    let (state, stop, gate) = (state.clone(), stop.clone(), gate.clone());
                    let h = set.spawn(async move {
                        if let Err(e) = crate::accept_loop(l, state, None, Limits::default(), stop, gate).await {
                            tracing::warn!(%addr, error = %e, "SMTP receive connector listener stopped");
                        }
                        addr
                    });
                    open.insert(addr, h);
                }
                Err(e) => tracing::warn!(%addr, error = %e, "cannot open the binding of a receive connector"),
            }
        }
    }
}

/// The session behaviour of a connection that a connector listener accepted: mail from other servers where the
/// connector grants `AnonymousUsers` or treats its clients as externally secured servers (`ExternalAuthoritative`),
/// else client submission. A connector without `Tls` in its `AuthMechanism` offers no STARTTLS
/// (`Session::can_starttls`); none of them is implicit TLS.
pub(crate) fn mode_of(c: &ReceiveConnector) -> crate::Mode {
    if c.permission_groups & rc::perm::ANONYMOUS_USERS != 0 || c.auth_mechanism & rc::auth::EXTERNAL_AUTHORITATIVE != 0 {
        crate::Mode::Relay
    } else {
        crate::Mode::Submission
    }
}

#[cfg(test)]
mod unit {
    use super::*;
    use ex_directory::transport::receive::auth;

    fn conn(name: &str, bindings: &[&str], enabled: bool) -> ReceiveConnector {
        let mut c = ReceiveConnector::new(name, "mail.example.test");
        c.bindings = bindings.iter().map(|s| (*s).to_owned()).collect();
        c.enabled = enabled;
        c.auth_mechanism = auth::TLS;
        c
    }

    #[test]
    fn endpoints_follow_the_enabled_connectors_and_the_wildcards() {
        let all = rc::defaults("mail.example.test");
        assert!(endpoints(&all, "mail.example.test").is_empty(), "the defaults need only [listen]");
        let mut all = all;
        all.push(conn("Scanners", &["0.0.0.0:2526", "10.0.0.5:2526", "[::1]:2526"], true));
        all.push(conn("Apps", &["10.0.0.5:2527", "10.0.0.5:2527"], true));
        all.push(conn("Off", &["0.0.0.0:2528"], false));
        let got: Vec<String> = endpoints(&all, "mail.example.test").iter().map(ToString::to_string).collect();
        assert_eq!(got, ["0.0.0.0:2526", "10.0.0.5:2527", "[::1]:2526"]);
    }

    #[tokio::test]
    async fn ipv4_and_ipv6_wildcards_of_one_port_both_bind() {
        let v4 = bind("0.0.0.0:0".parse().unwrap()).unwrap();
        let port = v4.local_addr().unwrap().port();
        // A host without IPv6 cannot open any IPv6 socket; there is nothing to check then.
        if std::net::TcpListener::bind("[::1]:0").is_err() {
            return;
        }
        bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port)).unwrap();
    }
}
