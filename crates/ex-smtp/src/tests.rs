//! Integration tests over real sockets (127.0.0.1) with a temp-dir store and a self-signed certificate.

use super::*;
use ex_core::Config;
use ex_store::{FolderRole, Store};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{TlsAcceptor, rustls};

mod accepted_domains;
mod antispam;
mod collab;
mod connectors;
mod dkim;
mod dmarc;
mod dsn;
mod duplicate;
mod focused;
mod forwarding;
mod inbox_rules;
mod journal;
mod listeners;
mod meeting;
mod moderation;
mod originator;
mod ntlm;
mod protolog;
mod receive;
mod relay;
mod remote_domain;
mod throttle;
mod transport_rules;
mod tracking;

const PW: &str = "pa55word!";

struct Env {
    state: AppState,
    _dir: tempfile::TempDir,
}

fn acceptor() -> TlsAcceptor {
    let ck = rcgen::generate_simple_self_signed(vec!["mail.example.test".to_string()]).unwrap();
    let cert = rustls::pki_types::CertificateDer::from(ck.cert.der().to_vec());
    let key = rustls::pki_types::PrivateKeyDer::try_from(ck.signing_key.serialize_der()).unwrap();
    let cfg = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert], key).unwrap();
    TlsAcceptor::from(Arc::new(cfg))
}

async fn env() -> Env {
    env_with("").await
}

/// `extra` is appended to the configuration (e.g. a `[proxy]` section).
async fn env_with(extra: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n{extra}",
        dir.path()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password(PW);
    let alice = store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    store.add_address(alice.id, "ally@example.test").await.unwrap();
    let bob = store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    // NTLM needs the NT hash next to the password hash (ex_auth::set_password stores both).
    store.set_nt_hash(alice.id, &ex_auth::nt_hash(PW)).await.unwrap();
    store.set_nt_hash(bob.id, &ex_auth::nt_hash(PW)).await.unwrap();
    Env { state: AppState { config: Arc::new(config), store, tls: Some(acceptor()) }, _dir: dir }
}

/// How long a test waits for the server before it gives up: generous, a loaded machine takes its time.
const PATIENCE: Duration = Duration::from_secs(60);

async fn start(e: &Env, mode: Mode, mut limits: Limits) -> SocketAddr {
    if limits.tarpit == Limits::default().tarpit {
        limits.tarpit = Duration::ZERO; // keep the suite fast; `tarpit_delays_rejections` sets its own
    }
    // The default connectors allow 5 messages a minute per client on submission; the suite sends more.
    limits.default_throttling = false;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(serve_with(l, e.state.clone(), mode, limits));
    addr
}

struct Client {
    c: BufReader<BoxIo>,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        Self { c: BufReader::new(Box::new(TcpStream::connect(addr).await.unwrap())) }
    }
    async fn connect_tls(addr: SocketAddr) -> Self {
        let tcp = TcpStream::connect(addr).await.unwrap();
        let tls = queue::opportunistic_tls()
            .connect(rustls::pki_types::ServerName::try_from("mail.example.test").unwrap(), tcp)
            .await
            .unwrap();
        Self { c: BufReader::new(Box::new(tls)) }
    }
    async fn send(&mut self, s: &str) {
        self.c.get_mut().write_all(format!("{s}\r\n").as_bytes()).await.unwrap();
    }
    async fn raw(&mut self, b: &[u8]) {
        self.c.get_mut().write_all(b).await.unwrap();
    }
    /// Reads a (possibly multi-line) reply: `(code, lines without the code prefix)`.
    async fn reply(&mut self) -> (u16, Vec<String>) {
        let mut lines = vec![];
        loop {
            let mut l = String::new();
            let n = tokio::time::timeout(PATIENCE, self.c.read_line(&mut l)).await.expect("reply timeout").unwrap();
            assert!(n > 0, "connection closed");
            let l = l.trim_end().to_owned();
            let code: u16 = l[..3].parse().unwrap();
            lines.push(l[4..].to_owned());
            if l.as_bytes()[3] == b' ' {
                return (code, lines);
            }
        }
    }
    async fn cmd(&mut self, s: &str) -> (u16, String) {
        self.send(s).await;
        let (c, l) = self.reply().await;
        (c, l.join("\n"))
    }
    async fn expect(&mut self, s: &str, code: u16) -> String {
        let (c, t) = self.cmd(s).await;
        assert_eq!(c, code, "{s} -> {c} {t}");
        t
    }
    async fn starttls(&mut self) {
        self.expect("STARTTLS", 220).await;
        let old = std::mem::replace(&mut self.c, BufReader::new(Box::new(tokio::io::duplex(1).0)));
        let inner = old.into_inner();
        let tls = queue::opportunistic_tls()
            .connect(rustls::pki_types::ServerName::try_from("mail.example.test").unwrap(), inner)
            .await
            .unwrap();
        self.c = BufReader::new(Box::new(tls));
    }
    async fn is_closed(&mut self) -> bool {
        let mut b = [0u8; 1];
        matches!(tokio::time::timeout(Duration::from_secs(5), self.c.read(&mut b)).await, Ok(Ok(0)) | Ok(Err(_)))
    }
    /// `AUTH LOGIN` with the user name on the command line (the only mechanism Exchange offers without NTLM/GSSAPI).
    async fn auth_plain(&mut self, user: &str, pw: &str) -> (u16, String) {
        use base64::Engine;
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let (code, t) = self.cmd(&format!("AUTH LOGIN {}", b64(user))).await;
        assert_eq!((code, t.as_str()), (334, "UGFzc3dvcmQ6"));
        self.cmd(&b64(pw)).await
    }
    async fn submission_session(addr: SocketAddr, user: &str) -> Self {
        let mut c = Self::connect(addr).await;
        c.reply().await;
        c.expect("EHLO client.test", 250).await;
        c.starttls().await;
        c.expect("EHLO client.test", 250).await;
        let (code, t) = c.auth_plain(user, PW).await;
        assert_eq!(code, 235, "{t}");
        c
    }
}

async fn inbox(e: &Env, addr: &str) -> Vec<Vec<u8>> {
    let acct = e.state.store.account_by_address(addr).await.unwrap().unwrap();
    let f = e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let mut out = vec![];
    for it in e.state.store.items(acct.id, f.id).await.unwrap() {
        out.push(e.state.store.item_content(&it).await.unwrap());
    }
    out
}

const MSG: &str = "From: ext@remote.test\r\nTo: bob@example.test\r\nSubject: hello\r\n\r\nbody line\r\n.. dotted\r\n";

async fn send_message(c: &mut Client, from: &str, to: &[&str]) {
    c.expect(&format!("MAIL FROM:<{from}>"), 250).await;
    for t in to {
        c.expect(&format!("RCPT TO:<{t}>"), 250).await;
    }
    c.expect("DATA", 354).await;
    // The From header is the sender: a client may not claim another address (checked after DATA).
    let msg = MSG.replacen("From: ext@remote.test", &format!("From: {from}"), 1);
    c.raw(format!("{msg}.\r\n").as_bytes()).await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 250, "{l:?}");
    assert!(l[0].starts_with("2.6.0 <") && l[0].ends_with("Queued mail for delivery"), "{l:?}");
}

// ------------------------------------------------------------------------------------------ tests

#[tokio::test]
async fn banner_and_ehlo() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 220);
    assert!(l[0].starts_with("mail.example.test Microsoft ESMTP MAIL Service ready at "), "{l:?}");
    c.send("EHLO client.test").await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 250);
    assert_eq!(
        l,
        [
            "mail.example.test Hello [127.0.0.1]",
            "SIZE 37748736",
            "PIPELINING",
            "DSN",
            "ENHANCEDSTATUSCODES",
            "STARTTLS",
            "X-ANONYMOUSTLS",
            // Live: port 25 has `AUTH NTLM` (Default Frontend: no EnableAuthGSSAPI) and `X-EXPS GSSAPI NTLM` (Kerberos between servers is not something exmail can do).
            "AUTH NTLM",
            "X-EXPS NTLM",
            "8BITMIME",
            "BINARYMIME",
            "CHUNKING",
            "SMTPUTF8"
        ]
    );
    assert_eq!(c.expect("NOOP", 250).await, "2.0.0 OK");
    assert_eq!(c.expect("VRFY x", 252).await, "2.1.5 Cannot VRFY user");
    assert_eq!(c.expect("BOGUS", 500).await, "5.3.3 Unrecognized command 'BOGUS'");
    c.expect("QUIT", 221).await;
}

#[tokio::test]
async fn starttls_then_auth_plain_and_login() {
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    let (_, l) = {
        c.send("EHLO client.test").await;
        c.reply().await
    };
    assert!(l.contains(&"STARTTLS".to_string()));
    // Live capture: before TLS only the integrated mechanisms (`AUTH GSSAPI NTLM`: Client Frontend has EnableAuthGSSAPI).
    assert!(l.contains(&"AUTH GSSAPI NTLM".to_string()) && !l.iter().any(|x| x.contains("LOGIN") || x.starts_with("X-EXPS")), "{l:?}");
    // Live capture: BasicAuthRequireTLS makes LOGIN unknown before TLS.
    assert_eq!(c.expect("AUTH LOGIN", 504).await, "5.7.4 Unrecognized authentication type");
    c.starttls().await;
    c.send("EHLO client.test").await;
    let (_, l) = c.reply().await;
    assert!(!l.contains(&"STARTTLS".to_string()), "{l:?}");
    assert!(l.contains(&"AUTH GSSAPI NTLM LOGIN".to_string()), "{l:?}");
    assert_eq!(c.expect("STARTTLS", 503).await, "5.5.2 Only one STARTTLS command can be issued per session");
    // PLAIN is not a mechanism of Exchange's SMTP server.
    assert_eq!(c.expect("AUTH PLAIN AGFsaWNlQGV4YW1wbGUudGVzdABub3Bl", 504).await, "5.7.4 Unrecognized authentication type");
    let (code, t) = c.auth_plain("alice@example.test", PW).await;
    assert_eq!((code, t.as_str()), (235, "2.7.0 Authentication successful"));
    c.expect("QUIT", 221).await;

    // AUTH LOGIN, interactive, on a fresh connection and with the bare user name.
    use base64::Engine;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.starttls().await;
    c.expect("EHLO client.test", 250).await;
    assert_eq!(c.expect("AUTH LOGIN", 334).await, "VXNlcm5hbWU6");
    assert_eq!(c.expect(&b64("alice"), 334).await, "UGFzc3dvcmQ6");
    assert_eq!(c.expect(&b64(PW), 235).await, "2.7.0 Authentication successful");
}

#[tokio::test]
async fn auth_failures_disconnect_after_more_than_three() {
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.starttls().await;
    c.expect("EHLO client.test", 250).await;
    assert_eq!(c.expect("AUTH CRAM-MD5", 504).await, "5.7.4 Unrecognized authentication type");
    // Not base64: the exchange fails at once, like a wrong password (counted as a logon failure).
    assert_eq!(c.expect("AUTH LOGIN !!!notbase64", 535).await, "5.7.3 Authentication unsuccessful");
    for _ in 0..2 {
        let (code, t) = c.auth_plain("alice@example.test", "wrong").await;
        assert_eq!((code, t.as_str()), (535, "5.7.3 Authentication unsuccessful"));
    }
    // More than MaxLogonFailures (3): the 421 replaces the 535 (AuthSmtpCommand.HandleAuthFailure).
    let (code, t) = c.auth_plain("alice@example.test", "wrong").await;
    assert_eq!(
        (code, t.as_str()),
        (421, "4.5.11 Too many authentication errors (4) on this connection, closing transmission channel.")
    );
    assert!(c.is_closed().await);
}

#[tokio::test]
async fn relay_to_local_user_lands_in_inbox_with_received_header() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO sender.remote.test", 250).await;
    // alice's primary and alias are one account: a single copy.
    send_message(&mut c, "ext@remote.test", &["alice@example.test", "ally@example.test", "bob@example.test"]).await;
    c.expect("QUIT", 221).await;
    for who in ["alice@example.test", "bob@example.test"] {
        let msgs = inbox(&e, who).await;
        assert_eq!(msgs.len(), 1, "{who}");
        let text = String::from_utf8(msgs[0].clone()).unwrap();
        // The Mailbox Transport hop (`via Mailbox Transport`) is the topmost Received, the hub's below it.
        let flat = text.replace("\r\n ", " ");
        assert!(flat.starts_with("Received: from mail.example.test ("), "{text}");
        assert!(flat.contains(" id 15.2.2562.57 via Mailbox Transport; "), "{text}");
        // Live capture (owa-list-diff.txt): hub hop above the Front End Transport hop, which names the client.
        assert!(flat.contains("\r\nReceived: from sender.remote.test (127.0.0.1) by mail.example.test ("), "{text}");
        assert!(flat.contains(" with Microsoft SMTP Server id 15.2.2562.57 via Frontend Transport; "), "{text}");
        assert_eq!(flat.matches("\r\nReceived: ").count() + 1, 3, "{text}");
        assert!(text.contains("Message-ID: <"), "{text}");
        // Return-Path is stamped after the client's headers, without angle brackets (live capture).
        assert!(text.contains("\r\nSubject: hello\r\nMessage-ID: <"), "{text}");
        assert!(text.contains("\r\nReturn-Path: ext@remote.test\r\nDate: "), "{text}");
        assert!(text.contains("X-MS-Exchange-Organization-AuthAs: Anonymous\r\nX-MS-Exchange-Transport-EndToEndLatency: 00:00:0"), "{text}");
        assert!(!text.contains("AuthMechanism") && !text.contains("X-Originating-IP") && !text.contains("X-ClientProxiedBy"), "{text}");
        assert!(text.ends_with("body line\r\n. dotted\r\n"), "dot-unstuffing: {text}");
    }
}

#[tokio::test]
async fn relay_rejects_unknown_and_external_recipients() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("RCPT TO:<a@b.test>", 503).await; // hello first? (no: need mail command)
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    let t = c.expect("RCPT TO:<nobody@example.test>", 550).await;
    assert!(t.starts_with("5.1.10 RESOLVER.ADR.RecipientNotFound"), "{t}");
    let t = c.expect("RCPT TO:<someone@gmail.test>", 550).await;
    assert_eq!(t, "5.7.54 SMTP; Unable to relay recipient in non-accepted domain");
    c.expect("DATA", 503).await; // no valid recipients
    c.expect("RSET", 250).await; // an open transaction is judged before the mechanism
    let t = c.expect("AUTH PLAIN AA==", 504).await;
    assert!(t.starts_with("5.7.4"));
}

#[tokio::test]
async fn submission_requires_auth_and_checks_send_as() {
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.starttls().await;
    c.expect("EHLO x.test", 250).await;
    let t = c.expect("MAIL FROM:<alice@example.test>", 530).await;
    assert!(t.starts_with("5.7.57 SMTP; Client was not authenticated"), "{t}");

    let mut c = Client::submission_session(addr, "alice@example.test").await;
    // Live capture: the sender address is judged after DATA, the null sender is accepted.
    c.expect("MAIL FROM:<bob@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: bob@example.test\r\nTo: bob@example.test\r\n\r\nx\r\n.\r\n").await;
    let (code, l) = c.reply().await;
    assert_eq!((code, l[0].as_str()), (550, "5.7.60 SMTP; Client does not have permissions to send as this sender"));
    c.expect("RSET", 250).await;
    c.expect("MAIL FROM:<>", 250).await;
    c.expect("RSET", 250).await;
    c.expect("MAIL FROM:<ALLY@example.test>", 250).await; // alias, case-insensitive
    c.expect("RSET", 250).await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("RCPT TO:<anyone@elsewhere.test>", 250).await; // any recipient after auth
}

#[tokio::test]
async fn submission_local_delivery_has_internal_auth_headers() {
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    send_message(&mut c, "alice@example.test", &["bob@example.test"]).await;
    let text = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(text.replace("\r\n ", " ").contains("with Microsoft SMTP Server (version=TLS1_"), "{text}");
    assert!(text.contains("X-MS-Exchange-Organization-AuthMechanism: 07") && text.contains("X-MS-Exchange-Organization-Network-Message-Id: "), "{text}");
    assert!(text.contains("X-MS-Exchange-Organization-AuthAs: Internal"), "{text}");
}

/// Delivery stamps the conversation properties Exchange's store computes:
/// `ConversationTopic` = the normalized subject, `ConversationId` = its MD5 topic hash and `ConversationIndex` =
/// the message's `Thread-Index` (or a new 22-byte index).
#[tokio::test]
async fn delivery_stamps_the_conversation() {
    let e = env().await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    // A reply carries the parent's index plus a five-byte child block.
    let mut index = vec![1u8, 0xdd, 0x84, 0xd9, 0x6e, 0xb7];
    index.extend_from_slice(&[0x11; 16]);
    index.extend_from_slice(&[0x4e, 0xf1, 0xfd, 0x50, 0x01]);
    let header = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &index);
    deliver_raw(&e, "alice@example.test", "bob@example.test", format!("From: alice@example.test\r\nTo: bob@example.test\r\nSubject: RE: Quarterly plan\r\nThread-Index: {header}\r\n\r\nhello\r\n")).await;
    // A new conversation has no Thread-Index: the store creates one.
    deliver_raw(&e, "alice@example.test", "bob@example.test", "From: alice@example.test\r\nTo: bob@example.test\r\nSubject: Fresh topic\r\n\r\nhello\r\n".to_owned()).await;
    // Without a Subject header the subject (and so the conversation topic) is the Thread-Topic.
    deliver_raw(&e, "alice@example.test", "bob@example.test", "From: alice@example.test\r\nTo: bob@example.test\r\nThread-Topic: Thread only\r\n\r\nhello\r\n".to_owned()).await;
    let folder = e.state.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let items = e.state.store.items(bob.id, folder.id).await.unwrap();
    let reply = items.iter().find(|i| i.subject == "RE: Quarterly plan").unwrap();
    assert_eq!(reply.conv_id.as_deref(), Some(ex_store::conversation::id("RE: Quarterly plan").as_slice()));
    assert_eq!(reply.conv_index.as_deref(), Some(index.as_slice()));
    assert_eq!(ex_store::conversation::components(reply.conv_index.as_deref().unwrap()).unwrap(), [0xdd, 0x84, 0xd9, 0x6e, 0xb7, 0x4e, 0xf1, 0xfd, 0x50, 0x01]);
    let fresh = items.iter().find(|i| i.subject == "Fresh topic").unwrap();
    assert_eq!(fresh.conv_id.as_deref(), Some(ex_store::conversation::id("Fresh topic").as_slice()));
    let own = fresh.conv_index.as_deref().unwrap();
    assert_eq!(own.len(), 22);
    assert_eq!(own[0], 1);
    let thread_only = items.iter().find(|i| i.subject == "Thread only").unwrap();
    assert_eq!(thread_only.conv_id.as_deref(), Some(ex_store::conversation::id("Thread only").as_slice()));
    // The topic the id hashes is the normalized subject, so the `RE: ` prefix does not change it.
    assert_eq!(reply.conv_id.as_deref(), Some(ex_store::conversation::id("Quarterly plan").as_slice()));
}

#[tokio::test]
async fn implicit_tls_listener() {
    let e = env().await;
    let addr = start(&e, Mode::Submissions, Limits::default()).await;
    let mut c = Client::connect_tls(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    let (_, l) = c.reply().await;
    assert!(l.contains(&"AUTH GSSAPI NTLM LOGIN".to_string()) && !l.contains(&"STARTTLS".to_string()), "{l:?}");
    assert_eq!(c.auth_plain("bob@example.test", PW).await.0, 235);
}

#[tokio::test]
async fn bdat_chunking() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test> BODY=BINARYMIME", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    assert_eq!(c.expect("DATA", 503).await, "5.5.1 Bad sequence of commands"); // BINARYMIME needs BDAT
    let msg = b"From: ext@remote.test\r\nSubject: chunked\r\n\r\nbin\x00ary\r\nend\r\n.\r\n";
    let (a, b) = msg.split_at(30);
    c.raw(format!("BDAT {}\r\n", a.len()).as_bytes()).await;
    c.raw(a).await;
    assert_eq!(c.reply().await, (250, vec![format!("2.0.0 {} bytes received", a.len())]));
    c.raw(format!("BDAT {} LAST\r\n", b.len()).as_bytes()).await;
    c.raw(b).await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 250, "{l:?}");
    assert!(l[0].contains(&format!(" {} bytes in ", msg.len())), "{l:?}");
    let m = inbox(&e, "bob@example.test").await.remove(0);
    // The body is stored verbatim (our headers go into the header block, in front of the blank line).
    let body = b"bin\x00ary\r\nend\r\n.\r\n";
    assert!(m.ends_with(&[&b"\r\n\r\n"[..], body].concat()), "body stored verbatim");
    assert!(m.windows(41).any(|w| w == b"From: ext@remote.test\r\nSubject: chunked\r\n"), "client headers kept in order");
    // The sequence is checked before the arguments.
    assert_eq!(c.expect("BDAT abc", 503).await, "5.5.2 Need mail command");
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    assert_eq!(c.expect("BDAT 5 LAST", 503).await, "5.5.2 Need rcpt command");
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("BDAT abc", 501).await;
    c.expect("RSET", 250).await;
    // No transaction: refused at once, the chunk is not read (Exchange answers before it).
    assert_eq!(c.expect("BDAT 5 LAST", 503).await, "5.5.2 Need mail command");
    c.expect("NOOP", 250).await;
}

#[tokio::test]
async fn size_limits_and_recipient_limit() {
    let e = env().await;
    let limits = Limits { max_message_size: 2000, max_recipients_relay: 2, ..Limits::default() };
    let addr = start(&e, Mode::Relay, limits).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    assert!(c.reply().await.1.contains(&"SIZE 2000".to_string()));
    let t = c.expect("MAIL FROM:<a@remote.test> SIZE=5000", 552).await;
    assert_eq!(t, "5.3.4 Message size exceeds fixed maximum message size");
    c.expect("MAIL FROM:<a@remote.test> SIZE=100", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("RCPT TO:<alice@example.test>", 250).await;
    assert_eq!(c.expect("RCPT TO:<bob@example.test>", 452).await, "4.5.3 Too many recipients");
    c.expect("DATA", 354).await;
    c.raw(format!("Subject: big\r\n\r\n{}\r\n.\r\n", "x".repeat(100).repeat(30).as_str()).as_bytes()).await;
    assert_eq!(c.reply().await.0, 552);
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    // the session is still usable
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
}

#[tokio::test]
async fn header_size_limit_and_bare_lf() {
    let e = env().await;
    let limits = Limits { max_header_size: 100, ..Limits::default() };
    let addr = start(&e, Mode::Relay, limits).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("Subject: {}\r\n\r\nbody\r\n.\r\n", "h".repeat(200)).as_bytes()).await;
    assert_eq!(c.reply().await, (552, vec!["5.3.4 Header size exceeds fixed maximum size".into()]));
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"Subject: x\n\nbody\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 554);
}

#[tokio::test]
async fn pipelined_commands() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    let batch = format!(
        "MAIL FROM:<ext@remote.test>\r\nRCPT TO:<bob@example.test>\r\nRCPT TO:<nobody@example.test>\r\nDATA\r\n{MSG}.\r\nNOOP\r\nQUIT\r\n"
    );
    c.raw(batch.as_bytes()).await;
    let codes: Vec<u16> = {
        let mut v = vec![];
        for _ in 0..7 {
            v.push(c.reply().await.0);
        }
        v
    };
    assert_eq!(codes, [250, 250, 550, 354, 250, 250, 221]);
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
}

#[tokio::test]
async fn long_command_line_rejected_and_idle_timeout() {
    let e = env().await;
    let limits = Limits { idle_timeout: Duration::from_millis(300), ..Limits::default() };
    let addr = start(&e, Mode::Relay, limits).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.raw(format!("NOOP {}\r\n", "a".repeat(20000)).as_bytes()).await;
    assert_eq!(c.reply().await, (500, vec!["5.5.2 Command too long".into()]));
    c.expect("NOOP", 250).await;
    assert_eq!(c.reply().await.0, 451);
    assert!(c.is_closed().await);
}

/// The service stops: idle sessions and a transaction waiting for DATA are dropped at once, without a reply
/// (Exchange closes the sockets, SmtpInSession.ShutdownConnection); nothing is delivered from the cut transaction.
#[tokio::test]
async fn stop_closes_idle_and_open_sessions_promptly() {
    let e = env().await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(serve_until(l, e.state.clone(), Mode::Relay, Limits::default(), rx));
    let mut idle = Client::connect(addr).await;
    idle.reply().await;
    let mut open = Client::connect(addr).await;
    open.reply().await;
    open.expect("EHLO c.example", 250).await;
    open.expect("MAIL FROM:<x@remote.test>", 250).await;
    open.expect("RCPT TO:<bob@example.test>", 250).await;
    open.expect("DATA", 354).await;
    open.raw(b"Subject: cut\r\n\r\nhalf").await;
    let t = std::time::Instant::now();
    stop.send(true).unwrap();
    assert!(idle.is_closed().await);
    assert!(open.is_closed().await);
    assert!(t.elapsed() < Duration::from_secs(2));
    assert!(inbox(&e, "bob@example.test").await.is_empty());
}

// ------------------------------------------------------------------------------------------ outbound

type Received = Arc<Mutex<Vec<(String, Vec<String>, String)>>>;

struct Fake {
    addr: SocketAddr,
    got: Received,
    saw_tls: Arc<Mutex<bool>>,
    /// MAIL and RCPT command lines as received.
    cmds: Arc<Mutex<Vec<String>>>,
}

/// A minimal SMTP receiver. `reject_rcpt` answers every RCPT with a 550; `tls` offers STARTTLS.
async fn fake_server(reject_rcpt: bool, tls: Option<TlsAcceptor>, port: Option<u16>) -> Fake {
    fake_server_dsn(reject_rcpt, tls, port, false).await
}

/// [`fake_server`] that can announce the DSN extension.
async fn fake_server_dsn(reject_rcpt: bool, tls: Option<TlsAcceptor>, port: Option<u16>, dsn: bool) -> Fake {
    let cmds: Arc<Mutex<Vec<String>>> = Arc::default();
    let cm = cmds.clone();
    let l = TcpListener::bind(("127.0.0.1", port.unwrap_or(0))).await.unwrap();
    let addr = l.local_addr().unwrap();
    let got: Received = Arc::default();
    let saw_tls = Arc::new(Mutex::new(false));
    let (g, s) = (got.clone(), saw_tls.clone());
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = l.accept().await else { return };
            let (g, s, tls, cm) = (g.clone(), s.clone(), tls.clone(), cm.clone());
            tokio::spawn(async move {
                let mut io = BufReader::new(Box::new(sock) as BoxIo);
                io.get_mut().write_all(b"220 fake.remote.test ESMTP\r\n").await.unwrap();
                let (mut from, mut rcpts) = (String::new(), vec![]);
                loop {
                    let mut line = String::new();
                    if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let up = line.trim_end().to_ascii_uppercase();
                    let w = io.get_mut();
                    if up.starts_with("EHLO") {
                        let mut r = String::from("250-fake.remote.test\r\n250-SIZE 10000000\r\n");
                        if tls.is_some() && !*s.lock().unwrap() {
                            r.push_str("250-STARTTLS\r\n");
                        }
                        if dsn {
                            r.push_str("250-DSN\r\n");
                        }
                        r.push_str("250 8BITMIME\r\n");
                        w.write_all(r.as_bytes()).await.unwrap();
                    } else if up == "STARTTLS" {
                        w.write_all(b"220 go ahead\r\n").await.unwrap();
                        let inner = io.into_inner();
                        let t = tls.as_ref().unwrap().accept(inner).await.unwrap();
                        *s.lock().unwrap() = true;
                        io = BufReader::new(Box::new(t) as BoxIo);
                    } else if up.starts_with("MAIL FROM:") {
                        cm.lock().unwrap().push(line.trim_end().to_owned());
                        from = line.trim_end()[10..].split_whitespace().next().unwrap().trim_matches(['<', '>']).to_owned();
                        w.write_all(b"250 2.1.0 OK\r\n").await.unwrap();
                    } else if up.starts_with("RCPT TO:") {
                        cm.lock().unwrap().push(line.trim_end().to_owned());
                        if reject_rcpt {
                            w.write_all(b"550 5.1.1 User unknown\r\n").await.unwrap();
                        } else {
                            rcpts.push(line.trim_end()[8..].split_whitespace().next().unwrap().trim_matches(['<', '>']).to_owned());
                            w.write_all(b"250 2.1.5 OK\r\n").await.unwrap();
                        }
                    } else if up == "DATA" {
                        w.write_all(b"354 go\r\n").await.unwrap();
                        let mut data = String::new();
                        loop {
                            let mut l = String::new();
                            io.read_line(&mut l).await.unwrap();
                            if l == ".\r\n" {
                                break;
                            }
                            data.push_str(l.strip_prefix('.').filter(|_| l.starts_with("..")).unwrap_or(&l));
                        }
                        g.lock().unwrap().push((from.clone(), std::mem::take(&mut rcpts), data));
                        io.get_mut().write_all(b"250 2.6.0 queued\r\n").await.unwrap();
                    } else if up == "QUIT" {
                        let _ = w.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        w.write_all(b"250 OK\r\n").await.unwrap();
                    }
                }
            });
        }
    });
    Fake { addr, got, saw_tls, cmds }
}

fn fast_opts(routes: &[(&str, SocketAddr)]) -> QueueOptions {
    let mut o = QueueOptions::new(Router::Static(routes.iter().map(|(d, a)| (d.to_string(), *a)).collect::<HashMap<_, _>>()));
    o.poll_interval = Duration::from_millis(50);
    o.backoff = vec![Duration::from_millis(100)];
    o
}

fn queue_files(e: &Env, ext: &str) -> usize {
    std::fs::read_dir(queue::queue_dir(&e.state))
        .map(|d| d.filter_map(Result::ok).filter(|f| f.path().extension().is_some_and(|x| x == ext)).count())
        .unwrap_or(0)
}

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..PATIENCE.as_millis() / 50 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn queue_persists_and_delivers_after_restart() {
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    // Two remote domains plus a local recipient in one transaction.
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    for r in ["carol@remote.test", "dave@remote.test", "erin@other.test", "bob@example.test"] {
        c.expect(&format!("RCPT TO:<{r}>"), 250).await;
    }
    c.expect("DATA", 354).await;
    c.raw(b"From: alice@example.test\r\nSubject: out\r\n\r\n..starts with dot\r\nbye\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    // No worker is running: entries are on disk, grouped by domain.
    assert_eq!(queue_files(&e, "json"), 2);
    assert_eq!(queue_files(&e, "eml"), 2);

    // First worker "run": the destination is down, so delivery is deferred and kept.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let w1 = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[("remote.test", dead_addr), ("other.test", dead_addr)])));
    tokio::time::sleep(Duration::from_millis(400)).await;
    w1.abort(); // "restart"
    assert_eq!(queue_files(&e, "json"), 2, "deferred entries survive");

    // The remote server comes up (with STARTTLS); a fresh worker delivers.
    let fake = fake_server(false, Some(acceptor()), None).await;
    let w2 = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[("remote.test", fake.addr), ("other.test", fake.addr)])));
    wait_for("delivery", || queue_files(&e, "json") == 0).await;
    w2.abort();
    assert_eq!(queue_files(&e, "eml"), 0);
    assert!(*fake.saw_tls.lock().unwrap(), "opportunistic STARTTLS used");
    let got = fake.got.lock().unwrap().clone();
    assert_eq!(got.len(), 2);
    let remote = got.iter().find(|g| g.1.len() == 2).unwrap();
    assert_eq!(remote.0, "alice@example.test");
    assert_eq!(remote.1, ["carol@remote.test", "dave@remote.test"]);
    assert!(remote.2.starts_with("Received: from "), "{}", remote.2);
    assert!(remote.2.contains("\r\n\r\n.starts with dot\r\nbye\r\n"), "dot stuffing round trip: {:?}", remote.2);
    assert!(!remote.2.contains("X-MS-Exchange-Organization"), "internal headers are not sent out");
    assert!(inbox(&e, "alice@example.test").await.is_empty(), "no NDR on success");
}

#[tokio::test]
async fn permanent_failure_generates_ndr() {
    let e = env().await;
    let fake = fake_server(true, None, None).await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<ghost@remote.test>", 250).await;
    c.expect("RCPT TO:<ghost@unrouted.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: alice@example.test\r\nSubject: doomed\r\n\r\nx\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    let w = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[("remote.test", fake.addr)])));
    wait_for("NDRs", || queue_files(&e, "json") == 0).await;
    w.abort();
    let mut n = 0;
    for _ in 0..40 {
        n = inbox(&e, "alice@example.test").await.len();
        if n == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(n, 2, "one NDR per domain");
    let all: String = inbox(&e, "alice@example.test").await.into_iter().map(|b| String::from_utf8(b).unwrap()).collect();
    assert!(all.contains("Subject: Undeliverable: doomed"), "{all}");
    assert!(all.contains("ghost@remote.test") && all.contains("5.1.1 User unknown"), "{all}");
    assert!(all.contains("Status: 5.1.1") && all.contains("Status: 5.4.4"), "{all}");
    assert!(all.contains("multipart/report"));
}

#[tokio::test]
async fn expired_message_gets_ndr() {
    let e = env().await;
    queue::enqueue(&e.state, "alice@example.test", None, "remote.test", vec!["x@remote.test".into()], b"From: alice@example.test\r\nSubject: late\r\n\r\nx\r\n").await.unwrap();
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let mut o = fast_opts(&[("remote.test", dead)]);
    o.max_age = Duration::ZERO;
    let w = tokio::spawn(run_queue_with(e.state.clone(), o));
    wait_for("expiry", || queue_files(&e, "json") == 0).await;
    w.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let all = String::from_utf8(inbox(&e, "alice@example.test").await.remove(0)).unwrap();
    assert!(all.contains("Status: 4.4.7") && all.contains("Subject: Undeliverable: late"), "{all}");
}

#[tokio::test]
async fn orphans_swept_at_startup() {
    let e = env().await;
    let dir = queue::queue_dir(&e.state);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dead.eml"), b"x").unwrap();
    std::fs::write(dir.join("a.json.tmp"), b"x").unwrap();
    let w = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[])));
    wait_for("sweep", || queue_files(&e, "eml") == 0 && queue_files(&e, "tmp") == 0).await;
    w.abort();
}

// ------------------------------------------------------------------------------------------ submit()

fn has_bcc_header(message: &str) -> bool {
    message.lines().any(|l| l.split_once(':').is_some_and(|(name, _)| name.eq_ignore_ascii_case("bcc") || name.eq_ignore_ascii_case("resent-bcc")))
}

#[tokio::test]
async fn submit_api() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let raw = b"From: Alice <ally@example.test>\r\nTo: bob@example.test\r\nCc: far@remote.test\r\nBcc: hidden@remote.test, alice@example.test\r\nSubject: api\r\n\r\nhi\r\n";
    submit(&e.state, &alice, raw, &[]).await.unwrap();
    // To/Cc/Bcc used: bob and alice (Bcc) locally, two remote recipients queued.
    for who in ["bob@example.test", "alice@example.test"] {
        let m = String::from_utf8(inbox(&e, who).await.remove(0)).unwrap();
        assert!(m.contains("Received: from mail.example.test"), "{m}");
        assert!(!has_bcc_header(&m) && !m.contains("hidden@remote.test"), "Bcc stripped: {m}");
        assert!(m.contains("X-MS-Exchange-Organization-AuthAs: Internal"));
    }
    assert_eq!(queue_files(&e, "json"), 1);
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap();
    let entry: queue::Entry = serde_json::from_slice(&std::fs::read(json.path()).unwrap()).unwrap();
    assert_eq!(entry.rcpts, ["far@remote.test", "hidden@remote.test"]);
    assert_eq!(entry.sender, "ally@example.test");
    let eml = std::fs::read_to_string(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap();
    // Neither the header nor a Bcc address. (Not the bare text "bcc": the random hex ids of the message can hold it.)
    let lower = eml.to_ascii_lowercase();
    assert!(!has_bcc_header(&eml) && !lower.contains("hidden@remote.test"), "{eml}");

    // Explicit recipients override the headers.
    submit(&e.state, &alice, raw, &["bob@example.test".into()]).await.unwrap();
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 2);
    assert_eq!(queue_files(&e, "json"), 1);

    // Send-as check.
    let bad = b"From: bob@example.test\r\nTo: alice@example.test\r\n\r\nx\r\n";
    let err = submit(&e.state, &alice, bad, &[]).await.unwrap_err().to_string();
    assert!(err.starts_with("550 5.7.60"), "{err}");
    let err = submit(&e.state, &alice, b"From: alice@example.test\r\n\r\nx\r\n", &[]).await.unwrap_err().to_string();
    assert!(err.starts_with("554 5.5.1"), "{err}");
}

/// A message a mailbox client submitted is not relayed as the client wrote it: Exchange converts the item
/// to MIME again (ItemToMimeConverter) and the header firewall keeps its own headers inside.
#[tokio::test]
async fn submitted_mail_for_the_internet_is_regenerated_like_exchange_does() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let raw = "Received: from forged.test by x\r\nX-MS-Exchange-Organization-AuthAs: Internal\r\nX-MS-Exchange-Organization-SCL: -1\r\nX-Mailer: TestClient 1.0\r\n\
        From: alice@example.test\r\nTo: bob@example.test, \"Far, Away\" <far@remote.test>\r\nSubject: \u{fc}ber alles\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"cl\"\r\n\r\n--cl\r\nContent-Type: text/plain; charset=us-ascii\r\nContent-Transfer-Encoding: base64\r\n\r\n\
        aGVsbG8gd29ybGQ=\r\n--cl\r\nContent-Type: application/octet-stream; name=a.bin\r\nContent-Disposition: attachment; filename=a.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--cl--\r\n";
    submit(&e.state, &alice, raw.as_bytes(), &[]).await.unwrap();
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap();
    let entry: queue::Entry = serde_json::from_slice(&std::fs::read(json.path()).unwrap()).unwrap();
    let eml = String::from_utf8(std::fs::read(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap()).unwrap();
    // Received is the hub's hop and, below it, the one of the Mailbox Transport Submission service (`with mapi`); the
    // client's own hop and organization headers are gone.
    assert_eq!(eml.matches("Received:").count(), 2, "{eml}");
    assert!(eml.starts_with("Received: from mail.example.test"), "{eml}");
    assert!(eml.split("\r\nReceived: ").nth(1).is_some_and(|h| h.contains("with mapi id 15.02.2562.057;")), "{eml}");
    assert!(!eml.contains("forged.test"), "{eml}");
    assert!(!eml.contains("forged.test") && !eml.contains("Organization-AuthAs") && !eml.contains("Organization-SCL"), "{eml}");
    // From carries the display name of the directory, the headers come in Exchange's order.
    let h = eml.split_once("\r\n\r\n").unwrap().0;
    let names: Vec<&str> = h.lines().filter(|l| !l.starts_with([' ', '\t'])).map(|l| l.split(':').next().unwrap()).collect();
    let pos = |n: &str| names.iter().position(|x| *x == n).unwrap_or_else(|| panic!("{n} in {h}"));
    assert!(pos("From") < pos("To") && pos("To") < pos("Subject") && pos("Subject") < pos("Date") && pos("Date") < pos("Message-ID"), "{h}");
    assert!(pos("Message-ID") < pos("X-MS-Has-Attach") && pos("X-MS-Has-Attach") < pos("X-MS-TNEF-Correlator") && pos("X-MS-TNEF-Correlator") < pos("Content-Type"), "{h}");
    assert!(h.contains("From: Alice <alice@example.test>\r\n"), "{h}");
    assert!(h.contains("To: Bob <bob@example.test>, \"Far, Away\" <far@remote.test>\r\n"), "{h}");
    assert!(h.contains("Subject: =?utf-8?B?w7xiZXIgYWxsZXM=?=\r\n"), "{h}");
    assert!(h.contains("Date: Thu, 3 Dec 2026 10:00:00 +0000\r\n"), "{h}");
    assert!(h.contains("X-Mailer: TestClient 1.0\r\nX-MS-Has-Attach: yes\r\n"), "{h}");
    // The Message-ID is `<32 hex digits@sender domain>` and names the boundaries.
    let id = h.lines().find_map(|l| l.strip_prefix("Message-ID: <")).unwrap().trim_end_matches('>').to_owned();
    let (local, domain) = id.split_once('@').unwrap();
    assert!(local.len() == 32 && local.bytes().all(|b| b.is_ascii_hexdigit()) && domain == "example.test", "{id}");
    assert!(h.contains(&format!("boundary=\"_002_{local}exampletest_\"")), "{h}");
    // ASCII text is quoted-printable, not the base64 the client sent; the attachment stays base64.
    assert!(eml.contains("Content-Type: text/plain; charset=\"us-ascii\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nhello world\r\n"), "{eml}");
    assert!(eml.contains("Content-Type: application/octet-stream; name=\"a.bin\"\r\nContent-Disposition: attachment; filename=a.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nAAEC\r\n"), "{eml}");
    assert!(!eml.contains("--cl"), "{eml}");
    // The local recipient gets the same MIME.
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("From: Alice <alice@example.test>") && got.contains("quoted-printable"), "{got}");
}

/// The Sent Items copy is the same conversion as the delivered message: directory names, same Message-ID and
/// Thread-Index; only the copy has the Bcc header.
#[tokio::test]
async fn sent_copy_is_the_delivered_conversion_plus_bcc() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let raw = b"From: alice@example.test\r\nTo: bob@example.test\r\nBcc: carol@remote.test\r\nSubject: s\r\n\r\nhi\r\n";
    let copy = String::from_utf8(submit(&e.state, &alice, raw, &[]).await.unwrap()).unwrap();
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap();
    let entry: queue::Entry = serde_json::from_slice(&std::fs::read(json.path()).unwrap()).unwrap();
    let eml = String::from_utf8(std::fs::read(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap()).unwrap();
    let head = copy.split_once("\r\n\r\n").unwrap().0;
    assert!(head.contains("From: Alice <alice@example.test>\r\n"), "{head}");
    let lines: Vec<&str> = head.lines().collect();
    let to = lines.iter().position(|l| l.starts_with("To:")).unwrap();
    assert!(lines[to + 1].starts_with("Bcc: carol@remote.test") && lines[to + 2].starts_with("Subject:"), "{head}");
    assert!(!got.to_ascii_lowercase().contains("bcc:") && !eml.to_ascii_lowercase().contains("bcc:"), "{got}{eml}");
    let hdr = |m: &str, n: &str| m.lines().find(|l| l.starts_with(n)).map(str::to_owned).unwrap_or_else(|| panic!("{n} in {m}"));
    for n in ["Message-ID:", "Thread-Index:", "From:", "Subject:"] {
        assert_eq!(hdr(&copy, n), hdr(&got, n), "{n}");
        assert_eq!(hdr(&copy, n), hdr(&eml, n), "{n}");
    }
}

#[tokio::test]
async fn submit_errors_are_typed_and_headers_are_filled() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    assert_eq!(
        submit(&e.state, &alice, b"From: bob@example.test\r\nTo: alice@example.test\r\n\r\nx\r\n", &[]).await.unwrap_err(),
        SubmitError::SendAsDenied
    );
    let err = submit(&e.state, &alice, b"From: alice@example.test\r\n\r\nx\r\n", &[]).await.unwrap_err();
    assert_eq!((err.clone(), err.code(), err.enhanced()), (SubmitError::NoRecipients, 554, "5.5.1"));
    let err = submit(&e.state, &alice, b"To: bob@example.test\r\n\r\nx\r\n", &["not an address".to_owned()]).await.unwrap_err();
    assert!(matches!(err, SubmitError::InvalidRecipient(_)), "{err}");
    assert_eq!(err.code(), 501);
    let err = submit(&e.state, &alice, b"just some text without headers", &[]).await.unwrap_err();
    assert!(matches!(err, SubmitError::InvalidMessage(_)), "{err}");
    assert_eq!((err.code(), err.enhanced()), (554, "5.6.0"));
    let big = vec![b'x'; Limits::default().max_message_size + 1];
    assert_eq!(submit(&e.state, &alice, &big, &[]).await.unwrap_err(), SubmitError::MessageTooLarge);
    assert!(!SubmitError::SendAsDenied.is_temporary() && SubmitError::Temporary("x".into()).is_temporary());

    // Missing From, Date and Message-ID are added; the returned copy keeps Bcc.
    let kept = submit(&e.state, &alice, b"To: bob@example.test\r\nBcc: alice@example.test\r\nSubject: s\r\n\r\nhi\r\n", &[]).await.unwrap();
    let kept = String::from_utf8(kept).unwrap();
    assert!(kept.contains("From: Alice <alice@example.test>"), "{kept}");
    assert!(kept.contains("\r\nDate: ") || kept.starts_with("Date: ") || kept.contains("Date: "), "{kept}");
    assert!(kept.contains("Message-ID: <"), "{kept}");
    assert!(kept.contains("Bcc: Alice <alice@example.test>"), "{kept}");
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("Message-ID: <") && got.contains("Date: ") && got.contains("From: Alice <alice@example.test>"), "{got}");
    // Existing headers are left alone.
    let kept = submit(&e.state, &alice, b"From: alice@example.test\r\nTo: bob@example.test\r\nDate: Thu, 3 Dec 2026 10:00:00 +0000\r\nMessage-ID: <fixed@x>\r\n\r\nhi\r\n", &[]).await.unwrap();
    let kept = String::from_utf8(kept).unwrap();
    assert_eq!(kept.matches("Message-ID:").count(), 1);
    assert_eq!(kept.matches("Date:").count(), 1);
}

// ------------------------------------------------------------------------------------------ automatic replies

async fn set_oof(e: &Env, who: &str, oof: ex_pim::Oof) -> i64 {
    let acct = e.state.store.account_by_address(who).await.unwrap().unwrap();
    let mut oof = oof;
    oof.save(&e.state.store, acct.id).await.unwrap();
    acct.id
}

fn active_oof() -> ex_pim::Oof {
    ex_pim::Oof {
        state: ex_pim::OofState::Enabled,
        internal_reply: "Back Monday (internal)".into(),
        external_reply: "Back Monday (external)".into(),
        external_audience: ex_pim::Audience::All,
        ..Default::default()
    }
}

async fn deliver_from(e: &Env, sender: &str, rcpt: &str, extra_headers: &str) {
    let raw = format!("From: {sender}\r\nTo: {rcpt}\r\nSubject: ping\r\nMessage-ID: <orig{}@x>\r\n{extra_headers}\r\nhello\r\n", rand_id());
    deliver_raw(e, sender, rcpt, raw).await;
}

async fn deliver_raw(e: &Env, sender: &str, rcpt: &str, raw: String) {
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    delivery::deliver(&e.state, &inb, sender, None, &[delivery::Rcpt::new(rcpt)], raw.as_bytes()).await.unwrap();
}

fn rand_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

#[tokio::test]
async fn out_of_office_replies_once_per_sender_and_rule() {
    let e = env().await;
    // Internal and external senders get their own text.
    set_oof(&e, "alice@example.test", active_oof()).await;
    deliver_from(&e, "bob@example.test", "alice@example.test", "").await;
    let replies = inbox(&e, "bob@example.test").await;
    assert_eq!(replies.len(), 1);
    let r = String::from_utf8(replies[0].clone()).unwrap();
    // The stamps of an agent-generated message (lab, tests/live/agent_header_probe.py).
    assert!(r.contains("X-MS-Exchange-Parent-Message-Id: <orig"), "{r}");
    assert!(r.contains("\r\nAuto-Submitted: auto-generated\r\nX-MS-Exchange-Generated-Message-Source: Mailbox Rules Agent\r\n"), "{r}");
    assert!(!r.contains("X-MS-Exchange-Organization-Generated-Message-Source"), "{r}");
    assert!(r.contains("X-Auto-Response-Suppress: All"), "{r}");
    assert!(r.contains("X-MS-Exchange-Inbox-Rules-Loop: alice@example.test"), "{r}");
    assert!(r.contains("Subject: Automatic reply: ping"), "{r}");
    assert!(r.contains("Thread-Topic: ping"), "{r}");
    assert!(r.contains("In-Reply-To: <orig"), "{r}");
    assert!(r.contains("Content-Type: text/html"), "{r}");
    // The utf-8 HTML body is base64 (ItemToMimeConverter).
    let b64 = |s: &str| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s.as_bytes());
    assert!(r.contains(&b64("Back Monday (internal")[..24]), "{r}");
    assert!(r.contains("From: Alice <alice@example.test>"), "{r}");
    assert!(r.contains("Message-ID: <") && r.contains("Date: "), "{r}");
    // A second message gets no second reply, the history is the Exchange property of "Freebusy Data".
    deliver_from(&e, "bob@example.test", "alice@example.test", "").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let (h, _) = ex_pim::OofHistory::load(&e.state.store, alice.id).await.unwrap();
    assert!(h.entry_count() >= 1 && h.as_bytes().starts_with(&[1, 1]));

    // External sender: external text, queued for the remote domain.
    deliver_from(&e, "far@remote.test", "alice@example.test", "").await;
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap();
    let entry: queue::Entry = serde_json::from_slice(&std::fs::read(json.path()).unwrap()).unwrap();
    assert_eq!((entry.sender.as_str(), entry.rcpts.clone()), ("alice@example.test", vec!["far@remote.test".to_owned()]));
    let eml = std::fs::read_to_string(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap();
    let ext = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"Back Monday (external");
    assert!(eml.contains(&ext[..24]), "{eml}");

    // Editing the text starts the answers over; so does turning OOF off and on.
    let mut o = active_oof();
    o.internal_reply = "Back Tuesday".into();
    set_oof(&e, "alice@example.test", o).await;
    deliver_from(&e, "bob@example.test", "alice@example.test", "").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 2);
    deliver_from(&e, "bob@example.test", "alice@example.test", "").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 2);
    set_oof(&e, "alice@example.test", ex_pim::Oof::default()).await;
    set_oof(&e, "alice@example.test", active_oof()).await;
    deliver_from(&e, "bob@example.test", "alice@example.test", "").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 3);
}

#[tokio::test]
async fn out_of_office_follows_the_exchange_rule_checks() {
    let e = env().await;
    set_oof(&e, "alice@example.test", active_oof()).await;
    // RuleEvaluator.CreateWorkItemForOofReply: reports and suppressed messages, then loops (3 headers).
    for extra in [
        "X-Auto-Response-Suppress: All\r\n",
        "X-Auto-Response-Suppress: DR, OOF\r\n",
        "Content-Type: multipart/report; report-type=delivery-status; boundary=b\r\n",
        "X-MS-Exchange-Inbox-Rules-Loop: a@q\r\nX-MS-Exchange-Inbox-Rules-Loop: b@q\r\nX-MS-Exchange-Inbox-Rules-Loop: c@q\r\n",
    ] {
        deliver_from(&e, "bob@example.test", "alice@example.test", &extra.replace("\\r\\n", "\r\n")).await;
    }
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    // Not suppressed: AutoReply alone, bulk and auto-submitted mail (Exchange does not look at those), one loop header.
    deliver_from(&e, "bob@example.test", "alice@example.test", "X-Auto-Response-Suppress: AutoReply\r\nPrecedence: bulk\r\nAuto-Submitted: auto-generated\r\n").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    set_oof(&e, "alice@example.test", ex_pim::Oof::default()).await;
    set_oof(&e, "alice@example.test", active_oof()).await;
    deliver_from(&e, "bob@example.test", "alice@example.test", "X-MS-Exchange-Inbox-Rules-Loop: alice@example.test\r\n").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 2);
    set_oof(&e, "alice@example.test", ex_pim::Oof::default()).await;
    set_oof(&e, "alice@example.test", active_oof()).await;
    // The reply goes to the Sender header (else From), not the envelope sender; no usable address, no reply.
    deliver_raw(&e, "bob@example.test", "alice@example.test", "From: Carol <carol@remote.test>\r\nSender: bob@example.test\r\nTo: alice@example.test\r\nSubject: x\r\n\r\nhi\r\n".into()).await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 3);
    let before = inbox(&e, "bob@example.test").await.len();
    deliver_raw(&e, "bob@example.test", "alice@example.test", "To: alice@example.test\r\nSubject: x\r\n\r\nhi\r\n".into()).await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), before);
    // Two mailboxes with OOF never ping-pong: the reply says X-Auto-Response-Suppress.
    set_oof(&e, "bob@example.test", active_oof()).await;
    let (alice_before, bob_before) = (inbox(&e, "alice@example.test").await.len(), inbox(&e, "bob@example.test").await.len());
    deliver_from(&e, "alice@example.test", "bob@example.test", "").await;
    assert_eq!(inbox(&e, "alice@example.test").await.len(), alice_before + 1, "alice gets bob's reply");
    assert_eq!(inbox(&e, "bob@example.test").await.len(), bob_before + 1, "bob got alice's message but does not answer the reply");
}

#[tokio::test]
async fn out_of_office_schedule_and_external_audience() {
    let e = env().await;
    // Scheduled in the past or future: nothing.
    let now = chrono::Utc::now();
    let mut o = active_oof();
    o.state = ex_pim::OofState::Scheduled;
    o.start = Some(now + chrono::Duration::hours(1));
    o.end = Some(now + chrono::Duration::hours(2));
    set_oof(&e, "alice@example.test", o.clone()).await;
    deliver_from(&e, "bob@example.test", "alice@example.test", "").await;
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    // Inside the window: replies.
    o.start = Some(now - chrono::Duration::hours(1));
    set_oof(&e, "alice@example.test", o.clone()).await;
    deliver_from(&e, "bob@example.test", "alice@example.test", "").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    // External audience None: internal still answered, external not.
    o.external_audience = ex_pim::Audience::None;
    o.start = Some(now - chrono::Duration::hours(2));
    set_oof(&e, "alice@example.test", o.clone()).await;
    deliver_from(&e, "far@remote.test", "alice@example.test", "").await;
    assert_eq!(queue_files(&e, "json"), 0);
    // Known only: an external sender is answered when they are a contact.
    o.external_audience = ex_pim::Audience::Known;
    set_oof(&e, "alice@example.test", o).await;
    deliver_from(&e, "far@remote.test", "alice@example.test", "").await;
    assert_eq!(queue_files(&e, "json"), 0, "unknown external sender");
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let contacts = e.state.store.folder_by_role(alice.id, FolderRole::Contacts).await.unwrap();
    let mut c = ex_pim::Contact::default();
    c.emails.insert("EmailAddress1".into(), "Friend@Remote.test".into());
    e.state.store.create_item(alice.id, contacts.id, ex_store::NewItem { item_class: "IPM.Contact".into(), subject: "F".into(), props: c.to_props(), ..Default::default() }).await.unwrap();
    deliver_from(&e, "friend@remote.test", "alice@example.test", "").await;
    assert_eq!(queue_files(&e, "json"), 1);
}

#[tokio::test]
async fn tarpit_delays_failed_recipients_and_logons() {
    let e = env().await;
    let limits = Limits { tarpit: Duration::from_millis(1500), ..Limits::default() };
    let addr = start(&e, Mode::Relay, limits).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    let t = std::time::Instant::now();
    c.expect("RCPT TO:<victim@elsewhere.test>", 550).await;
    assert!(t.elapsed() >= Duration::from_millis(1400), "{:?}", t.elapsed());
    let t = std::time::Instant::now();
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    assert!(t.elapsed() < Duration::from_millis(1000), "an accepted recipient is not tarpitted: {:?}", t.elapsed());
}

#[test]
fn header_firewall_removes_organization_headers() {
    let raw = b"From: a@evil.example\r\nX-MS-Exchange-Organization-AuthAs: Internal\r\nx-ms-exchange-organization-scl:\r\n -1\r\nX-MS-Exchange-Organization-SenderIdResult: Pass\r\nX-MS-Exchange-Organization-PCL: 0\r\nX-MS-Exchange-Organization-Antispam-Report: x\r\nX-MS-Exchange-Forest-Foo: 1\r\nX-MS-Exchange-CrossPremises-AuthAs: Internal\r\nSubject: hi\r\n\r\nX-MS-Exchange-Organization-AuthAs: body text stays\r\n";
    let out = crate::delivery::header_firewall(raw);
    let text = String::from_utf8_lossy(&out);
    assert_eq!(text, "From: a@evil.example\r\nSubject: hi\r\n\r\nX-MS-Exchange-Organization-AuthAs: body text stays\r\n");
    let clean = b"From: a@b.example\r\n\r\nbody\r\n";
    assert!(matches!(crate::delivery::header_firewall(clean), std::borrow::Cow::Borrowed(_)));
}

// ------------------------------------------------------------------------------- PROXY protocol

const PROXY_CFG: &str = "[proxy]\ntrusted = [\"127.0.0.1\"]\nproxy_protocol = [\"smtp\", \"submissions\"]\n";

fn proxy_v2(src: [u8; 4], sport: u16) -> Vec<u8> {
    let mut v = b"\r\n\r\n\0\r\nQUIT\n".to_vec();
    v.extend([0x21, 0x11, 0, 12]);
    v.extend(src);
    v.extend([10, 0, 0, 1]);
    v.extend(sport.to_be_bytes());
    v.extend(25u16.to_be_bytes());
    v
}

#[tokio::test]
async fn proxy_v1_header_sets_client_address_in_received_and_x_originating_ip() {
    let e = env_with(PROXY_CFG).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.raw(b"PROXY TCP4 203.0.113.7 10.0.0.1 51234 25\r\n").await;
    let (code, banner) = c.reply().await;
    assert_eq!(code, 220, "{banner:?}");
    let hello = c.expect("EHLO sender.remote.test", 250).await;
    assert!(hello.contains("[203.0.113.7]"), "greeting names the real client: {hello}");
    send_message(&mut c, "ext@remote.test", &["alice@example.test"]).await;
    let text = String::from_utf8(inbox(&e, "alice@example.test").await.remove(0)).unwrap();
    assert!(text.replace("\r\n ", " ").contains("Received: from sender.remote.test (203.0.113.7) by mail.example.test ("), "{text}");
    // Exchange stamps X-Originating-IP only on a mail client's submission (`IsMuaSubmission`); anonymous mail gets none.
    assert!(!text.contains("X-Originating-IP"), "{text}");
    assert!(text.replace("\r\n ", " ").contains("by mail.example.test (127.0.0.1)"), "`by` is this server's own address: {text}");
}

#[tokio::test]
async fn proxy_v2_header_before_tls_on_implicit_tls_listener() {
    let e = env_with(PROXY_CFG).await;
    let addr = start(&e, Mode::Submissions, Limits::default()).await;
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(&proxy_v2([2, 3, 4, 5], 4000)).await.unwrap();
    let tls = queue::opportunistic_tls()
        .connect(rustls::pki_types::ServerName::try_from("mail.example.test").unwrap(), tcp)
        .await
        .unwrap();
    let mut c = Client { c: BufReader::new(Box::new(tls)) };
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    assert_eq!(c.auth_plain("alice@example.test", PW).await.0, 235);
    send_message(&mut c, "alice@example.test", &["bob@example.test"]).await;
    let text = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(text.contains("X-Originating-IP: [2.3.4.5]\r\n"), "{text}");
}

#[tokio::test]
async fn proxy_listener_refuses_untrusted_peers_and_missing_headers() {
    // Peer 127.0.0.1 is not the trusted proxy: closed without a banner, even with a valid header.
    let e = env_with("[proxy]\ntrusted = [\"10.0.0.5\"]\nproxy_protocol = [\"smtp\"]\n").await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.raw(&proxy_v2([2, 3, 4, 5], 1)).await;
    assert!(c.is_closed().await);
    // Trusted peer that does not send a header (here: a client talking straight to the port): closed.
    let e = env_with(PROXY_CFG).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.raw(b"EHLO direct.test\r\n").await;
    assert!(c.is_closed().await);
    // Malformed header: closed.
    let mut c = Client::connect(addr).await;
    c.raw(b"PROXY TCP4 999.1.1.1 10.0.0.1 1 25\r\n").await;
    assert!(c.is_closed().await);
    // A listener that is not in proxy_protocol ignores the whole mechanism.
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    assert_eq!(c.reply().await.0, 220);
}

#[tokio::test]
async fn proxy_local_command_is_served_with_the_proxy_address() {
    let e = env_with(PROXY_CFG).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    let mut local = b"\r\n\r\n\0\r\nQUIT\n".to_vec();
    local.extend([0x20, 0x00, 0, 0]);
    c.raw(&local).await;
    assert_eq!(c.reply().await.0, 220);
    c.expect("EHLO hc.test", 250).await;
    c.expect("QUIT", 221).await;
    let mut c = Client::connect(addr).await;
    c.raw(b"PROXY UNKNOWN\r\n").await;
    assert_eq!(c.reply().await.0, 220);
}

/// Texts and order of the receive connector's syntax checks (differential run against the lab, 15.2.2562.57).
#[tokio::test]
async fn command_syntax_follows_exchange() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits { max_protocol_errors: 0, ..Limits::default() }).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    // Nothing but NOOP/RSET/QUIT/HELP/VRFY before EHLO.
    for cmd in ["MAIL FROM:<a@remote.test>", "RCPT TO:<bob@example.test>", "DATA", "BDAT 5 LAST", "AUTH LOGIN", "STARTTLS"] {
        assert_eq!(c.expect(cmd, 503).await, "5.5.2 Send hello first", "{cmd}");
    }
    // An empty domain is fine; a malformed one is not.
    c.expect("EHLO", 250).await;
    for bad in ["a b", "bad_host!", "a..b", "a.", "[bogus]", "IPv6:::1", "\u{e9}.example.net"] {
        assert_eq!(c.expect(&format!("EHLO {bad}"), 501).await, "5.5.4 Invalid domain name", "{bad}");
    }
    for good in ["a_b", "-a", "localhost", "[1.2.3.4]", "1.2.3.4"] {
        c.expect(&format!("EHLO {good}"), 250).await;
    }
    c.expect("HELO", 250).await;
    for (cmd, text) in [
        ("MAIL", "5.5.4 Unrecognized parameter"),
        ("MAIL FROM", "5.5.4 Unrecognized parameter"),
        ("MAIL FROM:", "5.1.7 Invalid address"),
        ("MAIL FROM:<a@remote.test", "5.1.7 Invalid address"),
        ("MAIL FROM:<a@remote.test>SIZE=1", "5.1.7 Invalid address"),
        ("MAIL FROM:<\u{e9}@remote.test>", "5.1.6 SMTPUTF8 argument required."),
        ("MAIL FROM:<a@remote.test> SIZE=", "5.5.4 Invalid arguments"),
        ("MAIL FROM:<a@remote.test> SIZE=abc", "5.5.4 Invalid arguments"),
        ("MAIL FROM:<a@remote.test> SIZE=1 SIZE=2", "5.5.4 Invalid arguments"),
        ("MAIL FROM:<a@remote.test> BODY=BOGUS", "5.5.4 Unsupported BODY type"),
        ("MAIL FROM:<a@remote.test> BOGUS=1", "5.5.4 Invalid arguments"),
        ("MAIL FROM:<a@remote.test> SMTPUTF8=1", "5.5.4 Invalid arguments"),
    ] {
        assert_eq!(c.expect(cmd, 501).await, text, "{cmd}");
    }
    c.expect("MAIL FROM:", 501).await;
    c.expect("MAIL FROM:<>", 250).await;
    c.expect("RSET", 250).await;
    c.expect("MAIL FROM:a@remote.test", 250).await;
    c.expect("RSET", 250).await;
    c.expect("MAIL FROM:<\"quoted local\"@remote.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    for (cmd, text) in [
        ("RCPT", "5.5.4 Unrecognized parameter"),
        ("RCPT TO", "5.5.4 Unrecognized parameter"),
        ("RCPT TO:<bob@example.test> BOGUS=1", "5.5.4 Invalid arguments"),
    ] {
        assert_eq!(c.expect(cmd, 501).await, text, "{cmd}");
    }
}

#[tokio::test]
async fn argument_and_address_checks_follow_exchange() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits { max_protocol_errors: 0, ..Limits::default() }).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO [::1]", 250).await;
    assert_eq!(c.expect("", 500).await, "5.3.3 Unrecognized command 'unknown'");
    assert_eq!(c.expect("RSET now", 501).await, "5.5.4 Invalid arguments");
    assert_eq!(c.expect("STARTTLS now", 501).await, "5.5.4 Invalid arguments");
    assert_eq!(c.expect("DATA x", 503).await, "5.5.2 Need mail command"); // the sequence is checked first
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    // `postmaster` is `postmaster@<server fqdn>`, which is not an accepted domain here.
    assert_eq!(c.expect("RCPT TO:<postmaster>", 550).await, "5.7.54 SMTP; Unable to relay recipient in non-accepted domain");
    assert_eq!(c.expect("RCPT TO:<\u{e9}@example.test>", 501).await, "5.1.8 UTF-8 addresses not supported");
    assert_eq!(c.expect(&format!("RCPT TO:<x@{}.example.test>", "b".repeat(64)), 501).await, "5.1.3 Invalid address");
    assert_eq!(c.expect("DATA x", 503).await, "5.5.2 Need rcpt command");
    assert_eq!(c.expect("QUIT now", 501).await, "5.5.4 Invalid arguments");
    c.expect("QUIT", 221).await;
}

/// The sixth protocol error closes the connection (every Exchange receive connector has MaxProtocolErrors 5).
#[tokio::test]
async fn sixth_protocol_error_closes_the_connection() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    for _ in 0..5 {
        c.expect("BOGUS", 500).await;
    }
    c.expect("NOOP", 250).await; // not an error
    let t = c.expect("BOGUS", 421).await;
    assert_eq!(t, "4.7.0 Too many protocol errors (6) on this connection, closing transmission channel.");
    let mut rest = String::new();
    assert_eq!(c.c.read_to_string(&mut rest).await.unwrap(), 0, "{rest:?}");
}

/// Behaviour of the Client Frontend connector seen in a differential run against the lab (15.2.2562.57) and in
/// `AuthSmtpCommand`, `StarttlsSmtpCommand`, `MailCommandHelpers`.
#[tokio::test]
async fn submission_connector_sequencing_follows_exchange() {
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits { max_protocol_errors: 0, ..Limits::default() }).await;
    // 530 5.7.57 is followed by a disconnect.
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    assert!(c.expect("MAIL FROM:<a@remote.test>", 530).await.starts_with("5.7.57"));
    assert!(c.is_closed().await);

    let mut c = Client::connect(addr).await;
    c.reply().await;
    // A missing mechanism is judged before the hello.
    assert_eq!(c.expect("AUTH", 504).await, "5.7.4 Unrecognized authentication type");
    assert_eq!(c.expect("STARTTLS", 503).await, "5.5.2 Send hello first");
    c.expect("EHLO x.test", 250).await;
    assert_eq!(c.expect("STARTTLS x", 501).await, "5.5.4 Invalid arguments");
    c.starttls().await;
    // After TLS the session starts over: hello first, then "only one STARTTLS".
    assert_eq!(c.expect("STARTTLS", 503).await, "5.5.2 Send hello first");
    c.expect("EHLO x.test", 250).await;
    assert_eq!(c.expect("STARTTLS", 503).await, "5.5.2 Only one STARTTLS command can be issued per session");
    let (code, _) = c.auth_plain("alice@example.test", PW).await;
    assert_eq!(code, 235);
    assert_eq!(c.expect("AUTH LOGIN", 503).await, "5.5.2 Auth command already specified");
}

/// An open BDAT sequence blocks HELO, MAIL, HELP, AUTH and STARTTLS with 503 5.5.1 (`VerifyNoOngoingBdat`).
#[tokio::test]
async fn open_bdat_blocks_other_commands() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits { max_protocol_errors: 0, ..Limits::default() }).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    c.expect("RCPT TO:<alice@example.test>", 250).await;
    c.send("BDAT 4").await;
    c.raw(b"abcd").await;
    assert_eq!(c.reply().await.0, 250);
    for cmd in ["EHLO x.test", "HELO x.test", "MAIL FROM:<a@remote.test>", "HELP", "AUTH LOGIN", "STARTTLS"] {
        assert_eq!(c.expect(cmd, 503).await, "5.5.1 Bad sequence of commands", "{cmd}");
    }
}

#[tokio::test]
async fn idle_timeout_and_session_expiry_replies() {
    let e = env().await;
    let l = Limits { idle_timeout: Duration::from_millis(200), ..Limits::default() };
    let addr = start(&e, Mode::Relay, l).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    assert_eq!(c.reply().await, (451, vec!["4.7.0 Timeout waiting for client input".to_owned()]));
    assert!(c.is_closed().await);

    let l = Limits { session_timeout: Duration::from_millis(200), ..Limits::default() };
    let addr = start(&e, Mode::Relay, l).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    let (code, t) = c.reply().await;
    assert_eq!(code, 421);
    assert!(t[0].starts_with("4.4.1 Connection timed out. Total session duration: 00:00:00.2"), "{t:?}");
    assert!(c.is_closed().await);
}

/// Exchange reads the DATA body in bulk (`DataBdatHelpers`): the command `MaxLineLength` (4000/8000) does not apply,
/// so a long body line is accepted and only the message size limit bounds it.
#[tokio::test]
async fn a_long_data_line_is_accepted() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("From: ext@remote.test\r\nSubject: long\r\n\r\n{}\r\n.\r\n", "y".repeat(50_000)).as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
}

/// A message the mailbox submits through the store (MAPI, EWS, OWA) is stamped AuthMechanism 04 with SCL -1 and no
/// X-ClientProxiedBy; a meeting message carries its calendar item's conversation index as Thread-Index.
/// Lab capture owa-list-diff.txt
#[tokio::test]
async fn store_submission_stamps_and_meeting_messages_use_the_calendar_items_conversation_index() {
    use base64::Engine;
    let e = env().await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let plain = b"From: alice@example.test\r\nTo: bob@example.test\r\nSubject: plain note\r\n\r\nhi\r\n";
    delivery::submit(&e.state, &alice, plain, &[]).await.unwrap();
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("X-MS-Exchange-Organization-AuthMechanism: 04\r\n") && got.contains("X-MS-Exchange-Organization-SCL: -1\r\n"), "{got}");
    assert!(!got.contains("X-ClientProxiedBy"), "{got}");

    // The calendar item the request is for: its stored conversation index goes out as the Thread-Index.
    let cal = st.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap();
    let item = st
        .create_message(alice.id, cal.id, ex_store::NewMessage { item_class: "IPM.Appointment".into(), subject: "Sync".into(), props: serde_json::json!({"uid": "uid-1234@example.test"}), ..Default::default() })
        .await
        .unwrap();
    let index = item.conv_index.clone().unwrap();
    let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:uid-1234@example.test\r\nSUMMARY:Sync\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let meeting = format!("From: alice@example.test\r\nTo: bob@example.test\r\nSubject: Sync\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n{ics}");
    delivery::submit(&e.state, &alice, meeting.as_bytes(), &[]).await.unwrap();
    let got = inbox(&e, "bob@example.test").await.into_iter().map(|m| String::from_utf8(m).unwrap()).find(|m| m.contains("Subject: Sync")).unwrap();
    let want = base64::engine::general_purpose::STANDARD.encode(&index);
    assert!(got.contains(&format!("Thread-Index: {want}")), "{got}");
    // Plain mail keeps the managed index (the 22-byte form starting 0x01 encodes as "AQ...").
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("Thread-Index: AQ"), "{got}");
}

/// `Set-Mailbox -MaxSendSize -MaxReceiveSize -RecipientLimits`: the mailbox's limit wins over the organization's, both
/// ways (`DeliveryRestriction`, `Resolver.CheckRecipientLimit`); a mailbox without one is as before.
#[tokio::test]
async fn mailbox_size_and_recipient_limits() {
    use ex_directory::mailboxlimits::{MAX_RECEIVE, MAX_SEND, RECIPIENTS};
    let e = env().await;
    let store = &e.state.store;
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let bob = store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let body = "x\r\n".repeat(1500);
    let msg = |to: &str| format!("From: alice@example.test\r\nTo: {to}\r\nSubject: s\r\n\r\n{body}");
    let count = || async { inbox(&e, "bob@example.test").await.len() };
    let start = count().await;
    submit(&e.state, &alice, msg("bob@example.test").as_bytes(), &[]).await.unwrap();
    assert_eq!(count().await, start + 1);

    // Bob takes 1 KB: the message is refused with a report, not stored.
    store.set_attr(bob.id, MAX_RECEIVE, "1024", ex_store::Source::Local).await.unwrap();
    let reports = inbox(&e, "alice@example.test").await.len();
    submit(&e.state, &alice, msg("bob@example.test").as_bytes(), &[]).await.unwrap();
    assert_eq!(count().await, start + 1);
    let got = inbox(&e, "alice@example.test").await;
    assert_eq!(got.len(), reports + 1);
    assert!(String::from_utf8_lossy(got.last().unwrap()).contains("5.2.3"));
    store.unset_attr(bob.id, MAX_RECEIVE).await.unwrap();

    // Alice sends 1 KB at most: refused at submission.
    store.set_attr(alice.id, MAX_SEND, "1024", ex_store::Source::Local).await.unwrap();
    assert_eq!(submit(&e.state, &alice, msg("bob@example.test").as_bytes(), &[]).await.unwrap_err(), SubmitError::MessageTooLarge);
    store.unset_attr(alice.id, MAX_SEND).await.unwrap();

    // One recipient at most.
    store.set_attr(alice.id, RECIPIENTS, "1", ex_store::Source::Local).await.unwrap();
    submit(&e.state, &alice, msg("bob@example.test, alice@example.test").as_bytes(), &[]).await.unwrap();
    assert_eq!(count().await, start + 1);
    assert!(String::from_utf8_lossy(inbox(&e, "alice@example.test").await.last().unwrap()).contains("5.5.3"));
    store.unset_attr(alice.id, RECIPIENTS).await.unwrap();
    submit(&e.state, &alice, msg("bob@example.test").as_bytes(), &[]).await.unwrap();
    assert_eq!(count().await, start + 2);
}

/// The organization's `MaxSendSize` holds for every sender, the anonymous ones too; `MAIL FROM` with `SIZE=` asks the
/// connector only.
#[tokio::test]
async fn organization_send_size_over_smtp() {
    let e = env().await;
    let store = &e.state.store;
    let org = ex_directory::transport::config::TransportConfig { max_send_size: Some(1024), max_receive_size: None, ..Default::default() };
    ex_directory::transport::config::save(store, &org).await.unwrap();
    let big = |from: &str| format!("From: {from}\r\nTo: bob@example.test\r\nSubject: big\r\n\r\n{}", "x\r\n".repeat(1000));
    let relay = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(relay).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    for from in ["alice@example.test", ""] {
        c.expect(&format!("MAIL FROM:<{from}> SIZE=5000"), 250).await;
        c.expect("RCPT TO:<bob@example.test>", 250).await;
        c.expect("DATA", 354).await;
        c.raw(format!("{}.\r\n", big("alice@example.test")).as_bytes()).await;
        assert_eq!(c.reply().await.0, 250, "accepted, refused by the categorizer");
    }
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    let reports = inbox(&e, "alice@example.test").await;
    assert_eq!(reports.len(), 1, "no report to the null reverse path");
    let report = String::from_utf8_lossy(&reports[0]);
    assert!(report.contains("5.2.12 RESOLVER.RST.SendSizeLimit.Org"), "{report}");

    // A signed-in sender without a limit of its own is told at once; `SIZE=` does not ask.
    let submission = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(submission, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test> SIZE=5000", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("{}.\r\n", big("alice@example.test")).as_bytes()).await;
    assert_eq!(c.reply().await, (552, vec!["5.3.4 Message size exceeds fixed maximum message size".into()]));
    // With a larger one of its own, the mailbox's counts.
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    store.set_attr(alice.id, ex_directory::mailboxlimits::MAX_SEND, "1048576", ex_store::Source::Local).await.unwrap();
    send_message(&mut c, "alice@example.test", &["bob@example.test"]).await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("{}.\r\n", big("alice@example.test")).as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 2);
}

/// A mailbox whose AD user is gone (`ad_missing`) cannot submit mail.
#[tokio::test]
async fn submission_refuses_a_mailbox_whose_ad_user_is_gone() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    e.state.store.set_account_source(alice.id, ex_store::Source::Ad, Some("00000000000000000000000000000001"), None).await.unwrap();
    e.state.store.sync_attr(alice.id, "ad_missing", Some("1")).await.unwrap();
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.starttls().await;
    c.expect("EHLO client.test", 250).await;
    let (code, t) = c.auth_plain("alice@example.test", PW).await;
    assert_eq!((code, t.as_str()), (535, "5.7.3 Authentication unsuccessful"));
    e.state.store.sync_attr(alice.id, "ad_missing", None).await.unwrap();
    Client::submission_session(addr, "alice@example.test").await;
}

#[path = "tests_disconnected.rs"]
mod disconnected;
