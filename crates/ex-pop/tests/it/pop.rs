//! Protocol-level POP3 tests over real sockets with a real store and TLS.

use ex_core::Config;
use ex_http::AppState;
use ex_pop::Mode;
use ex_store::{Flags, FolderRole, Store};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};

/// `ItemSchema.Size`, the stored message size POP reports in STAT and LIST (`ex_store::msgsize`).
fn stored(raw: &[u8]) -> usize {
    ex_store::msgsize::mime_base(raw, "IPM.Note") as usize
}

const MSG1: &[u8] = b"From: Alice <alice@example.com>\r\nSubject: One\r\n\r\nline1\r\n.dotted\r\nline3\r\n";
const MSG2: &[u8] = b"From: Carol <carol@example.org>\r\nSubject: Two\r\n\r\nsecond body\r\n";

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
    let acct = store.create_account("bob@example.com", "Bob", Some(&ex_auth::hash_password("secret"))).await.unwrap();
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
        tokio::spawn(ex_pop::serve_until(l, state.clone(), mode, stop_rx.clone()));
    }
    Env { _dir: dir, store, account: acct.id, plain: addrs[0], implicit: addrs[1], connector, stop }
}

trait Stream: tokio::io::AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

struct Client {
    r: BufReader<Box<dyn Stream>>,
}

impl Client {
    async fn plain(env: &Env) -> Self {
        let s = TcpStream::connect(env.plain).await.unwrap();
        Self { r: BufReader::new(Box::new(s)) }
    }

    async fn implicit(env: &Env) -> Self {
        let s = TcpStream::connect(env.implicit).await.unwrap();
        let tls = env.connector.connect(ServerName::try_from("localhost").unwrap(), s).await.unwrap();
        Self { r: BufReader::new(Box::new(tls)) }
    }

    async fn upgrade(&mut self, env: &Env) {
        let dummy: Box<dyn Stream> = Box::new(tokio::io::join(tokio::io::empty(), tokio::io::sink()));
        let old = std::mem::replace(&mut self.r, BufReader::new(dummy));
        let tls = env.connector.connect(ServerName::try_from("localhost").unwrap(), old.into_inner()).await.unwrap();
        self.r = BufReader::new(Box::new(tls));
    }

    async fn line(&mut self) -> String {
        let mut s = String::new();
        let n = tokio::time::timeout(Duration::from_secs(10), self.r.read_line(&mut s)).await.expect("timeout").unwrap();
        assert!(n > 0, "connection closed");
        s.trim_end_matches(['\r', '\n']).to_owned()
    }

    async fn send(&mut self, c: &str) {
        self.r.get_mut().write_all(format!("{c}\r\n").as_bytes()).await.unwrap();
    }

    /// Single-line response.
    async fn cmd(&mut self, c: &str) -> String {
        self.send(c).await;
        self.line().await
    }

    /// Multi-line response: status line plus lines up to the lone `.` (dot-unstuffing not applied).
    async fn multi(&mut self, c: &str) -> Vec<String> {
        self.send(c).await;
        let mut out = vec![self.line().await];
        if !out[0].starts_with("+OK") {
            return out;
        }
        loop {
            let l = self.line().await;
            if l == "." {
                return out;
            }
            out.push(l);
        }
    }

    async fn logged_in(env: &Env) -> Self {
        let mut c = Self::plain(env).await;
        c.line().await;
        assert_eq!(c.cmd("STLS").await, "+OK Begin TLS negotiation.");
        c.upgrade(env).await;
        assert_eq!(c.cmd("USER bob@example.com").await, "+OK");
        assert_eq!(c.cmd("PASS secret").await, "+OK User successfully logged on.");
        c
    }
}

async fn deliver(env: &Env, msgs: &[&[u8]]) {
    let inbox = env.store.folder_by_role(env.account, FolderRole::Inbox).await.unwrap().id;
    for m in msgs {
        env.store.append_message(env.account, inbox, m, Flags::default(), &[], None).await.unwrap();
        // Distinct delivery times keep the oldest-first order deterministic.
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn greeting_capa_stls_and_login() {
    let env = env().await;
    let mut c = Client::plain(&env).await;
    let g = c.line().await;
    assert_eq!(g, "+OK The Microsoft Exchange POP3 service is ready.");
    assert_eq!(c.multi("CAPA").await, vec!["+OK", "TOP", "UIDL", "STLS"]);
    // No plaintext logins before TLS.
    assert_eq!(c.cmd("USER bob@example.com").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("AUTH PLAIN").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("STLS").await, "+OK Begin TLS negotiation.");
    c.upgrade(&env).await;
    assert_eq!(c.multi("CAPA").await, vec!["+OK", "TOP", "UIDL", "SASL PLAIN", "USER"]);
    assert_eq!(c.cmd("USER bob@example.com").await, "+OK");
    // USER is valid once; the invalid state counter is the third.
    assert_eq!(c.cmd("PASS wrong").await, "-ERR Logon failure: unknown user name or bad password.");
    assert_eq!(c.cmd("USER bob@example.com").await, "+OK");
    assert_eq!(c.cmd("PASS secret").await, "+OK User successfully logged on.");
    assert_eq!(c.cmd("QUIT").await, "+OK Microsoft Exchange Server POP3 server signing off.");
}

/// Unknown verbs, invalid states, parse errors and non-ASCII lines share one counter; the third ends the session.
#[tokio::test]
async fn third_invalid_command_ends_the_session() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("BOGUS").await, "-ERR Protocol error. 19");
    assert_eq!(c.cmd("STAT").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("USER").await, "-ERR Protocol error. 16");
    assert_eq!(c.line().await, "Connection is closed. 21");
    let mut s = String::new();
    assert_eq!(c.r.read_line(&mut s).await.unwrap_or(0), 0);

    // An unknown verb as the third one: Protocol error. 20 and no further text.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("PASS x").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("FOO").await, "-ERR Protocol error. 19");
    assert_eq!(c.cmd("FOO").await, "-ERR Protocol error. 20");
    let mut s = String::new();
    assert_eq!(c.r.read_line(&mut s).await.unwrap_or(0), 0);

    // Nine commands without a logon end the session without a word.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    for _ in 0..8 {
        assert_eq!(c.cmd("CAPA").await, "+OK");
        loop {
            if c.line().await == "." {
                break;
            }
        }
    }
    c.send("CAPA").await;
    let mut rest = String::new();
    while c.r.read_line(&mut rest).await.unwrap_or(0) > 0 {}
    assert!(rest.ends_with(".\r\n"));
}

/// A successful logon starts the count again (live capture: an invalid state before it, three more after it).
#[tokio::test]
async fn logon_restarts_the_invalid_command_count() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    assert_eq!(c.cmd("USER bob@example.com").await, "+OK");
    assert_eq!(c.cmd("USER again").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("PASS secret").await, "+OK User successfully logged on.");
    assert_eq!(c.cmd("USER x").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("USER x").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("USER x").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.line().await, "Connection is closed. 21");
}

#[tokio::test]
async fn implicit_tls_and_auth_plain() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    assert_eq!(c.line().await, "+OK The Microsoft Exchange POP3 service is ready.");
    assert_eq!(c.multi("CAPA").await, vec!["+OK", "TOP", "UIDL", "SASL PLAIN", "USER"]);
    assert_eq!(c.multi("AUTH").await, vec!["+OK", "PLAIN"]);
    // POP3 has no initial response: a second argument is refused.
    assert_eq!(c.cmd("AUTH PLAIN AGJvYkBleGFtcGxlLmNvbQB3cm9uZw==").await, "-ERR Protocol error. 16");
    assert_eq!(c.cmd("AUTH FOO").await, "-ERR Protocol error. 14");
    assert_eq!(c.cmd("AUTH PLAIN").await, "+ ");
    assert_eq!(c.cmd("*").await, "-ERR The AUTH protocol exchange was canceled by the client.");
    assert_eq!(c.cmd("AUTH PLAIN").await, "+ ");
    assert_eq!(c.cmd("AGJvYkBleGFtcGxlLmNvbQB3cm9uZw==").await, "-ERR Authentication failure: unknown user name or bad password.");
    assert_eq!(c.cmd("AUTH PLAIN").await, "+ ");
    assert_eq!(c.cmd("AGJvYkBleGFtcGxlLmNvbQBzZWNyZXQ=").await, "+OK User successfully authenticated.");
    assert_eq!(c.cmd("AUTH PLAIN").await, "-ERR Command is not valid in this state.");
}

#[tokio::test]
async fn too_many_failed_logins_close_the_connection() {
    let env = env().await;
    let mut c = Client::implicit(&env).await;
    c.line().await;
    for _ in 0..3 {
        c.cmd("USER bob@example.com").await;
        assert!(c.cmd("PASS nope").await.starts_with("-ERR Logon failure"));
    }
    c.cmd("USER bob@example.com").await;
    assert_eq!(c.cmd("PASS nope").await, "-ERR Logon failure: unknown user name or bad password.");
    assert_eq!(c.line().await, "Connection is closed. 21");
    let mut s = String::new();
    assert_eq!(c.r.read_line(&mut s).await.unwrap_or(0), 0);
}

#[tokio::test]
async fn maildrop_flow_with_deletion_on_quit() {
    let env = env().await;
    // Oldest first (MessageRetrievalSortOrder Ascending): MSG2 is delivered first and is message 1.
    deliver(&env, &[MSG2, MSG1]).await;
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("STAT").await, format!("+OK 2 {}", stored(MSG1) + stored(MSG2)));
    // Exchange's LIST status line repeats the STAT numbers (live capture); UIDL's is a bare +OK.
    assert_eq!(c.multi("LIST").await, vec![format!("+OK 2 {}", stored(MSG1) + stored(MSG2)), format!("1 {}", stored(MSG2)), format!("2 {}", stored(MSG1))]);
    assert_eq!(c.cmd("LIST 2").await, format!("+OK 2 {}", stored(MSG1)));
    // The UIDL token is the message's ImapId in decimal.
    let uidl = c.multi("UIDL").await;
    assert_eq!(uidl, vec!["+OK", "1 1", "2 2"]);
    assert_eq!(c.cmd("UIDL 2").await, "+OK 2 2");
    assert_eq!(c.cmd("LIST 3").await, "-ERR The specified message is out of range.");
    assert_eq!(c.cmd("RETR 0").await, "-ERR Protocol error. 14");
    assert_eq!(c.cmd("RETR x").await, "-ERR Protocol error. 14");

    // RETR is dot-stuffed on the wire.
    let r = c.multi("RETR 2").await;
    assert_eq!(r[0], "+OK");
    assert_eq!(&r[1..], &["From: Alice <alice@example.com>", "Subject: One", "", "line1", "..dotted", "line3"]);
    let t = c.multi("TOP 2 1").await;
    assert_eq!(&t[1..], &["From: Alice <alice@example.com>", "Subject: One", "", "line1"]);
    assert_eq!(c.multi("TOP 2 0").await.len(), 4);

    // DELE is applied on QUIT only; RSET undoes it.
    assert_eq!(c.cmd("DELE 1").await, "+OK");
    let gone = "-ERR The requested message is no longer available; it may have been deleted.";
    assert_eq!(c.cmd("DELE 1").await, gone);
    assert_eq!(c.cmd("RETR 1").await, gone);
    assert_eq!(c.cmd("STAT").await, format!("+OK 1 {}", stored(MSG1)));
    assert_eq!(c.multi("LIST").await.len(), 2);
    let inbox = env.store.folder_by_role(env.account, FolderRole::Inbox).await.unwrap().id;
    assert_eq!(env.store.items(env.account, inbox).await.unwrap().len(), 2);
    assert_eq!(c.cmd("RSET").await, "+OK");
    assert_eq!(c.cmd("STAT").await, format!("+OK 2 {}", stored(MSG1) + stored(MSG2)));
    c.cmd("DELE 1").await;
    // RSET also forgot what had been retrieved.
    c.multi("RETR 2").await;
    assert_eq!(c.cmd("NOOP").await, "+OK");
    assert_eq!(c.cmd("QUIT").await, "+OK Microsoft Exchange Server POP3 server signing off.");
    let left = env.store.items(env.account, inbox).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].subject, "One");
    // RETR and TOP with lines retrieved the message: it is read now (TOP with 0 lines would not have counted).
    assert!(left[0].flags.contains(Flags::SEEN));

    // A dropped connection without QUIT deletes nothing.
    let mut c = Client::logged_in(&env).await;
    c.cmd("DELE 1").await;
    drop(c);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(env.store.items(env.account, inbox).await.unwrap().len(), 1);
}

#[tokio::test]
async fn only_the_inbox_is_exposed_and_hostile_lines_are_rejected() {
    let env = env().await;
    let sent = env.store.folder_by_role(env.account, FolderRole::SentItems).await.unwrap().id;
    env.store.append_message(env.account, sent, MSG2, Flags::default(), &[], None).await.unwrap();
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("STAT").await, "+OK 0 0");
    assert_eq!(c.cmd("RETR").await, "-ERR Protocol error. 16");
    assert_eq!(c.cmd("TOP 1").await, "-ERR Protocol error. 16");
    let mut c = Client::logged_in(&env).await;
    assert_eq!(c.cmd("DELE").await, "-ERR Protocol error. 16");
    assert_eq!(c.cmd("NOOP \u{e9}").await, "-ERR Protocol error. 17");
    c.r.get_mut().write_all(&vec![b'A'; 2000]).await.unwrap();
    c.r.get_mut().write_all(b"\r\n").await.unwrap();
    assert_eq!(c.line().await, "-ERR Protocol error. Connection is closed. 10");
}

/// The service stops: idle sessions (before and after logon) get the shutdown line and are closed at once.
#[tokio::test]
async fn stop_says_goodbye_and_closes_idle_sessions() {
    let env = env().await;
    let mut anon = Client::plain(&env).await;
    anon.line().await;
    let mut authed = Client::logged_in(&env).await;
    let t = std::time::Instant::now();
    env.stop.send(true).unwrap();
    assert_eq!(anon.line().await, "-ERR Connection is closed. 11");
    assert_eq!(authed.line().await, "-ERR Connection is closed. 11");
    let mut rest = String::new();
    assert_eq!(authed.r.read_line(&mut rest).await.unwrap_or(0), 0, "connection closed");
    assert!(t.elapsed() < Duration::from_secs(2));
}

// ---- BlockLegacyAuth. ----

async fn policy(env: &Env, name: &str, flags: i32) {
    let mut all = env.store.auth_policies().await.unwrap();
    all.push(ex_store::AuthPolicyRec { name: name.into(), flags, created: 0 });
    env.store.set_auth_policies(&all).await.unwrap();
}

async fn pop_login(env: &Env, user: &str) -> String {
    let mut c = Client::implicit(env).await;
    c.line().await;
    assert_eq!(c.cmd(&format!("USER {user}")).await, "+OK");
    c.cmd("PASS secret").await
}

async fn pop_auth(env: &Env, blob: &str) -> String {
    let mut c = Client::implicit(env).await;
    c.line().await;
    assert_eq!(c.cmd("AUTH PLAIN").await, "+ ");
    c.cmd(blob).await
}

const BOB_PLAIN: &str = "AGJvYkBleGFtcGxlLmNvbQBzZWNyZXQ=";
const CAROL_PLAIN: &str = "AGNhcm9sQGV4YW1wbGUuY29tAHNlY3JldA==";
const WRONG: &str = "-ERR Logon failure: unknown user name or bad password.";
const WRONG_AUTH: &str = "-ERR Authentication failure: unknown user name or bad password.";

#[tokio::test]
async fn block_legacy_auth_pop_refuses_like_a_wrong_password() {
    let env = env().await;
    env.store.create_account("carol@example.com", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    // Without a policy nothing changes.
    assert_eq!(pop_login(&env, "bob@example.com").await, "+OK User successfully logged on.");
    // A per-user policy that blocks POP (bit 128 clear).
    policy(&env, "NoPop", !128).await;
    env.store.set_user_auth_policy(env.account, Some("NoPop")).await.unwrap();
    assert_eq!(pop_login(&env, "bob@example.com").await, WRONG);
    assert_eq!(pop_auth(&env, BOB_PLAIN).await, WRONG_AUTH);
    // The other user has no policy and the organization no default: allowed.
    assert_eq!(pop_login(&env, "carol@example.com").await, "+OK User successfully logged on.");
    assert_eq!(pop_auth(&env, CAROL_PLAIN).await, "+OK User successfully authenticated.");
    // A refused logon counts toward the four failed attempts.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    for _ in 0..3 {
        c.cmd("USER bob@example.com").await;
        assert_eq!(c.cmd("PASS secret").await, WRONG);
    }
    c.cmd("USER bob@example.com").await;
    assert_eq!(c.cmd("PASS secret").await, WRONG);
    assert_eq!(c.line().await, "Connection is closed. 21");
}

#[tokio::test]
async fn block_legacy_auth_pop_org_default_and_user_override() {
    let env = env().await;
    let carol = env.store.create_account("carol@example.com", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    policy(&env, "NoPop", !128).await;
    policy(&env, "Open", -1).await;
    // Blocking IMAP only does not block POP.
    policy(&env, "NoImap", !4).await;
    let mut org = env.store.oauth_org().await.unwrap();
    org.default_authentication_policy = Some("NoImap".into());
    env.store.set_oauth_org(&org).await.unwrap();
    assert_eq!(pop_login(&env, "bob@example.com").await, "+OK User successfully logged on.");
    // The organization default blocks POP.
    org.default_authentication_policy = Some("NoPop".into());
    env.store.set_oauth_org(&org).await.unwrap();
    assert_eq!(pop_login(&env, "bob@example.com").await, WRONG);
    // A user's own policy overrides the default.
    env.store.set_user_auth_policy(carol.id, Some("Open")).await.unwrap();
    assert_eq!(pop_login(&env, "carol@example.com").await, "+OK User successfully logged on.");
    // A policy name that does not exist cannot be resolved: allowed (AuthBlockStatus.CannotResolveUserAuthPolicy).
    env.store.set_user_auth_policy(env.account, Some("Gone")).await.unwrap();
    assert_eq!(pop_login(&env, "bob@example.com").await, "+OK User successfully logged on.");
}

// ---- Get-PopSettings / Set-PopSettings and Set-CASMailbox -PopEnabled. ----

async fn settings(env: &Env, f: impl FnOnce(&mut ex_directory::popimap::ServerSettings)) {
    use ex_directory::popimap::{Protocol, ServerSettings};
    let mut s = ServerSettings::edit(&env.store, Protocol::Pop).await;
    f(&mut s);
    ServerSettings::save(&s, &env.store, Protocol::Pop).await.unwrap();
}

#[tokio::test]
async fn pop_enabled_switch_refuses_the_logon_like_a_wrong_password() {
    use ex_directory::popimap::{Both, Protocol, UserSettings};
    let env = env().await;
    env.store.create_account("carol@example.com", "Carol", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let mut both = UserSettings::edit_both(&env.store, env.account).await.unwrap();
    both.pop.enabled = false;
    UserSettings::save_both(&env.store, env.account, &both).await.unwrap();
    assert_eq!(pop_login(&env, "bob@example.com").await, WRONG);
    assert_eq!(pop_auth(&env, BOB_PLAIN).await, WRONG_AUTH);
    assert_eq!(pop_login(&env, "carol@example.com").await, "+OK User successfully logged on.");
    // It counts toward the four failed attempts.
    let mut c = Client::implicit(&env).await;
    c.line().await;
    for _ in 0..4 {
        c.cmd("USER bob@example.com").await;
        assert_eq!(c.cmd("PASS secret").await, WRONG);
    }
    assert_eq!(c.line().await, "Connection is closed. 21");
    // IMAP is a separate switch; turning POP back on is seen by the next logon.
    assert!(ex_directory::popimap::protocol_enabled(&env.store, env.account, Protocol::Imap).await.unwrap());
    let mut both = UserSettings::edit_both(&env.store, env.account).await.unwrap();
    *both = Both::default();
    UserSettings::save_both(&env.store, env.account, &both).await.unwrap();
    assert_eq!(pop_login(&env, "bob@example.com").await, "+OK User successfully logged on.");
}

#[tokio::test]
async fn banner_sort_order_and_login_type_follow_the_settings() {
    use ex_directory::popimap::LoginType;
    let env = env().await;
    deliver(&env, &[MSG1, MSG2]).await;
    settings(&env, |s| {
        s.banner = "Hello from exmail".into();
        s.sort_ascending = false;
        s.login_type = LoginType::PlainTextLogin;
    })
    .await;
    let mut c = Client::plain(&env).await;
    assert_eq!(c.line().await, "+OK Hello from exmail");
    // PlainTextLogin: USER, PASS and AUTH work without TLS; STLS is still offered.
    assert_eq!(c.multi("CAPA").await, vec!["+OK", "TOP", "UIDL", "SASL PLAIN", "USER", "STLS"]);
    assert_eq!(c.multi("AUTH").await, vec!["+OK", "PLAIN"]);
    assert_eq!(c.cmd("USER bob@example.com").await, "+OK");
    assert_eq!(c.cmd("PASS secret").await, "+OK User successfully logged on.");
    // Descending: the newest message is number 1.
    let list = c.multi("LIST").await;
    assert!(list[0].starts_with("+OK 2 "), "{list:?}");
    let first = c.multi("TOP 1 0").await.join("\n");
    assert!(first.contains("Subject: Two"), "{first}");
    c.cmd("QUIT").await;

    // PlainTextAuthentication: AUTH PLAIN and USER only under TLS; before it only STLS.
    settings(&env, |s| s.login_type = LoginType::PlainTextAuthentication).await;
    let mut c = Client::plain(&env).await;
    c.line().await;
    assert_eq!(c.multi("CAPA").await, vec!["+OK", "TOP", "UIDL", "STLS"]);
    assert_eq!(c.cmd("USER bob@example.com").await, "-ERR Command is not valid in this state.");
    assert_eq!(c.cmd("STLS").await, "+OK Begin TLS negotiation.");
    c.upgrade(&env).await;
    assert_eq!(c.multi("CAPA").await, vec!["+OK", "TOP", "UIDL", "SASL PLAIN", "USER"]);

    // An empty banner is the server name and the time.
    settings(&env, |s| {
        s.banner = String::new();
        s.login_type = LoginType::SecureLogin;
    })
    .await;
    let mut c = Client::plain(&env).await;
    let g = c.line().await;
    assert!(g.starts_with("+OK mail.example.com Microsoft POP3 MAIL Service, ready at "), "{g}");
}

#[tokio::test]
async fn connection_limits_follow_the_settings() {
    let env = env().await;
    // MaxConnections: the second connection is refused.
    settings(&env, |s| s.max_connections = 1).await;
    let mut a = Client::plain(&env).await;
    assert_eq!(a.line().await, "+OK The Microsoft Exchange POP3 service is ready.");
    let mut b = Client::plain(&env).await;
    assert_eq!(b.line().await, "-ERR BYE Connection refused");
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
    assert_eq!(refused.line().await, "-ERR BYE Connection refused");
    // Logging on frees the place.
    let mut c = waiting;
    assert_eq!(c.cmd("STLS").await, "+OK Begin TLS negotiation.");
    c.upgrade(&env).await;
    assert_eq!(c.cmd("USER bob@example.com").await, "+OK");
    assert_eq!(c.cmd("PASS secret").await, "+OK User successfully logged on.");
    let mut next = Client::plain(&env).await;
    assert_eq!(next.line().await, "+OK The Microsoft Exchange POP3 service is ready.");
    c.cmd("QUIT").await;
    drop(next);

    // MaxConnectionsPerUser: the logon of a second connection fails like a wrong password.
    settings(&env, |s| {
        s.max_connection_from_single_ip = i32::MAX;
        s.max_connections_per_user = 1;
    })
    .await;
    let mut first = Client::logged_in(&env).await;
    assert_eq!(pop_login(&env, "bob@example.com").await, WRONG);
    first.cmd("QUIT").await;
    drop(first);
    // The slot is given back when the first connection has ended.
    for _ in 0..50 {
        if pop_login(&env, "bob@example.com").await == "+OK User successfully logged on." {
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
    c.cmd("USER bob@example.com").await;
    let out = c.cmd("PASS secret").await;
    assert!(out.starts_with("-ERR"), "{out}");
    ad_gone(&env.store, env.account, false).await;
    c.cmd("USER bob@example.com").await;
    let out = c.cmd("PASS secret").await;
    assert!(out.starts_with("+OK"), "{out}");
}

mod disconnected;
