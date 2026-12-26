//! Protocol-level tests: a real server on loopback sockets, a real store in a temp dir, TLS via rustls.

use ex_core::Config;
use ex_http::AppState;
use ex_imap::Mode;
use ex_store::{Flags, FolderRole, Store};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};

/// `ItemSchema.Size`, the stored message size IMAP reports as RFC822.SIZE (`ex_store::msgsize`).
fn stored(raw: &[u8]) -> usize {
    ex_store::msgsize::mime_base(raw, "IPM.Note") as usize
}

const MSG1: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: First message\r\n\
Message-ID: <1@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\nHello Bob,\r\nthis is the body.\r\n";
const MSG2: &[u8] = b"From: Carol <carol@example.org>\r\nTo: bob@example.com\r\nSubject: Second one\r\n\
Message-ID: <2@example.com>\r\nDate: Fri, 04 Dec 2026 11:00:00 +0000\r\n\r\nUnique-needle in the body\r\n";
const MSG3: &[u8] = b"From: dave@example.net\r\nTo: bob@example.com\r\nSubject: Third\r\n\
Date: Sat, 05 Dec 2026 12:00:00 +0000\r\n\r\nthree\r\n";

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    account: i64,
    plain: std::net::SocketAddr,
    implicit: std::net::SocketAddr,
    connector: TlsConnector,
    stop: tokio::sync::watch::Sender<bool>,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let acct = store
        .create_account("bob@example.com", "Bob", Some(&ex_auth::hash_password("secret")))
        .await
        .unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {:?}\n",
        dir.path()
    ))
    .unwrap();
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = ck.cert.der().clone();
    let key = tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    let server_cfg = tokio_rustls::rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .unwrap();
    let state = AppState {
        config: Arc::new(config),
        store: store.clone(),
        tls: Some(tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg))),
    };
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let connector = TlsConnector::from(Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()));
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let mut addrs = Vec::new();
    for mode in [Mode::Plain, Mode::Implicit] {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        addrs.push(l.local_addr().unwrap());
        tokio::spawn(ex_imap::serve_until(l, state.clone(), mode, stop_rx.clone()));
    }
    Env { _dir: dir, store, account: acct.id, plain: addrs[0], implicit: addrs[1], connector, stop }
}

trait Stream: tokio::io::AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

struct Client {
    r: BufReader<Box<dyn Stream>>,
    n: u32,
}

impl Client {
    async fn plain(env: &Env) -> Self {
        let s = TcpStream::connect(env.plain).await.unwrap();
        Self { r: BufReader::new(Box::new(s)), n: 0 }
    }

    async fn implicit(env: &Env) -> Self {
        let s = TcpStream::connect(env.implicit).await.unwrap();
        let tls = env.connector.connect(ServerName::try_from("localhost").unwrap(), s).await.unwrap();
        Self { r: BufReader::new(Box::new(tls)), n: 0 }
    }

    /// Plain connection upgraded with STARTTLS and logged in.
    async fn logged_in(env: &Env) -> Self {
        let mut c = Self::plain(env).await;
        c.line().await;
        let out = c.cmd("STARTTLS").await;
        assert!(out.last().unwrap().contains("OK Begin TLS negotiation now."), "{out:?}");
        c.upgrade(env).await;
        let out = c.cmd("LOGIN bob@example.com secret").await;
        assert!(out.last().unwrap().ends_with("OK LOGIN completed."), "{out:?}");
        c.n = 1;
        c
    }

    async fn upgrade(&mut self, env: &Env) {
        let dummy: Box<dyn Stream> = Box::new(tokio::io::join(tokio::io::empty(), tokio::io::sink()));
        let old = std::mem::replace(&mut self.r, BufReader::new(dummy));
        assert!(old.buffer().is_empty());
        let tls = env.connector.connect(ServerName::try_from("localhost").unwrap(), old.into_inner()).await.unwrap();
        self.r = BufReader::new(Box::new(tls));
    }

    async fn line(&mut self) -> String {
        let mut s = String::new();
        let n = tokio::time::timeout(Duration::from_secs(10), self.r.read_line(&mut s)).await.expect("timeout").unwrap();
        assert!(n > 0, "connection closed");
        s.trim_end_matches(['\r', '\n']).to_owned()
    }

    async fn send_raw(&mut self, b: &[u8]) {
        self.r.get_mut().write_all(b).await.unwrap();
    }

    /// Sends a tagged command and returns all response lines (literals appended inline) up to and including
    /// the tagged completion.
    async fn cmd(&mut self, c: &str) -> Vec<String> {
        self.n += 1;
        let tag = format!("a{}", self.n);
        self.send_raw(format!("{tag} {c}\r\n").as_bytes()).await;
        self.until(&tag).await
    }

    async fn until(&mut self, tag: &str) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let mut l = self.line().await;
            while let Some(n) = literal_len(&l) {
                let mut buf = vec![0u8; n];
                self.r.read_exact(&mut buf).await.unwrap();
                l.push('\n');
                l.push_str(&String::from_utf8_lossy(&buf));
                let rest = self.line().await;
                l.push_str(&rest);
            }
            let done = l.starts_with(&format!("{tag} "));
            out.push(l);
            if done {
                return out;
            }
        }
    }
}

fn literal_len(l: &str) -> Option<usize> {
    let l = l.strip_suffix('}')?;
    let open = l.rfind('{')?;
    l[open + 1..].parse().ok()
}

fn joined(v: &[String]) -> String {
    v.join("\n")
}

async fn inbox(env: &Env) -> i64 {
    env.store.folder_by_role(env.account, FolderRole::Inbox).await.unwrap().id
}

async fn deliver(env: &Env, msgs: &[&[u8]]) {
    let inbox = inbox(env).await;
    for m in msgs {
        env.store.append_message(env.account, inbox, m, Flags::default(), &[], None).await.unwrap();
    }
}

const CAPS_PLAIN: &str = "* CAPABILITY IMAP4 IMAP4rev1 LOGINDISABLED STARTTLS SASL-IR UIDPLUS MOVE ID UNSELECT CHILDREN IDLE NAMESPACE LITERAL+";
const CAPS_TLS: &str = "* CAPABILITY IMAP4 IMAP4rev1 AUTH=PLAIN SASL-IR UIDPLUS MOVE ID UNSELECT CHILDREN IDLE NAMESPACE LITERAL+";

#[tokio::test]
async fn greeting_capability_starttls_and_login() {
    let env = env().await;
    let mut c = Client::plain(&env).await;
    let g = c.line().await;
    assert_eq!(g, "* OK The Microsoft Exchange IMAP4 service is ready.");
    assert!(!g.contains("[CAPABILITY"), "greeting carries no capability code");
    let out = c.cmd("CAPABILITY").await;
    assert_eq!(out[0], CAPS_PLAIN);
    assert_eq!(out[1], "a1 OK CAPABILITY completed.");
    // NOOP is valid before the logon.
    assert_eq!(c.cmd("NOOP").await[0], "a2 OK NOOP completed.");
    // No plaintext authentication before TLS.
    let out = c.cmd("LOGIN bob@example.com secret").await;
    assert_eq!(out[0], "a3 BAD Command received in Invalid state.");
    let out = c.cmd("STARTTLS").await;
    assert_eq!(out[0], "a4 OK Begin TLS negotiation now.");
    c.upgrade(&env).await;
    let out = c.cmd("CAPABILITY").await;
    assert_eq!(out[0], CAPS_TLS);
    let out = c.cmd("STARTTLS").await;
    assert!(out[0].starts_with("a6 BAD"), "{out:?}");
    let out = c.cmd("LOGIN bob@example.com wrong").await;
    assert_eq!(out[0], "a7 NO LOGIN failed.");
    let out = c.cmd("LOGIN nobody@example.com secret").await;
    assert_eq!(out[0], "a8 NO LOGIN failed.");
    let out = c.cmd("LOGIN \"bob@example.com\" \"secret\"").await;
    assert_eq!(out[0], "a9 OK LOGIN completed.");
    // After the logon the mailbox role answers, which adds CLIENTNETWORKPRESENCELOCATION (live capture).
    let out = c.cmd("CAPABILITY").await;
    assert_eq!(out[0], CAPS_TLS.replace("UNSELECT", "UNSELECT CLIENTNETWORKPRESENCELOCATION"));
    let out = c.cmd("LOGOUT").await;
    assert_eq!(out[0], "* BYE Microsoft Exchange Server IMAP4 server signing off.");
    assert_eq!(out[1], "a11 OK LOGOUT completed.");
}

#[tokio::test]
async fn implicit_tls_port_and_authenticate_plain() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    assert_eq!(c.line().await, "* OK The Microsoft Exchange IMAP4 service is ready.");
    assert_eq!(c.cmd("CAPABILITY").await[0], CAPS_TLS);
    // SASL-IR: \0bob@example.com\0wrong
    let out = c.cmd("AUTHENTICATE PLAIN AGJvYkBleGFtcGxlLmNvbQB3cm9uZw==").await;
    assert_eq!(out[0], "a2 NO AUTHENTICATE failed.");
    // Without initial response: server sends an empty continuation.
    c.send_raw(b"a3 AUTHENTICATE PLAIN\r\n").await;
    assert_eq!(c.line().await, "+ ");
    c.send_raw(b"AGJvYkBleGFtcGxlLmNvbQBzZWNyZXQ=\r\n").await;
    assert_eq!(c.until("a3").await[0], "a3 OK AUTHENTICATE completed.");
    // Also the DOMAIN\user form.
    let mut c2 = Client::implicit(&env).await;
    c2.line().await;
    assert_eq!(c2.cmd("LOGIN \"EXAMPLE\\\\bob\" secret").await[0], "a1 OK LOGIN completed.");
}

#[tokio::test]
async fn failed_logins_and_unknown_commands_drop_the_session() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    for i in 1..=3 {
        assert_eq!(c.cmd("LOGIN bob@example.com bad").await[0], format!("a{i} NO LOGIN failed."));
    }
    // The fourth failure carries the BYE after the tagged answer.
    let out = c.cmd("LOGIN bob@example.com bad").await;
    assert_eq!(out[0], "a4 NO LOGIN failed.");
    assert_eq!(c.line().await, "* BYE Connection closed. 14");
    let mut s = String::new();
    assert_eq!(c.r.read_line(&mut s).await.unwrap_or(0), 0, "connection closed after BYE");

    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("SORT (DATE) UTF-8 ALL").await[0], "a1 BAD Command Error. 12");
}

/// Exchange counts invalid commands (unknown verbs, invalid states, parse errors, exceptions) in one counter; the third
/// ends the session with the BYE after the tagged answer.
#[tokio::test]
async fn third_invalid_command_ends_the_session() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("FOO").await[0], "a1 BAD Command Error. 12");
    assert_eq!(c.cmd("SELECT INBOX").await[0], "a2 BAD Command received in Invalid state.");
    let out = c.cmd("CAPABILITY x").await;
    assert_eq!(out[0], "a3 BAD Command Argument Error. 12");
    assert_eq!(c.line().await, "* BYE Connection closed. 14");
    let mut rest = String::new();
    assert_eq!(c.r.read_line(&mut rest).await.unwrap_or(0), 0);

    // LOGIN again is an invalid state too.
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("LOGIN bob@example.com secret").await[0], "a2 BAD Command received in Invalid state.");
    // NOOP and LOGOUT take no arguments.
    assert_eq!(c.cmd("NOOP x").await[0], "a3 BAD Command Argument Error. 12");

    // Ten NO/BAD answers end the session.
    let mut c = Client::logged_in(&env).await;
    for i in 2..=10 {
        let out = c.cmd("CREATE INBOX").await;
        assert_eq!(out[0], format!("a{i} NO Mailbox already exists."));
    }
    let out = c.cmd("CREATE INBOX").await;
    assert_eq!(out[0], "a11 NO Mailbox already exists.");
    let mut rest = String::new();
    assert_eq!(c.r.read_line(&mut rest).await.unwrap_or(0), 0, "ten failed commands end the session");

    // Not ASCII: the first token is the tag.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    c.send_raw("a1 NOOP \u{e9}\r\n".as_bytes()).await;
    assert_eq!(c.line().await, "a1 BAD Command Error. 11");
}

/// Any first token is a tag, an empty one is an invalid command, and a successful logon starts the invalid command
/// count again. Live capture of the 2019 lab (`(a NOOP`, `a%1 NOOP`, two invalid commands before the logon).
#[tokio::test]
async fn tags_are_free_and_logon_restarts_the_count() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    c.send_raw(b"a%1 NOOP\r\n").await;
    assert_eq!(c.line().await, "a%1 OK NOOP completed.");
    c.send_raw(b"(a NOOP\r\n").await;
    assert_eq!(c.line().await, "(a OK NOOP completed.");
    c.send_raw(b"\r\n").await;
    assert_eq!(c.line().await, "* BAD Command Error. 12");
    c.n = 1;
    assert_eq!(c.cmd("FOO").await[0], "a2 BAD Command Error. 12");
    let out = c.cmd("LOGIN bob@example.com secret").await;
    assert!(out.last().unwrap().ends_with("OK LOGIN completed."), "{out:?}");
    // Two invalid commands were counted before the logon; three more are needed now.
    assert_eq!(c.cmd("FOO").await[0], "a4 BAD Command Error. 12");
    assert_eq!(c.cmd("FOO").await[0], "a5 BAD Command Error. 12");
    assert_eq!(c.cmd("FOO").await[0], "a6 BAD Command Error. 12");
    assert_eq!(c.line().await, "* BYE Connection closed. 14");
    // A literal over the limit in a state that does not allow the command: the state wins.
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("SEARCH SUBJECT {99999999}").await[0], "a2 BAD Command received in Invalid state.");
}

/// `user@domain/mailbox` opens another mailbox when the user has FullAccess; otherwise the logon fails like a wrong
/// password. A SASL PLAIN authorization id does the same.
#[tokio::test]
async fn logon_to_a_shared_mailbox_needs_full_access() {
    use ex_store::{AccountKind, Trustee, mailbox_rights};
    let env = env().await;
    let help = env.store.create_account_kind("help@example.com", "Help", AccountKind::Shared, None).await.unwrap();
    let inbox = env.store.folder_by_role(help.id, FolderRole::Inbox).await.unwrap();
    env.store.append_message(help.id, inbox.id, MSG1, Flags::default(), &[], None).await.unwrap();
    // Without the right: refused.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("LOGIN bob@example.com/help secret").await[0], "a1 NO LOGIN failed.");
    env.store.grant_mailbox_rights(help.id, Trustee::Account(env.account), mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("LOGIN bob@example.com/help secret").await[0], "a1 OK LOGIN completed.");
    assert!(joined(&c.cmd("SELECT INBOX").await).contains("* 1 EXISTS"));
    // The authorization id form, with the domain added to a bare alias.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    let plain = "aGVscABib2JAZXhhbXBsZS5jb20Ac2VjcmV0"; // help NUL bob@example.com NUL secret
    assert_eq!(c.cmd(&format!("AUTHENTICATE PLAIN {plain}")).await[0], "a1 OK AUTHENTICATE completed.");
    assert!(joined(&c.cmd("SELECT INBOX").await).contains("* 1 EXISTS"));
    // A mailbox that does not exist.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("LOGIN bob@example.com/nobody secret").await[0], "a1 NO LOGIN failed.");
}

/// A command line over MaxCommandSize: the tag, `BAD Command Error. 10` and a BYE without line end.
#[tokio::test]
async fn command_line_too_long() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    let mut line = b"a1 NOOP ".to_vec();
    line.extend(std::iter::repeat_n(b'x', 11000));
    line.extend_from_slice(b"\r\n");
    c.send_raw(&line).await;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 256];
    while let Ok(n) = tokio::io::AsyncReadExt::read(&mut c.r, &mut buf).await {
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    let all = String::from_utf8(bytes).unwrap();
    assert_eq!(all, "a1 BAD Command Error. 10\r\n* BYE Connection closed.");
}

#[tokio::test]
async fn list_namespace_status_id() {
    let env = env().await;
    deliver(&env, &[MSG1, MSG2]).await;
    let mut c = Client::logged_in(&env).await;
    let out = c.cmd("LIST \"\" \"\"").await;
    assert_eq!(out[0], "* LIST (\\Noselect \\HasChildren) \"/\" \"\"");
    let out = joined(&c.cmd("LIST \"\" \"*\"").await);
    assert!(out.contains("* LIST (\\Marked \\HasNoChildren) \"/\" INBOX"), "{out}");
    assert!(out.contains("* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent Items\""), "{out}");
    assert!(out.contains("* LIST (\\HasNoChildren \\Trash) \"/\" \"Deleted Items\""), "{out}");
    assert!(out.contains("* LIST (\\HasNoChildren \\Drafts) \"/\" Drafts"), "{out}");
    assert!(out.contains("* LIST (\\HasNoChildren \\Junk) \"/\" \"Junk Email\""), "{out}");
    assert!(!out.contains("Top of Information Store") && !out.contains("Root"), "{out}");
    let out = joined(&c.cmd("LIST \"\" \"%\"").await);
    assert!(out.contains("INBOX"), "{out}");
    // Live capture: a fresh Exchange mailbox has nothing subscribed.
    assert_eq!(c.cmd("LSUB \"\" \"*\"").await.len(), 1);
    assert!(c.cmd("SUBSCRIBE INBOX").await[0].ends_with("OK SUBSCRIBE completed."));
    let out = joined(&c.cmd("LSUB \"\" \"*\"").await);
    assert!(out.contains("* LSUB (\\Marked \\HasNoChildren) \"/\" INBOX"), "{out}");
    let out = c.cmd("LIST \"\" \"inbox\"").await;
    assert!(out[0].contains("INBOX"), "{out:?}");
    assert_eq!(c.cmd("LIST \"\" \"Nope*\"").await.len(), 1);

    assert_eq!(c.cmd("NAMESPACE").await[0], "* NAMESPACE ((\"\" \"/\")) NIL NIL");
    let out = c.cmd("ID NIL").await;
    assert_eq!(out[0], "* ID (\"name\" \"Microsoft.Exchange.Imap4.Imap4Server\" \"version\" \"15.2\")");
    assert_eq!(out[1], "a11 OK ID completed");
    let out = c.cmd("STATUS INBOX (MESSAGES UNSEEN UIDNEXT UIDVALIDITY RECENT)").await;
    assert!(out[0].starts_with("* STATUS INBOX (MESSAGES 2 UNSEEN 2 UIDNEXT 3 UIDVALIDITY "), "{out:?}");
    // Nothing has selected the folder yet, so both messages are still recent.
    assert!(out[0].ends_with("RECENT 2) "), "Exchange leaves a trailing space: {out:?}");
    assert!(c.cmd("STATUS Missing (MESSAGES)").await[0].ends_with(" NO Missing doesn't exist."));
}

#[tokio::test]
async fn select_and_fetch() {
    let env = env().await;
    deliver(&env, &[MSG1, MSG2]).await;
    let mut c = Client::logged_in(&env).await;
    let out = c.cmd("SELECT INBOX").await;
    assert_eq!(out[0], "* 2 EXISTS");
    assert_eq!(out[1], "* 2 RECENT");
    // Exchange 15.2 (live capture): fixed flag set ending in $MDNSent, no `\*`.
    assert_eq!(out[2], "* FLAGS (\\Seen \\Answered \\Flagged \\Deleted \\Draft $MDNSent)");
    assert_eq!(out[3], "* OK [PERMANENTFLAGS (\\Seen \\Answered \\Flagged \\Deleted \\Draft $MDNSent)] Permanent flags");
    assert_eq!(out[4], "* OK [UNSEEN 1] Is the first unseen message");
    assert!(out[5].starts_with("* OK [UIDVALIDITY ") && out[5].ends_with("] UIDVALIDITY value"));
    assert_eq!(out[6], "* OK [UIDNEXT 3] The next unique identifier value");
    assert_eq!(out[7], "a2 OK [READ-WRITE] SELECT completed.");
    assert_eq!(c.cmd("SELECT Nonexistent").await[0], "a3 NO Nonexistent doesn't exist.");
    // After a failed SELECT nothing is selected.
    assert_eq!(c.cmd("FETCH 1 FLAGS").await[0], "a4 BAD Command received in Invalid state.");
    c.cmd("SELECT INBOX").await;

    let out = c.cmd("FETCH 1 (FLAGS UID RFC822.SIZE INTERNALDATE)").await;
    assert!(out[0].starts_with(&format!("* 1 FETCH (FLAGS () UID 1 RFC822.SIZE {} INTERNALDATE \"", stored(MSG1))), "{out:?}");
    assert_eq!(out[1], "a6 OK FETCH completed.");

    let out = joined(&c.cmd("FETCH 1 ENVELOPE").await);
    assert!(
        out.contains("ENVELOPE (\"Thu, 03 Dec 2026 10:00:00 +0000\" \"First message\" ((\"Alice\" NIL \"alice\" \"example.com\")) NIL NIL ((NIL NIL \"bob\" \"example.com\")) NIL NIL NIL \"<1@example.com>\")"),
        "{out}"
    );
    let out = joined(&c.cmd("FETCH 1 BODYSTRUCTURE").await);
    assert!(out.contains("BODYSTRUCTURE (\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \"7BIT\" 31 2 NIL NIL NIL NIL)"), "{out}");
    let out = joined(&c.cmd("FETCH 1 BODY").await);
    assert!(out.contains("BODY (\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \"7BIT\" 31 2)"), "{out}");

    let out = joined(&c.cmd("FETCH 2 (BODY.PEEK[HEADER.FIELDS (Subject From)])").await);
    assert!(out.contains("BODY[HEADER.FIELDS (Subject From)] {"), "{out}");
    assert!(out.contains("Subject: Second one\r\n") || out.contains("Subject: Second one\n"), "{out}");
    assert!(!out.contains("Message-ID"), "{out}");
    // PEEK does not set \Seen.
    assert!(joined(&c.cmd("FETCH 2 FLAGS").await).contains("FLAGS ())"));

    let out = joined(&c.cmd("FETCH 1 BODY.PEEK[TEXT]<0.5>").await);
    assert!(out.contains("BODY[TEXT]<0> {5}\nHello"), "{out}");
    let out = joined(&c.cmd("FETCH 1 BODY.PEEK[1]").await);
    assert!(out.contains("BODY[1] {31}\nHello Bob,"), "{out}");
    let out = joined(&c.cmd("UID FETCH 2 RFC822.HEADER").await);
    assert!(out.starts_with("* 2 FETCH (RFC822.HEADER {") && out.contains(" UID 2)"), "{out}");

    // Non-peek fetch sets \Seen and reports FLAGS.
    let out = joined(&c.cmd("FETCH 1 BODY[]").await);
    assert!(out.contains(&format!("BODY[] {{{}}}", MSG1.len())), "{out}");
    assert!(out.contains("FLAGS (\\Seen)"), "{out}");
    let it = env.store.items(env.account, inbox(&env).await).await.unwrap();
    assert!(it[0].flags.contains(Flags::SEEN) && !it[1].flags.contains(Flags::SEEN));
    // EXAMINE is read-only: no \Seen side effect, STORE refused.
    assert!(c.cmd("EXAMINE INBOX").await.last().unwrap().contains("[READ-ONLY] EXAMINE completed."));
    c.cmd("FETCH 2 BODY[TEXT]").await;
    assert!(!env.store.items(env.account, inbox(&env).await).await.unwrap()[1].flags.contains(Flags::SEEN));
    assert!(c.cmd("STORE 2 +FLAGS (\\Seen)").await[0].contains("NO"));

    assert_eq!(c.cmd("FETCH 1 BOGUS").await[0], "a19 BAD Command Argument Error. 11");
    assert!(c.cmd("FETCH 9 FLAGS").await.len() == 1);
}

/// Recent is what arrived since the last read-write SELECT; EXAMINE and STATUS do not move the mark.
#[tokio::test]
async fn recent_follows_the_last_read_write_select() {
    let env = env().await;
    deliver(&env, &[MSG1, MSG2]).await;
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("EXAMINE INBOX").await[1], "* 2 RECENT");
    assert_eq!(c.cmd("EXAMINE INBOX").await[1], "* 2 RECENT");
    assert_eq!(c.cmd("SELECT INBOX").await[1], "* 2 RECENT");
    assert_eq!(c.cmd("SELECT INBOX").await[1], "* 0 RECENT");
    assert_eq!(c.cmd("STATUS INBOX (RECENT)").await[0], "* STATUS INBOX (RECENT 0) ");
    c.cmd("UNSELECT").await;
    deliver(&env, &[MSG3]).await;
    assert_eq!(c.cmd("STATUS INBOX (recent)").await[0], "* STATUS INBOX (recent 1) ");
    assert_eq!(c.cmd("STATUS INBOX MESSAGES").await[0], "* STATUS INBOX (MESSAGES 3) ");
    assert_eq!(c.cmd("STATUS INBOX (MESSAGES BOGUS)").await[0], "a10 BAD Command Argument Error. 11");
    assert_eq!(c.cmd("STATUS INBOX ()").await[0], "a11 BAD Command Argument Error. 11");
    // A plain BAD from the command itself is not an invalid command: a third one does not end the session.
    assert_eq!(c.cmd("SELECT \"\"").await[0], "a12 BAD Command Argument Error. 11");
    assert_eq!(c.cmd("NOOP").await[0], "a13 OK NOOP completed.");
}

/// A body section that has no data is NIL, an offset past the end is an empty string and an offset at the end an
/// empty literal.
#[tokio::test]
async fn body_sections_without_data() {
    let env = env().await;
    deliver(&env, &[MSG1]).await;
    let mut c = Client::logged_in(&env).await;
    c.cmd("SELECT INBOX").await;
    assert_eq!(c.cmd("FETCH 1 BODY.PEEK[2]").await[0], "* 1 FETCH (BODY[2] NIL)");
    assert_eq!(c.cmd("FETCH 1 BODY.PEEK[1.MIME]").await[0], "* 1 FETCH (BODY[1.MIME] NIL)");
    assert_eq!(c.cmd("FETCH 1 BODY.PEEK[TEXT]<1000.10>").await[0], "* 1 FETCH (BODY[TEXT]<1000> \"\")");
    let n = MSG1.len() - MSG1.windows(4).position(|w| w == b"\r\n\r\n").unwrap() - 4;
    let out = c.cmd(&format!("FETCH 1 BODY.PEEK[TEXT]<{n}.10>")).await;
    assert_eq!(out[0], format!("* 1 FETCH (BODY[TEXT]<{n}> {{0}}\n)"), "{out:?}");
}

#[tokio::test]
async fn store_flags() {
    let env = env().await;
    deliver(&env, &[MSG1, MSG2]).await;
    let mut c = Client::logged_in(&env).await;
    c.cmd("SELECT INBOX").await;
    let out = c.cmd("STORE 1 +FLAGS (\\Flagged \\Seen)").await;
    assert_eq!(out[0], "* 1 FETCH (FLAGS (\\Seen \\Flagged \\Recent))");
    assert_eq!(out[1], "a3 OK STORE completed.");
    let out = c.cmd("STORE 1 -FLAGS (\\Seen)").await;
    assert_eq!(out[0], "* 1 FETCH (FLAGS (\\Flagged \\Recent))");
    let out = c.cmd("STORE 1 FLAGS.SILENT (\\Answered $Label1)").await;
    assert_eq!(out, vec!["* NO Keywords are not supported!".to_string(), "a5 OK STORE completed.".to_string()], "{out:?}");
    let out = c.cmd("UID STORE 1 +FLAGS ($Label2)").await;
    assert_eq!(out[1], "* 1 FETCH (FLAGS (\\Answered \\Recent))");
    let it = env.store.items(env.account, inbox(&env).await).await.unwrap().remove(0);
    assert_eq!(it.flags, Flags::ANSWERED);
    assert!(it.keywords.is_empty());
    let out = c.cmd("STORE 1:* +FLAGS.SILENT (\\Deleted)").await;
    assert_eq!(out.len(), 1);
    assert!(c.cmd("SEARCH DELETED").await[0] == "* SEARCH 1 2");
    assert!(c.cmd("STORE 1 +FLAGS (\\Bogus)").await[0].starts_with("a9 BAD"));
    assert!(c.cmd("STORE 1 *FLAGS (\\Seen)").await[0].starts_with("a10 BAD"));
}

/// A completed follow-up flag is not `\\Flagged` for IMAP4 and survives `STORE FLAGS`; flagging it again makes it flagged
#[tokio::test]
async fn complete_flag_is_not_flagged_for_imap() {
    let env = env().await;
    deliver(&env, &[MSG1]).await;
    let item = env.store.items(env.account, inbox(&env).await).await.unwrap().remove(0);
    env.store.set_follow_up(env.account, item.id, ex_store::followup::FollowUp::Complete { time: None }).await.unwrap();
    let mut c = Client::logged_in(&env).await;
    c.cmd("SELECT INBOX").await;
    let out = c.cmd("FETCH 1 (FLAGS)").await;
    assert!(!out[0].contains("Flagged"), "{out:?}");
    // Unflagging what is not flagged changes nothing; a replace without \\Flagged keeps the complete flag.
    c.cmd("STORE 1 -FLAGS.SILENT (\\Flagged)").await;
    c.cmd("STORE 1 FLAGS.SILENT (\\Seen)").await;
    let it = env.store.item(env.account, item.id).await.unwrap();
    assert_eq!(it.flags.follow_up_status(), 1);
    assert!(c.cmd("SEARCH UNFLAGGED").await[0].contains(" 1"));
    // \\Flagged makes it flagged again, and not complete.
    let out = c.cmd("STORE 1 +FLAGS (\\Flagged)").await;
    assert!(out[0].contains("\\Flagged"), "{out:?}");
    assert_eq!(env.store.item(env.account, item.id).await.unwrap().flags.follow_up_status(), 2);
    c.cmd("STORE 1 -FLAGS.SILENT (\\Flagged)").await;
    assert_eq!(env.store.item(env.account, item.id).await.unwrap().flags.follow_up_status(), 0);
}

#[tokio::test]
async fn copy_move_expunge() {
    let env = env().await;
    deliver(&env, &[MSG1, MSG2, MSG3]).await;
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("CREATE Projects/Alpha").await[0], "a2 OK CREATE completed.");
    assert_eq!(c.cmd("CREATE Projects").await[0], "a3 NO Mailbox already exists.");
    let list = joined(&c.cmd("LIST \"\" \"Projects*\"").await);
    assert!(list.contains("* LIST (\\HasChildren) \"/\" Projects"), "{list}");
    assert!(list.contains("* LIST (\\HasNoChildren) \"/\" Projects/Alpha"), "{list}");
    c.cmd("SELECT INBOX").await;

    // COPY keeps the source and answers with COPYUID.
    let out = c.cmd("COPY 1:2 Projects/Alpha").await;
    assert!(out[0].starts_with("a6 OK [COPYUID ") && out[0].ends_with(" 1:2 1:2] COPY completed."), "{out:?}");
    assert!(c.cmd("COPY 1 Missing").await[0].contains("NO [TRYCREATE]"));
    assert_eq!(c.cmd("STATUS Projects/Alpha (MESSAGES)").await[0], "* STATUS Projects/Alpha (MESSAGES 2) ");

    // MOVE: COPYUID, then the EXPUNGEs highest first.
    let out = c.cmd("MOVE 1:2 Projects/Alpha").await;
    assert!(out[0].starts_with("* OK [COPYUID ") && out[0].contains(" 1:2 3:4]"), "{out:?}");
    assert_eq!(out[1], "* 2 EXPUNGE");
    assert_eq!(out[2], "* 1 EXPUNGE");
    // Live capture: the message count follows the expunged messages.
    assert_eq!(out[3], "* 1 EXISTS");
    assert_eq!(out[4], "a9 OK MOVE completed.");
    let st = c.cmd("STATUS INBOX (MESSAGES)").await;
    assert_eq!(st[0], "* STATUS INBOX (MESSAGES 1) ");
    assert!(c.cmd("UID MOVE 3 Missing").await[0].contains("TRYCREATE"));
    // Moving into the folder the message is in changes nothing (live capture).
    let out = c.cmd("MOVE 1 INBOX").await;
    assert!(out[0].starts_with("* OK [COPYUID ") && out[0].ends_with(" 3 3]"), "{out:?}");
    assert_eq!(out[1], "a12 OK MOVE completed.");

    // \Deleted + EXPUNGE
    deliver(&env, &[MSG1, MSG2]).await;
    let out = c.cmd("NOOP").await;
    assert_eq!(out[0], "* 3 RECENT");
    assert_eq!(out[1], "* 3 EXISTS");
    c.cmd("STORE 1,3 +FLAGS.SILENT (\\Deleted)").await;
    let out = c.cmd("EXPUNGE").await;
    assert_eq!(out, vec!["* 3 EXPUNGE", "* 1 EXPUNGE", "* 1 EXISTS", "a15 OK EXPUNGE completed."]);
    assert_eq!(env.store.items(env.account, inbox(&env).await).await.unwrap().len(), 1);
    assert_eq!(env.store.dumpster_items(env.account, ex_store::DumpsterFolder::Deletions).await.unwrap().len(), 2);
    // UID EXPUNGE only touches the given UIDs.
    c.cmd("STORE 1 +FLAGS.SILENT (\\Deleted)").await;
    let out = c.cmd("UID EXPUNGE 100:200").await;
    assert_eq!(out, vec!["* 1 EXISTS", "a17 OK EXPUNGE completed."]);
    let out = c.cmd("UID EXPUNGE 1:*").await;
    assert_eq!(out, vec!["* 1 EXPUNGE", "* 0 EXISTS", "a18 OK EXPUNGE completed."]);
    // CLOSE expunges silently; UNSELECT does not expunge.
    deliver(&env, &[MSG3]).await;
    c.cmd("NOOP").await;
    c.cmd("STORE 1 +FLAGS.SILENT (\\Deleted)").await;
    assert_eq!(c.cmd("UNSELECT").await[0], "a21 OK UNSELECT completed.");
    assert_eq!(env.store.items(env.account, inbox(&env).await).await.unwrap().len(), 1);
    c.cmd("SELECT INBOX").await;
    assert_eq!(c.cmd("CLOSE").await, vec!["a23 OK CLOSE completed."]);
    assert_eq!(env.store.items(env.account, inbox(&env).await).await.unwrap().len(), 0);
}

/// `Imap4RequestCopy` has no catch, so the
/// `QuotaExceededException` (a `StoragePermanentException`) reaches `Imap4ResponseFactory.ProcessException`, which
/// answers `NO Server Unavailable. 15` and counts an invalid command. `Imap4RequestMove` goes through
/// `MapiFolder.MoveMessageTo` -> `TopMessage.Move`, which does not grow the message, so `TopMessage.EnforceQuota`
/// checks no mailbox quota and the MOVE completes.
#[tokio::test]
async fn copy_over_quota_is_refused_and_move_is_not() {
    let env = env().await;
    deliver(&env, &[MSG1]).await;
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("CREATE Projects/Alpha").await[0], "a2 OK CREATE completed.");
    c.cmd("SELECT INBOX").await;
    let st = &env.store;
    st.set_attr(env.account, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    st.set_attr(env.account, "quota.prohibit_send_receive", "10", ex_store::Source::Local).await.unwrap();
    assert!(st.usage(env.account).await.unwrap().size > 10);
    // Over ProhibitSendReceive: the copy is refused and nothing reaches the destination.
    assert_eq!(c.cmd("COPY 1 Projects/Alpha").await.last().unwrap(), "a4 NO Server Unavailable. 15");
    assert_eq!(c.cmd("STATUS Projects/Alpha (MESSAGES)").await[0], "* STATUS Projects/Alpha (MESSAGES 0) ");
    // The move does not change the mailbox size, so the same over-quota mailbox accepts it.
    let out = c.cmd("MOVE 1 Projects/Alpha").await;
    assert_eq!(out.last().unwrap(), "a6 OK MOVE completed.");
    assert_eq!(c.cmd("STATUS Projects/Alpha (MESSAGES)").await[0], "* STATUS Projects/Alpha (MESSAGES 1) ");
}

#[tokio::test]
async fn folder_management() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("CREATE \"Entw&APw-rfe 2\"").await[0], "a2 OK CREATE completed.");
    let list = joined(&c.cmd("LIST \"\" \"*\"").await);
    assert!(list.contains("\"Entw&APw-rfe 2\""), "{list}");
    assert!(env.store.folders(env.account).await.unwrap().iter().any(|f| f.display_name == "Entw\u{fc}rfe 2"));
    // The new parent has to exist.
    assert_eq!(c.cmd("RENAME \"Entw&APw-rfe 2\" Old/Stuff").await[0], "a4 BAD Command Argument Error. 11");
    assert_eq!(c.cmd("CREATE Old").await[0], "a5 OK CREATE completed.");
    assert_eq!(c.cmd("RENAME \"Entw&APw-rfe 2\" Old/Stuff").await[0], "a6 OK RENAME completed.");
    assert!(joined(&c.cmd("LIST \"\" \"Old/*\"").await).contains("Old/Stuff"));
    // The inbox stays; its messages (none here) go to the new folder.
    assert_eq!(c.cmd("RENAME INBOX Foo").await[0], "a8 OK RENAME completed.");
    assert_eq!(c.cmd("RENAME Nope Foo").await[0], "a9 NO Target folder already exists.");
    assert_eq!(c.cmd("DELETE INBOX").await[0], "a10 NO The special name INBOX cannot be used in this context.");
    assert_eq!(c.cmd("CREATE inbox").await[0], "a11 NO Mailbox already exists.");
    assert_eq!(c.cmd("DELETE Old").await[0], "a12 NO The mailbox has inferiors.");
    assert_eq!(c.cmd("DELETE Old/Stuff").await[0], "a13 OK DELETE completed.");
    assert_eq!(c.cmd("DELETE Old").await[0], "a14 OK DELETE completed.");
    assert!(!joined(&c.cmd("LIST \"\" \"*\"").await).contains("Old"));
    assert_eq!(c.cmd("SUBSCRIBE INBOX").await[0], "a16 OK SUBSCRIBE completed.");
    assert!(c.cmd("SUBSCRIBE Nope").await[0].starts_with("a17 OK"));
    assert_eq!(c.cmd("UNSUBSCRIBE INBOX").await[0], "a18 OK UNSUBSCRIBE completed.");
}

/// CREATE, DELETE and RENAME answer as Imap4RequestCreate / Imap4RequestDelete / Imap4RequestRename do.
#[tokio::test]
async fn create_delete_rename_texts() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    // The first line of the answer without its tag.
    async fn first(c: &mut Client, cmd: &str) -> String {
        c.cmd(cmd).await[0].split_once(' ').unwrap().1.to_owned()
    }
    assert_eq!(first(&mut c, "CREATE /A/B/").await, "OK CREATE completed.");
    assert_eq!(first(&mut c, "CREATE A/B").await, "NO Mailbox already exists.");
    assert_eq!(first(&mut c, "CREATE a/b/c").await, "OK CREATE completed.");
    for cmd in ["CREATE \"\"", "CREATE /", "CREATE A//x", "CREATE //A"] {
        assert_eq!(first(&mut c, cmd).await, "BAD Command Argument Error. 11", "{cmd}");
    }
    // Unusual characters are fine in a name.
    assert_eq!(first(&mut c, "CREATE a\\b").await, "OK CREATE completed.");
    assert_eq!(first(&mut c, "CREATE \"a*b\"").await, "OK CREATE completed.");
    let out = c.cmd("LIST \"\" \"a*\"").await;
    assert!(out.iter().any(|l| l == "* LIST (\\HasNoChildren) \"/\" \"a*b\""), "{out:?}");
    // A backslash in a name goes out as a literal.
    assert!(joined(&out).contains("\"/\" {3}\na\\b"), "{out:?}");
    // DELETE (a new connection: ten failed commands end one).
    let mut c = Client::logged_in(&env).await;
    assert_eq!(first(&mut c, "DELETE A").await, "NO The mailbox has inferiors.");
    assert_eq!(first(&mut c, "DELETE Nope").await, "NO The requested item could not be found.");
    assert_eq!(first(&mut c, "DELETE \"\"").await, "BAD Command Argument Error. 11");
    assert_eq!(first(&mut c, "DELETE Drafts").await, "NO DELETE failed.");
    assert_eq!(first(&mut c, "DELETE Calendar").await, "NO DELETE failed.");
    assert_eq!(first(&mut c, "DELETE INBOX").await, "NO The special name INBOX cannot be used in this context.");
    assert_eq!(first(&mut c, "DELETE a/b/c").await, "OK DELETE completed.");
    // RENAME.
    let mut c = Client::logged_in(&env).await;
    assert_eq!(first(&mut c, "RENAME A/B A/B2").await, "OK RENAME completed.");
    assert_eq!(first(&mut c, "RENAME A/B A/B3").await, "NO Source folder is not found.");
    assert_eq!(first(&mut c, "RENAME A/B2 INBOX").await, "NO Target folder already exists.");
    assert_eq!(first(&mut c, "RENAME A/B2 A/B2").await, "NO Target folder already exists.");
    assert_eq!(first(&mut c, "RENAME A/B2 A/n/m").await, "BAD Command Argument Error. 11");
    assert_eq!(first(&mut c, "RENAME A A/B2/x").await, "BAD Command Argument Error. 11");
    assert_eq!(first(&mut c, "RENAME Drafts D2").await, "BAD Command Argument Error. 11");
    // The new parent being the folder itself only renames it, in place.
    assert_eq!(first(&mut c, "RENAME A/B2 A/B2/inner").await, "OK RENAME completed.");
    let list = joined(&c.cmd("LIST \"\" \"A/*\"").await);
    assert!(list.contains("A/inner") && !list.contains("A/B2"), "{list}");
    // A name with a space is an extra argument.
    assert_eq!(first(&mut c, "CREATE a b").await, "BAD Command Argument Error. 12");
}

#[tokio::test]
async fn append_with_literals() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    // Synchronising literal.
    c.send_raw(format!("a2 APPEND INBOX (\\Seen $Tag) \"01-Jan-2026 10:20:30 +0200\" {{{}}}\r\n", MSG1.len()).as_bytes()).await;
    assert_eq!(c.line().await, "+ Ready for additional command text.");
    c.send_raw(MSG1).await;
    c.send_raw(b"\r\n").await;
    // `$Tag` is a keyword: accepted, not stored, and announced before the tagged line.
    let out = c.until("a2").await;
    assert_eq!(out[0], "* NO Keywords are not supported!", "{out:?}");
    assert!(out[1].starts_with("a2 OK [APPENDUID ") && out[1].ends_with(" 1] APPEND completed."), "{out:?}");
    // LITERAL+ (non-synchronising) in one write.
    let mut cmd = format!("a3 APPEND Drafts {{{}+}}\r\n", MSG2.len()).into_bytes();
    cmd.extend_from_slice(MSG2);
    cmd.extend_from_slice(b"\r\n");
    c.send_raw(&cmd).await;
    let out = c.until("a3").await;
    assert!(out[0].contains("[APPENDUID ") && out[0].contains(" 1]"), "{out:?}");

    let it = env.store.items(env.account, inbox(&env).await).await.unwrap();
    assert_eq!(it.len(), 1);
    assert!(it[0].flags.contains(Flags::SEEN));
    // Live capture: Exchange refuses keywords (other than $MDNSent), so none are stored.
    assert!(it[0].keywords.is_empty());
    assert_eq!(it[0].received_at.to_rfc3339(), "2026-01-01T08:20:30+00:00");
    let drafts = env.store.folder_by_role(env.account, FolderRole::Drafts).await.unwrap();
    assert_eq!(env.store.items(env.account, drafts.id).await.unwrap().len(), 1);
    c.cmd("SELECT INBOX").await;
    let out = joined(&c.cmd("FETCH 1 (INTERNALDATE BODY.PEEK[])").await);
    // Imap4RequestFetch.GetInternalDate returns ImapInternalDate for an
    // appended item; the lab shows it in UTC (+0000) where a delivered item (ReceivedTime) is in the server zone.
    assert!(out.contains("INTERNALDATE \"01-Jan-2026 08:20:30 +0000\""), "{out}");
    assert!(out.contains("Subject: First message"), "{out}");
    // Appending to a missing folder.
    c.send_raw(b"a6 APPEND Nope {3+}\r\nabc\r\n").await;
    assert!(c.until("a6").await[0].contains("NO [TRYCREATE]"));
    // Literal above MaxReceiveSize: refused without reading it.
    c.send_raw(b"a7 SEARCH SUBJECT {99999999}\r\n").await;
    assert_eq!(c.until("a7").await[0], "a7 BAD Command Argument Error. 11");
    // APPEND answers NO.
    c.send_raw(b"a8 APPEND INBOX {99999999}\r\n").await;
    assert_eq!(c.until("a8").await[0], "a8 NO Maximum size of appendable message has been exceeded");
    // Non-synchronising oversize literal: the error, then the connection ends.
    c.send_raw(b"a9 SEARCH SUBJECT {99999999+}\r\n").await;
    assert_eq!(c.line().await, "a9 BAD Command Argument Error. 11");
    let mut rest = String::new();
    assert_eq!(c.r.read_line(&mut rest).await.unwrap_or(0), 0);
}

/// `\Answered` is the only reply state IMAP writes (`MessageAnswered`); `$Forwarded` is no flag Exchange knows.
#[tokio::test]
async fn append_over_quota_and_answered_flag() {
    let env = env().await;
    let st = &env.store;
    st.set_attr(env.account, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    st.set_attr(env.account, "quota.prohibit_send", "10", ex_store::Source::Local).await.unwrap();
    let mut c = Client::logged_in(&env).await;
    // Over ProhibitSend only (no quota message yet counts): the append is fine.
    let mut cmd = format!("b1 APPEND INBOX {{{}+}}\r\n", MSG1.len()).into_bytes();
    cmd.extend_from_slice(MSG1);
    cmd.extend_from_slice(b"\r\n");
    c.send_raw(&cmd).await;
    assert!(c.until("b1").await.last().unwrap().starts_with("b1 OK [APPENDUID "));
    // Over ProhibitSendReceive: refused.
    st.set_attr(env.account, "quota.prohibit_send_receive", "10", ex_store::Source::Local).await.unwrap();
    let mut cmd = format!("b2 APPEND INBOX {{{}+}}\r\n", MSG2.len()).into_bytes();
    cmd.extend_from_slice(MSG2);
    cmd.extend_from_slice(b"\r\n");
    c.send_raw(&cmd).await;
    assert_eq!(c.until("b2").await.last().unwrap(), "b2 BAD Command Argument Error. 11");
    assert_eq!(st.items(env.account, inbox(&env).await).await.unwrap().iter().filter(|i| i.subject == "Second one").count(), 0);
    // A flag set by the client is MessageAnswered, nothing else.
    st.set_attr(env.account, "quota.use_database_defaults", "true", ex_store::Source::Local).await.unwrap();
    assert!(c.cmd("SELECT INBOX").await.iter().any(|l| l.contains("OK")));
    let out = joined(&c.cmd("STORE 1 +FLAGS (\\Answered)").await);
    assert!(out.contains("\\Answered"), "{out}");
    let it = st.items(env.account, inbox(&env).await).await.unwrap().remove(0);
    assert!(it.flags.contains(Flags::ANSWERED) && !it.flags.contains(Flags::FORWARDED));
}

#[tokio::test]
async fn search() {
    let env = env().await;
    deliver(&env, &[MSG1, MSG2, MSG3]).await;
    let inbox_id = inbox(&env).await;
    let items = env.store.items(env.account, inbox_id).await.unwrap();
    env.store.set_flags(env.account, items[1].id, Flags::SEEN.with(Flags::FLAGGED), None).await.unwrap();
    let mut c = Client::logged_in(&env).await;
    c.cmd("SELECT INBOX").await;
    let s = |out: Vec<String>| out[0].clone();
    assert_eq!(s(c.cmd("SEARCH ALL").await), "* SEARCH 1 2 3");
    assert_eq!(s(c.cmd("SEARCH UNSEEN").await), "* SEARCH 1 3");
    assert_eq!(s(c.cmd("SEARCH SEEN FLAGGED").await), "* SEARCH 2");
    assert_eq!(s(c.cmd("SEARCH SUBJECT \"first\"").await), "* SEARCH 1");
    assert_eq!(s(c.cmd("SEARCH FROM carol").await), "* SEARCH 2");
    assert_eq!(s(c.cmd("SEARCH TO bob@example.com").await), "* SEARCH 1 2 3");
    assert_eq!(s(c.cmd("SEARCH BODY unique-needle").await), "* SEARCH 2");
    assert_eq!(s(c.cmd("SEARCH TEXT \"message-id: <1@\"").await), "* SEARCH 1");
    assert_eq!(s(c.cmd("SEARCH HEADER Message-ID <2@example.com>").await), "* SEARCH 2");
    assert_eq!(s(c.cmd("SEARCH NOT SEEN").await), "* SEARCH 1 3");
    assert_eq!(s(c.cmd("SEARCH OR FROM alice FROM dave").await), "* SEARCH 1 3");
    assert_eq!(s(c.cmd("SEARCH (SUBJECT Second) (FROM carol)").await), "* SEARCH 2");
    assert_eq!(s(c.cmd("SEARCH UID 2:3").await), "* SEARCH 2 3");
    assert_eq!(s(c.cmd("SEARCH 1,3").await), "* SEARCH 1 3");
    assert_eq!(s(c.cmd(&format!("SEARCH LARGER {}", stored(MSG1) - 1)).await), "* SEARCH 1");
    assert_eq!(s(c.cmd(&format!("SEARCH SMALLER {}", stored(MSG3) + 1)).await), "* SEARCH 3");
    assert_eq!(s(c.cmd("SEARCH SENTSINCE 4-Dec-2026").await), "* SEARCH 2 3");
    assert_eq!(s(c.cmd("SEARCH SENTBEFORE 4-Dec-2026").await), "* SEARCH 1");
    assert_eq!(s(c.cmd("SEARCH SENTON 4-Dec-2026").await), "* SEARCH 2");
    assert_eq!(s(c.cmd("SEARCH SINCE 1-Jan-2000").await), "* SEARCH 1 2 3");
    assert_eq!(s(c.cmd("SEARCH BEFORE 1-Jan-2000").await), "* SEARCH");
    assert_eq!(s(c.cmd("SEARCH ON 1-Jan-2000").await), "* SEARCH");
    assert_eq!(s(c.cmd("UID SEARCH FROM alice").await), "* SEARCH 1");
    assert_eq!(s(c.cmd("SEARCH CHARSET UTF-8 SUBJECT Third").await), "* SEARCH 3");
    assert!(c.cmd("SEARCH CHARSET KOI8-R ALL").await[0].contains("[BADCHARSET"));
    assert!(c.cmd("SEARCH WHATEVER").await[0].contains("BAD"));
    assert!(c.cmd("SEARCH").await[0].contains("BAD"));
}

/// Exchange keeps at most 250 hits of a content search: the store's search folder population keeps
/// `MaxHitsForFullTextIndexSearches` (250) hits, and BODY wraps its `TextFilter(ItemSchema.TextBody, ...)` in
/// `CountFilter(250u, ...)`. Live (260 and 300 messages, analysis/live/imap-text-search-2026-12-13.md) BODY, TEXT and
/// TO answer 250 sequence numbers - the newest ones for BODY and TO (11-260) - while ALL, FROM, SUBJECT, HEADER and
/// LARGER answer all 260. The lab's TEXT slice is not the newest 250 (open, see the report).
#[tokio::test]
async fn content_searches_are_capped_at_250_hits() {
    let env = env().await;
    let inbox = inbox(&env).await;
    for i in 0..260 {
        let msg = format!("From: alice@example.com\r\nTo: bob@example.com\r\nSubject: cap {i}\r\n\r\nneedle {i}\r\n");
        env.store.append_message(env.account, inbox, msg.as_bytes(), Flags::default(), &[], None).await.unwrap();
    }
    let mut c = Client::logged_in(&env).await;
    c.cmd("SELECT INBOX").await;
    let hits = |out: Vec<String>| -> Vec<u32> {
        out[0].strip_prefix("* SEARCH").unwrap_or("").split_whitespace().map(|n| n.parse().unwrap()).collect()
    };
    let body = hits(c.cmd("SEARCH BODY needle").await);
    assert_eq!((body.len(), body.first(), body.last()), (250, Some(&11), Some(&260)));
    assert_eq!(hits(c.cmd("SEARCH TEXT needle").await).len(), 250);
    let to = hits(c.cmd("SEARCH TO bob@example.com").await);
    assert_eq!((to.len(), to.first(), to.last()), (250, Some(&11), Some(&260)));
    assert_eq!(hits(c.cmd("UID SEARCH BODY needle").await).len(), 250);
    // Not content lookups: every hit.
    assert_eq!(hits(c.cmd("SEARCH ALL").await).len(), 260);
    assert_eq!(hits(c.cmd("SEARCH FROM alice").await).len(), 260);
    assert_eq!(hits(c.cmd("SEARCH SUBJECT cap").await).len(), 260);
}

#[tokio::test]
async fn idle_receives_exists_expunge_and_flag_updates() {
    let env = env().await;
    deliver(&env, &[MSG1]).await;
    let mut c = Client::logged_in(&env).await;
    c.cmd("SELECT INBOX").await;
    c.send_raw(b"a3 IDLE\r\n").await;
    assert_eq!(c.line().await, "+ IDLE accepted, awaiting DONE command.");
    // Another task delivers a message.
    let store = env.store.clone();
    let (acct, inbox_id) = (env.account, inbox(&env).await);
    let t = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        store.append_message(acct, inbox_id, MSG2, Flags::default(), &[], None).await.unwrap()
    });
    assert_eq!(c.line().await, "* 2 RECENT");
    assert_eq!(c.line().await, "* 2 EXISTS");
    let second = t.await.unwrap();
    // Flag change by another client.
    env.store.set_flags(acct, second.id, Flags::FLAGGED, None).await.unwrap();
    assert_eq!(c.line().await, "* 2 FETCH (UID 2 FLAGS (\\Flagged \\Recent))");
    // Removal by another client.
    env.store.delete_item(acct, second.id).await.unwrap();
    assert_eq!(c.line().await, "* 1 RECENT");
    assert_eq!(c.line().await, "* 2 EXPUNGE");
    assert_eq!(c.line().await, "* 1 EXISTS");
    c.send_raw(b"DONE\r\n").await;
    assert_eq!(c.until("a3").await, vec!["a3 OK IDLE completed."]);
    // The connection works normally afterwards.
    c.n = 3;
    assert_eq!(c.cmd("NOOP").await, vec!["a4 OK NOOP completed."]);
}

/// Other lines while idling are commands in the wrong state: they are answered under their first word and the
/// idle goes on; the third such command ends the session.
#[tokio::test]
async fn commands_while_idling_are_invalid_state() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    c.cmd("SELECT INBOX").await;
    c.send_raw(b"a3 IDLE\r\n").await;
    assert_eq!(c.line().await, "+ IDLE accepted, awaiting DONE command.");
    c.send_raw(b"NOOP\r\n").await;
    assert_eq!(c.line().await, "NOOP BAD Command received in Invalid state.");
    c.send_raw(b"a5 NOOP\r\n").await;
    assert_eq!(c.line().await, "a5 BAD Command received in Invalid state.");
    c.send_raw(b"DONE\r\n").await;
    assert_eq!(c.until("a3").await, vec!["a3 OK IDLE completed."]);
    // Two were counted; the third invalid command of the connection closes it.
    let out = c.cmd("FOO").await;
    assert_eq!(out[0], "a3 BAD Command Error. 12");
    assert_eq!(c.line().await, "* BYE Connection closed. 14");
}

#[tokio::test]
async fn second_session_changes_are_reported_on_noop_but_not_during_fetch() {
    let env = env().await;
    deliver(&env, &[MSG1, MSG2, MSG3]).await;
    let mut a = Client::logged_in(&env).await;
    let mut b = Client::logged_in(&env).await;
    a.cmd("SELECT INBOX").await;
    b.cmd("SELECT INBOX").await;
    b.cmd("STORE 2 +FLAGS.SILENT (\\Deleted)").await;
    b.cmd("EXPUNGE").await;
    // A: FETCH must not report the expunge; sequence numbers stay stable until NOOP.
    let out = a.cmd("FETCH 1:3 UID").await;
    assert_eq!(out.len(), 4, "{out:?}");
    assert!(out.iter().all(|l| !l.contains("EXPUNGE")));
    let out = a.cmd("NOOP").await;
    // The count of recent messages changed with the removal; the total follows the EXPUNGE.
    assert_eq!(out, vec!["* 2 RECENT", "* 2 EXPUNGE", "* 2 EXISTS", "a4 OK NOOP completed."]);
    let out = a.cmd("FETCH 1:* UID").await;
    assert_eq!(out[0], "* 1 FETCH (UID 1)");
    assert_eq!(out[1], "* 2 FETCH (UID 3)");
    b.cmd("STORE 1 +FLAGS.SILENT (\\Seen)").await;
    let out = a.cmd("NOOP").await;
    assert_eq!(out[0], "* 1 FETCH (UID 1 FLAGS (\\Seen \\Recent))");
}

#[tokio::test]
async fn non_mail_folders_are_listed_but_empty() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    let list = joined(&c.cmd("LIST \"\" \"*\"").await);
    assert!(list.contains("Calendar") && list.contains("Contacts"), "{list}");
    let out = c.cmd("SELECT Calendar").await;
    assert_eq!(out[0], "* 0 EXISTS");
}

/// The lab
/// accepts an APPEND into Calendar, Contacts and Tasks as a plain message in that folder.
#[tokio::test]
async fn append_and_copy_into_non_mail_folders_store_plain_messages() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    for (n, folder) in ["Calendar", "Contacts", "Tasks"].into_iter().enumerate() {
        let tag = format!("a{n}");
        c.send_raw(format!("{tag} APPEND {folder} {{3+}}\r\nabc\r\n").as_bytes()).await;
        let out = joined(&c.until(&tag).await);
        assert!(out.contains(&format!("{tag} OK")), "{folder}: {out}");
        let out = joined(&c.cmd(&format!("SELECT {folder}")).await);
        assert!(out.contains("* 1 EXISTS"), "{folder}: {out}");
    }
}

#[tokio::test]
async fn hostile_input_is_rejected_without_panics() {
    let env = env().await;
    for bad in [
        "FETCH 1:99999999999 FLAGS",
        "FETCH 0 FLAGS",
        "FETCH 1 (BODY[1.2.3.4.5.6.7.8.9.10.11.12.13.14.15.16.17.18.19.20.21.22.23.24.25.26.27.28.29.30.31.32.33.34.HEADER])",
        "FETCH 1 BODY[HEADER.FIELDS (",
        "SEARCH ((((((((((((((((((((((((((((((((((((ALL",
        "STORE 1 +FLAGS (",
        "SELECT \"&AP-\"",
        "LIST \"\" \"*%*%*%*%*%*%*%*%*%*%*%*%\"",
        "UID FETCH",
        "APPEND INBOX",
    ] {
        // One connection each: the third invalid command ends a session.
        let mut c = Client::logged_in(&env).await;
        c.cmd("SELECT INBOX").await;
        let out = c.cmd(bad).await;
        let last = out.last().unwrap();
        assert!(last.contains(" BAD ") || last.contains(" NO "), "{bad}: {out:?}");
    }
    // A line longer than the command limit closes the connection.
    let mut c3 = Client::implicit(&env).await;
    c3.line().await;
    c3.send_raw(&vec![b'a'; 20000]).await;
    c3.send_raw(b"\r\n").await;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), c3.r.read_to_end(&mut buf)).await;
    assert!(String::from_utf8_lossy(&buf).contains("BYE"));
}

#[tokio::test]
async fn subscriptions_are_persisted_and_follow_rfc3501() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("CREATE Projects/2026").await[0], "a2 OK CREATE completed.");
    // Before any change nothing is subscribed (Exchange 15.2); subscribe to the folders the test needs.
    assert_eq!(c.cmd("LSUB \"\" \"*\"").await.len(), 1);
    for f in ["INBOX", "Drafts", "\"Sent Items\"", "Projects/2026"] {
        assert!(c.cmd(&format!("SUBSCRIBE {f}")).await[0].contains("OK SUBSCRIBE"));
    }
    let out = joined(&c.cmd("LSUB \"\" \"*\"").await);
    assert!(out.contains("Projects/2026") && out.contains("INBOX") && out.contains("Sent Items"), "{out}");
    // UNSUBSCRIBE removes exactly that name; the rest stays subscribed.
    assert_eq!(c.cmd("UNSUBSCRIBE \"Sent Items\"").await[0], "a9 OK UNSUBSCRIBE completed.");
    let out = joined(&c.cmd("LSUB \"\" \"*\"").await);
    assert!(!out.contains("Sent Items") && out.contains("INBOX") && out.contains("Drafts"), "{out}");
    // LIST is unaffected.
    assert!(joined(&c.cmd("LIST \"\" \"*\"").await).contains("Sent Items"));
    // The setting lives in the store and survives a reconnect.
    let stored = env.store.get_config(env.account, "imap.subscriptions").await.unwrap().unwrap();
    assert!(stored.as_array().unwrap().iter().all(|v| v != "Sent Items") && !stored.as_array().unwrap().is_empty());
    let mut c2 = Client::implicit(&env).await;
    c2.line().await;
    c2.cmd("LOGIN bob@example.com secret").await;
    c2.n = 1;
    assert!(!joined(&c2.cmd("LSUB \"\" \"*\"").await).contains("Sent Items"));
    // Live capture: SUBSCRIBE accepts names that do not exist.
    assert!(c2.cmd("SUBSCRIBE Nope").await[0].ends_with("OK SUBSCRIBE completed."));
    c2.cmd("UNSUBSCRIBE Nope").await;
    assert!(c2.cmd("SUBSCRIBE \"Sent Items\"").await[0].ends_with("OK SUBSCRIBE completed."));
    assert!(joined(&c2.cmd("LSUB \"\" \"*\"").await).contains("\\Sent) \"/\" \"Sent Items\""));
    // A subscription outlives its mailbox (reported \Noselect) and is only removed by UNSUBSCRIBE.
    assert!(c2.cmd("DELETE Projects/2026").await[0].ends_with("OK DELETE completed."));
    let out = joined(&c2.cmd("LSUB \"\" \"Projects/*\"").await);
    assert!(out.contains("* LSUB (\\HasNoChildren) \"/\" Projects/2026"), "{out}");
    // Unsubscribed parent with a subscribed child: `%` shows the parent as \Noselect.
    assert!(c2.cmd("UNSUBSCRIBE Projects").await[0].ends_with("OK UNSUBSCRIBE completed."));
    let out = joined(&c2.cmd("LSUB \"\" \"%\"").await);
    // The parent is reported with its own flags plus \Noselect.
    assert!(out.contains("* LSUB (\\HasNoChildren \\Noselect) \"/\" Projects"), "{out}");
    assert!(c2.cmd("UNSUBSCRIBE Projects/2026").await[0].ends_with("OK UNSUBSCRIBE completed."));
    assert!(!joined(&c2.cmd("LSUB \"\" \"*\"").await).contains("Projects"));
}

#[tokio::test]
async fn hidden_folders_are_not_shown() {
    let env = env().await;
    let inbox = env.store.folder_by_role(env.account, FolderRole::Inbox).await.unwrap();
    let top = env.store.folder_by_role(env.account, FolderRole::MsgFolderRoot).await.unwrap();
    let secret = env.store.create_folder(env.account, top.id, "Internal", "IPF.Note").await.unwrap();
    env.store.append_message(env.account, secret.id, MSG1, Flags::default(), &[], None).await.unwrap();
    let _ = inbox;
    let mut c = Client::logged_in(&env).await;
    assert!(joined(&c.cmd("LIST \"\" \"*\"").await).contains("Internal"));
    env.store.set_folder_hidden(env.account, secret.id, true).await.unwrap();
    let out = joined(&c.cmd("LIST \"\" \"*\"").await);
    assert!(!out.contains("Internal") && out.contains("INBOX"), "{out}");
    assert!(!joined(&c.cmd("LSUB \"\" \"*\"").await).contains("Internal"));
    assert!(c.cmd("SELECT Internal").await.last().unwrap().contains("NO"));
    assert!(c.cmd("STATUS Internal (MESSAGES)").await.last().unwrap().contains("NO"));
    
    env.store.set_folder_hidden(env.account, secret.id, false).await.unwrap();
    assert!(joined(&c.cmd("LIST \"\" \"*\"").await).contains("Internal"));
}

/// Imap4Mailbox's folder query skips only folders whose IsHidden is true and their descendants. Once a MAPI client has
/// logged on Conversation History is listed (Exchange creates it at the logon); the Sync Issues tree is not: Exchange never
/// creates it (`DefaultFoldersCatalog`: `FolderNoCreator`), Outlook creates the folders and records them in 0x36D8.
#[tokio::test]
async fn conversation_history_is_listed_once_revealed() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    let out = joined(&c.cmd("LIST \"\" \"*\"").await);
    assert!(!out.contains("Conversation History") && !out.contains("Sync Issues"), "{out}");
    env.store.reveal_logon_folders(env.account).await.unwrap();
    let out = joined(&c.cmd("LIST \"\" \"*\"").await);
    assert!(out.contains("Conversation History"), "{out}");
    for n in ["Sync Issues", "Conflicts", "Local Failures", "Server Failures"] {
        assert!(!out.contains(n), "{n} must not be created: {out}");
    }
    assert!(!out.contains("Archive"), "{out}");
}

#[tokio::test]
async fn rename_leaves_subscriptions_alone() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    c.cmd("CREATE Projects/2026").await;
    c.cmd("CREATE Other").await;
    // Subscribe (nothing is by default), then rename the parent.
    for f in ["Projects", "Projects/2026", "Other"] {
        assert!(c.cmd(&format!("SUBSCRIBE {f}")).await[0].contains("OK SUBSCRIBE"));
    }
    assert!(c.cmd("UNSUBSCRIBE Other").await[0].ends_with("OK UNSUBSCRIBE completed."));
    assert!(c.cmd("RENAME Projects Work").await[0].ends_with("OK RENAME completed."));
    let out = joined(&c.cmd("LSUB \"\" \"*\"").await);
    assert!(out.contains("Projects/2026") && !out.contains("Work") && !out.contains("Other"), "{out}");
}

#[tokio::test]
async fn exchange_default_folder_list_and_empty_mailbox_errors() {
    let env = env().await;
    let mut c = Client::logged_in(&env).await;
    // Live capture of a vanilla mailbox: alphabetical (INBOX among the others), no Archive / Conversation History.
    let out = c.cmd("LIST \"\" \"*\"").await;
    let names: Vec<String> = out[..out.len() - 1]
        .iter()
        .map(|l| l.rsplit_once("\"/\" ").unwrap().1.trim_matches('"').to_owned())
        .collect();
    assert_eq!(
        names,
        ["Calendar", "Contacts", "Deleted Items", "Drafts", "INBOX", "Journal", "Junk Email", "Notes", "Outbox", "Sent Items", "Tasks"]
    );
    // Empty mailbox: a message-number set is invalid, a UID set is just empty.
    c.cmd("SELECT INBOX").await;
    assert_eq!(c.cmd("FETCH 1:* (UID FLAGS)").await[0], "a4 NO The specified message set is invalid.");
    assert_eq!(c.cmd("UID FETCH 1:* (FLAGS)").await[0], "a5 OK FETCH completed.");
    assert_eq!(c.cmd("SEARCH UNSEEN").await, ["* SEARCH", "a6 OK SEARCH completed."]);
}

/// The service stops: idle sessions, also one in IDLE, get the shutdown BYE and are closed at once.
#[tokio::test]
async fn stop_says_bye_and_closes_idle_sessions() {
    let env = env().await;
    let mut anon = Client::plain(&env).await;
    anon.line().await;
    let mut idle = Client::logged_in(&env).await;
    idle.cmd("SELECT INBOX").await;
    idle.send_raw(b"a9 IDLE\r\n").await;
    assert!(idle.line().await.starts_with("+ IDLE"));
    let mut authed = Client::logged_in(&env).await;
    let t = std::time::Instant::now();
    env.stop.send(true).unwrap();
    for c in [&mut anon, &mut idle, &mut authed] {
        assert_eq!(c.line().await, "* BYE Connection is closed. 12");
        let mut rest = String::new();
        assert_eq!(c.r.read_line(&mut rest).await.unwrap_or(0), 0, "connection closed");
    }
    assert!(t.elapsed() < Duration::from_secs(2));
}

/// Live capture (lab reatest1): IMAP lists the items of Calendar, Contacts and Tasks as messages; their conversion
/// fails, so the message is `NonRenderableItemConverter`'s (Imap4Message.IsNotRfc822Renderable). A note converts.
#[tokio::test]
async fn items_without_mime_are_messages_that_could_not_be_retrieved() {
    let env = env().await;
    let cal = env.store.folder_by_role(env.account, FolderRole::Calendar).await.unwrap().id;
    let notes = env.store.folder_by_role(env.account, FolderRole::Notes).await.unwrap().id;
    let appt = ex_store::NewMessage {
        item_class: "IPM.Appointment".into(),
        subject: "Planning".into(),
        sent_at: Some("2026-12-05T06:27:20Z".parse().unwrap()),
        props: serde_json::json!({}),
        ..Default::default()
    };
    env.store.create_message(env.account, cal, appt).await.unwrap();
    let note = ex_store::NewMessage {
        item_class: "IPM.StickyNote".into(),
        subject: "Buy milk".into(),
        props: serde_json::json!({"body": {"kind": "text", "text": "2 liters"}}),
        ..Default::default()
    };
    env.store.create_message(env.account, notes, note).await.unwrap();
    let mut c = Client::logged_in(&env).await;
    let out = joined(&c.cmd("SELECT Calendar").await);
    assert!(out.contains("* 1 EXISTS"), "{out}");
    let out = joined(&c.cmd("FETCH 1 (ENVELOPE BODYSTRUCTURE BODY[])").await).replace("\r\n", "\n").replace('\r', "");
    assert!(
        out.contains("ENVELOPE (NIL \"Retrieval using the IMAP4 protocol failed for the following message: 1\" ((\"Microsoft Exchange Server 2010\" NIL NIL \".MISSING-HOST-NAME.\")) NIL NIL ((\"bob\" NIL \"bob\" \"example.com\")) NIL NIL NIL NIL)"),
        "{out}"
    );
    assert!(out.contains("BODYSTRUCTURE (\"text\" \"plain\" (\"charset\" \"us-ascii\") NIL NIL \"quoted-printable\" 1 1 NIL NIL NIL NIL)"), "{out}");
    assert!(out.contains("Subject: \"Planning\"\nFrom: \"Not available\" (\"Not available\")\nSent date: 12/5/2026 6:27:20 AM"), "{out}");
    // The size is that of the message the client gets.
    let out = c.cmd("FETCH 1 (RFC822.SIZE BODY.PEEK[])").await;
    let size: usize = out[0].split("RFC822.SIZE ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
    let lit = literal_len(out[0].lines().next().unwrap()).unwrap();
    assert_eq!(size, lit, "{out:?}");
    let out = joined(&c.cmd("SELECT Notes").await);
    assert!(out.contains("* 1 EXISTS"), "{out}");
    let out = joined(&c.cmd("FETCH 1 (ENVELOPE BODY[TEXT])").await);
    assert!(out.contains("\"Buy milk\"") && out.contains("2 liters"), "{out}");
}

/// NextArticleId (live capture: Calendar with items that no IMAP client ever selected is not marked); Imap4RequestCreate
/// writes ImapLastSeenArticleId 0 on the folders it creates.
#[tokio::test]
async fn folders_are_marked_only_after_the_last_seen_id_exists() {
    let env = env().await;
    let drafts = env.store.folder_by_role(env.account, FolderRole::Drafts).await.unwrap().id;
    env.store.append_message(env.account, drafts, MSG1, Flags::default(), &[], None).await.unwrap();
    let mut c = Client::logged_in(&env).await;
    let out = joined(&c.cmd("LIST \"\" \"*\"").await);
    assert!(out.contains("* LIST (\\HasNoChildren \\Drafts) \"/\" Drafts"), "never selected: {out}");
    assert!(c.cmd("CREATE Made").await[0].ends_with("OK CREATE completed."));
    let id = env.store.folders(env.account).await.unwrap().into_iter().find(|f| f.display_name == "Made").unwrap().id;
    env.store.append_message(env.account, id, MSG2, Flags::default(), &[], None).await.unwrap();
    let out = joined(&c.cmd("LIST \"\" \"Made\"").await);
    assert!(out.contains("* LIST (\\Marked \\HasNoChildren) \"/\" Made"), "created folders start at 0: {out}");
}

// ---- BlockLegacyAuth. ----

async fn policy(env: &Env, name: &str, flags: i32) {
    let mut all = env.store.auth_policies().await.unwrap();
    all.push(ex_store::AuthPolicyRec { name: name.into(), flags, created: 0 });
    env.store.set_auth_policies(&all).await.unwrap();
}

const BOB_PLAIN: &str = "AGJvYkBleGFtcGxlLmNvbQBzZWNyZXQ=";
const CAROL_PLAIN: &str = "AGNhcm9sQGV4YW1wbGUuY29tAHNlY3JldA==";

/// First answer line of LOGIN and of AUTHENTICATE PLAIN, each on a fresh implicit-TLS connection.
async fn imap_logins(env: &Env, user: &str, plain: &str) -> (String, String) {
    let mut c = Client::implicit(env).await;
    c.line().await;
    let login = c.cmd(&format!("LOGIN {user} secret")).await[0].clone();
    let mut c = Client::implicit(env).await;
    c.line().await;
    let auth = c.cmd(&format!("AUTHENTICATE PLAIN {plain}")).await[0].clone();
    (login, auth)
}

fn answers(login: &str, auth: &str) -> (String, String) {
    (login.to_string(), auth.to_string())
}

#[tokio::test]
async fn block_legacy_auth_imap_refuses_like_a_wrong_password() {
    let env = env().await;
    let carol = env.store.create_account("carol@example.com", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let ok = answers("a1 OK LOGIN completed.", "a1 OK AUTHENTICATE completed.");
    let no = answers("a1 NO LOGIN failed.", "a1 NO AUTHENTICATE failed.");
    assert_eq!(imap_logins(&env, "bob@example.com", BOB_PLAIN).await, ok);
    // A per-user policy that blocks IMAP (bit 4 clear).
    policy(&env, "NoImap", !4).await;
    env.store.set_user_auth_policy(env.account, Some("NoImap")).await.unwrap();
    assert_eq!(imap_logins(&env, "bob@example.com", BOB_PLAIN).await, no);
    assert_eq!(imap_logins(&env, "carol@example.com", CAROL_PLAIN).await, ok);
    // A refused logon counts toward the four failed attempts.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    for i in 1..=3 {
        assert_eq!(c.cmd("LOGIN bob@example.com secret").await[0], format!("a{i} NO LOGIN failed."));
    }
    assert_eq!(c.cmd("LOGIN bob@example.com secret").await[0], "a4 NO LOGIN failed.");
    assert_eq!(c.line().await, "* BYE Connection closed. 14");
    // The organization default applies to a user without a policy; the user's own policy overrides it.
    policy(&env, "Open", -1).await;
    policy(&env, "NoPop", !128).await;
    env.store.set_user_auth_policy(env.account, None).await.unwrap();
    let mut org = env.store.oauth_org().await.unwrap();
    org.default_authentication_policy = Some("NoPop".into());
    env.store.set_oauth_org(&org).await.unwrap();
    // Blocking POP only does not block IMAP.
    assert_eq!(imap_logins(&env, "bob@example.com", BOB_PLAIN).await, ok);
    org.default_authentication_policy = Some("NoImap".into());
    env.store.set_oauth_org(&org).await.unwrap();
    assert_eq!(imap_logins(&env, "bob@example.com", BOB_PLAIN).await, no);
    env.store.set_user_auth_policy(carol.id, Some("Open")).await.unwrap();
    assert_eq!(imap_logins(&env, "carol@example.com", CAROL_PLAIN).await, ok);
}

// ---- Get-ImapSettings / Set-ImapSettings and Set-CASMailbox -ImapEnabled. ----

async fn settings(env: &Env, f: impl FnOnce(&mut ex_directory::popimap::ServerSettings)) {
    use ex_directory::popimap::{Protocol, ServerSettings};
    let mut s = ServerSettings::edit(&env.store, Protocol::Imap).await;
    f(&mut s);
    ServerSettings::save(&s, &env.store, Protocol::Imap).await.unwrap();
}

#[tokio::test]
async fn imap_enabled_switch_refuses_the_logon_like_a_wrong_password() {
    use ex_directory::popimap::UserSettings;
    let env = env().await;
    env.store.create_account("carol@example.com", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let ok = answers("a1 OK LOGIN completed.", "a1 OK AUTHENTICATE completed.");
    let no = answers("a1 NO LOGIN failed.", "a1 NO AUTHENTICATE failed.");
    let mut both = UserSettings::edit_both(&env.store, env.account).await.unwrap();
    both.imap.enabled = false;
    UserSettings::save_both(&env.store, env.account, &both).await.unwrap();
    assert_eq!(imap_logins(&env, "bob@example.com", BOB_PLAIN).await, no);
    assert_eq!(imap_logins(&env, "carol@example.com", CAROL_PLAIN).await, ok);
    // It counts toward the four failed attempts.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    for i in 1..=4 {
        assert_eq!(c.cmd("LOGIN bob@example.com secret").await[0], format!("a{i} NO LOGIN failed."));
    }
    assert_eq!(c.line().await, "* BYE Connection closed. 14");
    // POP is a separate switch; turning IMAP back on is seen by the next logon.
    let mut both = UserSettings::edit_both(&env.store, env.account).await.unwrap();
    both.imap.enabled = true;
    both.pop.enabled = false;
    UserSettings::save_both(&env.store, env.account, &both).await.unwrap();
    assert_eq!(imap_logins(&env, "bob@example.com", BOB_PLAIN).await, ok);
}

#[tokio::test]
async fn banner_and_login_type_follow_the_settings() {
    use ex_directory::popimap::LoginType;
    let env = env().await;
    settings(&env, |s| {
        s.banner = "Hello from exmail".into();
        s.login_type = LoginType::PlainTextLogin;
    })
    .await;
    let mut c = Client::plain(&env).await;
    assert_eq!(c.line().await, "* OK Hello from exmail");
    // PlainTextLogin: LOGIN works without TLS, and AUTH=PLAIN is advertised before it.
    assert_eq!(c.cmd("CAPABILITY").await[0], CAPS_PLAIN.replace("LOGINDISABLED STARTTLS", "AUTH=PLAIN STARTTLS"));
    assert_eq!(c.cmd("LOGIN bob@example.com secret").await[0], "a2 OK LOGIN completed.");
    let mut c = Client::plain(&env).await;
    c.line().await;
    c.send_raw(b"a1 AUTHENTICATE PLAIN AGJvYkBleGFtcGxlLmNvbQBzZWNyZXQ=\r\n").await;
    assert_eq!(c.until("a1").await[0], "a1 OK AUTHENTICATE completed.");

    // PlainTextAuthentication: the same answers as SecureLogin before TLS; AUTH=PLAIN under TLS.
    settings(&env, |s| s.login_type = LoginType::PlainTextAuthentication).await;
    let mut c = Client::plain(&env).await;
    c.line().await;
    assert_eq!(c.cmd("CAPABILITY").await[0], CAPS_PLAIN);
    assert_eq!(c.cmd("LOGIN bob@example.com secret").await[0], "a2 BAD Command received in Invalid state.");
    assert_eq!(c.cmd("AUTHENTICATE PLAIN AGJvYkBleGFtcGxlLmNvbQBzZWNyZXQ=").await[0], "a3 BAD Command received in Invalid state.");
    assert_eq!(c.cmd("STARTTLS").await[0], "a4 OK Begin TLS negotiation now.");
    c.upgrade(&env).await;
    assert_eq!(c.cmd("CAPABILITY").await[0], CAPS_TLS);

    // An empty banner is the server name and the time.
    settings(&env, |s| {
        s.banner = String::new();
        s.login_type = LoginType::SecureLogin;
    })
    .await;
    let mut c = Client::plain(&env).await;
    let g = c.line().await;
    assert!(g.starts_with("* OK mail.example.com Microsoft IMAP4 MAIL Service, ready at "), "{g}");
}

#[tokio::test]
async fn connection_limits_follow_the_settings() {
    let env = env().await;
    // MaxConnections: the second connection is refused.
    settings(&env, |s| s.max_connections = 1).await;
    let mut a = Client::plain(&env).await;
    assert_eq!(a.line().await, "* OK The Microsoft Exchange IMAP4 service is ready.");
    let mut b = Client::plain(&env).await;
    assert_eq!(b.line().await, "* BYE Connection is closed. 10");
    drop(a);
    drop(b);

    // MaxConnectionFromSingleIP counts connections that have not logged on.
    settings(&env, |s| {
        s.max_connections = i32::MAX;
        s.max_connection_from_single_ip = 1;
    })
    .await;
    let mut waiting = Client::plain(&env).await;
    waiting.line().await;
    let mut refused = Client::plain(&env).await;
    assert_eq!(refused.line().await, "* BYE Connection is closed. 10");
    // Logging on frees the place.
    assert_eq!(waiting.cmd("STARTTLS").await[0], "a1 OK Begin TLS negotiation now.");
    waiting.upgrade(&env).await;
    assert_eq!(waiting.cmd("LOGIN bob@example.com secret").await[0], "a2 OK LOGIN completed.");
    let mut next = Client::plain(&env).await;
    assert_eq!(next.line().await, "* OK The Microsoft Exchange IMAP4 service is ready.");
    drop(next);
    drop(waiting);

    // MaxConnectionsPerUser: the logon of a second connection fails like a wrong password.
    settings(&env, |s| {
        s.max_connection_from_single_ip = i32::MAX;
        s.max_connections_per_user = 1;
    })
    .await;
    let mut first = Client::logged_in(&env).await;
    let (login, _) = imap_logins(&env, "bob@example.com", BOB_PLAIN).await;
    assert_eq!(login, "a1 NO LOGIN failed.");
    first.cmd("LOGOUT").await;
    drop(first);
    // The slot is given back when the first connection has ended.
    for _ in 0..50 {
        let (login, _) = imap_logins(&env, "bob@example.com", BOB_PLAIN).await;
        if login == "a1 OK LOGIN completed." {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the user's connection was not released");
}

/// Marks the mailbox as `[ldap.sync]` does when its AD user is gone, or clears the mark.
async fn ad_gone(store: &Store, id: i64, on: bool) {
    store.set_account_source(id, ex_store::Source::Ad, Some("00000000000000000000000000000001"), Some("CN=Bob,DC=example,DC=com")).await.unwrap();
    store.sync_attr(id, "ad_missing", on.then_some("1")).await.unwrap();
}

#[tokio::test]
async fn a_mailbox_whose_ad_user_is_gone_cannot_log_in() {
    let env = env().await;
    ad_gone(&env.store, env.account, true).await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    let out = c.cmd("LOGIN bob@example.com secret").await;
    assert!(out.last().unwrap().contains("NO LOGIN failed."), "{out:?}");
    ad_gone(&env.store, env.account, false).await;
    let out = c.cmd("LOGIN bob@example.com secret").await;
    assert!(out.last().unwrap().ends_with("OK LOGIN completed."), "{out:?}");
}

mod disconnected;
