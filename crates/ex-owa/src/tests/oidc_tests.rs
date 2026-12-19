//! The OpenID Connect sign-in (`[oidc]`) against a fake provider on 127.0.0.1: discovery, JWKS and token endpoint, ID
//! tokens signed with generated keys.

use super::*;
use crate::session;
use aws_lc_rs::{rand, rsa, signature};
use axum::{Router, extract::State, routing::{get, post}};
use base64::Engine as _;
use signature::KeyPair as _;
use std::sync::Mutex;

const CLIENT_ID: &str = "exmail-owa";
const SECRET: &str = "s3cret-value";

fn b64u(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

enum SigKey {
    Rsa(rsa::KeyPair),
    Ec(signature::EcdsaKeyPair),
}

impl SigKey {
    fn rsa() -> SigKey {
        let kp = rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048).unwrap();
        SigKey::Rsa(rsa::KeyPair::from_pkcs8(&kp.serialize_der()).unwrap())
    }
    fn ec() -> SigKey {
        let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rand::SystemRandom::new()).unwrap();
        SigKey::Ec(signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap())
    }
    fn alg(&self) -> &'static str {
        match self {
            SigKey::Rsa(_) => "RS256",
            SigKey::Ec(_) => "ES256",
        }
    }
    fn jwk(&self, kid: &str) -> Value {
        match self {
            SigKey::Rsa(k) => {
                let p = k.public_key();
                json!({"kty": "RSA", "use": "sig", "alg": "RS256", "kid": kid,
                    "n": b64u(p.modulus().big_endian_without_leading_zero()), "e": b64u(p.exponent().big_endian_without_leading_zero())})
            }
            SigKey::Ec(k) => {
                let pt = k.public_key().as_ref();
                json!({"kty": "EC", "crv": "P-256", "use": "sig", "kid": kid, "x": b64u(&pt[1..33]), "y": b64u(&pt[33..65])})
            }
        }
    }
    fn sign(&self, msg: &[u8]) -> Vec<u8> {
        match self {
            SigKey::Rsa(k) => {
                let mut sig = vec![0u8; k.public_modulus_len()];
                k.sign(&signature::RSA_PKCS1_SHA256, &rand::SystemRandom::new(), msg, &mut sig).unwrap();
                sig
            }
            SigKey::Ec(k) => k.sign(&rand::SystemRandom::new(), msg).unwrap().as_ref().to_vec(),
        }
    }
}

/// What the fake provider puts in the next ID token.
struct Knobs {
    key: SigKey,
    kid: String,
    /// Key that signs instead of the published one (a forged token).
    forger: Option<SigKey>,
    claims: Value,
    iss: Option<String>,
    aud: Option<String>,
    nonce: Option<String>,
    exp_offset: i64,
    base: String,
}

struct Idp {
    base: String,
    k: Arc<Mutex<Knobs>>,
    /// code -> (nonce, code_challenge)
    codes: Arc<Mutex<Vec<(String, String, String)>>>,
}

type Shared = (Arc<Mutex<Knobs>>, Arc<Mutex<Vec<(String, String, String)>>>);

impl Idp {
    async fn start() -> Idp {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let k = Arc::new(Mutex::new(Knobs {
            key: SigKey::rsa(),
            kid: "k1".into(),
            forger: None,
            claims: json!({"email": "alice@example.test", "sub": "u1", "preferred_username": "alice"}),
            iss: None,
            aud: None,
            nonce: None,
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

    fn toml(&self, dir: &std::path::Path, extra: &str) -> String {
        let secret = dir.join("oidc.secret");
        std::fs::write(&secret, format!("{SECRET}\n")).unwrap();
        format!("[oidc]\nissuer = \"{}\"\nclient_id = \"{CLIENT_ID}\"\nclient_secret_file = {:?}\n{extra}", self.base, secret)
    }

    /// The browser's step at the provider: logs in and returns the code for an authorization request.
    fn authorize(&self, location: &str) -> (String, String) {
        let q = location.split_once('?').unwrap().1;
        let p: HashMap<String, String> = form_urlencoded::parse(q.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        assert_eq!(p["response_type"], "code");
        assert_eq!(p["client_id"], CLIENT_ID);
        assert_eq!(p["code_challenge_method"], "S256");
        assert_eq!(p["scope"], "openid email profile");
        assert_eq!(p["redirect_uri"], "https://mail.example.test/owa/oidc/callback");
        let code = format!("code{}", self.codes.lock().unwrap().len());
        self.codes.lock().unwrap().push((code.clone(), p["nonce"].clone(), p["code_challenge"].clone()));
        (code, p["state"].clone())
    }
}

use std::collections::HashMap;

async fn discovery(State((k, _)): State<Shared>) -> axum::Json<Value> {
    let base = k.lock().unwrap().base.clone();
    axum::Json(json!({"issuer": format!("{base}/"), "authorization_endpoint": format!("{base}/authorize"), "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/jwks"), "end_session_endpoint": format!("{base}/end-session/")}))
}

async fn jwks(State((k, _)): State<Shared>) -> axum::Json<Value> {
    let k = k.lock().unwrap();
    axum::Json(json!({"keys": [k.key.jwk(&k.kid)]}))
}

async fn token(State((k, codes)): State<Shared>, body: String) -> (StatusCode, axum::Json<Value>) {
    let f: HashMap<String, String> = form_urlencoded::parse(body.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    let bad = || (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "invalid_grant"})));
    let found = codes.lock().unwrap().iter().find(|c| Some(&c.0) == f.get("code")).cloned();
    let Some((_, nonce, challenge)) = found else { return bad() };
    use sha2::Digest;
    let verifier = f.get("code_verifier").cloned().unwrap_or_default();
    if b64u(&sha2::Sha256::digest(verifier.as_bytes())) != challenge
        || f.get("client_secret").map(String::as_str) != Some(SECRET)
        || f.get("client_id").map(String::as_str) != Some(CLIENT_ID)
        || f.get("grant_type").map(String::as_str) != Some("authorization_code")
    {
        return bad();
    }
    codes.lock().unwrap().retain(|c| Some(&c.0) != f.get("code"));
    let k = k.lock().unwrap();
    let now = session::now() as i64;
    let mut claims = k.claims.clone();
    let c = claims.as_object_mut().unwrap();
    c.insert("iss".into(), json!(k.iss.clone().unwrap_or(format!("{}/", k.base))));
    c.insert("aud".into(), json!(k.aud.clone().unwrap_or(CLIENT_ID.into())));
    c.insert("nonce".into(), json!(k.nonce.clone().unwrap_or(nonce)));
    c.insert("iat".into(), json!(now));
    c.insert("exp".into(), json!(now + k.exp_offset));
    let signer = k.forger.as_ref().unwrap_or(&k.key);
    let head = b64u(json!({"alg": signer.alg(), "typ": "JWT", "kid": k.kid}).to_string().as_bytes());
    let input = format!("{head}.{}", b64u(claims.to_string().as_bytes()));
    let sig = b64u(&signer.sign(input.as_bytes()));
    (StatusCode::OK, axum::Json(json!({"access_token": "at", "token_type": "Bearer", "id_token": format!("{input}.{sig}")})))
}

async fn setup(idp: &Idp, extra: &str) -> Env {
    let mut e = env().await;
    let toml = idp.toml(e.dir.path(), extra);
    e.state.config = Arc::new(Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n{toml}", e.dir.path())).unwrap());
    e
}

/// Unauthenticated page request, the provider's login and the callback. Returns the callback's answer.
async fn sign_in(e: &Env, idp: &Idp, path: &str) -> Resp {
    let r = send(e, "GET", path, &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    let state_cookie = cookie_header(&r.cookies());
    let (code, state) = idp.authorize(r.header("location"));
    send(e, "GET", &format!("/owa/oidc/callback?code={code}&state={}", urlenc(&state)), &[("cookie", &state_cookie)], "").await
}

fn urlenc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn no_session(r: &Resp) -> bool {
    r.cookies().iter().all(|(k, _)| !k.starts_with("cadata"))
}

#[tokio::test]
async fn without_the_section_the_forms_logon_is_unchanged() {
    let e = env().await;
    let r = send(&e, "GET", "/owa/?path=/mail", &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(r.header("location"), "https://mail.example.test/owa/auth/logon.aspx?url=https%3a%2f%2fmail.example.test%2fowa%2f%3fpath%3d%2fmail&reason=0");
    assert!(r.cookies().is_empty());
    // The callback path is just another page behind the logon.
    let r = send(&e, "GET", "/owa/oidc/callback?code=x&state=y", &[], "").await;
    assert!(r.header("location").contains("/owa/auth/logon.aspx"), "{}", r.header("location"));
    // Logoff as before.
    let r = send(&e, "GET", "/owa/logoff.owa", &[], "").await;
    assert!(r.header("location").contains("logon.aspx") && r.header("location").ends_with("reason=1"));
}

#[tokio::test]
async fn full_round_trip_lands_in_an_owa_session_and_logoff_ends_the_provider_session() {
    let idp = Idp::start().await;
    let e = setup(&idp, "post_logout_redirect = \"https://mail.example.test/owa/auth/logoff.aspx\"\n").await;
    let r = send(&e, "GET", "/owa/?path=/mail", &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").starts_with(&format!("{}/authorize?response_type=code", idp.base)), "{}", r.header("location"));
    let sc = r.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(sc.starts_with("OwaOidcState=") && sc.contains("HttpOnly") && sc.contains("secure") && sc.contains("SameSite=Lax") && sc.contains("path=/owa/oidc"), "{sc}");
    // AJAX / POST requests are not redirected to the provider.
    assert_eq!(send(&e, "POST", "/owa/service.svc", &[], "{}").await.status.as_u16(), 440);
    let r = sign_in(&e, &idp, "/owa/?path=/mail").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert_eq!(r.header("location"), "https://mail.example.test/owa/?path=/mail");
    let cookies = r.cookies();
    for n in ["cadata", "cadataTTL", "cadataSig"] {
        assert!(cookies.iter().any(|(k, _)| k == n), "{n} missing");
    }
    for h in r.headers.get_all(header::SET_COOKIE) {
        let c = h.to_str().unwrap();
        assert!(c.contains("secure") && c.contains("HttpOnly"), "{c}");
    }
    let ck = cookie_header(&cookies);
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &ck)], "").await.status, StatusCode::OK);
    // The code works once.
    let off = send(&e, "GET", "/owa/logoff.owa", &[("cookie", &ck)], "").await;
    let loc = off.header("location");
    assert!(loc.starts_with(&format!("{}/end-session/?client_id={CLIENT_ID}&post_logout_redirect_uri=https%3A%2F%2Fmail.example.test%2Fowa%2Fauth%2Flogoff.aspx", idp.base)), "{loc}");
    assert!(off.headers.get_all(header::SET_COOKIE).iter().any(|h| h.to_str().unwrap().starts_with("cadata=;")));
    // A forms session logs off the old way.
    let forms = logon(&e, "alice@example.test", "secret", "4").await;
    let off = send(&e, "GET", "/owa/logoff.owa", &[("cookie", &forms)], "").await;
    assert!(off.header("location").contains("logon.aspx"), "{}", off.header("location"));
}

#[tokio::test]
async fn es256_tokens_and_key_rotation() {
    let idp = Idp::start().await;
    let e = setup(&idp, "").await;
    assert_eq!(sign_in(&e, &idp, "/owa/").await.status, StatusCode::FOUND);
    {
        let mut k = idp.k.lock().unwrap();
        k.key = SigKey::ec();
        k.kid = "k2".into();
    }
    let r = sign_in(&e, &idp, "/owa/").await;
    assert_eq!(r.status, StatusCode::FOUND, "unknown kid refreshes the keys: {}", r.body);
    assert!(!no_session(&r));
}

type Tweak = Box<dyn Fn(&mut Knobs)>;

#[tokio::test]
async fn bad_id_tokens_are_refused() {
    let idp = Idp::start().await;
    let e = setup(&idp, "").await;
    let cases: Vec<(&str, Tweak)> = vec![
        ("nonce", Box::new(|k| k.nonce = Some("other".into()))),
        ("aud", Box::new(|k| k.aud = Some("someone-else".into()))),
        ("iss", Box::new(|k| k.iss = Some("https://evil.example/".into()))),
        ("signature", Box::new(|k| k.forger = Some(SigKey::rsa()))),
        ("expired", Box::new(|k| k.exp_offset = -3600)),
        ("no claim", Box::new(|k| k.claims = json!({"sub": "u1"}))),
        ("unknown email", Box::new(|k| k.claims = json!({"email": "nobody@example.test", "preferred_username": "nobody"}))),
        ("shared mailbox other domain", Box::new(|k| k.claims = json!({"email": "alice@other.test"}))),
    ];
    for (name, f) in cases {
        {
            let mut k = idp.k.lock().unwrap();
            k.forger = None;
            k.iss = None;
            k.aud = None;
            k.nonce = None;
            k.exp_offset = 3600;
            k.claims = json!({"email": "alice@example.test", "sub": "u1"});
            f(&mut k);
        }
        let r = sign_in(&e, &idp, "/owa/").await;
        assert!(r.status == StatusCode::FORBIDDEN && no_session(&r), "{name}: {} {}", r.status, r.body);
        assert!(!r.body.contains("alice") && !r.body.contains("nonce") && !r.body.contains("signature"), "{name} leaks: {}", r.body);
        assert!(r.body.contains("signInError"), "{name}");
    }
    // preferred_username finds the mailbox when the email claim matches none.
    {
        let mut k = idp.k.lock().unwrap();
        k.forger = None;
        k.exp_offset = 3600;
        k.claims = json!({"email": "ghost@elsewhere.test", "preferred_username": "bob@example.test", "sub": "u2"});
    }
    let r = sign_in(&e, &idp, "/owa/").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert!(!no_session(&r));
}

#[tokio::test]
async fn state_and_redirect_abuse_is_refused() {
    let idp = Idp::start().await;
    let e = setup(&idp, "").await;
    let r = send(&e, "GET", "/owa/", &[], "").await;
    let state_cookie = cookie_header(&r.cookies());
    let (code, _state) = idp.authorize(r.header("location"));
    // State that is not the one in the cookie.
    let r = send(&e, "GET", &format!("/owa/oidc/callback?code={code}&state=forged"), &[("cookie", &state_cookie)], "").await;
    assert!(r.status == StatusCode::BAD_REQUEST && no_session(&r), "{}", r.status);
    // No cookie at all.
    let r = send(&e, "GET", &format!("/owa/oidc/callback?code={code}&state=forged"), &[], "").await;
    assert!(r.status == StatusCode::BAD_REQUEST && no_session(&r));
    // A cookie that was altered (here: another destination) fails its signature.
    let tampered = state_cookie.replacen("OwaOidcState=", "OwaOidcState=A", 1);
    let r = send(&e, "GET", &format!("/owa/oidc/callback?code={code}&state=x"), &[("cookie", &tampered)], "").await;
    assert!(r.status == StatusCode::BAD_REQUEST && no_session(&r));
    // The provider reports an error.
    let r = send(&e, "GET", "/owa/oidc/callback?error=access_denied", &[("cookie", &state_cookie)], "").await;
    assert!(r.status == StatusCode::FORBIDDEN && no_session(&r));
    // A requested path that is not a plain local path never becomes the redirect target.
    let r = sign_in(&e, &idp, "/owa/%5Cevil.example/x").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert_eq!(r.header("location"), "https://mail.example.test/owa/");
    // A forged Host header does not choose the redirect URI or the target.
    let r = send(&e, "GET", "/owa/", &[("host", "evil.example")], "").await;
    assert!(r.header("location").contains("redirect_uri=https%3A%2F%2Fmail.example.test%2Fowa%2Foidc%2Fcallback"), "{}", r.header("location"));
}

#[tokio::test]
async fn owa_only_oidc_refuses_the_forms_logon_of_federated_mailboxes_only() {
    let idp = Idp::start().await;
    let form = |u: &str| format!("destination=https%3A%2F%2Fmail.example.test%2Fowa%2F&flags=4&username={}&password=secret&forcedownlevel=0", urlenc(u));
    let e = setup(&idp, "owa_only_oidc = true\n").await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    ex_auth::app_password::set_federated(&e.state.store, alice.id, Some(&ex_auth::app_password::Federated::default())).await.unwrap();
    // Even a federated mailbox that allows its own password for OWA is refused: the same answer as a wrong password.
    let allow = ex_auth::app_password::Federated { main_password: vec!["owa".into()] };
    for fed in [ex_auth::app_password::Federated::default(), allow] {
        ex_auth::app_password::set_federated(&e.state.store, alice.id, Some(&fed)).await.unwrap();
        for u in ["alice@example.test", "alice"] {
            let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], &form(u)).await;
            assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
            assert!(r.header("location").contains("/owa/auth/logon.aspx") && r.header("location").ends_with("reason=2"), "{}", r.header("location"));
            assert!(no_session(&r));
        }
    }
    // A mailbox that is not federated keeps the Exchange forms logon.
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], &form("bob@example.test")).await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(!no_session(&r));
    // The marker removed: alice may use the forms logon again.
    ex_auth::app_password::set_federated(&e.state.store, alice.id, None).await.unwrap();
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], &form("alice@example.test")).await;
    assert!(!no_session(&r));
    // Without the option the forms logon of an own-password-refusing federated mailbox is the library's refusal, and
    // other mailboxes work as before.
    let e = setup(&idp, "").await;
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], &form("alice@example.test")).await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(!no_session(&r));
}

#[tokio::test]
async fn owa_no_passwords_leaves_only_the_provider() {
    use base64::Engine as _;
    let idp = Idp::start().await;
    let mut e = setup(&idp, "").await;
    let with = e.state.config.clone();
    // A session a password started while it was still allowed.
    let old = logon(&e, "alice@example.test", "secret", "4").await;
    assert_eq!(send(&e, "POST", "/owa/ping.owa", &[("cookie", &old)], "").await.status.as_u16(), 242);
    let mut c = (*with).clone();
    c.oidc.as_mut().unwrap().owa_no_passwords = true;
    e.state.config = Arc::new(c);
    let to_idp = |r: &Resp| r.status == StatusCode::FOUND && r.header("location").starts_with(&idp.base) && no_session(r);
    let r = send(&e, "GET", "/owa/", &[("cookie", &old)], "").await;
    assert!(to_idp(&r), "{} {}", r.status, r.header("location"));
    assert_eq!(send(&e, "POST", "/owa/service.svc?action=GetFolder", &[("cookie", &old)], "{}").await.status.as_u16(), 440);
    // The logon page and its post, also under the old name, in any case.
    for p in ["/owa/auth/logon.aspx", "/OWA/auth/Logon.aspx?url=https%3a%2f%2fmail.example.test%2fowa%2f&reason=0"] {
        let r = send(&e, "GET", p, &[], "").await;
        assert!(to_idp(&r), "{p}: {} {}", r.status, r.header("location"));
    }
    let form = "destination=https%3A%2F%2Fmail.example.test%2Fowa%2F&flags=4&username=alice%40example.test&password=secret&forcedownlevel=0";
    for p in ["/owa/auth.owa", "/owa/owaauth.dll", "/OWA/Auth.OWA"] {
        let r = send(&e, "POST", p, &[("content-type", FORM)], form).await;
        assert_eq!((r.status, r.header("location")), (StatusCode::FOUND, "/owa/"), "{p}");
        assert!(no_session(&r));
    }
    // The right password in the Authorization header.
    let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("alice@example.test:secret"));
    let r = send(&e, "GET", "/owa/", &[("authorization", &basic)], "").await;
    assert!(to_idp(&r), "{} {}", r.status, r.header("location"));
    assert_eq!(send(&e, "POST", "/owa/service.svc?action=GetFolder", &[("authorization", &basic)], "{}").await.status.as_u16(), 440);
    // The provider still opens the mailbox.
    let r = sign_in(&e, &idp, "/owa/").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert!(!no_session(&r));
    let new = cookie_header(&r.cookies());
    assert_eq!(send(&e, "POST", "/owa/ping.owa", &[("cookie", &new)], "").await.status.as_u16(), 242);
}

#[tokio::test]
async fn smtp_claim_without_at_gets_the_default_accepted_domain() {
    let idp = Idp::start().await;
    let e = setup(&idp, "claim = \"smtp\"\n").await;
    idp.k.lock().unwrap().claims = json!({"smtp": "bob", "sub": "u3"});
    let r = sign_in(&e, &idp, "/owa/").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert!(!no_session(&r));
    // A domain-qualified value is used as it is; a bare name that is no mailbox gives the generic refusal.
    idp.k.lock().unwrap().claims = json!({"smtp": "nobody", "sub": "u4"});
    let r = sign_in(&e, &idp, "/owa/").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(no_session(&r));
}

#[tokio::test]
async fn provider_down_gives_an_error_page() {
    let idp = Idp::start().await;
    let dead = Idp { base: "http://127.0.0.1:1".into(), k: idp.k.clone(), codes: idp.codes.clone() };
    let e = setup(&dead, "").await;
    let r = send(&e, "GET", "/owa/", &[], "").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(r.body.contains("signInError") && !r.body.contains("127.0.0.1"));
}
