//! OpenID Connect client logic shared by the `[oidc]` sign-ins of OWA (`/owa/`) and the web mail client (`/mail/`):
//! discovery, JWKS cache, ID token validation (RS256 / ES256, `iss`, `aud`, `exp`, `iat`, `nbf`, `nonce`), the
//! authorization URL (code flow, PKCE S256), the code exchange, the claim to mailbox mapping and the provider's
//! `end_session_endpoint`. Not part of Exchange. What a sign-in does with the result (cookies, state storage) stays
//! with the caller.

use aws_lc_rs::{rsa::PublicKeyComponents, signature};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ex_core::config::Oidc;
use ex_directory::oauth::http::{FetchOptions, get, post_form};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Clock skew allowed for `exp`, `iat` and `nbf`.
const SKEW_SECS: u64 = 60;
const META_TTL: Duration = Duration::from_secs(3600);
/// How long a failed discovery stands. Sign-ins wait for each other here, so without it each of them would wait for a
/// timeout of its own, one after the other, while the provider is away.
const META_RETRY: Duration = Duration::from_secs(10);
/// Fewest time between two JWKS downloads caused by unknown key ids (a client cannot make us fetch in a loop).
pub const JWKS_MIN_REFETCH: Duration = Duration::from_secs(30);
const MAX_TOKEN_LEN: usize = 16 * 1024;
const MAX_KEYS: usize = 64;

pub fn fetch_options(cfg: &Oidc) -> FetchOptions {
    FetchOptions { trust_any_cert: false, timeout: Duration::from_secs(10), ca_file: cfg.ca_file.clone() }
}

// ------------------------------------------------------------------------------------------------ provider data

#[derive(Debug, Clone)]
pub struct Meta {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    pub end_session_endpoint: Option<String>,
}

#[derive(Debug, Clone)]
struct Jwk {
    kid: Option<String>,
    key: KeyMaterial,
}

#[derive(Debug, Clone)]
enum KeyMaterial {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    /// Uncompressed P-256 point.
    Ec { point: Vec<u8> },
}

#[derive(Default)]
struct Cache {
    meta: Option<(Meta, Instant)>,
    /// The last failed discovery: not tried again for [`META_RETRY`].
    failed: Option<(String, Instant)>,
    keys: Vec<Jwk>,
    keys_at: Option<Instant>,
}

fn cache_for(issuer: &str) -> Arc<tokio::sync::Mutex<Cache>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<Cache>>>>> = OnceLock::new();
    let mut m = C.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(issuer.to_owned()).or_default().clone()
}

fn url_ok(u: &str) -> bool {
    u.starts_with("https://") || u.strip_prefix("http://").is_some_and(|r| r.starts_with("127.0.0.1") || r.starts_with("[::1]"))
}

fn str_field(v: &Value, name: &str) -> Option<String> {
    v.get(name).and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 2048).map(str::to_owned)
}

async fn fetch_meta(cfg: &Oidc) -> Result<Meta, String> {
    let url = format!("{}/.well-known/openid-configuration", cfg.issuer.trim_end_matches('/'));
    let text = get(&url, &fetch_options(cfg)).await.map_err(|e| format!("discovery: {e}"))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("discovery document: {e}"))?;
    let issuer = str_field(&v, "issuer").ok_or("discovery document has no issuer")?;
    if issuer.trim_end_matches('/') != cfg.issuer.trim_end_matches('/') {
        return Err("the issuer of the discovery document is not the configured issuer".into());
    }
    let need = |n: &str| str_field(&v, n).filter(|u| url_ok(u)).ok_or_else(|| format!("discovery document has no usable {n}"));
    Ok(Meta {
        issuer,
        authorization_endpoint: need("authorization_endpoint")?,
        token_endpoint: need("token_endpoint")?,
        jwks_uri: need("jwks_uri")?,
        end_session_endpoint: str_field(&v, "end_session_endpoint").filter(|u| url_ok(u)),
    })
}

pub async fn meta(cfg: &Oidc) -> Result<Meta, String> {
    let cache = cache_for(&cfg.issuer);
    let mut c = cache.lock().await;
    if let Some((m, at)) = &c.meta
        && at.elapsed() < META_TTL
    {
        return Ok(m.clone());
    }
    let error = match &c.failed {
        Some((e, at)) if at.elapsed() < META_RETRY => e.clone(),
        _ => match fetch_meta(cfg).await {
            Ok(m) => {
                c.meta = Some((m.clone(), Instant::now()));
                c.failed = None;
                return Ok(m);
            }
            Err(e) => {
                c.failed = Some((e.clone(), Instant::now()));
                e
            }
        },
    };
    // A provider that is briefly away does not end the logins that only need the endpoints.
    c.meta.as_ref().map(|(m, _)| m.clone()).ok_or(error)
}

fn parse_jwks(text: &str) -> Result<Vec<Jwk>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("JWKS: {e}"))?;
    let mut out = Vec::new();
    for k in v.get("keys").and_then(Value::as_array).ok_or("JWKS has no keys")?.iter().take(MAX_KEYS) {
        if k.get("use").and_then(Value::as_str).is_some_and(|u| u != "sig") {
            continue;
        }
        let dec = |n: &str| k.get(n).and_then(Value::as_str).and_then(|s| B64.decode(s.trim_end_matches('=')).ok());
        let key = match k.get("kty").and_then(Value::as_str) {
            Some("RSA") => match (dec("n"), dec("e")) {
                (Some(n), Some(e)) if !n.is_empty() && !e.is_empty() => KeyMaterial::Rsa { n, e },
                _ => continue,
            },
            Some("EC") if k.get("crv").and_then(Value::as_str) == Some("P-256") => match (dec("x"), dec("y")) {
                (Some(x), Some(y)) if x.len() <= 32 && y.len() <= 32 && !x.is_empty() && !y.is_empty() => {
                    let mut point = vec![4u8];
                    point.extend(std::iter::repeat_n(0, 32 - x.len()));
                    point.extend(&x);
                    point.extend(std::iter::repeat_n(0, 32 - y.len()));
                    point.extend(&y);
                    KeyMaterial::Ec { point }
                }
                _ => continue,
            },
            _ => continue,
        };
        out.push(Jwk { kid: str_field(k, "kid"), key });
    }
    Ok(out)
}

/// The signing key for `kid` (and `alg`), downloading the JWKS when it is not cached, or when the `kid` is unknown (at
/// most every 30 s).
async fn signing_key(cfg: &Oidc, meta: &Meta, kid: Option<&str>, ec: bool, min_refetch: Duration) -> Result<KeyMaterial, String> {
    let cache = cache_for(&cfg.issuer);
    let mut c = cache.lock().await;
    let pick = |keys: &[Jwk]| -> Option<KeyMaterial> {
        let kind = |k: &Jwk| matches!(k.key, KeyMaterial::Ec { .. }) == ec;
        match kid {
            Some(id) => keys.iter().find(|k| k.kid.as_deref() == Some(id) && kind(k)).map(|k| k.key.clone()),
            None => {
                let mut it = keys.iter().filter(|k| kind(k));
                let first = it.next()?;
                it.next().is_none().then(|| first.key.clone())
            }
        }
    };
    if let Some(k) = pick(&c.keys) {
        return Ok(k);
    }
    if c.keys_at.is_some_and(|t| t.elapsed() < min_refetch) {
        return Err("unknown signing key".into());
    }
    c.keys_at = Some(Instant::now());
    let text = get(&meta.jwks_uri, &fetch_options(cfg)).await.map_err(|e| format!("JWKS download: {e}"))?;
    c.keys = parse_jwks(&text)?;
    pick(&c.keys).ok_or_else(|| "unknown signing key".into())
}

// ------------------------------------------------------------------------------------------------ ID token

pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn verify_signature(key: &KeyMaterial, msg: &[u8], sig: &[u8]) -> bool {
    match key {
        KeyMaterial::Rsa { n, e } => {
            let trim = |b: &[u8]| b.iter().position(|x| *x != 0).map_or(&b[b.len()..], |i| &b[i..]).to_vec();
            PublicKeyComponents { n: trim(n), e: trim(e) }.verify(&signature::RSA_PKCS1_2048_8192_SHA256, msg, sig).is_ok()
        }
        KeyMaterial::Ec { point } => signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point).verify(msg, sig).is_ok(),
    }
}

/// Validates an ID token and returns its claims. `now` is Unix seconds.
pub async fn validate_id_token(cfg: &Oidc, meta: &Meta, token: &str, nonce: &str, now: u64, min_refetch: Duration) -> Result<Value, String> {
    if token.len() > MAX_TOKEN_LEN {
        return Err("ID token too long".into());
    }
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err("ID token is not a JWT".into());
    };
    let json = |b: &str| -> Result<Value, String> {
        serde_json::from_slice(&B64.decode(b).map_err(|_| "bad base64".to_owned())?).map_err(|_| "bad JSON".to_owned())
    };
    let header = json(h)?;
    // `none` and the HMAC algorithms are never accepted.
    let ec = match header.get("alg").and_then(Value::as_str) {
        Some("RS256") => false,
        Some("ES256") => true,
        _ => return Err("unsupported signing algorithm".into()),
    };
    let sig = B64.decode(s).map_err(|_| "bad signature encoding")?;
    let key = signing_key(cfg, meta, header.get("kid").and_then(Value::as_str), ec, min_refetch).await?;
    if !verify_signature(&key, format!("{h}.{p}").as_bytes(), &sig) {
        return Err("invalid signature".into());
    }
    let c = json(p)?;
    if c.get("iss").and_then(Value::as_str) != Some(meta.issuer.as_str()) {
        return Err("wrong issuer".into());
    }
    let aud_ok = match c.get("aud") {
        Some(Value::String(a)) => a == &cfg.client_id,
        Some(Value::Array(a)) => {
            a.iter().any(|x| x.as_str() == Some(cfg.client_id.as_str()))
                && (a.len() == 1 || c.get("azp").and_then(Value::as_str) == Some(cfg.client_id.as_str()))
        }
        _ => false,
    };
    if !aud_ok {
        return Err("wrong audience".into());
    }
    let num = |n: &str| c.get(n).and_then(Value::as_u64);
    match num("exp") {
        Some(exp) if exp + SKEW_SECS > now => {}
        _ => return Err("token expired".into()),
    }
    if num("iat").is_some_and(|iat| iat > now + SKEW_SECS) || num("nbf").is_some_and(|nbf| nbf > now + SKEW_SECS) {
        return Err("token not yet valid".into());
    }
    if !c.get("nonce").and_then(Value::as_str).is_some_and(|n| same(n, nonce)) {
        return Err("wrong nonce".into());
    }
    Ok(c)
}

// ------------------------------------------------------------------------------------------------ flow pieces

pub fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("no random numbers for the OIDC state");
    B64.encode(b)
}

pub fn enc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A fresh `(state, nonce, PKCE verifier)`.
pub fn new_login() -> (String, String, String) {
    (random_token(24), random_token(24), random_token(32))
}

/// The authorization endpoint URL of a login (code flow, PKCE S256).
pub fn authorization_url(cfg: &Oidc, m: &Meta, redirect_uri: &str, state: &str, nonce: &str, verifier: &str) -> String {
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let sep = if m.authorization_endpoint.contains('?') { '&' } else { '?' };
    format!(
        "{}{sep}response_type=code&client_id={}&redirect_uri={}&scope={}&state={state}&nonce={nonce}&code_challenge={challenge}&code_challenge_method=S256",
        m.authorization_endpoint,
        enc(&cfg.client_id),
        enc(redirect_uri),
        enc(&cfg.scopes),
    )
}

/// Why the code exchange failed.
#[derive(Debug)]
pub enum ExchangeError {
    /// The client secret file cannot be read.
    Secret,
    /// The token request failed, or the answer has no `id_token`.
    Token,
}

/// Exchanges the authorization code and returns the ID token.
pub async fn exchange_code(cfg: &Oidc, m: &Meta, code: &str, redirect_uri: &str, verifier: &str) -> Result<String, ExchangeError> {
    let mut form = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
        enc(code),
        enc(redirect_uri),
        enc(&cfg.client_id),
        enc(verifier)
    );
    if let Some(f) = &cfg.client_secret_file {
        match std::fs::read_to_string(f) {
            Ok(s) => form.push_str(&format!("&client_secret={}", enc(s.trim()))),
            Err(e) => {
                tracing::error!(error = %e, "cannot read the OIDC client secret file");
                return Err(ExchangeError::Secret);
            }
        }
    }
    let body = post_form(&m.token_endpoint, &form, &fetch_options(cfg)).await.map_err(|e| {
        tracing::warn!(error = %e, "OIDC token request failed");
        ExchangeError::Token
    })?;
    serde_json::from_str::<Value>(&body).ok().and_then(|v| v.get("id_token").and_then(Value::as_str).map(str::to_owned)).ok_or_else(|| {
        tracing::warn!("OIDC token response has no id_token");
        ExchangeError::Token
    })
}

/// The mailbox of an ID token's claims.
pub enum Mapped {
    Account(ex_store::Account),
    NoMailbox,
    StoreError,
}

/// The mailbox: the configured claim, then `preferred_username`.
pub async fn account_for_claims(state: &crate::AppState, cfg: &Oidc, claims: &Value) -> Mapped {
    let mut names: Vec<&str> = vec![cfg.claim.as_str()];
    if cfg.claim != "preferred_username" {
        names.push("preferred_username");
    }
    for n in names {
        let Some(v) = claims.get(n).and_then(Value::as_str).filter(|v| !v.is_empty() && v.len() <= 320) else { continue };
        let mut found = ex_auth::find_login(&state.store, v, state.default_domain().as_deref()).await;
        // A refused account is not passed over for the next claim's.
        if let Ok(a) = found {
            found = match ex_auth::refuse_blocked(&state.store, a).await {
                Err(ex_auth::AuthError::BadCredentials) => return Mapped::NoMailbox,
                other => other,
            };
        }
        match found {
            Ok(a) => return Mapped::Account(a),
            Err(ex_auth::AuthError::Store(e)) => {
                tracing::error!(error = %e, "store error during OIDC sign-in");
                return Mapped::StoreError;
            }
            Err(_) => {}
        }
    }
    let sub: String = claims.get("sub").and_then(|v| v.as_str()).unwrap_or("").chars().take(64).collect();
    tracing::info!(%sub, "OIDC sign-in: no mailbox for the claims");
    Mapped::NoMailbox
}

/// The provider's `end_session_endpoint` URL for a logoff, when it has one.
pub async fn logoff_url(cfg: &Oidc) -> Option<String> {
    let m = meta(cfg).await.ok()?;
    let mut url = m.end_session_endpoint?;
    let sep = if url.contains('?') { '&' } else { '?' };
    url.push_str(&format!("{sep}client_id={}", enc(&cfg.client_id)));
    if let Some(p) = &cfg.post_logout_redirect {
        url.push_str(&format!("&post_logout_redirect_uri={}", enc(p)));
    }
    Some(url)
}
