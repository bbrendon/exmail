//! App passwords through real protocol requests: HTTP Basic and NTLM on the dispatcher (EAS, EWS, MAPI), IMAP LOGIN
//! and SMTP AUTH on implicit-TLS sockets, all on one store.

use super::*;
use crate::ntlm_tests::{Conn, EWS, MAPI, Reply, ntlm_handshake};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_auth::{AppProtocol, Federated, app_password};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};

const EAS: &str = "/Microsoft-Server-ActiveSync";
const MAIN: &str = "Main-pw-1!";

struct Env {
    store: Store,
    http: std::net::SocketAddr,
    imap: std::net::SocketAddr,
    smtp: std::net::SocketAddr,
    connector: tokio_rustls::TlsConnector,
    _dir: tempfile::TempDir,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"texch.contoso.com\"\ndomains = [\"contoso.com\"]\ndata_dir = {:?}\n",
        dir.path()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = ck.cert.der().clone();
    let key = tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    let server_cfg = tokio_rustls::rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert.clone()], key).unwrap();
    let state = AppState {
        config: Arc::new(config),
        store: store.clone(),
        tls: Some(tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg))),
    };
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()));
    let app = Router::new().fallback(dispatch).with_state(state.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = l.local_addr().unwrap();
    tokio::spawn(tls::serve_http(l, None, app, None));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let imap = l.local_addr().unwrap();
    tokio::spawn(ex_imap::serve(l, state.clone(), ex_imap::Mode::Implicit));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let smtp = l.local_addr().unwrap();
    tokio::spawn(ex_smtp::serve(l, state, ex_smtp::Mode::Submissions));
    Env { store, http, imap, smtp, connector, _dir: dir }
}

impl Env {
    async fn user(&self, address: &str) -> i64 {
        let a = self.store.create_account(address, address, None).await.unwrap();
        ex_auth::set_password(&self.store, a.id, MAIN).await.unwrap();
        a.id
    }

    async fn app(&self, id: i64, protocols: &[AppProtocol]) -> (i64, String) {
        let c = app_password::create(&self.store, id, "phone", protocols).await.unwrap();
        (c.id, c.secret)
    }

    async fn http(&self) -> Conn {
        // A fresh connection per probe: Basic is checked on every request, NTLM binds to the connection.
        crate::ntlm_tests::Server { addr: self.http, store: self.store.clone(), _dir: tempfile::tempdir().unwrap() }.connect().await
    }

    async fn basic(&self, path: &str, user: &str, pw: &str) -> u16 {
        let h = format!("Basic {}", B64.encode(format!("{user}:{pw}")));
        let m = if path == EAS { "OPTIONS" } else { "GET" };
        self.http().await.send(m, path, Some(&h), b"").await.status
    }

    async fn imap(&self, user: &str, pw: &str) -> bool {
        let s = tokio::net::TcpStream::connect(self.imap).await.unwrap();
        let tls = self.connector.connect(ServerName::try_from("localhost").unwrap(), s).await.unwrap();
        let mut r = BufReader::new(tls);
        let mut l = String::new();
        r.read_line(&mut l).await.unwrap();
        r.get_mut().write_all(format!("a1 LOGIN \"{user}\" \"{pw}\"\r\n").as_bytes()).await.unwrap();
        loop {
            l.clear();
            r.read_line(&mut l).await.unwrap();
            if let Some(rest) = l.strip_prefix("a1 ") {
                return rest.starts_with("OK");
            }
        }
    }

    async fn smtp(&self, user: &str, pw: &str) -> u16 {
        let s = tokio::net::TcpStream::connect(self.smtp).await.unwrap();
        let tls = self.connector.connect(ServerName::try_from("localhost").unwrap(), s).await.unwrap();
        let mut r = BufReader::new(tls);
        let mut l = String::new();
        r.read_line(&mut l).await.unwrap();
        r.get_mut().write_all(b"EHLO client.example\r\n").await.unwrap();
        loop {
            l.clear();
            r.read_line(&mut l).await.unwrap();
            if l.as_bytes().get(3) == Some(&b' ') {
                break;
            }
        }
        r.get_mut().write_all(format!("AUTH LOGIN {}\r\n", B64.encode(user)).as_bytes()).await.unwrap();
        l.clear();
        r.read_line(&mut l).await.unwrap();
        assert!(l.starts_with("334"), "{l}");
        r.get_mut().write_all(format!("{}\r\n", B64.encode(pw)).as_bytes()).await.unwrap();
        l.clear();
        r.read_line(&mut l).await.unwrap();
        l[..3].parse().unwrap()
    }
}

#[tokio::test]
async fn app_password_signs_in_on_every_protocol_it_allows() {
    let e = env().await;
    let id = e.user("fed@contoso.com").await;
    app_password::set_federated(&e.store, id, Some(&Federated::default())).await.unwrap();
    let (_, secret) = e.app(id, &AppProtocol::DEFAULT).await;
    let bare = secret.replace('-', "").to_uppercase();

    for pw in [secret.as_str(), bare.as_str()] {
        assert_eq!(e.basic(EAS, "fed@contoso.com", pw).await, 200, "EAS");
        assert_eq!(e.basic(EWS, "fed@contoso.com", pw).await, 200, "EWS");
        assert!(e.imap("fed@contoso.com", pw).await, "IMAP");
        assert_eq!(e.smtp("fed@contoso.com", pw).await, 235, "SMTP");
    }
    // Every login form keeps working.
    assert_eq!(e.basic(EWS, "CONTOSO\\fed", &secret).await, 200);
    assert_eq!(e.basic(EWS, "fed", &secret).await, 200);

    // The mailbox's own password is refused everywhere, with the answer a wrong password gets.
    assert_eq!(e.basic(EAS, "fed@contoso.com", MAIN).await, 401);
    assert_eq!(e.basic(EWS, "fed@contoso.com", MAIN).await, 401);
    assert!(!e.imap("fed@contoso.com", MAIN).await);
    assert_eq!(e.smtp("fed@contoso.com", MAIN).await, 535);
    assert_eq!(e.basic(EAS, "fed@contoso.com", "xxxxx-xxxxx-xxxxx-xxxxx-xxxxx-xxxxx").await, 401);
}

#[tokio::test]
async fn revoked_and_out_of_scope_app_passwords_fail_like_a_wrong_password() {
    let e = env().await;
    let id = e.user("fed@contoso.com").await;
    app_password::set_federated(&e.store, id, Some(&Federated::default())).await.unwrap();
    let (imap_only, imap_secret) = e.app(id, &[AppProtocol::Imap]).await;
    let (all, secret) = e.app(id, &AppProtocol::DEFAULT).await;

    assert!(e.imap("fed@contoso.com", &imap_secret).await);
    assert_eq!(e.basic(EAS, "fed@contoso.com", &imap_secret).await, 401, "scoped to IMAP");
    assert_eq!(e.smtp("fed@contoso.com", &imap_secret).await, 535);
    // OWA is not in the default set.
    let creds = ex_auth::Credentials { username: "fed@contoso.com".into(), password: secret.clone() };
    let owa = ex_auth::Via::new(AppProtocol::Owa, None);
    assert!(ex_auth::authenticate_as(&e.store, &creds, Some("contoso.com"), owa).await.is_err());
    let ews = ex_auth::Via::new(AppProtocol::Ews, None);
    assert!(ex_auth::authenticate_as(&e.store, &creds, Some("contoso.com"), ews).await.is_ok());

    assert_eq!(e.basic(EWS, "fed@contoso.com", &secret).await, 200);
    e.store.revoke_app_password(id, all).await.unwrap();
    assert_eq!(e.basic(EWS, "fed@contoso.com", &secret).await, 401, "a revoked secret stops at once, cache or not");
    assert!(!e.imap("fed@contoso.com", &secret).await);
    assert!(e.imap("fed@contoso.com", &imap_secret).await, "the other one is unaffected");
    e.store.revoke_app_password(id, imap_only).await.unwrap();
    assert!(!e.imap("fed@contoso.com", &imap_secret).await);
    assert!(e.store.revoke_app_password(id, imap_only).await.is_err(), "revoking twice says so");
}

#[tokio::test]
async fn a_mailbox_without_the_marker_is_unchanged() {
    let e = env().await;
    let plain = e.user("bob@contoso.com").await;
    let other = e.user("eve@contoso.com").await;
    assert_eq!(e.basic(EWS, "bob@contoso.com", MAIN).await, 200);
    assert!(e.imap("bob@contoso.com", MAIN).await);
    assert_eq!(e.smtp("bob@contoso.com", MAIN).await, 235);
    // An app password of another mailbox is nothing here, and with none created the mailbox is untouched.
    let (_, secret) = e.app(other, &AppProtocol::DEFAULT).await;
    assert_eq!(e.basic(EWS, "bob@contoso.com", &secret).await, 401);
    assert_eq!(e.basic(EWS, "eve@contoso.com", &secret).await, 200);
    // Not federated: the main password still works next to the app password.
    assert_eq!(e.basic(EWS, "eve@contoso.com", MAIN).await, 200);
    assert!(e.store.app_passwords(plain).await.unwrap().is_empty());
    // Clearing the marker restores the password.
    app_password::set_federated(&e.store, plain, Some(&Federated::default())).await.unwrap();
    assert_eq!(e.basic(EWS, "bob@contoso.com", MAIN).await, 401);
    app_password::set_federated(&e.store, plain, None).await.unwrap();
    assert_eq!(e.basic(EWS, "bob@contoso.com", MAIN).await, 200);
}

#[tokio::test]
async fn the_marker_can_keep_the_main_password_on_named_protocols() {
    let e = env().await;
    let id = e.user("fed@contoso.com").await;
    app_password::set_federated(&e.store, id, Some(&Federated { main_password: vec!["smtp".into()] })).await.unwrap();
    assert_eq!(e.smtp("fed@contoso.com", MAIN).await, 235);
    assert!(!e.imap("fed@contoso.com", MAIN).await);
    assert_eq!(e.basic(EWS, "fed@contoso.com", MAIN).await, 401);
}

#[tokio::test]
async fn last_use_is_recorded() {
    let e = env().await;
    let id = e.user("fed@contoso.com").await;
    app_password::set_federated(&e.store, id, Some(&Federated::default())).await.unwrap();
    let (n, secret) = e.app(id, &AppProtocol::DEFAULT).await;
    let row = |e: &Env| {
        let s = e.store.clone();
        async move { s.app_passwords(id).await.unwrap().into_iter().find(|r| r.id == n).unwrap() }
    };
    assert!(row(&e).await.last_used.is_none());
    assert!(!e.imap("fed@contoso.com", "wrong-wrong").await);
    assert!(row(&e).await.last_used.is_none(), "a failed attempt records nothing");
    assert!(e.imap("fed@contoso.com", &secret).await);
    let r = row(&e).await;
    assert!(r.last_used.is_some());
    assert_eq!(r.last_ip.as_deref(), Some("127.0.0.1"));
}

#[tokio::test]
async fn ntlm_accepts_app_passwords_and_not_the_main_password_of_a_federated_mailbox() {
    let e = env().await;
    let id = e.user("fed@contoso.com").await;
    app_password::set_federated(&e.store, id, Some(&Federated::default())).await.unwrap();
    let (_, secret) = e.app(id, &[AppProtocol::Ews, AppProtocol::Mapi]).await;
    let (_, imap_only) = e.app(id, &[AppProtocol::Imap]).await;
    let bare = secret.replace('-', "");

    for (path, pw, want) in [
        (EWS, secret.as_str(), 200),
        (EWS, bare.as_str(), 200),
        (MAPI, secret.as_str(), 200),
        (EWS, MAIN, 401),
        (EWS, imap_only.as_str(), 401),
        (EWS, "nope", 401),
    ] {
        let mut c = e.http().await;
        let (_, r3) = ntlm_handshake(&mut c, path, "GET", "fed", "CONTOSO", pw).await;
        let got: &Reply = &r3;
        // The MAPI endpoint answers a bodiless GET with something other than 200 once authenticated; 401 is the only refusal.
        if want == 200 {
            assert_ne!(got.status, 401, "{path} {pw}");
        } else {
            assert_eq!(got.status, 401, "{path} {pw}");
        }
    }
    let rows = e.store.app_passwords(id).await.unwrap();
    assert!(rows[0].last_used.is_some() && rows[1].last_used.is_none());
}

/// A connection signed in with NTLM goes on without credentials only as far as its secret does.
#[tokio::test]
async fn an_ntlm_connection_keeps_the_limits_of_its_secret() {
    let e = env().await;
    let id = e.user("fed@contoso.com").await;
    let (ews_only, secret) = e.app(id, &[AppProtocol::Ews]).await;
    let status = |r: Reply| r.status;

    let mut c = e.http().await;
    assert_eq!(status(ntlm_handshake(&mut c, EWS, "GET", "fed", "CONTOSO", &secret).await.1), 200);
    assert_eq!(status(c.send("GET", EWS, None, b"").await), 200);
    // Not valid for these virtual directories, and still good for its own.
    assert_eq!(status(c.send("POST", MAPI, None, b"").await), 401);
    assert_eq!(status(c.send("OPTIONS", EAS, None, b"").await), 401);
    assert_eq!(status(c.send("GET", EWS, None, b"").await), 200);
    // Credentials that cannot be read are not "no credentials".
    for path in [EWS, "/owa/", "/ecp/"] {
        assert_ne!(status(c.send("GET", path, Some("\u{ff}"), b"").await), 200, "{path}");
    }
    // Revoked: at once, also on the open connection.
    e.store.revoke_app_password(id, ews_only).await.unwrap();
    assert_eq!(status(c.send("GET", EWS, None, b"").await), 401);

    // The main password: anywhere, until the mailbox becomes federated; then where the marker keeps it.
    let mut c = e.http().await;
    assert_eq!(status(ntlm_handshake(&mut c, EWS, "GET", "fed", "CONTOSO", MAIN).await.1), 200);
    assert_ne!(status(c.send("POST", MAPI, None, b"").await), 401);
    app_password::set_federated(&e.store, id, Some(&Federated { main_password: vec!["ews".into()] })).await.unwrap();
    assert_eq!(status(c.send("GET", EWS, None, b"").await), 200);
    assert_eq!(status(c.send("POST", MAPI, None, b"").await), 401);
}

#[tokio::test]
async fn a_disabled_ad_account_refuses_its_app_passwords_like_a_wrong_password() {
    // A disabled AD user (UserAccountControlFlags.AccountDisabled) cannot sign in. The AD sync records it.
    let e = env().await;
    let ad = e.user("fed@contoso.com").await;
    e.store.set_account_source(ad, ex_store::Source::Ad, Some("guid-fed"), Some("CN=fed,DC=contoso,DC=com")).await.unwrap();
    app_password::set_federated(&e.store, ad, Some(&Federated::default())).await.unwrap();
    let (_, secret) = e.app(ad, &AppProtocol::DEFAULT).await;
    // A local mailbox with the column forced on: the flag means nothing for it.
    let local = e.user("bob@contoso.com").await;
    let (_, bob_secret) = e.app(local, &AppProtocol::DEFAULT).await;
    e.store.set_account_ad_disabled(local, true).await.unwrap();

    let ntlm = |pw: String| {
        let e = &e;
        async move {
            let mut c = e.http().await;
            ntlm_handshake(&mut c, EWS, "GET", "fed", "CONTOSO", &pw).await.1.status
        }
    };
    // Enabled: everything works (and warms the sign-in cache).
    assert_eq!(e.basic(EWS, "fed@contoso.com", &secret).await, 200);
    assert_eq!(e.basic(EAS, "fed@contoso.com", &secret).await, 200);
    assert!(e.imap("fed@contoso.com", &secret).await);
    assert_eq!(e.smtp("fed@contoso.com", &secret).await, 235);
    assert_eq!(ntlm(secret.clone()).await, 200);

    e.store.set_account_ad_disabled(ad, true).await.unwrap();
    let wrong = "xxxxx-xxxxx-xxxxx-xxxxx-xxxxx-xxxxx";
    assert_eq!(e.basic(EWS, "fed@contoso.com", wrong).await, 401);
    assert_eq!(e.basic(EWS, "fed@contoso.com", &secret).await, 401, "cache hit or not");
    assert_eq!(e.basic(EAS, "fed@contoso.com", &secret).await, 401);
    assert!(!e.imap("fed@contoso.com", &secret).await);
    assert_eq!(e.smtp("fed@contoso.com", &secret).await, 535);
    assert_eq!(ntlm(secret.clone()).await, 401);
    assert_eq!(ntlm(wrong.into()).await, 401);

    // Re-enabled: back at once.
    e.store.set_account_ad_disabled(ad, false).await.unwrap();
    assert_eq!(e.basic(EWS, "fed@contoso.com", &secret).await, 200);
    assert_eq!(ntlm(secret.clone()).await, 200);

    // The local mailbox is unaffected.
    assert_eq!(e.basic(EWS, "bob@contoso.com", &bob_secret).await, 200);
    assert_eq!(e.basic(EWS, "bob@contoso.com", MAIN).await, 200);
    let mut c = e.http().await;
    assert_eq!(ntlm_handshake(&mut c, EWS, "GET", "bob", "CONTOSO", &bob_secret).await.1.status, 200);
}
