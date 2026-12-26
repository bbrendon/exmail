//! POP3 front end modelled on Exchange 15.2 (ports 110 with STLS and 995 with implicit TLS).
//!
//! Only the Inbox is exposed. Messages are numbered oldest first, by ImapId (Exchange `MessageRetrievalSortOrder`
//! default is ascending); deletions are committed on QUIT only and remove the message permanently, and messages
//! that were retrieved become read at QUIT.

use ex_auth::{AuthError, Credentials};
use ex_http::AppState;
use ex_store::{Flags, FolderRole, ImapRow};
use ex_directory::popimap::{Limits, LoginType, Protocol, ServerSettings, Slot};
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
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

const MAX_LINE: usize = 512;
const MAX_CONNECTIONS: usize = 8192;
const MAX_FAILED_LOGINS: u32 = 4;
/// The third invalid command ends the session.
const MAX_INVALID_COMMANDS: u32 = 3;
/// Commands before the logon, and `-ERR` answers, that end a session.
const MAX_PREAUTH_COMMANDS: u32 = 9;
const MAX_FAILED_COMMANDS: u32 = 10;
/// Said to a client that is over `MaxConnections` or `MaxConnectionFromSingleIP`.
const MAX_CONNECTIONS_ERROR: &str = "-ERR BYE Connection refused";
const SIGNOFF: &str = "Microsoft Exchange Server POP3 server signing off.";

/// Accepts connections on `listener` until an unrecoverable error.
pub async fn serve(listener: TcpListener, state: AppState, mode: Mode) -> anyhow::Result<()> {
    serve_until(listener, state, mode, never_stop()).await
}

/// Resolves when the server is asked to stop; never when the sender is gone.
async fn stopped(rx: &mut tokio::sync::watch::Receiver<bool>) {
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

/// Like [`serve`]; when `stop` turns true every session finishes its command, says `-ERR` and closes.
pub async fn serve_until(listener: TcpListener, state: AppState, mode: Mode, stop: tokio::sync::watch::Receiver<bool>) -> anyhow::Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let dir = ex_http::directory(&state);
    let limits = Limits::shared(&state.config.data_dir);
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(v) => v,
            Err(e) if is_transient(&e) => {
                tracing::warn!(error = %e, "pop accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            tracing::warn!(%peer, "pop connection limit reached");
            continue;
        };
        let (state, dir, stop) = (state.clone(), dir.clone(), stop.clone());
        let slot = Slot::new(limits.clone());
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = handle(sock, peer, state, mode, dir, stop, slot).await {
                tracing::debug!(%peer, error = %e, "pop connection ended");
            }
        });
    }
}

fn is_transient(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(e.kind(), ConnectionAborted | ConnectionReset | Interrupted | WouldBlock | TimedOut)
        || e.raw_os_error().is_some_and(|c| c == 24 || c == 23)
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> Io for T {}

struct Conn {
    io: Box<dyn Io>,
    rbuf: Vec<u8>,
    wbuf: Vec<u8>,
    tls: bool,
}

impl Conn {
    fn new(io: impl Io + 'static, tls: bool) -> Self {
        Self { io: Box::new(io), rbuf: Vec::new(), wbuf: Vec::new(), tls }
    }

    fn line(&mut self, s: &str) {
        self.wbuf.extend_from_slice(s.as_bytes());
        self.wbuf.extend_from_slice(b"\r\n");
    }

    async fn flush(&mut self) -> io::Result<()> {
        if !self.wbuf.is_empty() {
            self.io.write_all(&self.wbuf).await?;
            self.wbuf.clear();
        }
        self.io.flush().await
    }

    async fn read_line(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(pos) = self.rbuf.iter().take(MAX_LINE + 2).position(|&c| c == b'\n') {
                let mut l: Vec<u8> = self.rbuf.drain(..=pos).collect();
                l.pop();
                if l.last() == Some(&b'\r') {
                    l.pop();
                }
                return Ok(l);
            }
            if self.rbuf.len() > MAX_LINE + 2 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
            }
            if self.io.read_buf(&mut self.rbuf).await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    async fn start_tls(&mut self, acceptor: &tokio_rustls::TlsAcceptor) -> io::Result<()> {
        if !self.rbuf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "data pipelined after STLS"));
        }
        let old = std::mem::replace(&mut self.io, Box::new(tokio::io::join(tokio::io::empty(), tokio::io::sink())));
        let tls = tokio::time::timeout(Duration::from_secs(30), acceptor.accept(old))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out"))??;
        self.io = Box::new(tls);
        self.tls = true;
        Ok(())
    }
}

async fn handle(
    mut sock: tokio::net::TcpStream,
    peer: std::net::SocketAddr,
    state: AppState,
    mode: Mode,
    dir: ex_directory::Directory,
    stop: tokio::sync::watch::Receiver<bool>,
    mut slot: Slot,
) -> io::Result<()> {
    sock.set_nodelay(true)?;
    // Get-PopSettings / Set-PopSettings: read from the store for every connection.
    let cfg = ServerSettings::load(&state.store, Protocol::Pop).await;
    // Behind a reverse proxy the real client address comes first, before any TLS handshake.
    let name = if mode == Mode::Plain { "pop3" } else { "pop3s" };
    let Some(peer) = ex_http::proxy::client_addr(&state.config.proxy, &mut sock, peer, name).await else { return Ok(()) };
    let conn = match mode {
        Mode::Plain => Conn::new(sock, false),
        Mode::Implicit => {
            let Some(acceptor) = state.tls.clone() else { return Ok(()) };
            let tls = tokio::time::timeout(Duration::from_secs(30), acceptor.accept(sock))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out"))??;
            Conn::new(tls, true)
        }
    };
    let mut conn = conn;
    // ProtocolSession.AddToUnauthenticatedConnectionsPerIp: the session is told and closed.
    let over_total = i64::try_from(slot.total()).unwrap_or(i64::MAX) > i64::from(cfg.max_connections);
    let max_ip = usize::try_from(cfg.max_connection_from_single_ip).unwrap_or(usize::MAX);
    if over_total || !slot.add_unauth(peer.ip(), max_ip) {
        tracing::warn!(%peer, over_total, "pop connection limit reached");
        conn.line(MAX_CONNECTIONS_ERROR);
        return conn.flush().await;
    }
    Session {
        stop,
        conn,
        cfg,
        slot,
        state,
        dir,
        peer,
        plain_port: mode == Mode::Plain,
        user: None,
        failed: 0,
        invalid: 0,
        pre_auth: 0,
        failed_commands: 0,
        close: false,
        msgs: Vec::new(),
        deleted: HashSet::new(),
        read: HashSet::new(),
        account: None,
    }
    .run()
    .await
}

struct Session {
    stop: tokio::sync::watch::Receiver<bool>,
    conn: Conn,
    /// The settings of the service when the connection started.
    cfg: ServerSettings,
    slot: Slot,
    state: AppState,
    /// Resolves the mailbox a delegate asks to open and what they may do there.
    dir: ex_directory::Directory,
    /// The client (the real one behind a reverse proxy), for logs.
    peer: std::net::SocketAddr,
    plain_port: bool,
    /// User name given with USER, waiting for PASS.
    user: Option<String>,
    /// Failed logons.
    failed: u32,
    /// Invalid commands: unknown verbs, invalid states, parse errors, non-ASCII lines.
    invalid: u32,
    /// Commands received before the session authenticated.
    pre_auth: u32,
    /// `-ERR` answers so far.
    failed_commands: u32,
    /// The answer just written ends the session.
    close: bool,
    /// The mailbox being read (the logged-in user's own, or the delegate's).
    account: Option<i64>,
    /// Maildrop snapshot taken at login, in message-number order.
    /// What the listing needs of each message (the covering index); a message's MIME is read when it is retrieved.
    msgs: Vec<ImapRow>,
    deleted: HashSet<usize>,
    /// Messages retrieved with RETR or TOP (more than 0 lines); they are marked read at QUIT.
    read: HashSet<usize>,
}

/// Dot-stuffs a message body and appends the terminating `.` line.
fn dot_stuff(data: &[u8], out: &mut Vec<u8>) {
    let mut at_line_start = true;
    for &b in data {
        if at_line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        at_line_start = b == b'\n';
    }
    if !data.is_empty() && !data.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
}

/// Headers plus the first `n` body lines.
fn top(data: &[u8], n: usize) -> &[u8] {
    let mut i = 0;
    let mut body_start = data.len();
    while i < data.len() {
        let end = data[i..].iter().position(|&c| c == b'\n').map_or(data.len(), |p| i + p + 1);
        let line = &data[i..end];
        if line == b"\r\n" || line == b"\n" {
            body_start = end;
            break;
        }
        i = end;
    }
    let mut end = body_start;
    for _ in 0..n {
        if end >= data.len() {
            break;
        }
        end = data[end..].iter().position(|&c| c == b'\n').map_or(data.len(), |p| end + p + 1);
    }
    &data[..end]
}

/// The message number of LIST, UIDL, RETR, TOP and DELE: a whole number from 1 up.
fn message_number(arg: &str) -> Option<usize> {
    arg.parse::<i32>().ok().filter(|&n| n >= 1).map(|n| n as usize)
}

impl Session {
    fn stls_available(&self) -> bool {
        self.plain_port && !self.conn.tls && self.state.tls.is_some()
    }

    /// USER and PASS: under TLS, or without it when `LoginType` is `PlainTextLogin`.
    fn plain_text_ok(&self) -> bool {
        self.conn.tls || self.cfg.login_type.level() < LoginType::PlainTextAuthentication.level()
    }

    /// AUTH: under TLS, or without it when `LoginType` is `PlainTextLogin` (NTLM and GSSAPI are not offered, so the
    /// `GSSAPIAndNTLMAuthDisabled` branch applies).
    fn auth_ok(&self) -> bool {
        self.conn.tls || self.cfg.login_type == LoginType::PlainTextLogin
    }

    fn capa(&mut self) {
        self.conn.line("+OK");
        self.conn.line("TOP");
        self.conn.line("UIDL");
        let tls = self.conn.tls;
        let (sasl, stls) = match self.cfg.login_type {
            LoginType::PlainTextLogin => (true, !tls),
            LoginType::PlainTextAuthentication => (tls, !tls),
            LoginType::SecureLogin => (tls, !tls),
        };
        if sasl {
            self.conn.line("SASL PLAIN");
            self.conn.line("USER");
        }
        if stls && self.stls_available() {
            self.conn.line("STLS");
        }
        self.conn.line(".");
    }

    /// An `-ERR` answer. Ten of them end the session.
    fn err(&mut self, text: &str) {
        self.conn.line(&format!("-ERR {text}"));
        self.failed_commands += 1;
        if self.failed_commands >= MAX_FAILED_COMMANDS {
            self.close = true;
        }
    }

    /// An `-ERR` answer that counts as an invalid command: the third one ends the session with a closing line.
    fn invalid(&mut self, text: &str) {
        self.invalid += 1;
        if self.invalid >= MAX_INVALID_COMMANDS {
            self.err(&format!("{text}\r\nConnection is closed. 21"));
            self.close = true;
        } else {
            self.err(text);
        }
    }

    fn invalid_state(&mut self) {
        self.invalid("Command is not valid in this state.");
    }

    async fn run(mut self) -> io::Result<()> {
        let r = self.run_session().await;
        // The session's mailbox logon is released when the connection ends (`MapiLogon.OnRelease` ->
        // `UpdateLastLogoffTime`).
        if let Some(a) = self.account {
            let _ = self.state.store.record_logoff(a).await;
        }
        r
    }

    async fn run_session(&mut self) -> io::Result<()> {
        if self.plain_port && self.state.tls.is_none() {
            self.conn.line("-ERR Connection is closed. 13");
            return self.conn.flush().await;
        }
        // The configured `Banner`, or the server name and the time when it is empty.
        let banner = if self.cfg.banner.is_empty() {
            format!("+OK {} Microsoft POP3 MAIL Service, ready at {}", self.state.config.hostname, chrono::Utc::now().format("%a, %-d %b %Y %H:%M:%S %z"))
        } else {
            format!("+OK {}", self.cfg.banner)
        };
        self.conn.line(&banner);
        self.conn.flush().await?;
        loop {
            let limit = Duration::from_secs(if self.account.is_some() { self.cfg.authenticated_timeout } else { self.cfg.preauth_timeout });
            let mut stop = self.stop.clone();
            let line = match tokio::time::timeout(limit, async {
                tokio::select! {
                    biased;
                    () = stopped(&mut stop) => None,
                    r = self.conn.read_line() => Some(r),
                }
            }).await {
                Ok(None) => {
                    // The service stops: the command in progress has been answered; error line, then close.
                    self.conn.line("-ERR Connection is closed. 11");
                    return self.conn.flush().await;
                }
                Err(_) => {
                    self.conn.line("-ERR Connection is closed. 12");
                    return self.conn.flush().await;
                }
                Ok(Some(Err(e))) => {
                    if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "line too long" {
                        self.conn.line("-ERR Protocol error. Connection is closed. 10");
                        let _ = self.conn.flush().await;
                    }
                    return Ok(());
                }
                Ok(Some(Ok(l))) => l,
            };
            let quit = self.command(&line).await?;
            if self.account.is_none() {
                self.pre_auth += 1;
                if self.pre_auth >= MAX_PREAUTH_COMMANDS {
                    self.close = true;
                }
            }
            self.conn.flush().await?;
            if quit || self.close {
                return Ok(());
            }
        }
    }

    /// The message a number names, or an error answer.
    fn msg(&mut self, arg: &str) -> Option<usize> {
        let Some(n) = message_number(arg) else {
            self.invalid("Protocol error. 14");
            return None;
        };
        if n > self.msgs.len() {
            self.err("The specified message is out of range.");
            None
        } else if self.deleted.contains(&(n - 1)) {
            self.err("The requested message is no longer available; it may have been deleted.");
            None
        } else {
            Some(n - 1)
        }
    }

    /// The number of messages that are not deleted, and their sizes added up.
    fn totals(&self) -> (usize, i64) {
        self.msgs
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.deleted.contains(i))
            .fold((0, 0i64), |(n, s), (_, m)| (n + 1, s + m.size))
    }

    /// Handles one command line. Returns true when the connection is to be closed.
    async fn command(&mut self, line: &[u8]) -> io::Result<bool> {
        if !line.is_ascii() || line.contains(&0) {
            self.invalid("Protocol error. 17");
            return Ok(false);
        }
        let text = String::from_utf8_lossy(line).into_owned();
        let mut it = text.split(' ').filter(|s| !s.is_empty());
        let cmd = if text.starts_with(' ') { String::new() } else { it.next().unwrap_or("").to_ascii_uppercase() };
        let args: Vec<&str> = it.collect();
        let authed = self.account.is_some();
        const KNOWN: [&str; 14] =
            ["USER", "PASS", "AUTH", "STLS", "CAPA", "STAT", "LIST", "UIDL", "RETR", "TOP", "DELE", "RSET", "NOOP", "QUIT"];
        if !KNOWN.contains(&cmd.as_str()) {
            self.invalid += 1;
            if self.invalid >= MAX_INVALID_COMMANDS {
                self.err("Protocol error. 20");
                self.close = true;
            } else {
                self.err("Protocol error. 19");
            }
            return Ok(false);
        }
        match cmd.as_str() {
            "QUIT" => {
                if !args.is_empty() {
                    self.invalid("Protocol error. 16");
                    return Ok(false);
                }
                if authed {
                    let account = self.account.unwrap_or_default();
                    let mut failed = false;
                    let mut read: Vec<usize> = self.read.iter().copied().filter(|i| !self.deleted.contains(i)).collect();
                    read.sort_unstable();
                    for i in read {
                        let m = &self.msgs[i];
                        if !m.flags.contains(Flags::SEEN)
                            && let Err(e) = self.state.store.set_flags(account, m.id, m.flags.with(Flags::SEEN), None).await
                        {
                            tracing::warn!(error = %e, "pop could not mark a message read");
                        }
                    }
                    let mut idx: Vec<usize> = self.deleted.iter().copied().collect();
                    idx.sort_unstable();
                    for i in idx {
                        match self.state.store.delete_item(account, self.msgs[i].id).await {
                            Ok(()) | Err(ex_store::Error::NotFound) => {}
                            Err(e) => {
                                tracing::error!(error = %e, "pop delete failed");
                                failed = true;
                            }
                        }
                    }
                    if failed {
                        self.err(&format!("Some deleted messages could not be removed. {SIGNOFF}"));
                    } else {
                        self.conn.line(&format!("+OK {SIGNOFF}"));
                    }
                } else {
                    self.conn.line(&format!("+OK {SIGNOFF}"));
                }
                return Ok(true);
            }
            "CAPA" => {
                if args.is_empty() {
                    self.capa();
                } else {
                    // Live capture: CAPA takes no argument.
                    self.invalid("Protocol error. 16");
                }
            }
            "STLS" => {
                if authed || !self.stls_available() {
                    self.invalid_state();
                } else if !args.is_empty() {
                    self.invalid("Protocol error. 16");
                } else {
                    self.conn.line("+OK Begin TLS negotiation.");
                    self.conn.flush().await?;
                    let acceptor = self.state.tls.clone().expect("checked");
                    self.conn.start_tls(&acceptor).await?;
                    self.user = None;
                }
            }
            "USER" => {
                // Valid before the logon, once, and only under TLS (LoginType SecureLogin).
                if authed || !self.plain_text_ok() || self.user.is_some() {
                    self.invalid_state();
                } else if args.is_empty() {
                    self.invalid("Protocol error. 16");
                } else {
                    // Live capture: `USER <name> <anything>` logs in as <name>; only the first word counts.
                    self.user = Some(args[0].to_owned());
                    self.conn.line("+OK");
                }
            }
            "PASS" => {
                if authed || self.user.is_none() {
                    self.invalid_state();
                } else {
                    let user = self.user.take().unwrap_or_default();
                    // The password is everything after the first space.
                    let pass = text[4..].strip_prefix(' ').unwrap_or("").to_owned();
                    self.logon(user, pass, None, "User successfully logged on.", "Logon failure: unknown user name or bad password.")
                        .await?;
                }
            }
            "AUTH" => {
                if authed || !self.auth_ok() {
                    self.invalid_state();
                } else if args.is_empty() {
                    self.conn.line("+OK");
                    self.conn.line("PLAIN");
                    self.conn.line(".");
                } else if args.len() > 1 {
                    self.invalid("Protocol error. 16");
                } else if !args[0].eq_ignore_ascii_case("PLAIN") {
                    self.err("Protocol error. 14");
                } else {
                    self.conn.line("+ ");
                    self.conn.flush().await?;
                    let l = tokio::time::timeout(Duration::from_secs(self.cfg.preauth_timeout), self.conn.read_line())
                        .await
                        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
                    let resp = String::from_utf8_lossy(&l).into_owned();
                    if resp.trim() == "*" {
                        self.login_failed("The AUTH protocol exchange was canceled by the client.");
                    } else {
                        const FAILED: &str = "Authentication failure: unknown user name or bad password.";
                        match Credentials::from_sasl_plain_delegate(&resp) {
                            Ok((c, mailbox)) => {
                                self.logon(c.username, c.password, mailbox, "User successfully authenticated.", FAILED).await?
                            }
                            Err(_) => self.login_failed(FAILED),
                        }
                    }
                }
            }
            _ if !authed => self.invalid_state(),
            "STAT" => {
                if !args.is_empty() {
                    self.invalid("Protocol error. 16");
                } else {
                    let (n, size) = self.totals();
                    self.conn.line(&format!("+OK {n} {size}"));
                }
            }
            "NOOP" => {
                if !args.is_empty() {
                    self.invalid("Protocol error. 16");
                } else {
                    self.conn.line("+OK");
                }
            }
            "RSET" => {
                if !args.is_empty() {
                    self.invalid("Protocol error. 16");
                } else {
                    self.deleted.clear();
                    self.read.clear();
                    self.conn.line("+OK");
                }
            }
            "LIST" | "UIDL" => {
                let uidl = cmd == "UIDL";
                let one = |i: usize, m: &ImapRow| {
                    if uidl { format!("{} {}", i + 1, uid_string(m)) } else { format!("{} {}", i + 1, m.size) }
                };
                match args.as_slice() {
                    [] => {
                        // Live capture: LIST's status line carries `count size` like STAT, UIDL's is a bare +OK.
                        if uidl {
                            self.conn.line("+OK");
                        } else {
                            let (n, size) = self.totals();
                            self.conn.line(&format!("+OK {n} {size}"));
                        }
                        for (i, m) in self.msgs.iter().enumerate().filter(|(i, _)| !self.deleted.contains(i)) {
                            let l = one(i, m);
                            self.conn.line(&l);
                        }
                        self.conn.line(".");
                    }
                    [a] => {
                        if let Some(i) = self.msg(a) {
                            let l = format!("+OK {}", one(i, &self.msgs[i]));
                            self.conn.line(&l);
                        }
                    }
                    _ => self.invalid("Protocol error. 16"),
                }
            }
            "RETR" | "TOP" => {
                let want = if cmd == "RETR" { 1 } else { 2 };
                if args.len() != want {
                    self.invalid("Protocol error. 16");
                } else if let Some(i) = self.msg(args[0]) {
                    let lines = if cmd == "TOP" {
                        match args[1].parse::<i32>() {
                            Ok(n) if n >= 0 => Some(n as usize),
                            _ => {
                                self.invalid("Protocol error. 14");
                                return Ok(false);
                            }
                        }
                    } else {
                        None
                    };
                    let content = match self.state.store.item(self.account.unwrap_or_default(), self.msgs[i].id).await {
                        Ok(item) => self.state.store.item_content(&item).await,
                        Err(e) => Err(e),
                    };
                    match content {
                        Ok(data) => {
                            let part = lines.map_or(&data[..], |n| top(&data, n));
                            let mut out = Vec::with_capacity(part.len() + 16);
                            dot_stuff(part, &mut out);
                            self.conn.line("+OK");
                            self.conn.wbuf.extend_from_slice(&out);
                            if lines != Some(0) {
                                self.read.insert(i);
                            }
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "pop cannot read message");
                            self.err("Message corrupted");
                        }
                    }
                }
            }
            "DELE" => {
                if args.len() != 1 {
                    self.invalid("Protocol error. 16");
                } else if let Some(i) = self.msg(args[0]) {
                    self.deleted.insert(i);
                    self.conn.line("+OK");
                }
            }
            _ => self.err("Protocol error. 19"),
        }
        Ok(false)
    }

    /// A failed logon; the fourth one ends the session.
    fn login_failed(&mut self, text: &str) {
        self.failed += 1;
        if self.failed >= MAX_FAILED_LOGINS {
            self.err(&format!("{text}\r\nConnection is closed. 21"));
            self.close = true;
        } else {
            self.err(text);
        }
    }

    /// Logs in with a name in any of the POP3/IMAP4 forms; `authzid` is the SASL authorization identity, if any.
    async fn logon(&mut self, name: String, password: String, authzid: Option<String>, ok: &str, failed: &str) -> io::Result<()> {
        let Some(login) = ex_auth::parse_pop_imap_login(&name) else {
            self.login_failed(failed);
            return Ok(());
        };
        let creds = Credentials { username: login.user, password };
        let mailbox = login.mailbox.or(authzid);
        let result = match ex_auth::authenticate_as(&self.state.store, &creds, self.state.default_domain().as_deref(), ex_auth::Via::new(ex_auth::AppProtocol::Pop, Some(self.peer.ip()))).await {
            Ok(user) => match &mailbox {
                Some(m) => ex_auth::open_delegate(&self.dir, &self.state.store, &user, m, self.state.default_domain().as_deref())
                    .await
                    .map(|target| (user, target)),
                None => Ok((user.clone(), user)),
            },
            Err(e) => Err(e),
        };
        if let Ok((user, _)) = &result {
            match ex_directory::popimap::protocol_enabled(&self.state.store, user.id, Protocol::Pop).await {
                Ok(true) => {}
                Ok(false) => {
                    tracing::info!(peer = %self.peer, user = %creds.username, "pop user is not enabled for protocol access");
                    self.login_failed(failed);
                    return Ok(());
                }
                Err(e) => {
                    tracing::error!(error = %e, "pop mailbox protocol settings unreadable");
                    self.exception();
                    return Ok(());
                }
            }
        }
        let blocked = match &result {
            Ok((user, _)) => match ex_auth::oauth::legacy_auth_blocked(&self.state.store, user.id, "Pop").await {
                Ok(b) => b,
                Err(e) => {
                    // The policy cannot be read: the logon fails.
                    tracing::warn!(error = %e, "pop authentication policy unreadable");
                    true
                }
            },
            Err(_) => false,
        };
        match result {
            Ok(_) if blocked => {
                tracing::info!(peer = %self.peer, user = %creds.username, "pop legacy authentication blocked by policy");
                self.login_failed(failed);
            }
            Ok((user, _)) if !self.slot.add_user(user.id, usize::try_from(self.cfg.max_connections_per_user).unwrap_or(usize::MAX)) => {
                tracing::info!(peer = %self.peer, user = %creds.username, "pop user connection limit reached");
                self.login_failed(failed);
            }
            Ok((user, acct)) => {
                self.slot.authenticated();
                // The logon runs the store's quota check, which may leave the quota message in the Inbox.
                let _ = self.state.store.send_quota_report(acct.id).await;
                // The session is a mailbox logon of ClientType Pop: `MapiLogon.UpdateLastLogonTime`; the logoff time
                // is written when the session ends.
                let _ = self.state.store.record_logon(acct.id).await;
                let loaded = async {
                    let inbox = self.state.store.folder_by_role(acct.id, FolderRole::Inbox).await?;
                    // Messages with MIME, by ImapId (UID).
                    self.state.store.imap_index(acct.id, inbox.id).await
                }
                .await;
                match loaded {
                    Ok(mut items) => {
                        // Get-PopSettings on a vanilla server: MessageRetrievalSortOrder = Ascending, by ImapId.
                        if !self.cfg.sort_ascending {
                            items.reverse();
                        }
                        tracing::info!(user = %user.primary_address, mailbox = %acct.primary_address, messages = items.len(), "pop login");
                        self.msgs = items;
                        self.account = Some(acct.id);
                        // Live capture: a successful logon starts the count of invalid commands again.
                        self.invalid = 0;
                        self.conn.line(&format!("+OK {ok}"));
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "pop maildrop load failed");
                        self.exception();
                    }
                }
            }
            Err(AuthError::Store(e)) => {
                tracing::error!(error = %e, "pop auth store error");
                self.exception();
            }
            // Directory unreachable: an exception in the original, not a failed guess.
            Err(AuthError::Unavailable) => self.exception(),
            Err(e) => {
                tracing::info!(peer = %self.peer, user = %creds.username, error = %e, "pop authentication failed");
                self.login_failed(failed);
            }
        }
        Ok(())
    }

    /// An internal failure: counts as an invalid command, like every exception in the original.
    fn exception(&mut self) {
        self.invalid("Server Unavailable. 21");
    }
}

/// UIDL token: the message's ImapId, in decimal.
fn uid_string(m: &ImapRow) -> String {
    m.uid.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_numbers() {
        assert_eq!(message_number("1"), Some(1));
        assert_eq!(message_number("007"), Some(7));
        assert_eq!(message_number("+3"), Some(3));
        assert_eq!(message_number("0"), None);
        assert_eq!(message_number("-1"), None);
        assert_eq!(message_number("x"), None);
        assert_eq!(message_number("99999999999"), None);
    }

    #[test]
    fn stuffing_and_top() {
        let mut out = Vec::new();
        dot_stuff(b"a\r\n.b\r\n..c", &mut out);
        assert_eq!(out, b"a\r\n..b\r\n...c\r\n.\r\n");
        let msg = b"H: 1\r\n\r\nl1\r\nl2\r\nl3\r\n";
        assert_eq!(top(msg, 0), b"H: 1\r\n\r\n");
        assert_eq!(top(msg, 2), b"H: 1\r\n\r\nl1\r\nl2\r\n");
        assert_eq!(top(msg, 99), &msg[..]);
        assert_eq!(top(b"H: 1", 5), b"H: 1");
    }
}
