//! One SMTP server connection (RFC 5321 plus the Exchange extensions listed in the EHLO reply).

use crate::{
    track,
    BoxIo, Limits, Mode, antispam,
    delivery::{self, Inbound, Rcpt, TlsInfo},
    dsn, email_auth, mime, route,
};
use ex_auth::Credentials;
use ex_directory::transport::receive;
use ex_directory::transport::protocollog::LogSession;
use ex_http::AppState;
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug)]
enum ReadErr {
    TooLong,
    /// No input for `idle_timeout`.
    Timeout,
    /// The whole session outlived `session_timeout`.
    SessionExpired,
    /// The service is stopping: drop the connection without a reply.
    Stopped,
    Io(std::io::Error),
}

enum Flow {
    Continue,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    SevenBit,
    EightBit,
    Binary,
}

struct Txn {
    sender: String,
    /// MAIL FROM carried SMTPUTF8.
    utf8: bool,
    body: Body,
    env: dsn::Envelope,
    rcpts: Vec<Rcpt>,
    bdat: Vec<u8>,
    bdat_started: bool,
    /// A BDAT chunk was refused; everything until RSET is refused too.
    bdat_failed: bool,
}

struct Authed {
    account: ex_store::Account,
}

pub struct Session {
    state: AppState,
    mode: Mode,
    limits: Limits,
    io: Option<BoxIo>,
    rbuf: Vec<u8>,
    rstart: usize,
    wbuf: Vec<u8>,
    discarding: bool,
    peer: SocketAddr,
    local: SocketAddr,
    tls: Option<TlsInfo>,
    helo: Option<String>,
    auth: Option<Authed>,
    auth_failures: u32,
    /// Protocol errors so far.
    errors: u32,
    /// Start of the protocol-error reply in `wbuf` while one is pending.
    err_mark: Option<usize>,
    txn: Option<Txn>,
    /// Close the connection once the reply of the current command is out.
    closing: bool,
    started: Instant,
    deadline: Instant,
    stop: Option<tokio::sync::watch::Receiver<bool>>,
    /// The SMTP receive protocol log of the session (inert unless the connector logs at `Verbose`).
    plog: LogSession,
    /// Replies in `wbuf` that are not logged yet: a reply is logged when it is written (after the tarpit delay).
    pending: Vec<Reply>,
    /// Why the connection ends, as the `-` row says (`DisconnectReason`).
    disc: &'static str,
    /// Rows for the client certificate are due after the first hello over TLS.
    tls_rows: bool,
    started_utc: chrono::DateTime<chrono::Utc>,
    messages: u32,
}

/// A reply queued in the write buffer, for the protocol log.
struct Reply {
    /// Offset of its first byte in `wbuf`.
    start: usize,
    code: u16,
    lines: Vec<String>,
}

/// Syntax check for an SMTP mailbox (no source routes, no domain literals).
pub fn valid_address(a: &str) -> bool {
    if a.len() > 320 || a.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>')) {
        return false;
    }
    match a.split_once('@') {
        Some((l, d)) => {
            !l.is_empty() && !d.is_empty() && !d.contains('@') && !d.starts_with(['[', '.']) && !d.ends_with('.') && !d.contains("..")
        }
        None => false,
    }
}

fn valid_helo_domain(d: &str) -> bool {
    if let Some(inner) = d.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv4Addr>().is_ok()
            || inner.parse::<std::net::Ipv6Addr>().is_ok()
            || inner.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("IPv6:")) && inner[5..].parse::<std::net::Ipv6Addr>().is_ok();
    }
    d.len() <= 255
        && d.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// Parses `<addr> params` (also tolerates a bare address). Returns `(addr, params)`; `None` when the
/// brackets do not match or text follows `>` without a space.
fn parse_path(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if let Some(rest) = s.strip_prefix('<') {
        // The first `>` outside a quoted local part ends the path.
        let (mut quoted, mut end) = (false, None);
        for (i, c) in rest.char_indices() {
            match c {
                '"' => quoted = !quoted,
                '>' if !quoted => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let end = end?;
        let mut inner = &rest[..end];
        if inner.starts_with('@') {
            // obsolete source route "@a,@b:user@host"
            inner = inner.split_once(':')?.1;
        }
        let tail = &rest[end + 1..];
        if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
            return None;
        }
        Some((inner.to_owned(), tail.trim()))
    } else {
        let (a, p) = s.split_once(' ').unwrap_or((s, ""));
        Some((a.to_owned(), p.trim()))
    }
}

/// A sender or recipient address as the receive connector accepts it: `valid_address`, and the local part may
/// be a quoted string.
fn mail_address_ok(a: &str) -> bool {
    if let Some(q) = a.strip_prefix('"')
        && let Some(end) = q.rfind("\"@")
    {
        let (local, domain) = (&q[..end], &q[end + 2..]);
        return !local.is_empty()
            && local.len() <= 64
            && !local.chars().any(|c| c.is_control())
            && valid_address(&format!("x@{domain}"));
    }
    valid_address(a)
}

impl Session {
    pub fn new(
        state: AppState,
        mode: Mode,
        limits: Limits,
        io: BoxIo,
        peer: SocketAddr,
        local: SocketAddr,
        tls: Option<TlsInfo>,
    ) -> Self {
        let deadline = Instant::now() + limits.session_timeout;
        let plog = crate::protolog::receive_session(&state, limits.protocol_log.as_ref(), peer, local);
        let tls_rows = tls.is_some();
        Self {
            state,
            mode,
            limits,
            io: Some(io),
            rbuf: Vec::new(),
            rstart: 0,
            wbuf: Vec::new(),
            discarding: false,
            peer,
            local,
            tls,
            helo: None,
            auth: None,
            auth_failures: 0,
            errors: 0,
            err_mark: None,
            txn: None,
            closing: false,
            started: Instant::now(),
            deadline,
            stop: None,
            plog,
            pending: Vec::new(),
            disc: "Local",
            tls_rows,
            started_utc: chrono::Utc::now(),
            messages: 0,
        }
    }

    pub fn with_stop(mut self, stop: tokio::sync::watch::Receiver<bool>) -> Self {
        self.stop = Some(stop);
        self
    }

    fn fqdn(&self) -> &str {
        &self.state.config.hostname
    }

    /// The name the banner and the greeting give: the connector's `Fqdn`, else the server's.
    fn advertised_domain(&self) -> &str {
        if self.limits.fqdn.is_empty() { self.fqdn() } else { &self.limits.fqdn }
    }

    /// Client submission: a submission listener, or a session that authenticated (only possible where the connector gives
    /// users the submit right, see [`Self::users_may_submit`]).
    fn submission(&self) -> bool {
        self.mode != Mode::Relay || self.auth.is_some()
    }

    /// Whether an authenticated user may submit here. Without stored connectors the listener kind decides.
    fn users_may_submit(&self) -> bool {
        match self.limits.permission_groups {
            Some(p) => p & receive::perm::EXCHANGE_USERS != 0,
            None => self.mode != Mode::Relay,
        }
    }

    /// Whether the session holds an SMTP right (`receive::right`) of its connector before authenticating. Sessions
    /// that authenticated, and listeners without stored connectors, keep the built-in rules (`None`).
    fn has_right(&self, r: u32) -> bool {
        self.auth.is_none() && self.limits.permissions.is_some_and(|p| p & r != 0)
    }

    /// The anti-spam agents run for anonymous mail on port 25, unless the session may bypass them (`BypassAntiSpam`,
    /// e.g. an `ExternalAuthoritative` connector).
    fn antispam_applies(&self) -> bool {
        antispam::applies(&self.state, self.mode, self.auth.is_some()) && !self.has_right(receive::right::BYPASS_ANTI_SPAM)
    }

    fn cmd_limit(&self) -> usize {
        if self.submission() { 8000 } else { 4000 }
    }

    // ------------------------------------------------------------------ I/O

    fn say(&mut self, code: u16, text: &str) {
        // Replies Exchange classes as `ParsingStatus.ProtocolError`: unrecognized command, syntax, bad sequence.
        if (500..=504).contains(&code) {
            self.err_mark.get_or_insert(self.wbuf.len());
        }
        self.queue_reply(code, vec![text.to_owned()]);
        self.wbuf.extend_from_slice(format!("{code} {text}\r\n").as_bytes());
    }

    /// Remembers a reply for the protocol log; it is logged when `flush` writes it.
    fn queue_reply(&mut self, code: u16, lines: Vec<String>) {
        if self.plog.enabled() {
            let lines = if code == 334 { vec!["<authentication response>".to_owned()] } else { lines };
            self.pending.push(Reply { start: self.wbuf.len(), code, lines });
        }
    }

    fn say_multi(&mut self, code: u16, lines: &[String]) {
        self.queue_reply(code, lines.to_vec());
        for (i, l) in lines.iter().enumerate() {
            let sep = if i + 1 == lines.len() { ' ' } else { '-' };
            self.wbuf.extend_from_slice(format!("{code}{sep}{l}\r\n").as_bytes());
        }
    }

    async fn flush(&mut self) -> std::io::Result<()> {
        if self.wbuf.is_empty() {
            return Ok(());
        }
        for r in std::mem::take(&mut self.pending) {
            self.plog.response('>', &r.code.to_string(), &r.lines);
        }
        let io = self.io.as_mut().expect("io present");
        let r = tokio::time::timeout(Duration::from_secs(60), async {
            io.write_all(&self.wbuf).await?;
            io.flush().await
        })
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()));
        self.wbuf.clear();
        r
    }

    fn buffered(&self) -> &[u8] {
        &self.rbuf[self.rstart..]
    }

    fn consume(&mut self, n: usize) {
        self.rstart += n;
        if self.rstart == self.rbuf.len() {
            self.rbuf.clear();
            self.rstart = 0;
        } else if self.rstart > 65536 {
            self.rbuf.drain(..self.rstart);
            self.rstart = 0;
        }
    }

    /// Reads more bytes from the socket (flushing pending replies first). `Ok(false)` on EOF.
    async fn fill(&mut self) -> Result<bool, ReadErr> {
        self.flush().await.map_err(ReadErr::Io)?;
        let left = self.deadline.saturating_duration_since(Instant::now());
        let wait = self.limits.idle_timeout.min(left);
        if wait.is_zero() {
            return Err(ReadErr::SessionExpired);
        }
        let mut tmp = [0u8; 8192];
        let io = self.io.as_mut().expect("io present");
        let mut stop = self.stop.clone();
        let stopped = async {
            match stop.as_mut() {
                Some(rx) => crate::stopped(rx).await,
                None => std::future::pending().await,
            }
        };
        let read = tokio::select! {
            biased;
            () = stopped => return Err(ReadErr::Stopped),
            r = tokio::time::timeout(wait, io.read(&mut tmp)) => r,
        };
        match read {
            Err(_) if wait >= left => Err(ReadErr::SessionExpired),
            Err(_) => Err(ReadErr::Timeout),
            Ok(Err(e)) => Err(ReadErr::Io(e)),
            Ok(Ok(0)) => Ok(false),
            Ok(Ok(n)) => {
                self.rbuf.extend_from_slice(&tmp[..n]);
                Ok(true)
            }
        }
    }

    /// Reads one line without its terminator. `Ok(None)` on EOF. Over-long lines are skipped and
    /// reported as `TooLong` once their end is reached.
    async fn read_line(&mut self, max: usize) -> Result<Option<(Vec<u8>, bool)>, ReadErr> {
        loop {
            if let Some(p) = self.buffered().iter().position(|&b| b == b'\n') {
                let mut line = self.buffered()[..p].to_vec();
                self.consume(p + 1);
                let cr = line.last() == Some(&b'\r');
                if cr {
                    line.pop();
                }
                if std::mem::take(&mut self.discarding) || line.len() > max {
                    return Err(ReadErr::TooLong);
                }
                return Ok(Some((line, cr)));
            }
            if self.buffered().len() > max {
                self.discarding = true;
                let n = self.buffered().len();
                self.consume(n);
            }
            if !self.fill().await? {
                return Ok(None);
            }
        }
    }

    /// Reads exactly `n` bytes into `out` (or discards them when `out` is `None`).
    async fn read_exact_n(&mut self, mut n: u64, mut out: Option<&mut Vec<u8>>) -> Result<bool, ReadErr> {
        while n > 0 {
            if self.buffered().is_empty() && !self.fill().await? {
                return Ok(false);
            }
            let take = (self.buffered().len() as u64).min(n) as usize;
            if let Some(o) = out.as_deref_mut() {
                o.extend_from_slice(&self.buffered()[..take]);
            }
            self.consume(take);
            n -= take as u64;
        }
        Ok(true)
    }

    // ------------------------------------------------------------------ main loop

    pub async fn run(mut self) -> std::io::Result<()> {
        self.plog.connect();
        if self.tls.is_some() {
            // Implicit TLS (465): the handshake is over before the session starts.
            self.log_tls();
        }
        let r = self.run_loop().await;
        let reason = if r.is_err() { "Remote(SocketError)" } else { self.disc };
        self.plog.disconnect(reason);
        r
    }

    /// The `*` row of a negotiated TLS session (`Util.FormatTlsSuccessResult`).
    fn log_tls(&mut self) {
        if let Some(t) = &self.tls {
            self.plog.note(&crate::protolog::tls_line(&t.version, &t.cipher, true));
        }
    }

    /// The `<` row of a command line. `AUTH` and `X-EXPS` are logged up to the mechanism only: what follows (an initial
    /// response) and the lines of the exchange that follow never reach the log.
    fn log_command(&self, line: &[u8]) {
        if !self.plog.enabled() {
            return;
        }
        let mut tokens = line.split(|&b| b == b' ').scan(0usize, |pos, t| {
            let start = *pos;
            *pos += t.len() + 1;
            Some((start, t))
        });
        let first = tokens.find(|(_, t)| !t.is_empty());
        let is_auth = first.is_some_and(|(_, t)| t.eq_ignore_ascii_case(b"AUTH") || t.eq_ignore_ascii_case(b"X-EXPS"));
        let shown = match (is_auth, tokens.find(|(_, t)| !t.is_empty())) {
            (true, Some((start, t))) => &line[..start + t.len()],
            _ => line,
        };
        self.plog.receive(shown);
    }

    async fn run_loop(&mut self) -> std::io::Result<()> {
        if self.limits.banner.is_empty() {
            let banner = format!("{} Microsoft ESMTP MAIL Service ready at {}", self.advertised_domain(), delivery::rfc2822_now());
            self.say(220, &banner);
        } else {
            let text = format!("{}\r\n", self.limits.banner.trim_end());
            if self.plog.enabled() {
                let lines: Vec<String> = text.lines().map(|l| l.get(4..).unwrap_or_default().to_owned()).collect();
                let code = text.get(..3).and_then(|c| c.parse().ok()).unwrap_or(220);
                self.queue_reply(code, lines);
            }
            self.wbuf.extend_from_slice(text.as_bytes());
        }
        loop {
            let limit = self.cmd_limit();
            let line = match self.read_line(limit).await {
                Ok(Some((l, _))) => l,
                Ok(None) => {
                    self.disc = "Remote";
                    return Ok(());
                }
                Err(ReadErr::TooLong) => {
                    self.say(500, "5.5.2 Command too long");
                    if self.after_command().await {
                        break;
                    }
                    continue;
                }
                Err(ReadErr::Timeout) => {
                    self.timed_out();
                    break;
                }
                Err(ReadErr::SessionExpired) => {
                    self.session_expired();
                    break;
                }
                Err(ReadErr::Io(e)) => return Err(e),
                // The service stops: Exchange closes the connection without a reply (SmtpInSession.ShutdownConnection).
                Err(ReadErr::Stopped) => return self.flush().await,
            };
            self.log_command(&line);
            let flow = self.command(&String::from_utf8_lossy(&line)).await;
            if matches!(flow, Ok(Flow::Continue)) && self.after_command().await {
                break;
            }
            match flow {
                Ok(Flow::Continue) => {}
                Ok(Flow::Close) => break,
                Err(ReadErr::Timeout) => {
                    self.timed_out();
                    break;
                }
                Err(ReadErr::SessionExpired) => {
                    self.session_expired();
                    break;
                }
                Err(ReadErr::Io(e)) => return Err(e),
                Err(ReadErr::Stopped) => return self.flush().await,
                Err(ReadErr::TooLong) => {
                    self.say(500, "5.5.2 Command too long");
                }
            }
        }
        self.flush().await
    }

    fn timed_out(&mut self) {
        self.disc = "Timeout";
        self.say(451, "4.7.0 Timeout waiting for client input");
    }

    fn session_expired(&mut self) {
        self.disc = "Timeout";
        let d = self.started.elapsed();
        let (s, ticks) = (d.as_secs(), d.subsec_nanos() / 100);
        let days = if s >= 86400 { format!("{}.", s / 86400) } else { String::new() };
        self.say(421, &format!("4.4.1 Connection timed out. Total session duration: {days}{:02}:{:02}:{:02}.{ticks:07}", s / 3600 % 24, s / 60 % 60, s % 60));
    }

    /// An earlier BDAT chunk without LAST is still open.
    fn bdat_ongoing(&self) -> bool {
        self.txn.as_ref().is_some_and(|t| t.bdat_started)
    }

    /// After each command: the reply of a protocol error is delayed (tarpit) for a client that has not
    /// authenticated, and the connection is closed after `max_protocol_errors`.
    async fn after_command(&mut self) -> bool {
        let Some(mark) = self.err_mark.take() else { return false };
        // An error answered while more commands are already waiting (pipelining) is not counted.
        if self.buffered().contains(&b'\n') {
            return false;
        }
        self.errors += 1;
        let max = self.limits.max_protocol_errors;
        if max != 0 && self.errors > max {
            self.wbuf.truncate(mark.min(self.wbuf.len()));
            self.pending.retain(|r| r.start < mark);
            self.disc = "TooManyErrors";
            let n = self.errors;
            self.say(421, &format!("4.7.0 Too many protocol errors ({n}) on this connection, closing transmission channel."));
            self.err_mark = None;
            return true;
        }
        if self.auth.is_none() && !self.limits.tarpit.is_zero() && mark <= self.wbuf.len() {
            let tail = self.wbuf.split_off(mark);
            let (early, late): (Vec<Reply>, Vec<Reply>) = std::mem::take(&mut self.pending).into_iter().partition(|r| r.start < mark);
            self.pending = early;
            let _ = self.flush().await;
            if let Some(r) = late.first() {
                let why = format!("{} {}", r.code, r.lines.join(" "));
                let note = format!("Tarpit for '{}' due to '{why}'", crate::protolog::time_span(self.limits.tarpit));
                self.plog.info(Some(note.as_bytes()), None);
            }
            tokio::time::sleep(self.limits.tarpit).await;
            self.wbuf = tail;
            self.pending = late.into_iter().map(|r| Reply { start: r.start - mark, ..r }).collect();
        }
        false
    }

    async fn command(&mut self, line: &str) -> Result<Flow, ReadErr> {
        let line = line.trim_end();
        let (verb, args) = line.split_once(' ').map_or((line, ""), |(v, a)| (v, a.trim()));
        match verb.to_ascii_uppercase().as_str() {
            "HELO" => self.helo(args, false),
            "EHLO" => self.helo(args, true),
            "STARTTLS" => return self.starttls(args).await,
            "AUTH" => return self.auth(args, false).await,
            "X-EXPS" => return self.auth(args, true).await,
            "MAIL" => {
                self.mail(args).await;
                if std::mem::take(&mut self.closing) {
                    return Ok(Flow::Close);
                }
            }
            "RCPT" => self.rcpt(args).await,
            "DATA" => return self.data(args).await,
            "BDAT" => return self.bdat(args).await,
            "RSET" | "QUIT" if !args.is_empty() => self.say(501, "5.5.4 Invalid arguments"),
            "RSET" => {
                self.txn = None;
                self.say(250, "2.0.0 Resetting");
            }
            "NOOP" => self.say(250, "2.0.0 OK"),
            "QUIT" => {
                self.say(221, "2.0.0 Service closing transmission channel");
                return Ok(Flow::Close);
            }
            "HELP" if self.bdat_ongoing() => self.say(503, "5.5.1 Bad sequence of commands"),
            "HELP" => {
                self.say_multi(
                    214,
                    &[
                        "This server supports the following commands:".into(),
                        "HELO EHLO STARTTLS RCPT DATA RSET MAIL QUIT HELP AUTH BDAT".into(),
                    ],
                );
            }
            "VRFY" => self.say(252, "2.1.5 Cannot VRFY user"),
            "EXPN" => self.say(502, "5.3.3 Command not implemented"),
            _ => {
                // Exchange echoes the verb: `500 5.3.3 Unrecognized command 'BOGUS'` (live capture).
                let mut shown: String = verb.chars().filter(char::is_ascii_graphic).take(32).collect();
                if line.is_empty() {
                    shown = "unknown".into();
                }
                self.say(500, &format!("5.3.3 Unrecognized command '{shown}'"));
            }
        }
        Ok(Flow::Continue)
    }

    // ------------------------------------------------------------------ commands

    fn helo(&mut self, args: &str, ehlo: bool) {
        if self.tls.is_some() && std::mem::take(&mut self.tls_rows) {
            self.plog.note("Client certificate chain validation status: 'EmptyCertificate'");
            self.plog.note("TlsDomainCapabilities='None'; Status='NoRemoteCertificate'");
        }
        if self.bdat_ongoing() {
            return self.say(503, "5.5.1 Bad sequence of commands");
        }
        // An empty domain is accepted unless the connector
        // has RequireEHLODomain (default false), a malformed one is `501 5.5.4 Invalid domain name`.
        if !args.is_empty() && !valid_helo_domain(args) {
            self.say(501, "5.5.4 Invalid domain name");
            return;
        }
        self.helo = Some(args.to_owned());
        self.txn = None;
        let hello = format!("{} Hello [{}]", self.advertised_domain(), self.peer.ip());
        if !ehlo {
            self.say(250, &hello);
            return;
        }
        let size = match self.limits.size_mode {
            0 => None,
            2 => Some("SIZE".to_owned()),
            _ => Some(format!("SIZE {}", self.limits.max_message_size)),
        };
        let mut l = vec![hello];
        l.extend(size);
        l.extend(["PIPELINING".to_owned(), "DSN".to_owned()]);
        l.push("ENHANCEDSTATUSCODES".into());
        if self.can_starttls() {
            l.push("STARTTLS".into());
            // Before TLS, where the connector has
            // `AuthMechanism ExchangeServer` (the Default Frontend, port 25: live capture).
            let anonymous_tls = match self.limits.auth_mechanism {
                Some(m) => m & receive::auth::EXCHANGE_SERVER != 0,
                None => self.mode == Mode::Relay,
            };
            if anonymous_tls {
                l.push("X-ANONYMOUSTLS".into());
            }
        }
        // The `AUTH` line (GSSAPI NTLM LOGIN, those that apply), then `X-EXPS`.
        // `GSSAPI` is listed when the connector has Integrated authentication and `EnableAuthGSSAPI`
        // (SmtpInSessionUtils.ShouldAuthGssApiBeAdvertised). exmail has no Kerberos acceptor, so a client that tries it
        // gets `504 5.7.4` and falls back to NTLM. Exchange never offers PLAIN.
        let mechs = self.auth_mechanisms();
        if !mechs.is_empty() {
            l.push(format!("AUTH {}", mechs.join(" ")));
        }
        if self.exps_available() {
            l.push("X-EXPS NTLM".into());
        }
        l.extend(["8BITMIME", "BINARYMIME", "CHUNKING", "SMTPUTF8"].map(String::from));
        self.say_multi(250, &l);
    }

    /// Whether the receive connector's `AuthMechanism` has `flag` (no connector settings: the listener's built-in set).
    fn connector_auth(&self, flag: u32) -> bool {
        self.limits.auth_mechanism.is_none_or(|m| m & flag != 0)
    }

    fn can_starttls(&self) -> bool {
        self.tls.is_none() && self.state.tls.is_some() && self.connector_auth(receive::auth::TLS)
    }

    /// The `AUTH` mechanisms on offer. None once the session is authenticated.
    fn auth_mechanisms(&self) -> Vec<&'static str> {
        if self.auth.is_some() {
            return vec![];
        }
        let mut m = Vec::new();
        if self.connector_auth(receive::auth::INTEGRATED) {
            if self.limits.enable_auth_gssapi {
                m.push("GSSAPI");
            }
            m.push("NTLM");
        }
        if self.login_available() {
            m.push("LOGIN");
        }
        m
    }

    fn login_available(&self) -> bool {
        self.users_may_submit()
            && self.tls.is_some()
            && self.auth.is_none()
            && self.connector_auth(receive::auth::BASIC_AUTH | receive::auth::BASIC_AUTH_REQUIRE_TLS)
    }

    /// `X-EXPS NTLM`: Exchange servers authenticating to each other, offered where the connector has
    /// `AuthMechanism ExchangeServer` (the Default Frontend connector on port 25).
    fn exps_available(&self) -> bool {
        self.auth.is_none()
            && match self.limits.auth_mechanism {
                Some(m) => m & receive::auth::EXCHANGE_SERVER != 0,
                None => self.mode == Mode::Relay,
            }
    }

    async fn starttls(&mut self, args: &str) -> Result<Flow, ReadErr> {
        // Hello, no open BDAT, arguments, then "already negotiated" (live capture: a
        // STARTTLS after TLS without a new EHLO says "Send hello first"; one inside a transaction is accepted).
        if self.helo.is_none() {
            self.say(503, "5.5.2 Send hello first");
        } else if self.bdat_ongoing() {
            self.say(503, "5.5.1 Bad sequence of commands");
        } else if !args.is_empty() {
            self.say(501, "5.5.4 Invalid arguments");
        } else if self.tls.is_some() {
            self.say(503, "5.5.2 Only one STARTTLS command can be issued per session");
        } else if self.state.tls.is_none() {
            self.say(554, "5.7.3 Unable to initialize security subsystem");
        } else if !self.buffered().is_empty() {
            // Plaintext injected after STARTTLS (CVE-2011-0411 class): refuse and drop.
            self.say(554, "5.5.0 Bad sequence of commands");
            return Ok(Flow::Close);
        } else {
            self.say(220, "2.0.0 SMTP server ready");
            self.flush().await.map_err(ReadErr::Io)?;
            let acceptor = self.state.tls.clone().expect("checked");
            let io = self.io.take().expect("io present");
            match tokio::time::timeout(Duration::from_secs(30), acceptor.accept(io)).await {
                Ok(Ok(stream)) => {
                    self.tls = Some(tls_info(stream.get_ref().1));
                    self.tls_rows = true;
                    self.log_tls();
                    self.io = Some(Box::new(stream));
                    // RFC 3207: discard everything learned before TLS.
                    self.helo = None;
                    self.auth = None;
                    self.txn = None;
                }
                _ => return Ok(Flow::Close),
            }
        }
        Ok(Flow::Continue)
    }

    /// The largest message DATA/BDAT takes: the connector's `MaxMessageSize`; for an authenticated sender the mailbox's
    /// `MaxSendSize`, else the organization's, instead (never more than the connector or exmail's built-in size allows,
    /// whichever is larger). A directory or configuration that cannot be read leaves the connector's limit; the
    /// categorizer checks again. `MAIL FROM` with `SIZE=` asks the connector only (`MailCommandHelpers.ValidateSizeRestrictions`).
    fn message_size_limit(&self) -> impl Future<Output = usize> + Send + use<> {
        let (account, connector) = (self.auth.as_ref().map(|a| a.account.id), self.limits.max_message_size);
        let state = self.state.clone();
        async move {
            let Some(account) = account else { return connector };
            let own = match crate::route::directory(&state).snapshot().await {
                Ok(snap) => snap.mailbox_limits(account).max_send,
                Err(e) => {
                    tracing::warn!(error = %e, "directory unreadable, connector message size limit used");
                    return connector;
                }
            };
            let limit = match own {
                Some(n) => Some(n),
                None => match ex_directory::transport::config::load(&state.store).await {
                    Ok(c) => c.max_send_size,
                    Err(e) => {
                        tracing::warn!(error = %e, "transport config unreadable, connector message size limit used");
                        return connector;
                    }
                },
            };
            let most = connector.max(crate::Limits::default().max_message_size);
            limit.map_or(most, |n| usize::try_from(n).map_or(most, |n| n.min(most)))
        }
    }

    async fn auth(&mut self, args: &str, exps: bool) -> Result<Flow, ReadErr> {
        // Order: open BDAT, missing mechanism, hello, already
        // authenticated, open transaction, then the mechanism (LOGIN, only with BasicAuth on the connector and TLS
        // up when it has BasicAuthRequireTLS; NTLM; everything else, GSSAPI included, is `504 5.7.4`). `X-EXPS`
        // exists only on a connector with ExchangeServer authentication (AuthSmtpCommandParser.ParseAuthMechanism).
        if self.bdat_ongoing() {
            self.say(503, "5.5.1 Bad sequence of commands");
            return Ok(Flow::Continue);
        }
        let (mech, initial) = args.split_once(' ').map_or((args, None), |(m, i)| (m, Some(i.trim())));
        if mech.is_empty() || (exps && !self.exps_available()) {
            self.say(504, "5.7.4 Unrecognized authentication type");
            return Ok(Flow::Continue);
        }
        if self.helo.is_none() {
            self.say(503, "5.5.2 Send hello first");
            return Ok(Flow::Continue);
        }
        if self.auth.is_some() {
            self.say(503, "5.5.2 Auth command already specified");
            return Ok(Flow::Continue);
        }
        if self.txn.is_some() {
            self.say(503, "5.5.1 Bad sequence of commands");
            return Ok(Flow::Continue);
        }
        if mech.eq_ignore_ascii_case("NTLM") && self.connector_auth(receive::auth::INTEGRATED) {
            return self.auth_ntlm(initial, exps).await;
        }
        if exps || !mech.eq_ignore_ascii_case("LOGIN") || !self.login_available() {
            self.say(504, "5.7.4 Unrecognized authentication type");
            return Ok(Flow::Continue);
        }
        let user = match initial {
            Some(i) => Some(i.to_owned()),
            None => {
                self.say(334, "VXNlcm5hbWU6");
                self.read_sasl().await?
            }
        };
        let Some(user) = user else { return Ok(Flow::Continue) };
        // A username that is not base64 fails the exchange at once (live capture: `535 5.7.3`, no password prompt).
        let Ok(username) = Credentials::decode_sasl_login_line(&user) else {
            return self.auth_failed("").await;
        };
        self.say(334, "UGFzc3dvcmQ6");
        let Some(pass) = self.read_sasl().await? else { return Ok(Flow::Continue) };
        let Ok(password) = Credentials::decode_sasl_login_line(&pass) else {
            return self.auth_failed(&username).await;
        };
        let creds = Credentials { username, password };
        match ex_auth::authenticate_as(&self.state.store, &creds, self.state.default_domain().as_deref(), ex_auth::Via::new(ex_auth::AppProtocol::Smtp, Some(self.peer.ip()))).await {
            Ok(account) => {
                self.auth = Some(Authed { account });
                self.say(235, "2.7.0 Authentication successful");
            }
            Err(ex_auth::AuthError::Store(e)) => {
                tracing::error!(error = %e, "store error during SMTP AUTH");
                self.say(454, "4.7.0 Temporary authentication failure");
            }
            // Directory (Active Directory) unreachable: retryable, not "wrong password".
            Err(ex_auth::AuthError::Unavailable) => self.say(454, "4.7.0 Temporary authentication failure"),
            Err(_) => return self.auth_failed(&creds.username).await,
        }
        Ok(Flow::Continue)
    }

    /// The failure is counted and tarpitted; once more than
    /// `MaxLogonFailures` happened the reply is `421 4.5.11` and the connection closes.
    async fn auth_failed(&mut self, user: &str) -> Result<Flow, ReadErr> {
        self.auth_failed_for(user, false).await
    }

    /// `exps`: a failed `X-EXPS` is answered `454 4.7.0` and the connection closes (HandleAuthFailure, `expsCommand`).
    async fn auth_failed_for(&mut self, user: &str, exps: bool) -> Result<Flow, ReadErr> {
        tracing::info!(peer = %self.peer, user = %user, "SMTP authentication failed");
        self.auth_failures += 1;
        self.tarpit().await;
        if self.limits.max_auth_failures > 0 && self.auth_failures > self.limits.max_auth_failures {
            let n = self.auth_failures;
            self.say(421, &format!("4.5.11 Too many authentication errors ({n}) on this connection, closing transmission channel."));
            return Ok(Flow::Close);
        }
        if exps {
            self.say(454, "4.7.0 Temporary authentication failure");
            return Ok(Flow::Close);
        }
        self.say(535, "5.7.3 Authentication unsuccessful");
        Ok(Flow::Continue)
    }

    /// `AUTH NTLM [blob]` and `X-EXPS NTLM [blob]`: the challenge exchange of Exchange's SSPI-backed SASL NTLM.
    /// Without an initial
    /// blob the server answers `334 NTLM supported`; the Type 1 is answered `334 <Type 2>`, the Type 3 `235`; a
    /// lone `*` cancels (`501 5.5.4`); `=` is an empty initial response. A failed negotiation is a counted logon
    /// failure (`535 5.7.3`, `454 4.7.0` and a disconnect for X-EXPS, `421 4.5.11` past MaxLogonFailures).
    async fn auth_ntlm(&mut self, initial: Option<&str>, exps: bool) -> Result<Flow, ReadErr> {
        use base64::Engine;
        use ex_auth::ntlm::{self, ServerNames};
        let b64 = base64::engine::general_purpose::STANDARD;
        let first = match initial {
            Some("*") => {
                self.say(501, "5.5.4 Authentication cancelled");
                return Ok(Flow::Continue);
            }
            Some(i) if !i.is_empty() && i != "=" => i.to_owned(),
            _ => {
                self.say(334, "NTLM supported");
                match self.read_sasl().await? {
                    Some(l) => l,
                    None => return Ok(Flow::Continue),
                }
            }
        };
        let names = ServerNames::from_config(&self.state.config.hostname, &self.state.config.domains);
        let Ok(type1) = b64.decode(&first) else { return self.auth_failed_for("", exps).await };
        let Ok(challenge) = ntlm::challenge(&names, &type1) else { return self.auth_failed_for("", exps).await };
        self.say(334, &b64.encode(&challenge.type2));
        let Some(line) = self.read_sasl().await? else { return Ok(Flow::Continue) };
        let Ok(type3) = b64.decode(&line) else { return self.auth_failed_for("", exps).await };
        let Ok(t3) = ntlm::parse_authenticate(&type3) else { return self.auth_failed_for("", exps).await };
        let who = if t3.domain.is_empty() { t3.user.clone() } else { format!("{}\\{}", t3.domain, t3.user) };
        // A domain that is not ours is another domain's user (Windows would pass it to that domain's controller).
        let own = t3.user.contains('@')
            || names.is_own_domain(&t3.domain)
            || self
                .state
                .config
                .domains
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&t3.domain) || d.split('.').next().is_some_and(|l| l.eq_ignore_ascii_case(&t3.domain)));
        if !own {
            return self.auth_failed_for(&who, exps).await;
        }
        let via = ex_auth::Via::new(ex_auth::AppProtocol::Smtp, Some(self.peer.ip()));
        let (account, candidates) = match ex_auth::ntlm_candidates(&self.state.store, &t3.user, &t3.domain, self.state.default_domain().as_deref(), via).await {
            Ok(v) => v,
            Err(ex_auth::AuthError::Store(e)) => {
                tracing::error!(error = %e, "store error during SMTP NTLM AUTH");
                self.say(454, "4.7.0 Temporary authentication failure");
                return Ok(Flow::Continue);
            }
            Err(ex_auth::AuthError::Unavailable) => {
                self.say(454, "4.7.0 Temporary authentication failure");
                return Ok(Flow::Continue);
            }
            Err(_) => return self.auth_failed_for(&who, exps).await,
        };
        let Some(matched) = candidates.iter().find(|c| ntlm::verify(&challenge, &type3, &t3, &c.nt_hash).is_ok()) else {
            return self.auth_failed_for(&who, exps).await;
        };
        // The proof is good. Exchange then checks the account's rights on the connector
        // (AuthCommandHelpers.OnAuthenticationComplete: `HasSMTPSubmitPermission`): the Default Frontend connector
        // (port 25) gives users no submit permission, and `X-EXPS` is for Exchange servers' machine accounts, which
        // exmail does not have: both fail like any other logon.
        if exps || !self.users_may_submit() {
            return self.auth_failed_for(&who, exps).await;
        }
        ex_auth::app_password::note_ntlm_success(&self.state.store, matched, via.ip).await;
        tracing::debug!(peer = %self.peer, user = %account.primary_address, "SMTP NTLM authentication succeeded");
        self.auth = Some(Authed { account });
        self.say(235, "2.7.0 Authentication successful");
        Ok(Flow::Continue)
    }

    /// Slows down answers to failed logons and rejected recipients (Exchange `TarpitInterval`).
    async fn tarpit(&mut self) {
        if !self.limits.tarpit.is_zero() {
            let _ = self.flush().await;
            tokio::time::sleep(self.limits.tarpit).await;
        }
    }

    /// Reads one SASL response line; `None` if the client cancelled with `*` (reply already sent).
    async fn read_sasl(&mut self) -> Result<Option<String>, ReadErr> {
        match self.read_line(12288).await {
            Ok(Some((l, _))) => {
                let s = String::from_utf8_lossy(&l).trim().to_owned();
                if s == "*" {
                    self.say(501, "5.5.4 Authentication cancelled");
                    Ok(None)
                } else {
                    Ok(Some(s))
                }
            }
            Ok(None) => Err(ReadErr::Io(std::io::ErrorKind::UnexpectedEof.into())),
            Err(ReadErr::TooLong) => {
                self.say(501, "5.5.4 Authentication response too long");
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    async fn mail(&mut self, args: &str) {
        // The sequence is checked first, then the address, then the
        // state of the transaction, the right to submit, and last the parameters.
        if self.helo.is_none() {
            return self.say(503, "5.5.2 Send hello first");
        }
        if self.bdat_ongoing() {
            return self.say(503, "5.5.1 Bad sequence of commands");
        }
        let Some(rest) = args.get(..5).filter(|p| p.eq_ignore_ascii_case("FROM:")).map(|_| &args[5..]) else {
            return self.say(501, "5.5.4 Unrecognized parameter");
        };
        let rest = rest.trim_start();
        if rest.is_empty() {
            return self.say(501, "5.1.7 Invalid address");
        }
        let Some((sender, params)) = parse_path(rest) else {
            return self.say(501, "5.1.7 Invalid address");
        };
        let utf8 = params.split_whitespace().any(|t| t.eq_ignore_ascii_case("SMTPUTF8"));
        if !sender.is_empty() && !mail_address_ok(&sender) {
            return self.say(501, "5.1.7 Invalid address");
        }
        if !sender.is_ascii() && !utf8 {
            return self.say(501, "5.1.6 SMTPUTF8 argument required.");
        }
        if self.limits.require_tls && self.tls.is_none() {
            self.closing = true;
            return self.say(451, "5.7.3 STARTTLS is required to send mail");
        }
        if self.txn.is_some() {
            return self.say(503, "5.5.2 Sender already specified");
        }
        if self.limits.message_rate_source != 0
            && let Some(gate) = self.limits.gate.clone()
            && gate.throttled(self.peer.ip(), self.limits.message_rate_limit)
        {
            self.closing = true;
            return self.say(421, "4.4.2 Message submission rate for this client has exceeded the configured limit");
        }
        let anonymous_allowed = match (self.limits.permissions, self.limits.permission_groups) {
            (Some(p), _) => p & receive::right::SMTP_SUBMIT != 0,
            (None, Some(p)) => p & receive::perm::ANONYMOUS_USERS != 0,
            (None, None) => !self.submission(),
        };
        if !anonymous_allowed && self.auth.is_none() {
            // Same answer before and after STARTTLS (live capture of the Client Frontend connector); Exchange then
            // drops the connection (MailCommandHelpers: shouldDisconnect = true).
            self.closing = true;
            return self.say(530, "5.7.57 SMTP; Client was not authenticated to send anonymous mail during MAIL FROM");
        }
        let mut body: Option<Body> = None;
        let (mut ret, mut envid, mut auth_seen, mut size, mut utf8_seen) = (None, None, false, None::<u64>, false);
        for p in params.split_whitespace() {
            let invalid = |s: &mut Self| s.say(501, "5.5.4 Invalid arguments");
            let (k, v) = match p.split_once('=') {
                Some((k, v)) if !k.is_empty() && !v.is_empty() => (k, v),
                None if p.eq_ignore_ascii_case("SMTPUTF8") => (p, ""),
                _ => return invalid(self),
            };
            match k.to_ascii_lowercase().as_str() {
                "size" => {
                    if size.is_some() || v.len() > 20 {
                        return invalid(self);
                    }
                    match v.parse::<i64>() {
                        Ok(n) if n >= 0 => size = Some(n as u64),
                        _ if v.bytes().all(|b| b.is_ascii_digit()) => {
                            return self.say(552, "5.3.4 Message size exceeds fixed maximum message size");
                        }
                        _ => return invalid(self),
                    }
                }
                "smtputf8" if v.is_empty() && !utf8_seen => utf8_seen = true,
                "body" if body.is_none() => {
                    body = Some(match v.to_ascii_lowercase().as_str() {
                        "7bit" => Body::SevenBit,
                        "8bitmime" => Body::EightBit,
                        "binarymime" => Body::Binary,
                        _ => return self.say(501, "5.5.4 Unsupported BODY type"),
                    })
                }
                // DSN parameters: a repeated or malformed one is `501 5.5.4 Invalid arguments` (live capture).
                "ret" if ret.is_none() => match dsn::parse_ret(v) {
                    Some(r) => ret = Some(r),
                    None => return invalid(self),
                },
                "envid" if envid.is_none() => match dsn::parse_envid(v) {
                    Some(e) => envid = Some(e),
                    None => return invalid(self),
                },
                "auth" if !auth_seen && v.len() <= 500 => auth_seen = true,
                _ => return invalid(self),
            }
        }
        if size.is_some_and(|n| n > self.limits.max_message_size as u64) {
            return self.say(552, "5.3.4 Message size exceeds fixed maximum message size");
        }
        let body = body.unwrap_or(Body::SevenBit);
        // Exchange checks the right to use the sender address (SendAs) after DATA, in `finish`; the null sender
        // is fine (live capture of the Client Frontend connector).
        let env = dsn::Envelope::new(ret.unwrap_or_default(), envid, self.helo.as_deref().unwrap_or_default());
        self.txn = Some(Txn { sender, utf8, body, env, rcpts: vec![], bdat: vec![], bdat_started: false, bdat_failed: false });
        self.messages += 1;
        if let Some(id) = self.plog.id() {
            let data = format!("{id};{};{}", ex_directory::transport::protocollog::stamp(self.started_utc), self.messages);
            self.plog.info(Some(data.as_bytes()), Some("receiving message"));
        }
        self.say(250, "2.1.0 Sender OK");
    }

    async fn rcpt(&mut self, args: &str) {
        if self.helo.is_none() {
            return self.say(503, "5.5.2 Send hello first");
        }
        let Some(txn) = self.txn.as_ref() else {
            return self.say(503, "5.5.2 Need mail command");
        };
        if txn.bdat_started {
            return self.say(503, "5.5.1 Bad sequence of commands");
        }
        let Some(rest) = args.get(..3).filter(|p| p.eq_ignore_ascii_case("TO:")).map(|_| &args[3..]) else {
            return self.say(501, "5.5.4 Unrecognized parameter");
        };
        let Some((mut addr, params)) = parse_path(rest) else {
            return self.say(501, "5.1.3 Invalid address");
        };
        if addr.eq_ignore_ascii_case("postmaster") {
            addr = format!("postmaster@{}", self.fqdn());
        }
        let domain_ok = |d: &str| d.len() <= 255 && d.split('.').all(|l| l.len() <= 63);
        if !mail_address_ok(&addr) || !addr.rsplit_once('@').is_some_and(|(_, d)| domain_ok(d)) {
            return self.say(501, "5.1.3 Invalid address");
        }
        if !addr.is_ascii() && !txn.utf8 {
            return self.say(501, "5.1.8 UTF-8 addresses not supported");
        }
        let mut rdsn = dsn::RcptDsn::default();
        let mut orcpt_seen = false;
        for p in params.split_whitespace() {
            let (k, v) = p.split_once('=').map_or((p, ""), |(k, v)| (k, v));
            match k.to_ascii_uppercase().as_str() {
                "NOTIFY" if rdsn.notify.is_default() => match dsn::parse_notify(v) {
                    Some(n) => rdsn.notify = n,
                    None => return self.say(501, "5.5.4 Invalid arguments"),
                },
                "ORCPT" if !orcpt_seen => match dsn::parse_orcpt(v) {
                    Some(o) => {
                        orcpt_seen = true;
                        rdsn.orcpt = Some(o);
                    }
                    None => return self.say(501, "5.5.4 Invalid arguments"),
                },
                "NOTIFY" | "ORCPT" => return self.say(501, "5.5.4 Invalid arguments"),
                _ => return self.say(501, "5.5.4 Invalid arguments"),
            }
        }
        let max = if self.submission() { self.limits.max_recipients_submission } else { self.limits.max_recipients_relay };
        if txn.rcpts.len() >= max && !self.has_right(receive::right::BYPASS_MESSAGE_SIZE_LIMIT) {
            return self.say(452, "4.5.3 Too many recipients");
        }
        let snap = match route::directory(&self.state).snapshot().await {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "recipient lookup failed");
                return self.say(451, "4.3.0 Temporary server error. Please try again later.");
            }
        };
        let known = snap.resolve(&addr).is_some();
        let domains = self.state.accepted_domains();
        let entry = domains.for_address(&addr);
        let accepted_domain = entry.is_some();
        let validates = entry.is_some_and(|e| e.address_book_enabled);
        // Recipient Filter agent (blocked recipients, recipient validation) for anonymous mail on port 25.
        if self.antispam_applies()
            && let Some(r) = antispam::recipient_filter(&self.state, &addr, known, validates)
        {
            self.tarpit().await;
            return self.say(r.code, &r.text);
        }
        if !known && !self.submission() {
            let accepted = accepted_domain;
            if !accepted && self.has_right(receive::right::SMTP_ACCEPT_ANY_RECIPIENT) {
                // A recipient outside the accepted domains needs
                // ms-Exch-SMTP-Accept-Any-Recipient (a relay connector's ACE for ANONYMOUS LOGON, or the externally
                // secured servers of an `ExternalAuthoritative` connector); the message then goes to the queue.
                let txn = self.txn.as_mut().expect("checked");
                txn.rcpts.push(Rcpt { addr, dsn: rdsn });
                return self.say(250, "2.1.5 Recipient OK");
            }
            // InternalRelay / ExternalRelay domain is a one-off recipient that the send connectors route. A domain whose
            // `AddressBookEnabled` is off is not looked up at RCPT: accepted here, reported after DATA.
            let relayed = entry.is_some_and(|e| !e.is_authoritative());
            let unvalidated = accepted && !validates;
            if relayed || unvalidated || (accepted && self.antispam_applies() && antispam::accepts_unknown_recipients(&self.state)) {
                // RecipientValidationEnabled is off: accepted here, reported as undeliverable after DATA.
                let txn = self.txn.as_mut().expect("checked");
                txn.rcpts.push(Rcpt { addr, dsn: rdsn });
                return self.say(250, "2.1.5 Recipient OK");
            }
            self.tarpit().await;
            return if accepted {
                // Live capture: a vanilla Exchange (no recipient-filter agent) answers `250 2.1.5 Recipient OK`
                // here and bounces later. We reject instead: no backscatter NDRs to forged senders, and the
                // text is the one Exchange puts in that bounce (RESOLVER.ADR.RecipientNotFound).
                self.say(550, "5.1.10 RESOLVER.ADR.RecipientNotFound; Recipient not found by SMTP address lookup")
            } else {
                self.say(550, "5.7.54 SMTP; Unable to relay recipient in non-accepted domain")
            };
        }
        if known && !self.submission() {
            // Delivery restrictions that do not depend on the message ("require sender authentication", public folder
            // permission; the accept and reject lists judge the P2 sender, which only `DATA` brings). Exchange accepts the recipient here and bounces after DATA with these very
            // codes (live capture); from a sender we cannot send a report to, refuse right away like the unknown
            // recipient above. Submissions get the NDR after DATA instead.
            let sender = if txn.sender.is_empty() { None } else { snap.account_for_address(&txn.sender) };
            let ctx = ex_directory::SenderContext { account: sender, authenticated: false, ..Default::default() };
            let cat = snap.categorize(ctx, &[addr.as_str()]);
            // Only restrictions: a forwarding fault in the directory is the categorizer's, reported after DATA.
            use ex_directory::FailureReason::{GroupRequiresAuthentication, MailboxRequiresAuthentication, PublicFolderDenied};
            if let Some(f) = cat.failures.iter().find(|f| matches!(f.reason, GroupRequiresAuthentication | MailboxRequiresAuthentication | PublicFolderDenied) && f.address.eq_ignore_ascii_case(&addr)) {
                let (code, text) = route::refusal(f.reason);
                self.tarpit().await;
                return self.say(550, &format!("{code} {text}"));
            }
        }
        let txn = self.txn.as_mut().expect("checked");
        txn.rcpts.push(Rcpt { addr, dsn: rdsn });
        self.say(250, "2.1.5 Recipient OK");
    }

    async fn data(&mut self, args: &str) -> Result<Flow, ReadErr> {
        if self.helo.is_none() {
            self.say(503, "5.5.2 Send hello first");
            return Ok(Flow::Continue);
        }
        let Some(txn) = self.txn.as_ref() else {
            self.say(503, "5.5.2 Need mail command");
            return Ok(Flow::Continue);
        };
        if txn.rcpts.is_empty() {
            self.say(503, "5.5.2 Need rcpt command");
            return Ok(Flow::Continue);
        }
        if !args.is_empty() {
            self.say(501, "5.5.4 Invalid arguments");
            return Ok(Flow::Continue);
        }
        if txn.bdat_started || txn.body == Body::Binary {
            self.say(503, "5.5.1 Bad sequence of commands");
            return Ok(Flow::Continue);
        }
        self.say(354, "Start mail input; end with <CRLF>.<CRLF>");
        let started = Instant::now();
        let max = self.message_size_limit().await;
        let mut data: Vec<u8> = Vec::new();
        let (mut too_big, mut bare_lf) = (false, false);
        loop {
            // Exchange reads the DATA body in bulk (`DataBdatHelpers`, MIME parser): the 4000/8000 `MaxLineLength` only
            // limits command lines, so a long body line is fine; only the message size bounds it (552 5.3.4).
            match self.read_line(max.saturating_add(3)).await {
                Ok(Some((line, cr))) => {
                    if line == b"." {
                        break;
                    }
                    if !cr {
                        bare_lf = true;
                    }
                    if too_big {
                        continue;
                    }
                    let l = if line.first() == Some(&b'.') { &line[1..] } else { &line[..] };
                    if data.len() + l.len() + 2 > max {
                        too_big = true;
                        data = Vec::new();
                        continue;
                    }
                    data.extend_from_slice(l);
                    data.extend_from_slice(b"\r\n");
                }
                Ok(None) => return Err(ReadErr::Io(std::io::ErrorKind::UnexpectedEof.into())),
                Err(ReadErr::TooLong) => {
                    too_big = true;
                    data = Vec::new();
                }
                Err(e) => return Err(e),
            }
        }
        if too_big {
            self.txn = None;
            self.say(552, "5.3.4 Message size exceeds fixed maximum message size");
        } else if bare_lf {
            self.txn = None;
            self.say(554, "5.6.0 Invalid message content, contains bare linefeeds");
        } else {
            self.finish(data, started).await;
        }
        Ok(Flow::Continue)
    }

    async fn bdat(&mut self, args: &str) -> Result<Flow, ReadErr> {
        // The sequence is checked before the arguments and the chunk is not read (the lab answers at once).
        let seq = match self.txn.as_ref() {
            _ if self.helo.is_none() => Some("5.5.2 Send hello first"),
            None => Some("5.5.2 Need mail command"),
            Some(t) if t.rcpts.is_empty() => Some("5.5.2 Need rcpt command"),
            Some(_) => None,
        };
        if let Some(t) = seq {
            self.say(503, t);
            return Ok(Flow::Continue);
        }
        let mut it = args.split_whitespace();
        let size = it.next().and_then(|s| s.parse::<u64>().ok());
        let last = match it.next() {
            None => false,
            Some(l) if l.eq_ignore_ascii_case("LAST") => true,
            _ => {
                self.say(501, "5.5.4 Syntax error in parameters or arguments");
                return Ok(Flow::Continue);
            }
        };
        let (Some(size), None) = (size, it.next()) else {
            self.say(501, "5.5.4 Syntax error in parameters or arguments");
            return Ok(Flow::Continue);
        };
        // The chunk bytes follow immediately and must be consumed whatever we answer.
        let max = self.message_size_limit().await as u64;
        if size > max.saturating_mul(2).max(1 << 20) {
            self.say(552, "5.3.4 Message size exceeds fixed maximum message size");
            return Ok(Flow::Close);
        }
        let started = Instant::now();
        let ok_state = match self.txn.as_ref() {
            None => Err((503, "5.5.2 Need mail command")),
            Some(t) if t.rcpts.is_empty() => Err((503, "5.5.2 Need rcpt command")),
            Some(t) if t.bdat_failed => Err((503, "5.5.1 Bad sequence of commands")),
            Some(t) if t.bdat.len() as u64 + size > max => Err((552, "5.3.4 Message size exceeds fixed maximum message size")),
            Some(_) => Ok(()),
        };
        match ok_state {
            Err((code, text)) => {
                self.read_exact_n(size, None).await?;
                if let Some(t) = self.txn.as_mut() {
                    t.bdat_failed = true;
                    if code == 552 {
                        t.bdat = Vec::new();
                    }
                }
                self.say(code, text);
            }
            Ok(()) => {
                let mut chunk = Vec::new();
                if !self.read_exact_n(size, Some(&mut chunk)).await? {
                    return Err(ReadErr::Io(std::io::ErrorKind::UnexpectedEof.into()));
                }
                let t = self.txn.as_mut().expect("checked");
                t.bdat_started = true;
                t.bdat.extend_from_slice(&chunk);
                if last {
                    let data = std::mem::take(&mut t.bdat);
                    self.finish(data, started).await;
                } else {
                    self.say(250, &format!("2.0.0 {size} bytes received"));
                }
            }
        }
        Ok(Flow::Continue)
    }

    /// Checks, stamps and delivers a complete message and sends the final reply.
    async fn finish(&mut self, data: Vec<u8>, started: Instant) {
        let txn = self.txn.take().expect("transaction");
        let (hend, _) = mime::header_block(&data);
        if hend > self.limits.max_header_size {
            return self.say(552, "5.3.4 Header size exceeds fixed maximum size");
        }
        if mime::header_values(&data, "received").len() > 60 {
            return self.say(554, "5.4.14 Hop count exceeded - possible mail loop");
        }
        // The reply counts the bytes received, not the headers added below.
        let received = data.len();
        // One look at the anti-phish policy for the whole message. A store that cannot be read gives the last known one. With
        // none at all nobody knows whether the administrator asked for protection: a message of a stranger waits at the
        // sender's server, which neither loses it nor lets a forged one through. Mail of users is not checked. All that
        // depends on the policy there is whether results in this server's name are removed, and to remove them is safe.
        let policy = match self.state.store.anti_phish_policy().await {
            Ok(p) => p,
            Err(_) if self.auth.is_some() => Arc::new(email_auth::AntiPhishPolicy { enabled: true, ..Default::default() }),
            Err(_) => {
                if let Some(text) = email_auth::PUT_OFF.put_off(Instant::now()) {
                    tracing::error!("{text}");
                }
                return self.say(451, "4.3.0 Temporary server error. Please try again later.");
            }
        };
        // A DKIM signature covers the bytes as they came, so they are kept from before the changes below.
        let outside = policy.enabled && self.mode == Mode::Relay && self.auth.is_none();
        let original = (outside && !self.has_right(receive::right::BYPASS_ANTI_SPAM)).then(|| Arc::new(data.clone()));
        let data = mime::normalize_headers(data);
        let mut data = mime::patch_received(data, &txn.sender, &self.state.config.hostname);
        // From users too: a reader trusts what is written in this server's name.
        if policy.enabled {
            data = email_auth::remove_own_results(data, &self.state.config.hostname);
        }
        let helo = self.helo.clone().unwrap_or_default();
        let authenticated = self.auth.is_some();
        // The header firewall comes first: the agents must not see (or trust) organization headers a sender made up.
        let fw = delivery::header_firewall(&data);
        let mut inb = Inbound {
            helo,
            peer: Some(self.peer.ip()),
            local: Some(self.local.ip()),
            tls: self.tls.clone(),
            auth_as: self.auth.as_ref().map(|a| a.account.primary_address.clone()),
            stamps: String::new(),
            refused: vec![],
            quarantine: false,
            dsn: txn.env.clone(),
            arrived: Some(started),
            client_proxied: self.submission(),
            store_submit: false,
            submission_hop: false,
            system: false,
            rule_history: vec![],
            forwarding: Default::default(),
        };
        let rcpts_in = txn.rcpts.clone();
        let mut rcpts = rcpts_in.clone();
        let mut quarantined: Vec<Rcpt> = vec![];
        if self.antispam_applies() {
            let addrs: Vec<String> = rcpts.iter().map(|r| r.addr.clone()).collect();
            let msg = antispam::Message { peer: self.peer.ip(), helo: &inb.helo, mail_from: &txn.sender, rcpts: &addrs, raw: &fw };
            let out = antispam::scan(&self.state, &msg).await;
            tracing::info!(peer = %self.peer, from = %txn.sender, scl = ?out.scl, verdict = ?out.verdict, "anti-spam agents");
            match out.verdict {
                antispam::Verdict::Reject(r) | antispam::Verdict::Delete(r) => return self.say(r.code, &r.text),
                antispam::Verdict::Accept => {}
            }
            inb.stamps = out.stamps;
            inb.refused = out.rejected;
            rcpts = out.deliver.iter().map(|a| rcpt_like(&rcpts_in, a)).collect();
            quarantined = out.quarantined.iter().map(|a| rcpt_like(&rcpts_in, a)).collect();
        }
        if let Some(received) = original {
            let msg = email_auth::Message { peer: self.peer.ip(), helo: &inb.helo, mail_from: &txn.sender, received, stored: &data };
            let out = email_auth::check(&self.state, &policy, &msg).await;
            match out.action {
                email_auth::Action::Reject(text) => return self.say(550, &text),
                email_auth::Action::Defer(text) => return self.say(451, &text),
                email_auth::Action::Junk => {
                    email_auth::junk_stamp(&self.state, &mut inb.stamps);
                    // The envelope sender is probably forged as well: whatever happens to the message, he gets no report.
                    inb.dsn.no_reports = !out.sender_proven;
                }
                email_auth::Action::Deliver => {}
            }
            // In front of the message, so below the `Received` headers of this server: the place RFC 8601 gives it.
            data.splice(0..0, out.header.into_bytes());
        }
        let acct = self.auth.as_ref().map(|a| a.account.id);
        if let Some(user) = acct {
            // Send As / Send on Behalf, as the receive connector checks them once the message is complete.
            match route::directory(&self.state).snapshot().await {
                Ok(snap) => {
                    if let Err(d) = route::verify_client(&snap, &self.state.accepted_domains(), user, &txn.sender, &data) {
                        let (code, text) = d.reply();
                        return self.say(code, text);
                    }
                }
                Err(e) => {
                    tracing::error!(error = %e, "directory unavailable");
                    return self.say(451, "4.3.0 Temporary server error. Please try again later.");
                }
            }
        }
        // Message tracking: the message was accepted.
        // The mail item of a signed-in session is Originating (the lab's rows of such a submission).
        let ids = track::Ids { originating: authenticated, ..track::Ids::next() };
        {
            let mut e = track::base(&self.state, "RECEIVE", "SMTP", &ids, &data);
            e.client_ip = self.peer.ip().to_string();
            e.client_hostname = inb.helo.clone();
            e.server_ip = self.local.ip().to_string();
            e.source_context = if authenticated { "Authenticated".into() } else { String::new() };
            e.sender = if txn.sender.is_empty() { track::p2_sender(&data) } else { txn.sender.clone() };
            e.return_path = txn.sender.clone();
            e.recipients = rcpts_in.iter().map(|r| r.addr.clone()).collect();
            e.recipient_count = Some(e.recipients.len() as i64);
            track::log(&self.state).record(&e);
        }
        let delivered = async {
            if !rcpts.is_empty() || !inb.refused.is_empty() {
                delivery::deliver(&self.state, &inb, &txn.sender, acct, &rcpts, &data).await?;
            }
            if let (false, Some(q)) = (quarantined.is_empty(), self.state.config.antispam.content_filter.quarantine_mailbox.clone()) {
                // The Content Filter's quarantine: the message goes to the quarantine mailbox instead.
                let qinb = Inbound { quarantine: true, refused: vec![], ..inb.clone() };
                delivery::deliver(&self.state, &qinb, &txn.sender, None, &[Rcpt::new(&q)], &data).await?;
            }
            anyhow::Ok(())
        };
        match track::CURRENT.scope(ids.clone(), delivered).await {
            Ok(()) => {
                let mid = mime::header_value(&data, "message-id").unwrap_or_else(|| "<unknown>".into());
                let secs = started.elapsed().as_secs_f64();
                let kb = received as f64 / 1024.0;
                let rate = if secs > 0.0 { kb / secs } else { kb };
                let id = ids.internal;
                self.say(
                    250,
                    &format!(
                        "2.6.0 {mid} [InternalId={id}, Hostname={}] {} bytes in {secs:.3}, {rate:.3} KB/sec Queued mail for delivery",
                        self.fqdn(),
                        received
                    ),
                );
            }
            Err(e) => {
                tracing::error!(error = %e, "delivery failed");
                self.say(451, "4.3.0 Temporary server error. Please try again later.");
            }
        }
    }
}

/// The recipient `addr` with the DSN request it came in with (the anti-spam agents only hand back addresses).
fn rcpt_like(original: &[Rcpt], addr: &str) -> Rcpt {
    original.iter().find(|r| r.addr.eq_ignore_ascii_case(addr)).cloned().unwrap_or_else(|| Rcpt::new(addr))
}

pub fn tls_info(c: &tokio_rustls::rustls::ServerConnection) -> TlsInfo {
    use tokio_rustls::rustls::ProtocolVersion;
    let version = match c.protocol_version() {
        Some(ProtocolVersion::TLSv1_3) => "TLS1_3",
        Some(ProtocolVersion::TLSv1_2) => "TLS1_2",
        _ => "TLS1_2",
    };
    // Windows names the TLS 1.3 suites `TLS_AES_256_GCM_SHA384` where rustls says `TLS13_AES_256_GCM_SHA384`.
    let cipher = c
        .negotiated_cipher_suite()
        .map_or("unknown".into(), |s| format!("{:?}", s.suite()).replacen("TLS13_", "TLS_", 1));
    TlsInfo { version: version.into(), cipher }
}
