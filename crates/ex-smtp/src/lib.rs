//! SMTP front end: receive (25 relay, 587 / 465 submission), local delivery, durable outbound queue.
//! See analysis/14-smtp-imap-pop.md section 2.

mod agent_loop;
pub mod assist;
mod autoreply;
mod inbox_rules;
pub use inbox_rules::mailbox_zone;
mod journal;
pub mod moderation;
mod focused;
pub mod forward;
pub mod rtf_html;
pub mod template_body;
mod delivery;
pub mod deferred;
pub mod antispam;
pub mod dkim;
mod dns;
mod dsn;
mod eight_to_seven;
mod email_auth;
pub mod receipts;
mod mime;
mod tnef;
mod rule_message;
mod outbound;
pub use outbound::{accept_language, sender_as_from};
mod protolog;
mod queue;
mod listeners;
mod receive;
mod route;
mod session;
mod track;
mod transport_rules;
#[cfg(test)]
mod mockdns;
#[cfg(test)]
mod tests;

use ex_http::AppState;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::Semaphore,
};

pub use listeners::{POLL_INTERVAL as CONNECTOR_POLL_INTERVAL, endpoints as connector_endpoints, serve_connectors};
pub use protolog::Target as ProtocolLogTarget;
pub use queue::{QueueOptions, Router};

/// Which kind of listener this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Port 25: inbound from other servers (anonymous; STARTTLS offered).
    Relay,
    /// Port 587: client submission (STARTTLS, then AUTH required).
    Submission,
    /// Port 465: client submission over implicit TLS (AUTH required).
    Submissions,
}

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub(crate) type BoxIo = Box<dyn Io>;

/// Protocol limits (defaults follow the Exchange receive connector defaults, report section 2.2).
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_message_size: usize,
    pub max_header_size: usize,
    pub max_recipients_relay: usize,
    pub max_recipients_submission: usize,
    pub idle_timeout: Duration,
    pub session_timeout: Duration,
    pub max_auth_failures: u32,
    /// Receive connector `MaxProtocolErrors` (Exchange setup creates every connector with 5; 0 = unlimited).
    pub max_protocol_errors: u32,
    /// Delay before answering a failed logon or a rejected recipient (Exchange `TarpitInterval`, 5 s).
    pub tarpit: Duration,
    pub max_connections: usize,
    /// Receive connector `Banner` (`220 ...`; empty: Exchange's `<fqdn> Microsoft ESMTP MAIL Service ready at <date>`).
    pub banner: String,
    /// Receive connector `AuthMechanism` flags (`ex_directory::transport::receive::auth`); `None`: the built-in set.
    pub auth_mechanism: Option<u32>,
    /// Receive connector `PermissionGroups`; `None`: the built-in rule (anonymous mail only on port 25).
    pub permission_groups: Option<u32>,
    /// The SMTP rights (`receive::right`) a session has before it authenticates: those of `ANONYMOUS LOGON`, or of
    /// `Externally Secured Servers` on an `ExternalAuthoritative` connector. `None`: the built-in rule.
    pub permissions: Option<u32>,
    /// Receive connector `SizeEnabled`: 0 Disabled (no `SIZE`), 1 Enabled (`SIZE n`), 2 EnabledWithoutValue (`SIZE`).
    pub size_mode: u8,
    /// Receive connector `RequireTLS`: `MAIL FROM` needs TLS first.
    pub require_tls: bool,
    /// Receive connector `EnableAuthGSSAPI`: `GSSAPI` is on the `AUTH` line (with Integrated authentication).
    pub enable_auth_gssapi: bool,
    /// Receive connector `Fqdn`: the name of the banner and the `HELO`/`EHLO` greeting (empty: the server's).
    pub fqdn: String,
    /// Receive connector `MessageRateLimit` per minute (`None`: unlimited) and `MessageRateSource` (0 None, 1 IPAddress,
    /// 2 User, 3 All). The default source is `None`, so a listener without connector settings does not throttle.
    pub message_rate_limit: Option<u32>,
    pub message_rate_source: u32,
    /// Apply the throttling (connection counts, message rate) of the default connectors while the connectors were never
    /// changed; connectors an administrator stored always apply.
    pub default_throttling: bool,
    /// The message rate and connection counts the listener keeps; set when a connection is accepted.
    pub gate: Option<Arc<receive::Gate>>,
    /// Receive connector `ProtocolLoggingLevel Verbose`: the id and service of the connector whose SMTP receive protocol
    /// log the sessions write (`None`: no protocol log).
    pub protocol_log: Option<ProtocolLogTarget>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_message_size: 37_748_736,
            max_header_size: 262_144,
            max_recipients_relay: 200,
            max_recipients_submission: 200,
            idle_timeout: Duration::from_secs(300),
            session_timeout: Duration::from_secs(600),
            max_auth_failures: 3,
            max_protocol_errors: 5,
            tarpit: Duration::from_secs(5),
            max_connections: 1000,
            banner: String::new(),
            auth_mechanism: None,
            permission_groups: None,
            permissions: None,
            size_mode: 1,
            require_tls: false,
            enable_auth_gssapi: false,
            fqdn: String::new(),
            message_rate_limit: None,
            message_rate_source: 0,
            default_throttling: true,
            gate: None,
            protocol_log: None,
        }
    }
}

/// Accepts connections on `listener` until an unrecoverable error.
pub async fn serve(listener: TcpListener, state: AppState, mode: Mode) -> anyhow::Result<()> {
    serve_with(listener, state, mode, Limits::default()).await
}

pub async fn serve_with(listener: TcpListener, state: AppState, mode: Mode, limits: Limits) -> anyhow::Result<()> {
    let (tx, stop) = tokio::sync::watch::channel(false);
    std::mem::forget(tx); // never stops
    serve_until(listener, state, mode, limits, stop).await
}

/// Resolves when the server is asked to stop; never when the sender is gone.
pub(crate) async fn stopped(rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Like [`serve_with`]; when `stop` turns true the sessions close without a reply once they wait for client
/// input (idle, or in the middle of a transaction); a command being processed finishes first.
pub async fn serve_until(
    listener: TcpListener,
    state: AppState,
    mode: Mode,
    limits: Limits,
    stop: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    if mode == Mode::Submissions && state.tls.is_none() {
        anyhow::bail!("implicit-TLS SMTP listener needs a TLS configuration");
    }
    accept_loop(listener, state, Some(mode), limits, stop, Arc::new(receive::Gate::default())).await
}

/// Accepts connections until the socket fails. `fixed`: a `[listen]` listener of that kind (its connector is the one of
/// Exchange's port for it); `None`: a listener of connector bindings (`listeners.rs`), where the local port picks the
/// connector and the connector the session behaviour.
pub(crate) async fn accept_loop(
    listener: TcpListener,
    state: AppState,
    fixed: Option<Mode>,
    limits: Limits,
    stop: tokio::sync::watch::Receiver<bool>,
    gate: Arc<receive::Gate>,
) -> anyhow::Result<()> {
    let permits = Arc::new(Semaphore::new(limits.max_connections));
    loop {
        let (sock, peer) = listener.accept().await?;
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            // Over the connection limit: Exchange answers 421 4.3.2.
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let mut sock = sock;
                let _ = sock.write_all(b"421 4.3.2 Service not available\r\n").await;
            });
            continue;
        };
        let (state, limits, stop, gate) = (state.clone(), limits.clone(), stop.clone(), gate.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let mut sock = sock;
            let _ = sock.set_nodelay(true);
            let Ok(local) = sock.local_addr() else { return };
            // Behind a reverse proxy the real client address comes first, before any TLS handshake.
            let name = match fixed {
                Some(Mode::Relay) => "smtp",
                Some(Mode::Submission) => "submission",
                Some(Mode::Submissions) => "submissions",
                // Not a `[proxy] proxy_protocol` listener name: connector bindings take no PROXY header.
                None => "receive-connector",
            };
            let Some(peer) = ex_http::proxy::client_addr(&state.config.proxy, &mut sock, peer, name).await else { return };
            // The connector is chosen by local binding and client address, read per connection; a disabled
            // connector does not listen.
            let port = match fixed {
                Some(m) => receive::fixed_port(m),
                None => local.port(),
            };
            let Some(adm) = receive::admit(&state, port, fixed.is_none(), limits, local.ip(), peer.ip(), &gate).await else { return };
            let mode = fixed.or(adm.mode).unwrap_or(Mode::Relay);
            let (limits, _guard, refuse) = (adm.limits, adm.guard, adm.refuse);
            let (io, tls): (BoxIo, _) = if mode == Mode::Submissions {
                let acceptor = state.tls.clone().expect("checked at startup");
                match tokio::time::timeout(Duration::from_secs(30), acceptor.accept(sock)).await {
                    Ok(Ok(s)) => {
                        let info = session::tls_info(s.get_ref().1);
                        (Box::new(s), Some(info))
                    }
                    _ => return,
                }
            } else {
                (Box::new(sock), None)
            };
            if let Some(reply) = refuse {
                use tokio::io::AsyncWriteExt;
                let mut io = io;
                let _ = io.write_all(format!("{reply}\r\n").as_bytes()).await;
                return;
            }
            let s = session::Session::new(state, mode, limits, io, peer, local, tls).with_stop(stop);
            if let Err(e) = s.run().await {
                tracing::debug!(%peer, error = %e, "smtp session ended with error");
            }
        });
    }
}

/// Runs the outbound delivery queue (mail to non-local recipients) until an unrecoverable error.
pub async fn run_queue(state: AppState) -> anyhow::Result<()> {
    // The retention of the approval items of moderated recipients (the ELC move the Approval Assistant sees).
    tokio::spawn(moderation::run_expiry(state.clone()));
    tokio::spawn(dkim::run(state.clone()));
    tokio::spawn(email_auth::follow_policy(state.store.clone()));
    queue::run(state).await
}

/// Like [`run_queue`] with explicit routing and retry settings.
pub async fn run_queue_with(state: AppState, opts: QueueOptions) -> anyhow::Result<()> {
    queue::run_with(state, opts).await
}

pub use delivery::{Forwarding, SubmitError, Vote, store_size, submit_with_history};
pub use queue::queue_dir;
pub use tnef::{encode_vote as encode_tnef_vote, vote_of_mime};
pub use moderation::{item_decision, Decision, item_option_data, item_options, item_vote, verb_option_data, verb_options};

/// [`submit`] for a reply a MAPI client sent with `PidLidVerbResponse` and `PidTagReportTag` (a moderator's vote).
pub async fn submit_vote(
    state: &AppState,
    account: &ex_store::Account,
    raw: &[u8],
    recipients: &[String],
    vote: Option<Vote>,
) -> Result<Vec<u8>, SubmitError> {
    delivery::submit_with_history(state, account, raw, recipients, Vec::new(), delivery::Forwarding { vote, ..Default::default() }).await
}

/// Sends a message for an authenticated account the way SMTP submission on 587 would: send-as check on
/// the From header, local recipients get it in their Inbox, remote ones go to the outbound queue.
/// `recipients` empty means "use To/Cc/Bcc"; Bcc is stripped. A missing From, Date or Message-ID header is
/// added. Returns the message to keep as the Sent Items copy (added headers, Bcc intact); callers save it.
pub async fn submit(
    state: &AppState,
    account: &ex_store::Account,
    raw: &[u8],
    recipients: &[String],
) -> Result<Vec<u8>, SubmitError> {
    delivery::submit(state, account, raw, recipients).await
}
