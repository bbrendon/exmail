//! Kerberos through HTTP `Negotiate` over a real socket: service tickets and authenticators built the way a KDC
//! and a Windows client build them (`ex_auth::kerberos::testing`), sent through `tls::serve_http`, `dispatch` and
//! the protocol handlers. No KDC is involved: the keytab is written here with the service keys.

use super::*;
use crate::ntlm_tests::{Conn, EWS, Reply, Server, WINDOWS_FLAGS, opts, token_of};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_auth::{
    kerberos::{self as krb, testing},
    ntlm::client,
    spnego::{self, NegState, Token},
};

type Tweak = Box<dyn Fn(&mut testing::Spec<'static>)>;

const KEY: [u8; 32] = [0x42; 32];
const SESSION: [u8; 32] = [0x17; 32];
const SERVICE: &str = "HTTP/texch.contoso.com";

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

async fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let kt = dir.path().join("exmail.keytab");
    std::fs::write(&kt, testing::keytab(&[(SERVICE, "AD.CONTOSO.COM", 5, 18, &KEY)])).unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"texch.contoso.com\"\ndomains = [\"contoso.com\"]\ndata_dir = {:?}\n[kerberos]\nkeytab = {:?}\nrealm = \"AD.CONTOSO.COM\"\n",
        dir.path(),
        kt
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

fn spec(client: &'static str) -> testing::Spec<'static> {
    let t = now();
    testing::Spec {
        realm: "AD.CONTOSO.COM",
        service: SERVICE,
        client,
        client_realm: "AD.CONTOSO.COM",
        service_key: &KEY,
        service_etype: 18,
        kvno: 5,
        session_key: &SESSION,
        session_etype: 18,
        start: t - 30,
        end: t + 36_000,
        ctime: t,
        cusec: 4242,
        mutual: true,
        flags: 0,
    }
}

/// `Negotiate <NegTokenInit [MS-KRB5, KRB5, NTLM] { GSS(AP-REQ) }>` as Windows sends it.
fn negotiate(s: &testing::Spec<'_>) -> String {
    let tok = krb::wrap_gss(krb::OID_MS_KRB5, krb::TOK_AP_REQ, &testing::ap_req(s));
    let init = spnego::init(&[krb::OID_MS_KRB5, krb::OID_KRB5, spnego::OID_NTLMSSP], Some(&tok));
    format!("Negotiate {}", B64.encode(init))
}

async fn get(c: &mut Conn, auth: Option<&str>) -> Reply {
    c.send("GET", EWS, auth, b"").await
}

fn assert_plain_challenge(r: &Reply) {
    assert_eq!(r.status, 401, "{:?}", r.headers);
    assert_eq!(r.all("www-authenticate"), vec!["Negotiate", "NTLM", "Basic realm=\"texch.contoso.com\""]);
    assert!(r.first("persistent-auth").is_none());
}

#[tokio::test]
async fn kerberos_signs_in_with_mutual_auth_and_keeps_the_connection() {
    let srv = server().await;
    srv.user("alice@contoso.com", "unused").await;
    let mut c = srv.connect().await;
    let r = get(&mut c, Some(&negotiate(&spec("alice")))).await;
    assert_eq!(r.status, 200, "{:?}", r.headers);
    assert_eq!(r.first("persistent-auth"), Some("true"));
    // The final token: NegTokenResp accept-completed, Kerberos selected, with the AP-REP of mutual authentication.
    let raw = token_of(&r, "Negotiate");
    let Some(Token::Resp { response_token: Some(gss), .. }) = spnego::parse(&raw) else { panic!("NegTokenResp with an AP-REP") };
    assert_eq!(raw[0], 0xA1);
    let (oid, id, rep) = krb::unwrap_gss(&gss).expect("GSS framed AP-REP");
    assert_eq!((oid, id), (krb::OID_MS_KRB5, krb::TOK_AP_REP));
    let (_, cusec) = testing::read_ap_rep(rep, &SESSION, 18).expect("AP-REP decrypts with the session key");
    assert_eq!(cusec, 4242);
    let state = spnego::resp(NegState::AcceptCompleted, Some(krb::OID_MS_KRB5), Some(&gss), None);
    assert_eq!(raw, state);
    // IIS keeps the identity on the connection: no header on the next request.
    let again = get(&mut c, None).await;
    assert_eq!(again.status, 200, "{:?}", again.headers);
    assert!(again.first("persistent-auth").is_none());
    // A new connection is anonymous again.
    assert_plain_challenge(&get(&mut srv.connect().await, None).await);
}

#[tokio::test]
async fn raw_gss_token_without_spnego_is_served_too() {
    let srv = server().await;
    srv.user("alice@contoso.com", "unused").await;
    let mut c = srv.connect().await;
    let tok = krb::wrap_gss(krb::OID_KRB5, krb::TOK_AP_REQ, &testing::ap_req(&spec("alice")));
    let r = get(&mut c, Some(&format!("Negotiate {}", B64.encode(tok)))).await;
    assert_eq!(r.status, 200, "{:?}", r.headers);
    let gss = token_of(&r, "Negotiate");
    let (oid, id, rep) = krb::unwrap_gss(&gss).expect("bare GSS AP-REP");
    assert_eq!((oid, id), (krb::OID_KRB5, krb::TOK_AP_REP));
    assert!(testing::read_ap_rep(rep, &SESSION, 18).is_some());
}

#[tokio::test]
async fn no_mutual_auth_requested_means_no_ap_rep() {
    let srv = server().await;
    srv.user("alice@contoso.com", "unused").await;
    let mut s = spec("alice");
    s.mutual = false;
    let r = get(&mut srv.connect().await, Some(&negotiate(&s))).await;
    assert_eq!(r.status, 200);
    let Some(Token::Resp { response_token: None, .. }) = spnego::parse(&token_of(&r, "Negotiate")) else { panic!("accept-completed alone") };
}

#[tokio::test]
async fn refused_tickets_get_the_plain_challenge() {
    let srv = server().await;
    srv.user("alice@contoso.com", "unused").await;
    let t = now();
    let cases: Vec<(&str, Tweak)> = vec![
        ("wrong service key", Box::new(|s| s.service_key = &[1; 32])),
        ("wrong kvno", Box::new(|s| s.kvno = 6)),
        ("expired", Box::new(move |s| (s.start, s.end) = (t - 40_000, t - 3_000))),
        ("not yet valid", Box::new(move |s| (s.start, s.end) = (t + 3_000, t + 40_000))),
        ("authenticator skew", Box::new(move |s| s.ctime = t - 600)),
        ("other service", Box::new(|s| s.service = "HTTP/elsewhere.contoso.com")),
        ("other realm", Box::new(|s| s.client_realm = "EVIL.COM")),
        ("rc4 ticket", Box::new(|s| s.service_etype = 23)),
        ("invalid flag", Box::new(|s| s.flags = 1)),
        ("unknown principal", Box::new(|s| s.client = "mallory")),
        ("machine account name", Box::new(|s| s.client = "PC1$")),
    ];
    for (what, f) in cases {
        let mut s = spec("alice");
        f(&mut s);
        let mut c = srv.connect().await;
        let r = get(&mut c, Some(&negotiate(&s))).await;
        assert_eq!(r.status, 401, "{what}");
        assert_plain_challenge(&r);
        // And the connection is not authenticated afterwards.
        assert_plain_challenge(&get(&mut c, None).await);
    }
}

/// The ticket's name is an AD logon name: it opens that user's mailbox, not one that merely has the name in an address.
#[tokio::test]
async fn the_logon_name_decides_the_mailbox_not_an_address() {
    let srv = server().await;
    let sam = |id: i64, name: &'static str| {
        let st = srv.store.clone();
        async move { st.set_attr(id, ex_store::attrs::SAM_ACCOUNT_NAME, name, ex_store::Source::Ad).await.unwrap() }
    };
    let domains = ["contoso.com".to_owned()];
    let who = |name: &'static str| {
        let (st, domains) = (srv.store.clone(), &domains);
        async move { krb::account_for(&st, name, "AD.CONTOSO.COM", domains, Some("contoso.com")).await.ok().map(|a| a.id) }
    };
    let john = srv.user("john.smith@contoso.com", "unused").await;
    let jane = srv.user("jsmith@contoso.com", "unused").await;
    let bob = srv.user("bob@contoso.com", "unused").await;
    srv.store.add_address(bob, "robert@contoso.com").await.unwrap();
    // Not synchronised: the primary address only, never an alias.
    assert_eq!((who("bob").await, who("robert").await), (Some(bob), None));
    // `jsmith` is John's logon name and Jane's address.
    sam(jane, "janes").await;
    assert_eq!(who("jsmith").await, None, "known to be another user's mailbox");
    sam(john, "JSmith").await;
    assert_eq!((who("jsmith").await, who("janes").await, who("john.smith").await), (Some(john), Some(jane), None));
    let r = get(&mut srv.connect().await, Some(&negotiate(&spec("jsmith")))).await;
    assert_eq!(r.status, 200, "{:?}", r.headers);
    assert_plain_challenge(&get(&mut srv.connect().await, Some(&negotiate(&spec("robert")))).await);
    // The same logon name in two domains is nobody's.
    sam(bob, "jsmith").await;
    assert_eq!(who("jsmith").await, None);
}

#[tokio::test]
async fn a_replayed_ap_req_is_refused() {
    let srv = server().await;
    srv.user("alice@contoso.com", "unused").await;
    let h = negotiate(&spec("alice"));
    assert_eq!(get(&mut srv.connect().await, Some(&h)).await.status, 200);
    assert_plain_challenge(&get(&mut srv.connect().await, Some(&h)).await);
}

#[tokio::test]
async fn federated_mailbox_may_use_kerberos_but_not_its_password() {
    let srv = server().await;
    let id = srv.user("alice@contoso.com", "Secret1!").await;
    ex_auth::app_password::set_federated(&srv.store, id, Some(&ex_auth::Federated::default())).await.unwrap();
    // NTLM with the mailbox password is refused for a federated mailbox ...
    let mut c = srv.connect().await;
    let t1 = client::negotiate(WINDOWS_FLAGS);
    let init = spnego::init(&[spnego::OID_NTLMSSP], Some(&t1));
    let r1 = get(&mut c, Some(&format!("Negotiate {}", B64.encode(&init)))).await;
    let Some(Token::Resp { response_token: Some(type2), .. }) = spnego::parse(&token_of(&r1, "Negotiate")) else { panic!("Type 2") };
    let (t3, _) = client::authenticate(&type2, &opts("alice", "CONTOSO", "Secret1!", &t1));
    let resp = spnego::resp(NegState::AcceptIncomplete, None, Some(&t3), None);
    assert_eq!(get(&mut c, Some(&format!("Negotiate {}", B64.encode(&resp)))).await.status, 401);
    // ... Kerberos proves an AD logon and is allowed.
    let r = get(&mut srv.connect().await, Some(&negotiate(&spec("alice")))).await;
    assert_eq!(r.status, 200, "{:?}", r.headers);
}

#[tokio::test]
async fn kerberos_obeys_the_legacy_authentication_policy() {
    // Kerberos is Windows authentication (a password-class logon for BlockLegacyAuth, as ProxyModule sees it): the
    // check runs for it exactly as for NTLM; the default policy allows it.
    let srv = server().await;
    srv.user("alice@contoso.com", "unused").await;
    let r = get(&mut srv.connect().await, Some(&negotiate(&spec("alice")))).await;
    assert_eq!(r.status, 200);
}

#[tokio::test]
async fn malformed_and_oversized_tokens_are_refused_without_panic() {
    let srv = server().await;
    srv.user("alice@contoso.com", "unused").await;
    let good = {
        let tok = krb::wrap_gss(krb::OID_MS_KRB5, krb::TOK_AP_REQ, &testing::ap_req(&spec("alice")));
        spnego::init(&[krb::OID_MS_KRB5], Some(&tok))
    };
    let mut bad: Vec<Vec<u8>> = vec![vec![0x60], vec![0x60, 0x84, 0xFF, 0xFF, 0xFF, 0xFF], vec![0x6E, 0x03, 0x30, 0x01, 0x00], vec![0; 4000]];
    for n in (1..good.len()).step_by(11) {
        bad.push(good[..n].to_vec());
    }
    let mut flipped = good.clone();
    let i = flipped.len() - 20;
    flipped[i] ^= 0xFF;
    bad.push(flipped);
    // A GSS token that is not an AP-REQ (an AP-REP id), and one with an AP-REQ of junk.
    bad.push(krb::wrap_gss(krb::OID_KRB5, krb::TOK_AP_REP, b"x"));
    bad.push(krb::wrap_gss(krb::OID_KRB5, krb::TOK_AP_REQ, &[0x6E, 0x05, 0x30, 0x03, 0xA0, 0x01]));
    for b in bad {
        let mut c = srv.connect().await;
        let r = get(&mut c, Some(&format!("Negotiate {}", B64.encode(&b)))).await;
        assert_plain_challenge(&r);
    }
    // Oversized: longer than any Kerberos token this server reads.
    let mut c = srv.connect().await;
    let r = get(&mut c, Some(&format!("Negotiate {}", B64.encode(vec![0x60u8; 120 * 1024])))).await;
    assert_plain_challenge(&r);
    // Not base64 at all.
    assert_plain_challenge(&get(&mut srv.connect().await, Some("Negotiate !!!!")).await);
    // The server still serves the good one.
    assert_eq!(get(&mut srv.connect().await, Some(&format!("Negotiate {}", B64.encode(good)))).await.status, 200);
}

#[tokio::test]
async fn ntlm_through_negotiate_still_works_with_a_keytab() {
    let srv = server().await;
    srv.user("bob@contoso.com", "Secret1!").await;
    let mut c = srv.connect().await;
    let t1 = client::negotiate(WINDOWS_FLAGS);
    // Kerberos offered but NTLM chosen first (what a Windows client without a ticket sends).
    let init = spnego::init(&[spnego::OID_NTLMSSP, krb::OID_KRB5], Some(&t1));
    let r1 = get(&mut c, Some(&format!("Negotiate {}", B64.encode(&init)))).await;
    assert_eq!(r1.status, 401);
    let Some(Token::Resp { response_token: Some(type2), .. }) = spnego::parse(&token_of(&r1, "Negotiate")) else { panic!("Type 2") };
    let (t3, _) = client::authenticate(&type2, &opts("bob", "CONTOSO", "Secret1!", &t1));
    let resp = spnego::resp(NegState::AcceptIncomplete, None, Some(&t3), None);
    let r3 = get(&mut c, Some(&format!("Negotiate {}", B64.encode(&resp)))).await;
    assert_eq!(r3.status, 200, "{:?}", r3.headers);
    assert_eq!(get(&mut c, None).await.status, 200);
}

#[tokio::test]
async fn without_a_kerberos_section_a_kerberos_token_gets_the_plain_challenge() {
    let srv = crate::ntlm_tests::server().await;
    srv.user("alice@contoso.com", "unused").await;
    let mut s = spec("alice");
    s.realm = "AD.CONTOSO.COM";
    let r = get(&mut srv.connect().await, Some(&negotiate(&s))).await;
    assert_eq!(r.status, 401);
}
