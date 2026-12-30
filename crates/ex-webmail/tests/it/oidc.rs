//! `/mail/` sign-in through the `[oidc]` provider against a fake provider on 127.0.0.1 (discovery, JWKS and token
//! endpoints; ID tokens signed with a generated ES256 key).

use crate::common;
use axum::{
    Router,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::Response,
    routing::{get, post},
};
use aws_lc_rs::{rand, signature};
use base64::Engine as _;
use common::*;
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use serde_json::{Value, json};
use signature::KeyPair as _;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const CLIENT_ID: &str = "exmail-mail";

fn b64u(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

struct Knobs {
    key: signature::EcdsaKeyPair,
    claims: Value,
    nonce: Option<String>,
    aud: Option<String>,
    exp_offset: i64,
    base: String,
}

struct Idp {
    base: String,
    k: Arc<Mutex<Knobs>>,
    /// (code, nonce, code_challenge)
    codes: Arc<Mutex<Vec<(String, String, String)>>>,
}

type Shared = (Arc<Mutex<Knobs>>, Arc<Mutex<Vec<(String, String, String)>>>);

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

impl Idp {
    async fn start() -> Idp {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rand::SystemRandom::new()).unwrap();
        let key = signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap();
        let k = Arc::new(Mutex::new(Knobs {
            key,
            claims: json!({"email": "alice@example.com", "sub": "u1", "preferred_username": "alice"}),
            nonce: None,
            aud: None,
            exp_offset: 3600,
            base: base.clone(),
        }));
        let codes: Arc<Mutex<Vec<(String, String, String)>>> = Default::default();
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .with_state((k.clone(), codes.clone()));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Idp { base, k, codes }
    }

    /// The browser's step at the provider: returns `(code, state)` for an authorization request.
    fn authorize(&self, location: &str) -> (String, String) {
        assert!(location.starts_with(&format!("{}/authorize?", self.base)), "{location}");
        let q = location.split_once('?').unwrap().1;
        let p: HashMap<String, String> = form_urlencoded::parse(q.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        assert_eq!(p["response_type"], "code");
        assert_eq!(p["client_id"], CLIENT_ID);
        assert_eq!(p["code_challenge_method"], "S256");
        assert_eq!(p["redirect_uri"], "https://mail.example.com/mail/auth/callback");
        let code = format!("code{}", self.codes.lock().unwrap().len());
        self.codes.lock().unwrap().push((code.clone(), p["nonce"].clone(), p["code_challenge"].clone()));
        (code, p["state"].clone())
    }
}

async fn discovery(State((k, _)): State<Shared>) -> axum::Json<Value> {
    let base = k.lock().unwrap().base.clone();
    axum::Json(json!({"issuer": format!("{base}/"), "authorization_endpoint": format!("{base}/authorize"), "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/jwks"), "end_session_endpoint": format!("{base}/end-session/")}))
}

async fn jwks(State((k, _)): State<Shared>) -> axum::Json<Value> {
    let k = k.lock().unwrap();
    let pt = k.key.public_key().as_ref().to_vec();
    axum::Json(json!({"keys": [{"kty": "EC", "crv": "P-256", "use": "sig", "kid": "k1", "x": b64u(&pt[1..33]), "y": b64u(&pt[33..65])}]}))
}

async fn token(State((k, codes)): State<Shared>, body: String) -> (StatusCode, axum::Json<Value>) {
    let f: HashMap<String, String> = form_urlencoded::parse(body.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    let bad = || (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "invalid_grant"})));
    let found = codes.lock().unwrap().iter().find(|c| Some(&c.0) == f.get("code")).cloned();
    let Some((_, nonce, challenge)) = found else { return bad() };
    use sha2::Digest;
    let verifier = f.get("code_verifier").cloned().unwrap_or_default();
    if b64u(&sha2::Sha256::digest(verifier.as_bytes())) != challenge || f.get("client_id").map(String::as_str) != Some(CLIENT_ID) {
        return bad();
    }
    codes.lock().unwrap().retain(|c| Some(&c.0) != f.get("code"));
    let k = k.lock().unwrap();
    let mut claims = k.claims.clone();
    let c = claims.as_object_mut().unwrap();
    c.insert("iss".into(), json!(format!("{}/", k.base)));
    c.insert("aud".into(), json!(k.aud.clone().unwrap_or(CLIENT_ID.into())));
    c.insert("nonce".into(), json!(k.nonce.clone().unwrap_or(nonce)));
    c.insert("iat".into(), json!(now()));
    c.insert("exp".into(), json!(now() + k.exp_offset));
    let head = b64u(json!({"alg": "ES256", "typ": "JWT", "kid": "k1"}).to_string().as_bytes());
    let input = format!("{head}.{}", b64u(claims.to_string().as_bytes()));
    let sig = b64u(k.key.sign(&rand::SystemRandom::new(), input.as_bytes()).unwrap().as_ref());
    (StatusCode::OK, axum::Json(json!({"access_token": "at", "token_type": "Bearer", "id_token": format!("{input}.{sig}")})))
}

/// A web mail server with `[oidc]` pointing at the fake provider.
async fn env_with(idp: &Idp, webmail_extra: &str, with_oidc_section: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let oidc = if with_oidc_section { format!("[oidc]\nissuer = \"{}\"\nclient_id = \"{CLIENT_ID}\"\n", idp.base) } else { String::new() };
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {data:?}\n{oidc}[webmail]\nenabled = true\n{webmail_extra}"
    ))
    .unwrap();
    let store = Store::open(&data).await.unwrap();
    store.create_account("alice@example.com", "Alice Example", Some(&ex_auth::hash_password("alice-pw"))).await.unwrap();
    store.create_account("bob@example.com", "Bob Example", Some(&ex_auth::hash_password("bob-pw"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    async fn h(State(s): State<AppState>, req: Request) -> Response {
        ex_webmail::handle(s, req).await
    }
    Env { dir, app: Router::new().fallback(h).with_state(state.clone()), store, state }
}

async fn on(idp: &Idp) -> Env {
    env_with(idp, "oidc = true\noidc_name = \"Authentik\"\n", true).await
}

fn set_cookies(r: &Resp) -> Vec<String> {
    r.headers.get_all("set-cookie").iter().map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned()).collect()
}

fn urlenc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// The browser: login URL, provider, callback. Returns the callback's answer.
async fn sign_in(e: &Env, idp: &Idp, login: &str) -> Resp {
    let r = send(e, Method::GET, login, &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    let pending = set_cookies(&r).join("; ");
    let (code, state) = idp.authorize(r.headers["location"].to_str().unwrap());
    send(e, Method::GET, &format!("/mail/auth/callback?code={code}&state={}", urlenc(&state)), &[("cookie", &pending)], "").await
}

fn session_cookie(r: &Resp) -> Option<String> {
    set_cookies(r).into_iter().find(|c| c.starts_with("exmail_webmail="))
}

#[tokio::test]
async fn config_offers_the_provider_only_when_switched_on() {
    let idp = Idp::start().await;
    let off = env_with(&idp, "", true).await;
    let r = send(&off, Method::GET, "/mail/api/v1/config", &[], "").await;
    assert!(r.json().get("oidc").is_none());
    let r = send(&off, Method::GET, "/mail/auth/login", &[], "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let e = on(&idp).await;
    let r = send(&e, Method::GET, "/mail/api/v1/config", &[], "").await;
    assert_eq!(r.json()["oidc"], json!({"name": "Authentik", "loginUrl": "/mail/auth/login"}));
    // The password form stays.
    login(&e, "alice@example.com", "alice-pw").await;
    // `oidc = true` without `[oidc]` is a configuration error.
    assert!(Config::from_toml("hostname = \"h\"\n[webmail]\nenabled = true\noidc = true\n").is_err());
}

#[tokio::test]
async fn oidc_only_refuses_every_password_and_keeps_the_provider() {
    let idp = Idp::start().await;
    // Default: the form is offered.
    let r = send(&on(&idp).await, Method::GET, "/mail/api/v1/config", &[], "").await;
    assert_eq!(r.json()["passwordLogin"], json!(true));

    let e = env_with(&idp, "oidc = true\noidc_only = true\n", true).await;
    let r = send(&e, Method::GET, "/mail/api/v1/config", &[], "").await;
    assert_eq!(r.json()["passwordLogin"], json!(false));
    assert_eq!(r.json()["oidc"]["loginUrl"], "/mail/auth/login");
    // The right password, a wrong one, an unknown user and no credentials at all: the same answer, no session.
    let mut answers = Vec::new();
    for body in [
        r#"{"username":"alice@example.com","password":"alice-pw"}"#,
        r#"{"username":"alice@example.com","password":"wrong"}"#,
        r#"{"username":"nobody@example.com","password":"x"}"#,
        "",
    ] {
        let r = send(&e, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], body).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(r.json()["error"]["code"], "PasswordLoginDisabled");
        assert!(set_cookies(&r).is_empty(), "{body}");
        answers.push(r.text());
    }
    assert!(answers.windows(2).all(|w| w[0] == w[1]));
    // The provider still signs in.
    let r = sign_in(&e, &idp, "/mail/auth/login").await;
    let cookie = session_cookie(&r).expect("session through the provider");
    let s = send(&e, Method::GET, "/mail/api/v1/session", &[("cookie", &cookie)], "").await;
    assert_eq!(s.json()["user"]["mail"], "alice@example.com");
    // Without the provider nobody could sign in: a configuration error.
    assert!(Config::from_toml("hostname = \"h\"\n[webmail]\nenabled = true\noidc_only = true\n").is_err());
}

#[tokio::test]
async fn round_trip_starts_a_normal_session_and_sign_out_ends_the_provider_session() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    let r = sign_in(&e, &idp, "/mail/auth/login?dest=%2Fmail%2F%3Ffolder%3Dinbox").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("url=/mail/?folder=inbox"), "{}", r.text());
    let cookie = session_cookie(&r).expect("session cookie");
    let sc = r.headers.get_all("set-cookie").iter().map(|v| v.to_str().unwrap().to_owned()).find(|c| c.starts_with("exmail_webmail=")).unwrap();
    assert!(sc.contains("HttpOnly") && sc.contains("Secure") && sc.contains("Path=/mail/"), "{sc}");
    let s = send(&e, Method::GET, "/mail/api/v1/session", &[("cookie", &cookie)], "").await;
    assert_eq!(s.status, StatusCode::OK);
    assert_eq!(s.json()["user"]["mail"], "alice@example.com");
    let csrf = s.json()["csrfToken"].as_str().unwrap().to_owned();
    let me = send(&e, Method::GET, "/mail/api/v1/me/mailFolders", &[("cookie", &cookie)], "").await;
    assert_eq!(me.status, StatusCode::OK);
    // Without the CSRF token a change is refused, with it the sign-out returns the provider's logout URL.
    let no = send(&e, Method::DELETE, "/mail/api/v1/session", &[("cookie", &cookie)], "").await;
    assert_eq!(no.status, StatusCode::FORBIDDEN);
    let out = send(&e, Method::DELETE, "/mail/api/v1/session", &[("cookie", &cookie), ("x-csrf-token", &csrf)], "").await;
    assert_eq!(out.status, StatusCode::OK);
    assert!(out.json()["logoutUrl"].as_str().unwrap().starts_with(&format!("{}/end-session/?client_id={CLIENT_ID}", idp.base)));
    let gone = send(&e, Method::GET, "/mail/api/v1/session", &[("cookie", &cookie)], "").await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_mailbox_with_web_access_turned_off_gets_no_session() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    let alice = e.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let mut off = ex_directory::casmailbox::edit(&e.store, alice.id).await.unwrap();
    off.owa = false;
    ex_directory::casmailbox::save(&e.store, alice.id, &off).await.unwrap();
    let r = sign_in(&e, &idp, "/mail/auth/login").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(r.text().contains("Web access is turned off"), "{}", r.text());
    assert!(session_cookie(&r).is_none_or(|c| c.starts_with("exmail_webmail=;")), "no session");
}

#[tokio::test]
async fn password_sessions_sign_out_without_the_provider() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    let u = login(&e, "bob@example.com", "bob-pw").await;
    let out = send(&e, Method::DELETE, "/mail/api/v1/session", &u.write(), "").await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn claim_mapping_uses_the_claim_then_preferred_username() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    idp.k.lock().unwrap().claims = json!({"email": "ghost@elsewhere.test", "preferred_username": "bob@example.com", "sub": "u2"});
    let r = sign_in(&e, &idp, "/mail/auth/login").await;
    let cookie = session_cookie(&r).expect("session via preferred_username");
    let s = send(&e, Method::GET, "/mail/api/v1/session", &[("cookie", &cookie)], "").await;
    assert_eq!(s.json()["user"]["mail"], "bob@example.com");
    // A bare local part gets the default accepted domain.
    idp.k.lock().unwrap().claims = json!({"email": "alice", "sub": "u1"});
    let r = sign_in(&e, &idp, "/mail/auth/login").await;
    assert!(session_cookie(&r).is_some(), "{}", r.text());
}

#[tokio::test]
async fn refused_sign_ins_start_no_session() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    type Tweak = Box<dyn Fn(&mut Knobs)>;
    let cases: Vec<(&str, StatusCode, Tweak)> = vec![
        ("nonce", StatusCode::FORBIDDEN, Box::new(|k| k.nonce = Some("other".into()))),
        ("aud", StatusCode::FORBIDDEN, Box::new(|k| k.aud = Some("someone-else".into()))),
        ("expired", StatusCode::FORBIDDEN, Box::new(|k| k.exp_offset = -3600)),
        ("unknown user", StatusCode::FORBIDDEN, Box::new(|k| k.claims = json!({"email": "nobody@example.com", "preferred_username": "nobody", "sub": "x"}))),
        ("no claim", StatusCode::FORBIDDEN, Box::new(|k| k.claims = json!({"sub": "u1"}))),
        ("other domain", StatusCode::FORBIDDEN, Box::new(|k| k.claims = json!({"email": "alice@other.test"}))),
    ];
    for (name, status, f) in cases {
        {
            let mut k = idp.k.lock().unwrap();
            k.nonce = None;
            k.aud = None;
            k.exp_offset = 3600;
            k.claims = json!({"email": "alice@example.com", "sub": "u1"});
            f(&mut k);
        }
        let r = sign_in(&e, &idp, "/mail/auth/login").await;
        assert_eq!(r.status, status, "{name}: {}", r.text());
        assert!(session_cookie(&r).is_none(), "{name}");
        let t = r.text();
        assert!(!t.contains("alice") && !t.contains("nonce") && !t.contains("expired"), "{name} leaks: {t}");
    }
}

#[tokio::test]
async fn state_and_destination_abuse_is_refused() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    // Wrong state.
    let r = send(&e, Method::GET, "/mail/auth/login", &[], "").await;
    let pending = set_cookies(&r).join("; ");
    let (code, _) = idp.authorize(r.headers["location"].to_str().unwrap());
    let bad = send(&e, Method::GET, &format!("/mail/auth/callback?code={code}&state=forged"), &[("cookie", &pending)], "").await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert!(session_cookie(&bad).is_none());
    // The pending login is used up: even the right state cannot be replayed with the same cookie.
    let r = send(&e, Method::GET, "/mail/auth/login", &[], "").await;
    let pending = set_cookies(&r).join("; ");
    let (code, state) = idp.authorize(r.headers["location"].to_str().unwrap());
    let url = format!("/mail/auth/callback?code={code}&state={}", urlenc(&state));
    assert_eq!(send(&e, Method::GET, &url, &[("cookie", &pending)], "").await.status, StatusCode::OK);
    assert_eq!(send(&e, Method::GET, &url, &[("cookie", &pending)], "").await.status, StatusCode::BAD_REQUEST);
    // No cookie (another browser), missing parameters, a provider error.
    let r = send(&e, Method::GET, "/mail/auth/login", &[], "").await;
    let (code, state) = idp.authorize(r.headers["location"].to_str().unwrap());
    let url = format!("/mail/auth/callback?code={code}&state={}", urlenc(&state));
    assert_eq!(send(&e, Method::GET, &url, &[], "").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&e, Method::GET, "/mail/auth/callback", &[], "").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&e, Method::GET, "/mail/auth/callback?error=access_denied", &[], "").await.status, StatusCode::FORBIDDEN);
    // An open redirect through `dest` becomes the root.
    for dest in ["https%3A%2F%2Fevil.example%2F", "%2F%2Fevil.example", "%2Fowa%2F"] {
        let r = sign_in(&e, &idp, &format!("/mail/auth/login?dest={dest}")).await;
        assert!(r.text().contains("url=/mail/\""), "{dest}: {}", r.text());
    }
    let post = send(&e, Method::POST, "/mail/auth/login", &[], "").await;
    assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn a_mailbox_whose_ad_user_is_gone_gets_no_session_from_the_provider() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    let alice = e.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    e.store.set_account_source(alice.id, ex_store::Source::Ad, Some("00000000000000000000000000000001"), None).await.unwrap();
    e.store.sync_attr(alice.id, "ad_missing", Some("1")).await.unwrap();
    // The first claim names the marked mailbox; the next one must not be tried in its place.
    idp.k.lock().unwrap().claims = json!({"email": "alice@example.com", "preferred_username": "bob@example.com", "sub": "u1"});
    let r = sign_in(&e, &idp, "/mail/auth/login").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(session_cookie(&r).is_none_or(|c| c.starts_with("exmail_webmail=;")), "no session");
}

/// Anyone can start logins; starting many must not end the one a user is in the middle of.
#[tokio::test]
async fn a_flood_of_started_logins_does_not_end_another() {
    let idp = Idp::start().await;
    let e = on(&idp).await;
    let r = send(&e, Method::GET, "/mail/auth/login", &[], "").await;
    let cookie = set_cookies(&r).join("; ");
    let (code, state) = idp.authorize(r.headers["location"].to_str().unwrap());
    for _ in 0..5100 {
        assert_eq!(send(&e, Method::GET, "/mail/auth/login", &[], "").await.status, StatusCode::FOUND);
    }
    let url = format!("/mail/auth/callback?code={code}&state={}", urlenc(&state));
    // A cookie this server did not sign is no login.
    let forged = format!("{}x", cookie);
    assert_eq!(send(&e, Method::GET, &url, &[("cookie", &forged)], "").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&e, Method::GET, &url, &[("cookie", &cookie)], "").await.status, StatusCode::OK);
}

/// While the provider is away the sign-ins fail at once, not each after a timeout of its own.
#[tokio::test]
async fn a_provider_that_is_away_is_not_asked_by_every_sign_in() {
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let n = hits.clone();
    let app = Router::new().fallback(move || {
        n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async { StatusCode::SERVICE_UNAVAILABLE }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut idp = Idp::start().await;
    idp.base = base;
    let e = on(&idp).await;
    for _ in 0..5 {
        assert_eq!(send(&e, Method::GET, "/mail/auth/login", &[], "").await.status, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}
