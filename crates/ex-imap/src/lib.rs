//! IMAP4rev1 front end modelled on Exchange 15.2 (ports 143 with STARTTLS and 993 with implicit TLS).
//!
//! Subscriptions are persisted per account (`imap.subscriptions` in the store's account config) and behave as
//! RFC 3501 describes: `SUBSCRIBE` needs an existing mailbox, `UNSUBSCRIBE` always works, `LSUB` lists the
//! subscribed names (`\Noselect` for vanished mailboxes and for unsubscribed parents matched by `%`). Until a
//! client subscribes, nothing is subscribed. Hidden folders are not shown at all.

mod conn;
mod mailbox;
mod mime;
mod parse;
mod pim_item;
mod session;
mod utf7;

/// The authors the ENVELOPE of a message shows, as `mailbox@host`. For the tests of the DMARC checks, which must have judged
/// everybody a client shows.
#[doc(hidden)]
pub fn envelope_authors(raw: &[u8]) -> Vec<String> {
    let headers = mime::parse_headers(raw, 0, raw.len());
    let list = mime::header(&headers, "from").map(mime::parse_addresses).unwrap_or_default();
    list.into_iter().filter_map(|a| Some(format!("{}@{}", a.mailbox?, a.host?))).collect()
}

use conn::Conn;
use ex_http::AppState;
use ex_directory::popimap::{Limits, Protocol, ServerSettings, Slot};
use session::Session;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// Which kind of listener this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// STARTTLS/STLS port (143 / 110).
    Plain,
    /// Implicit TLS port (993 / 995).
    Implicit,
}

/// Upper bound on simultaneous connections per listener (Exchange has no total limit; this protects memory).
const MAX_CONNECTIONS: usize = 8192;

/// Accepts connections on `listener` until an unrecoverable error.
pub async fn serve(listener: TcpListener, state: AppState, mode: Mode) -> anyhow::Result<()> {
    serve_until(listener, state, mode, never_stop()).await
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

/// A stop signal that never fires (for callers that do not shut down gracefully).
fn never_stop() -> tokio::sync::watch::Receiver<bool> {
    let (tx, rx) = tokio::sync::watch::channel(false);
    std::mem::forget(tx);
    rx
}

/// Like [`serve`]; when `stop` turns true every session answers what it is doing, says BYE and closes.
pub async fn serve_until(listener: TcpListener, state: AppState, mode: Mode, stop: tokio::sync::watch::Receiver<bool>) -> anyhow::Result<()> {
    let limits = Limits::shared(&state.config.data_dir);
    let dir = ex_http::directory(&state);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(v) => v,
            Err(e) if is_transient(&e) => {
                tracing::warn!(error = %e, "imap accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            tracing::warn!(%peer, "imap connection limit reached");
            // Said only where no TLS
            // negotiation is owed first (the plain port); best effort.
            if mode == Mode::Plain {
                tokio::spawn(async move {
                    use tokio::io::AsyncWriteExt;
                    let mut sock = sock;
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), sock.write_all(b"* BYE Connection is closed. 10\r\n")).await;
                });
            }
            continue;
        };
        let (state, dir, stop) = (state.clone(), dir.clone(), stop.clone());
        let slot = Slot::new(limits.clone());
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = handle(sock, peer, state, mode, slot, dir, stop).await {
                tracing::debug!(%peer, error = %e, "imap connection ended");
            }
        });
    }
}

fn is_transient(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(e.kind(), ConnectionAborted | ConnectionReset | Interrupted | WouldBlock | TimedOut)
        || e.raw_os_error().is_some_and(|c| c == 24 || c == 23) // EMFILE / ENFILE
}

async fn handle(mut sock: tokio::net::TcpStream, peer: std::net::SocketAddr, state: AppState, mode: Mode, mut slot: Slot, dir: ex_directory::Directory, stop: tokio::sync::watch::Receiver<bool>) -> std::io::Result<()> {
    sock.set_nodelay(true)?;
    // Get-ImapSettings / Set-ImapSettings: read from the store for every connection.
    let cfg = ServerSettings::load(&state.store, Protocol::Imap).await;
    // Behind a reverse proxy the real client address comes first, before any TLS handshake.
    let name = if mode == Mode::Plain { "imap" } else { "imaps" };
    let Some(peer) = ex_http::proxy::client_addr(&state.config.proxy, &mut sock, peer, name).await else { return Ok(()) };
    let conn = match mode {
        Mode::Plain => Conn::new(sock, false),
        Mode::Implicit => {
            let Some(acceptor) = state.tls.clone() else { return Ok(()) };
            let tls = tokio::time::timeout(std::time::Duration::from_secs(30), acceptor.accept(sock))
                .await
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "TLS handshake timed out"))??;
            Conn::new(tls, true)
        }
    };
    let mut conn = conn;
    // ProtocolSession.AddToUnauthenticatedConnectionsPerIp: Imap4Server.MaxConnectionsError, then the session is closed.
    let over_total = i64::try_from(slot.total()).unwrap_or(i64::MAX) > i64::from(cfg.max_connections);
    let max_ip = usize::try_from(cfg.max_connection_from_single_ip).unwrap_or(usize::MAX);
    if over_total || !slot.add_unauth(peer.ip(), max_ip) {
        tracing::warn!(%peer, over_total, "imap connection limit reached");
        conn.line("* BYE Connection is closed. 10");
        return conn.flush().await;
    }
    Session::new(conn, state, mode == Mode::Plain, cfg, slot, peer, dir).with_stop(stop).run().await
}
