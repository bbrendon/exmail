//! NTLM and Negotiate over a real socket: the whole handshake through `tls::serve_http`, `dispatch`, the
//! protocol handlers and the store, with the client side computed here (MS-NLMP). The connection is what is
//! authenticated, so these tests keep one TCP connection across requests.

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_auth::{
    ntlm::{self, client, flags},
    spnego::{self, NegState, Token},
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub(crate) const WINDOWS_FLAGS: u32 = flags::UNICODE
    | flags::REQUEST_TARGET
    | flags::SIGN
    | flags::SEAL
    | flags::NTLM
    | flags::ALWAYS_SIGN
    | flags::EXTENDED_SESSIONSECURITY
    | flags::VERSION
    | flags::BITS_128
    | flags::KEY_EXCH
    | flags::BITS_56;

pub(crate) struct Server {
    pub(crate) addr: std::net::SocketAddr,
    pub(crate) store: Store,
    pub(crate) _dir: tempfile::TempDir,
}

pub(crate) async fn server() -> Server {
    server_with("").await
}

async fn server_with(extra: &str) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"texch.contoso.com\"\ndomains = [\"contoso.com\"]\ndata_dir = {:?}\n{extra}",
        dir.path()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new().fallback(dispatch).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(tls::serve_http(listener, None, app, None));
    Server { addr, store, _dir: dir }
}

impl Server {
    pub(crate) async fn user(&self, address: &str, password: &str) -> i64 {
        let a = self.store.create_account(address, address, None).await.unwrap();
        ex_auth::set_password(&self.store, a.id, password).await.unwrap();
        a.id
    }

    pub(crate) async fn connect(&self) -> Conn {
        Conn { s: BufReader::new(tokio::net::TcpStream::connect(self.addr).await.unwrap()) }
    }
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    pub(crate) fn all(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect()
    }
    pub(crate) fn first(&self, name: &str) -> Option<&str> {
        self.all(name).into_iter().next()
    }
}

pub(crate) struct Conn {
    s: BufReader<tokio::net::TcpStream>,
}

impl Conn {
    /// Sends one request on this connection and reads the whole answer.
    pub(crate) async fn send(&mut self, method: &str, path: &str, auth: Option<&str>, body: &[u8]) -> Reply {
        let extra: Vec<(&str, &str)> = auth.map(|a| ("Authorization", a)).into_iter().collect();
        self.send_with(method, path, &extra, body).await
    }

    /// [`Conn::send`] with arbitrary extra request headers (a `Host` among them replaces the default).
    pub(crate) async fn send_with(&mut self, method: &str, path: &str, extra: &[(&str, &str)], body: &[u8]) -> Reply {
        let host = extra.iter().find(|(n, _)| n.eq_ignore_ascii_case("host")).map_or("texch.contoso.com", |(_, v)| v);
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n", body.len());
        for (n, v) in extra.iter().filter(|(n, _)| !n.eq_ignore_ascii_case("host")) {
            req += &format!("{n}: {v}\r\n");
        }
        req += "\r\n";
        self.s.write_all(req.as_bytes()).await.unwrap();
        self.s.write_all(body).await.unwrap();
        let mut line = String::new();
        self.s.read_line(&mut line).await.unwrap();
        let status: u16 = line.split(' ').nth(1).unwrap_or_else(|| panic!("no status line (connection closed?): {line:?}")).parse().unwrap();
        let mut headers = vec![];
        loop {
            line.clear();
            self.s.read_line(&mut line).await.unwrap();
            let l = line.trim_end();
            if l.is_empty() {
                break;
            }
            let (n, v) = l.split_once(':').unwrap();
            headers.push((n.to_owned(), v.trim().to_owned()));
        }
        let mut r = Reply { status, headers, body: vec![] };
        if r.first("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked")) {
            loop {
                line.clear();
                self.s.read_line(&mut line).await.unwrap();
                let n = usize::from_str_radix(line.trim().split(';').next().unwrap(), 16).unwrap();
                let mut chunk = vec![0; n + 2];
                self.s.read_exact(&mut chunk).await.unwrap();
                r.body.extend_from_slice(&chunk[..n]);
                if n == 0 {
                    break;
                }
            }
        } else if let Some(n) = r.first("content-length") {
            let mut b = vec![0; n.parse().unwrap()];
            self.s.read_exact(&mut b).await.unwrap();
            r.body = b;
        }
        r
    }
}

pub(crate) fn token_of(r: &Reply, scheme: &str) -> Vec<u8> {
    let v = r.first("www-authenticate").unwrap_or_else(|| panic!("no challenge: {:?}", r.headers));
    let (s, t) = v.split_once(' ').unwrap_or_else(|| panic!("no token in {v:?}"));
    assert!(s.eq_ignore_ascii_case(scheme), "{v}");
    B64.decode(t).unwrap()
}

pub(crate) fn opts<'a>(user: &'a str, domain: &'a str, password: &'a str, type1: &'a [u8]) -> client::Options<'a> {
    client::Options {
        user,
        domain,
        password,
        workstation: "PC1",
        client_challenge: [7; 8],
        mic: true,
        version: true,
        zero_lm: true,
        key_exch: true,
        type1,
    }
}

pub(crate) const EWS: &str = "/EWS/Exchange.asmx";
pub(crate) const MAPI: &str = "/mapi/emsmdb/";

/// Runs NTLM Type 1 -> Type 2 -> Type 3 on `c`; returns the answers to the Type 1 and the Type 3.
pub(crate) async fn ntlm_handshake(c: &mut Conn, path: &str, method: &str, user: &str, domain: &str, password: &str) -> (Reply, Reply) {
    let t1 = client::negotiate(WINDOWS_FLAGS);
    // A POST carries a small body on the Type 1 request (the 401 must not stop the connection from being
    // reused); real clients send an empty body on the negotiation legs.
    let body: &[u8] = if method == "POST" { b"unread body" } else { b"" };
    let r1 = c.send(method, path, Some(&format!("NTLM {}", B64.encode(&t1))), body).await;
    if r1.status != 401 || !r1.first("www-authenticate").is_some_and(|v| v.starts_with("NTLM ")) {
        return (r1, Reply { status: 0, headers: vec![], body: vec![] });
    }
    let type2 = token_of(&r1, "NTLM");
    let (t3, _) = client::authenticate(&type2, &opts(user, domain, password, &t1));
    let r3 = c.send(method, path, Some(&format!("NTLM {}", B64.encode(&t3))), b"").await;
    (r1, r3)
}

#[tokio::test]
async fn ntlm_on_ews_authenticates_the_connection() {
    let srv = server().await;
    let id = srv.user("bob@contoso.com", "Secret1!").await;
    let mut c = srv.connect().await;

    // No credentials: IIS's challenge list, in its order.
    let r = c.send("GET", EWS, None, b"").await;
    assert_eq!(r.status, 401);
    let offers = r.all("www-authenticate");
    assert_eq!(offers[..2], ["Negotiate", "NTLM"]);
    assert!(offers[2].starts_with("Basic realm="));

    let (r1, r3) = ntlm_handshake(&mut c, EWS, "GET", "bob", "CONTOSO", "Secret1!").await;
    // The Type 2 leg: the token header first, then the schemes still offered.
    assert_eq!(r1.status, 401);
    assert_eq!(r1.all("www-authenticate").len(), 3);
    assert_eq!(r1.all("www-authenticate")[1], "Negotiate");
    assert!(r1.all("www-authenticate")[2].starts_with("Basic"));
    assert_eq!(r3.status, 200, "{:?}", r3.headers);
    assert_eq!(r3.first("persistent-auth"), Some("true"));

    // IIS keeps the connection authenticated: the next request carries no Authorization and still works,
    // without another Persistent-Auth.
    let r = c.send("GET", EWS, None, b"").await;
    assert_eq!(r.status, 200, "{:?}", r.headers);
    assert!(r.first("persistent-auth").is_none());

    // Another connection is not authenticated by it.
    let mut other = srv.connect().await;
    assert_eq!(other.send("GET", EWS, None, b"").await.status, 401);
    let _ = id;
}

#[tokio::test]
async fn ntlm_on_mapi_http_reuses_the_authenticated_connection() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let mut c = srv.connect().await;
    // Outlook's first MAPI/HTTP request is a POST: the handshake runs on POSTs with bodies.
    let (r1, r3) = ntlm_handshake(&mut c, MAPI, "POST", "bob@contoso.com", "", "Secret1!").await;
    assert_eq!(r1.status, 401);
    assert_ne!(r3.status, 401, "UPN login: {:?}", r3.headers);
    assert_eq!(r3.first("persistent-auth"), Some("true"));
    // The same connection, no Authorization: a GET of the status page needs authentication and gets it.
    assert_eq!(c.send("GET", MAPI, None, b"").await.status, 200);
    assert_eq!(c.send("GET", MAPI, None, b"").await.status, 200);
    let mut other = srv.connect().await;
    assert_eq!(other.send("GET", MAPI, None, b"").await.status, 401);
}

/// A proxy that shares one connection to us between its clients: the sign-in is the client's, not the connection's.
#[tokio::test]
async fn a_signed_in_connection_does_not_serve_another_client() {
    let srv = server_with("[proxy]\ntrusted = [\"127.0.0.1\"]\n").await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let (bob, eve) = ([("X-Forwarded-For", "192.0.2.1")], [("X-Forwarded-For", "192.0.2.2")]);
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let hello = format!("NTLM {}", B64.encode(&t1));
    let mut c = srv.connect().await;
    let answer = |r: &Reply| format!("NTLM {}", B64.encode(client::authenticate(&token_of(r, "NTLM"), &opts("bob@contoso.com", "", "Secret1!", &t1)).0));
    let r = c.send_with("GET", MAPI, &[bob[0], ("Authorization", &hello)], b"").await;
    let t3 = answer(&r);
    assert_eq!(c.send_with("GET", MAPI, &[bob[0], ("Authorization", &t3)], b"").await.status, 200);
    assert_eq!(c.send_with("GET", MAPI, &bob, b"").await.status, 200);
    // Another client over the same connection is nobody, and afterwards so is the first one until he signs in again.
    assert_eq!(c.send_with("GET", MAPI, &eve, b"").await.status, 401);
    assert_eq!(c.send_with("GET", MAPI, &bob, b"").await.status, 401);
    // A handshake that one client began is not finished by another.
    let r = c.send_with("GET", MAPI, &[bob[0], ("Authorization", &hello)], b"").await;
    let t3 = answer(&r);
    assert_eq!(c.send_with("GET", MAPI, &[eve[0], ("Authorization", &t3)], b"").await.status, 401);
}

/// A check that fails is a 500, not a pass.
#[tokio::test]
async fn an_unreadable_authentication_policy_refuses_password_sign_ins() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let basic = format!("Basic {}", B64.encode("bob@contoso.com:Secret1!"));
    let mut c = srv.connect().await;
    assert_eq!(c.send("GET", MAPI, Some(&basic), b"").await.status, 200);
    srv.store.set_dir_meta("oauth.auth_policies", Some("{not json")).await.unwrap();
    assert_eq!(c.send("GET", MAPI, Some(&basic), b"").await.status, 500);
    assert_eq!(c.send("GET", MAPI, Some("Basic Ym9iOng="), b"").await.status, 401, "a wrong password is still just that");
    srv.store.set_dir_meta("oauth.auth_policies", None).await.unwrap();
    assert_eq!(c.send("GET", MAPI, Some(&basic), b"").await.status, 200);
}

#[tokio::test]
async fn username_forms_resolve_to_the_account() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    for (user, domain) in [("bob", ""), ("bob", "CONTOSO"), ("bob", "contoso.com"), ("BOB", "Contoso"), ("bob@contoso.com", "")] {
        let mut c = srv.connect().await;
        let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", user, domain, "Secret1!").await;
        assert_eq!(r3.status, 200, "{domain}\\{user}");
    }
    // A domain that is not ours, and a user that does not exist.
    for (user, domain) in [("bob", "OTHERDOM"), ("nobody", "CONTOSO")] {
        let mut c = srv.connect().await;
        let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", user, domain, "Secret1!").await;
        assert_eq!(r3.status, 401, "{domain}\\{user}");
    }
}

#[tokio::test]
async fn wrong_password_is_a_fresh_challenge_and_the_connection_stays_usable() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let mut c = srv.connect().await;
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "bob", "CONTOSO", "wrong").await;
    assert_eq!(r3.status, 401);
    assert_eq!(r3.all("www-authenticate")[..2], ["Negotiate", "NTLM"], "the plain list starts a new handshake");
    assert!(r3.first("persistent-auth").is_none());
    assert_eq!(c.send("GET", EWS, None, b"").await.status, 401, "still anonymous");
    // Same connection, right password.
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "bob", "CONTOSO", "Secret1!").await;
    assert_eq!(r3.status, 200);
}

#[tokio::test]
async fn a_new_handshake_drops_the_old_identity_and_a_type3_needs_its_own_type2() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let mut c = srv.connect().await;
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "bob", "CONTOSO", "Secret1!").await;
    assert_eq!(r3.status, 200);
    // A new Type 1 starts over: until its Type 3 arrives the connection is not authenticated.
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let r1 = c.send("GET", EWS, Some(&format!("NTLM {}", B64.encode(&t1))), b"").await;
    assert_eq!(r1.status, 401);
    assert_eq!(c.send("GET", EWS, None, b"").await.status, 401);
    // A Type 3 computed for an earlier Type 2 does not verify against a new challenge (single use, per connection).
    let type2_old = token_of(&r1, "NTLM");
    let r1b = c.send("GET", EWS, Some(&format!("NTLM {}", B64.encode(&t1))), b"").await;
    assert_eq!(r1b.status, 401);
    let (t3, _) = client::authenticate(&type2_old, &opts("bob", "CONTOSO", "Secret1!", &t1));
    assert_eq!(c.send("GET", EWS, Some(&format!("NTLM {}", B64.encode(&t3))), b"").await.status, 401);
    // And a Type 3 with no Type 1 at all.
    let mut fresh = srv.connect().await;
    assert_eq!(fresh.send("GET", EWS, Some(&format!("NTLM {}", B64.encode(&t3))), b"").await.status, 401);
}

#[tokio::test]
async fn negotiate_wraps_ntlm_in_spnego() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let mut c = srv.connect().await;
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let kerberos: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x12, 0x01, 0x02, 0x02];
    let init = spnego::init(&[kerberos, spnego::OID_NTLMSSP], Some(&t1));
    let r1 = c.send("GET", EWS, Some(&format!("Negotiate {}", B64.encode(&init))), b"").await;
    assert_eq!(r1.status, 401);
    let raw = token_of(&r1, "Negotiate");
    let Some(Token::Resp { response_token: Some(type2), .. }) = spnego::parse(&raw) else { panic!("NegTokenResp with a Type 2") };
    assert_eq!(&type2[..8], ntlm::SIGNATURE);
    assert_eq!(r1.all("www-authenticate")[1], "NTLM", "the other scheme stays on offer");

    let (t3, _) = client::authenticate(&type2, &opts("bob", "CONTOSO", "Secret1!", &t1));
    let resp = spnego::resp(NegState::AcceptIncomplete, None, Some(&t3), None);
    let r3 = c.send("GET", EWS, Some(&format!("Negotiate {}", B64.encode(&resp))), b"").await;
    assert_eq!(r3.status, 200, "{:?}", r3.headers);
    assert_eq!(r3.first("persistent-auth"), Some("true"));
    // The final token: accept-completed.
    let fin = r3.first("www-authenticate").expect("final Negotiate token");
    let fin = B64.decode(fin.strip_prefix("Negotiate ").unwrap()).unwrap();
    assert!(matches!(spnego::parse(&fin), Some(Token::Resp { response_token: None, .. })));
    assert_eq!(fin[..2], [0xA1, fin.len() as u8 - 2]);
    assert_eq!(c.send("GET", EWS, None, b"").await.status, 200);
}

#[tokio::test]
async fn negotiate_with_raw_ntlmssp_and_kerberos_only() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    // Raw NTLMSSP under the Negotiate scheme gets raw NTLMSSP back.
    let mut c = srv.connect().await;
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let r1 = c.send("GET", EWS, Some(&format!("Negotiate {}", B64.encode(&t1))), b"").await;
    let type2 = token_of(&r1, "Negotiate");
    assert_eq!(&type2[..8], ntlm::SIGNATURE);
    let (t3, _) = client::authenticate(&type2, &opts("bob", "CONTOSO", "Secret1!", &t1));
    let r3 = c.send("GET", EWS, Some(&format!("Negotiate {}", B64.encode(&t3))), b"").await;
    assert_eq!(r3.status, 200);
    assert!(r3.first("www-authenticate").is_none(), "no SPNEGO framing, no final token");

    // A ticket we cannot decrypt (no keytab): the plain challenge, so the client falls back to NTLM.
    let kerberos: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x12, 0x01, 0x02, 0x02];
    let init = spnego::init(&[kerberos], Some(b"\x60\x03ticket"));
    let mut k = srv.connect().await;
    let r = k.send("GET", EWS, Some(&format!("Negotiate {}", B64.encode(&init))), b"").await;
    assert_eq!(r.status, 401);
    assert_eq!(r.all("www-authenticate")[..2], ["Negotiate", "NTLM"]);
    // Garbage tokens are refused the same way, never a crash.
    for junk in ["Negotiate !!!!", "Negotiate AAAA", "NTLM", "NTLM TlRMTVNTUAAB", "Negotiate oIIB"] {
        let r = k.send("GET", EWS, Some(junk), b"").await;
        assert_eq!(r.status, 401, "{junk}");
    }
}

#[tokio::test]
async fn ntlm_needs_a_local_password_and_its_nt_hash() {
    let srv = server().await;
    // Password set before NTLM existed: Argon2 only.
    let a = srv.store.create_account("old@contoso.com", "Old", Some(&ex_auth::hash_password("Secret1!"))).await.unwrap();
    assert!(srv.store.nt_hash(a.id).await.unwrap().is_none());
    let mut c = srv.connect().await;
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "old", "CONTOSO", "Secret1!").await;
    assert_eq!(r3.status, 401, "no NT hash yet");
    // One Basic login backfills it.
    let basic = format!("Basic {}", B64.encode("old@contoso.com:Secret1!"));
    assert_eq!(c.send("GET", EWS, Some(&basic), b"").await.status, 200);
    assert!(srv.store.nt_hash(a.id).await.unwrap().is_some());
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "old", "CONTOSO", "Secret1!").await;
    assert_eq!(r3.status, 200);

    // Changing the password through a path that only knows the Argon2 hash drops the old NT hash.
    srv.store.set_password_hash(a.id, &ex_auth::hash_password("Changed2!")).await.unwrap();
    assert!(srv.store.nt_hash(a.id).await.unwrap().is_none());
    let mut c = srv.connect().await;
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "old", "CONTOSO", "Secret1!").await;
    assert_eq!(r3.status, 401);

    // A mailbox that authenticates in Active Directory fails NTLM cleanly, with the hash or without; Basic is unaffected.
    let ad = srv.user("ad@contoso.com", "Secret1!").await;
    ex_auth::set_auth_setting(&srv.store, ad, &ex_auth::AuthSetting { source: ex_core::config::AuthSource::Ldap, ldap_login: None }).await.unwrap();
    let mut c = srv.connect().await;
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "ad", "CONTOSO", "Secret1!").await;
    assert_eq!(r3.status, 401);
    assert_eq!(r3.all("www-authenticate")[..2], ["Negotiate", "NTLM"]);

    // Shared mailboxes never log in.
    let sh = srv.store.create_account_kind("shared@contoso.com", "Shared", ex_store::AccountKind::Shared, None).await.unwrap();
    srv.store.set_nt_hash(sh.id, &ex_auth::nt_hash("x")).await.unwrap();
    let (_, r3) = ntlm_handshake(&mut c, EWS, "GET", "shared", "CONTOSO", "x").await;
    assert_eq!(r3.status, 401);
}

#[tokio::test]
async fn activesync_offers_basic_only_and_basic_still_works_everywhere() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let mut c = srv.connect().await;
    let r = c.send("OPTIONS", "/Microsoft-Server-ActiveSync", None, b"").await;
    assert_eq!(r.status, 401);
    assert_eq!(r.all("www-authenticate").len(), 1);
    assert!(r.all("www-authenticate")[0].starts_with("Basic realm="));
    // An NTLM attempt there is not honoured (the lab's ActiveSync answers with its one scheme).
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let r = c.send("OPTIONS", "/Microsoft-Server-ActiveSync", Some(&format!("NTLM {}", B64.encode(&t1))), b"").await;
    assert_eq!(r.status, 401);
    assert!(r.all("www-authenticate")[0].starts_with("Basic realm="));
    let basic = format!("Basic {}", B64.encode("bob@contoso.com:Secret1!"));
    for path in [EWS, MAPI] {
        assert_eq!(c.send("GET", path, Some(&basic), b"").await.status, 200, "{path}");
    }
    assert_eq!(c.send("OPTIONS", "/Microsoft-Server-ActiveSync", Some(&basic), b"").await.status, 200);
}
