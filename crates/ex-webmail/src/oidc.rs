//! Sign-in to `/mail/` through the `[oidc]` identity provider (for example Authentik), when `[webmail] oidc` is on.
//! Not part of Exchange. The protocol logic (discovery, PKCE, ID token validation, claim to mailbox mapping) is
//! `ex_http::oidc`, shared with OWA's `/owa/oidc` sign-in; this file keeps what is specific to `/mail/`.
//!
//! * `GET /mail/auth/login[?dest=/mail/...]`: redirects to the provider. `state`, `nonce` and the PKCE verifier travel in
//!   a short-lived signed cookie, as in OWA's sign-in (so a callback can only complete in the browser that started the
//!   login, and starting logins costs the server no memory).
//! * `GET /mail/auth/callback`: checks the state, exchanges the code, validates the ID token, finds the mailbox and
//!   starts the normal web mail session (cookie and CSRF token as the password sign-in does), then goes to `dest`.
//!   The answer is a small page that moves on by itself, not a redirect: the session cookie is `SameSite=Strict`
//!   and a redirect chain that began at the provider would not carry it.
//! * Sign-out of such a session also returns the provider's `end_session_endpoint` (see `api.rs`).

use crate::session;
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header, request::Parts},
    response::Response,
};
use ex_http::{
    AppState,
    oidc::{self as shared, ExchangeError, Mapped, same},
};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(crate) const LOGIN_PATH: &str = "/mail/auth/login";
const CALLBACK_PATH: &str = "/mail/auth/callback";
const COOKIE: &str = "exmail_webmail_oidc";
const COOKIE_PATH: &str = "/mail/auth/";
/// How long a login may take.
const TTL: Duration = Duration::from_secs(600);
/// Used logins remembered until they expire, so that none is used twice. Beyond this the oldest is forgotten; the provider
/// takes each code once anyway.
const MAX_USED: usize = 5000;
const MAX_PARAM_LEN: usize = 2048;
const MAX_DEST_LEN: usize = 1024;

const SEAL: &str = "webmail-oidc-state";

struct Pending {
    expires: u64,
    state: String,
    nonce: String,
    verifier: String,
    dest: String,
}

impl Pending {
    fn seal(&self, state: &AppState) -> String {
        let text = format!("{}|{}|{}|{}|{}", self.expires, self.state, self.nonce, self.verifier, self.dest);
        ex_owa::shared::seal(&ex_owa::shared::key(state), SEAL, &text)
    }

    /// The login of a cookie this server signed. It is used up by this, whatever becomes of it: `None` the second time.
    fn take(state: &AppState, cookie: &str) -> Option<Pending> {
        let text = ex_owa::shared::open(&ex_owa::shared::key(state), SEAL, cookie)?;
        let mut it = text.splitn(5, '|').map(str::to_owned);
        let p = Pending { expires: it.next()?.parse().ok()?, state: it.next()?, nonce: it.next()?, verifier: it.next()?, dest: it.next()? };
        static USED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
        let mut used = USED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        used.retain(|_, at| at.elapsed() < TTL);
        if used.len() >= MAX_USED
            && let Some(oldest) = used.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone())
        {
            used.remove(&oldest);
        }
        used.insert(p.state.clone(), Instant::now()).is_none().then_some(p)
    }
}

/// True when the sign-in page offers the identity provider.
pub(crate) fn enabled(state: &AppState) -> bool {
    state.config.webmail.oidc && state.config.oidc.is_some()
}

pub(crate) async fn handle(state: &AppState, parts: &Parts, rest: &str) -> Response {
    if !enabled(state) {
        return page(StatusCode::NOT_FOUND, "Sign-in through the identity provider is not set up.");
    }
    if parts.method != axum::http::Method::GET {
        let mut r = page(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
        r.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET"));
        return r;
    }
    match rest {
        "/login" => start(state, parts).await,
        "/callback" => callback(state, parts).await,
        _ => page(StatusCode::NOT_FOUND, "Not found."),
    }
}

/// The provider's logout URL for a sign-out, when it has one.
pub(crate) async fn logout_url(state: &AppState) -> Option<String> {
    shared::logoff_url(state.config.oidc.as_ref()?).await
}

// ---------------------------------------------------------------------------------------------- helpers

fn query(parts: &Parts, name: &str) -> Option<String> {
    form_urlencoded::parse(parts.uri.query()?.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

fn cookie(parts: &Parts, name: &str) -> Option<String> {
    parts
        .headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, v)| v.trim().to_owned())
}

fn redirect_uri(state: &AppState, parts: &Parts) -> String {
    let host = parts.headers.get(header::HOST).and_then(|v| v.to_str().ok());
    format!("{}{CALLBACK_PATH}", ex_http::oauth::trusted_base(&state.config, &state.accepted_domains().names(), host))
}

/// A page to return to after sign-in: a path under `/mail/` (no `//`, no backslash, no control characters).
fn safe_dest(dest: &str) -> String {
    let ok = dest.starts_with("/mail/")
        && dest.len() <= MAX_DEST_LEN
        && !dest.starts_with("/mail//")
        && !dest.chars().any(|c| c.is_control() || c == '\\');
    if ok { dest.to_owned() } else { "/mail/".to_owned() }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn set_cookie(r: &mut Response, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn clear_cookie(r: &mut Response) {
    set_cookie(r, &format!("{COOKIE}=; Path={COOKIE_PATH}; Max-Age=0; HttpOnly; Secure; SameSite=Lax"));
}

/// A small HTML page. Says nothing about why a sign-in failed (the reason is in the log).
fn page(status: StatusCode, message: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><meta name=\"robots\" content=\"noindex, nofollow\"><title>Sign-in</title></head>\n<body><p role=\"alert\">{}</p><p><a href=\"/mail/\">Back to sign-in</a></p></body></html>\n",
        html_escape(message)
    );
    let mut r = Response::new(Body::from(html));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

const MSG_FAILED: &str = "We couldn't sign you in. Please try again.";
const MSG_NO_MAILBOX: &str = "Your account doesn't have a mailbox in this organization.";

fn failure(status: StatusCode, message: &str) -> Response {
    let mut r = page(status, message);
    clear_cookie(&mut r);
    r
}

// ---------------------------------------------------------------------------------------------- flow

async fn start(state: &AppState, parts: &Parts) -> Response {
    let Some(cfg) = state.config.oidc.as_ref() else { return page(StatusCode::NOT_FOUND, MSG_FAILED) };
    let m = match shared::meta(cfg).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, "OIDC provider unavailable at web mail sign-in start");
            return page(StatusCode::SERVICE_UNAVAILABLE, MSG_FAILED);
        }
    };
    let (st, nonce, verifier) = shared::new_login();
    let url = shared::authorization_url(cfg, &m, &redirect_uri(state, parts), &st, &nonce, &verifier);
    let dest = safe_dest(&query(parts, "dest").unwrap_or_default());
    let token = Pending { expires: unix_now() + TTL.as_secs(), state: st, nonce, verifier, dest }.seal(state);
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::FOUND;
    match HeaderValue::from_str(&url) {
        Ok(v) => r.headers_mut().insert(header::LOCATION, v),
        Err(_) => return page(StatusCode::BAD_GATEWAY, MSG_FAILED),
    };
    set_cookie(&mut r, &format!("{COOKIE}={token}; Path={COOKIE_PATH}; Max-Age={}; HttpOnly; Secure; SameSite=Lax", TTL.as_secs()));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn callback(state: &AppState, parts: &Parts) -> Response {
    let Some(cfg) = state.config.oidc.as_ref() else { return page(StatusCode::NOT_FOUND, MSG_FAILED) };
    // The pending login is used once, whatever the outcome.
    let saved = cookie(parts, COOKIE).filter(|c| c.len() <= 4096).and_then(|c| Pending::take(state, &c));
    if let Some(e) = query(parts, "error") {
        tracing::warn!(error = %e.chars().take(64).collect::<String>(), "OIDC provider returned an error (web mail)");
        return failure(StatusCode::FORBIDDEN, MSG_FAILED);
    }
    let (Some(code), Some(got_state)) = (query(parts, "code"), query(parts, "state")) else {
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    };
    if code.is_empty() || code.len() > MAX_PARAM_LEN || got_state.len() > MAX_PARAM_LEN {
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    }
    let Some(saved) = saved else {
        tracing::info!("web mail OIDC callback without a pending login");
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    };
    if saved.expires <= unix_now() {
        tracing::info!("web mail OIDC callback after the login expired");
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    }
    if !same(&saved.state, &got_state) {
        tracing::warn!("web mail OIDC callback with a state that does not match");
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    }
    let m = match shared::meta(cfg).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, "OIDC discovery failed at the web mail callback");
            return failure(StatusCode::BAD_GATEWAY, MSG_FAILED);
        }
    };
    let id_token = match shared::exchange_code(cfg, &m, &code, &redirect_uri(state, parts), &saved.verifier).await {
        Ok(t) => t,
        Err(ExchangeError::Secret) => return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED),
        Err(ExchangeError::Token) => return failure(StatusCode::BAD_GATEWAY, MSG_FAILED),
    };
    let claims = match shared::validate_id_token(cfg, &m, &id_token, &saved.nonce, unix_now(), shared::JWKS_MIN_REFETCH).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "OIDC ID token refused (web mail)");
            return failure(StatusCode::FORBIDDEN, MSG_FAILED);
        }
    };
    let account = match shared::account_for_claims(state, cfg, &claims).await {
        Mapped::Account(a) => a,
        Mapped::StoreError => return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED),
        Mapped::NoMailbox => return failure(StatusCode::FORBIDDEN, MSG_NO_MAILBOX),
    };
    match crate::access::allowed(state, account.id).await {
        Ok(true) => {}
        Ok(false) => return failure(StatusCode::FORBIDDEN, crate::access::MESSAGE),
        Err(e) => {
            tracing::error!(error = %e, "protocol switches");
            return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED);
        }
    }
    let tag = match session::current_tag(&state.store, &account).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!(error = %e, "store error in the web mail OIDC sign-in");
            return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED);
        }
    };
    let Some((token, _csrf)) = session::sessions(&state.config.data_dir).create_oidc(account.id, tag).await else {
        tracing::error!("no random numbers for a web mail session");
        return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED);
    };
    tracing::info!(user = %account.primary_address, "web mail OIDC sign-in");
    // The client reads its CSRF token from `GET /session` after the page loads.
    let dest = html_escape(&saved.dest);
    let html = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><meta name=\"robots\" content=\"noindex, nofollow\"><meta http-equiv=\"refresh\" content=\"0;url={dest}\"><title>Sign-in</title></head>\n<body><p><a href=\"{dest}\">Continue</a></p></body></html>\n"
    );
    let mut r = Response::new(Body::from(html));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    set_cookie(&mut r, &format!("{}={token}; Path=/mail/; HttpOnly; Secure; SameSite=Strict", session::COOKIE));
    clear_cookie(&mut r);
    r
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn destinations() {
        assert_eq!(safe_dest("/mail/?x=1"), "/mail/?x=1");
        for bad in ["//evil.example", "https://evil.example/", "/mail//evil", "/owa/", "/mail/\r\nX: y", "/mail/\\x", "mail", ""] {
            assert_eq!(safe_dest(bad), "/mail/", "{bad:?}");
        }
    }
}
