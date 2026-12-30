//! OWA sign-in through an OpenID Connect provider (`[oidc]`, for example Authentik). Not part of an approved
//! add-on that is off unless the section exists, and then only replaces the redirect an unauthenticated request gets
//! with a redirect to the provider.
//!
//! Flow: an unauthenticated GET goes to the authorization endpoint (code flow, PKCE S256). `state`, `nonce`, the PKCE
//! verifier and the requested URL travel in a short-lived signed cookie. The callback checks the state, exchanges the
//! code, validates the ID token (RS256 / ES256 against the provider's JWKS, `iss`, `aud`, `exp`, `iat`, `nonce`), finds
//! the mailbox by the configured claim and then issues the same session cookies as the forms logon
//! ([`session::issue`]), flagged [`session::FLAG_OIDC`] so that logoff ends the provider's session too.

use crate::{Req, html_escape, logon, redirect, session};
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use ex_core::config::Oidc;
use ex_http::oidc::{self as shared, ExchangeError, Mapped, meta, same};
use std::time::Duration;

/// Cookie holding the signed login state (path-limited to the callback).
const STATE_COOKIE: &str = "OwaOidcState";
const STATE_PATH: &str = "/owa/oidc";
/// Where the provider sends the browser back to.
pub(crate) const CALLBACK_PATH: &str = "/owa/oidc/callback";
/// How long a login may take (state cookie lifetime).
const STATE_TTL_SECS: u64 = 600;
/// Fewest time between two JWKS downloads caused by unknown key ids.
fn jwks_min_refetch() -> Duration {
    if cfg!(test) { Duration::ZERO } else { shared::JWKS_MIN_REFETCH }
}
const MAX_PARAM_LEN: usize = 2048;
const MAX_DEST_LEN: usize = 1024;

pub(crate) fn config(r: &Req) -> Option<&Oidc> {
    r.state.config.oidc.as_ref()
}

// ------------------------------------------------------------------------------------------------ pages

/// The page shown when the sign-in cannot be completed. Says nothing about why (the reason is in the log).
fn error_page(status: StatusCode, message: &str) -> Response {
    let html = format!(
        "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.0 Transitional//EN\">\n<html>\n<head>\n<meta http-equiv=\"Content-Type\" content=\"text/html; CHARSET=utf-8\">\n<meta name=\"Robots\" content=\"NOINDEX, NOFOLLOW\">\n<title>Outlook</title>\n</head>\n<body class=\"owaLgnBdy\">\n<div class=\"signInHeader\">Outlook</div>\n<div id=\"signInErrorDiv\" class=\"signInError\" role=\"alert\" tabIndex=\"0\">{}</div>\n<div class=\"signInEnter\"><a href=\"/owa/\">Try again</a></div>\n</body>\n</html>\n",
        html_escape(message)
    );
    let mut resp = Response::new(Body::from(html));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(header::EXPIRES, HeaderValue::from_static("-1"));
    h.insert("X-Frame-Options", HeaderValue::from_static("SAMEORIGIN"));
    resp
}

const MSG_FAILED: &str = "We couldn't sign you in. Please try again.";
const MSG_NO_MAILBOX: &str = "Your account doesn't have a mailbox in this organization.";

fn failure(status: StatusCode, message: &str) -> Response {
    let mut resp = error_page(status, message);
    clear_state_cookie(&mut resp);
    resp
}

fn clear_state_cookie(resp: &mut Response) {
    logon::add_cookie(resp, &format!("{STATE_COOKIE}=; path={STATE_PATH}; expires=Thu, 01 Jan 1970 00:00:00 GMT; secure; HttpOnly; SameSite=Lax"));
}

// ------------------------------------------------------------------------------------------------ flow

fn redirect_uri(r: &Req) -> String {
    format!("{}{CALLBACK_PATH}", ex_http::oauth::trusted_base(&r.state.config, &r.state.accepted_domains().names(), Some(&r.host)))
}

/// A request target that may be redirected to after sign-in: an absolute path on this host (no `//`, no backslash, no
/// control characters). Anything else becomes the OWA root.
fn safe_dest(dest: &str) -> String {
    let ok = dest.starts_with('/')
        && !dest.starts_with("//")
        && !dest.starts_with("/\\")
        && dest.len() <= MAX_DEST_LEN
        && !dest.chars().any(|c| c.is_control() || c == '\\' || c == '\u{7f}');
    if ok { dest.to_owned() } else { "/owa/".to_owned() }
}

/// `[oidc] owa_no_passwords`: the provider is the only way into `/owa/`.
pub(crate) fn no_passwords(r: &Req) -> bool {
    config(r).is_some_and(|c| c.owa_no_passwords)
}

/// The answer to a forms logon post when `owa_no_passwords` is on.
pub(crate) fn refuse_password() -> Response {
    tracing::info!(client = ?ex_http::proxy::current_client(), "OWA forms logon refused: owa_no_passwords is on");
    redirect(StatusCode::FOUND, "/owa/")
}

/// An unauthenticated request: the redirect to the provider's authorization endpoint, with the state cookie. Boxed here, not by the
/// callers: its state would otherwise take stack in every request of `/owa/` (test `calendar_calls_fit_in_a_small_stack`).
pub(crate) fn start<'a>(r: &'a Req, dest: &'a str) -> std::pin::Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
    Box::pin(start_sign_in(r, dest))
}

async fn start_sign_in(r: &Req, dest: &str) -> Response {
    let Some(cfg) = config(r) else { return error_page(StatusCode::NOT_FOUND, MSG_FAILED) };
    let m = match meta(cfg).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, "OIDC provider unavailable at sign-in start");
            return error_page(StatusCode::SERVICE_UNAVAILABLE, MSG_FAILED);
        }
    };
    let (state, nonce, verifier) = shared::new_login();
    let url = shared::authorization_url(cfg, &m, &redirect_uri(r), &state, &nonce, &verifier);
    let dest = safe_dest(dest);
    let key = r.key();
    let token = session::seal(&key, "oidc-state", &format!("{}|{state}|{nonce}|{verifier}|{dest}", session::now() + STATE_TTL_SECS));
    let mut resp = redirect(StatusCode::FOUND, &url);
    logon::add_cookie(&mut resp, &format!("{STATE_COOKIE}={token}; path={STATE_PATH}; max-age={STATE_TTL_SECS}; secure; HttpOnly; SameSite=Lax"));
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    resp
}

/// `GET /owa/oidc/callback`.
pub(crate) async fn callback(r: &Req) -> Response {
    let Some(cfg) = config(r) else { return error_page(StatusCode::NOT_FOUND, MSG_FAILED) };
    let (code, state) = (r.query("code"), r.query("state"));
    if let Some(e) = r.query("error") {
        tracing::warn!(error = %e.chars().take(64).collect::<String>(), "OIDC provider returned an error");
        return failure(StatusCode::FORBIDDEN, MSG_FAILED);
    }
    let (Some(code), Some(state)) = (code, state) else { return failure(StatusCode::BAD_REQUEST, MSG_FAILED) };
    if code.len() > MAX_PARAM_LEN || state.len() > MAX_PARAM_LEN || code.is_empty() {
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    }
    let key = r.key();
    let Some(saved) = r.cookie(STATE_COOKIE).and_then(|c| session::open(&key, "oidc-state", &c)) else {
        tracing::info!("OIDC callback without a valid state cookie");
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    };
    let mut it = saved.splitn(5, '|');
    let (Some(exp), Some(want_state), Some(nonce), Some(verifier), Some(dest)) = (it.next().and_then(|v| v.parse::<u64>().ok()), it.next(), it.next(), it.next(), it.next())
    else {
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    };
    if exp <= session::now() {
        tracing::info!("OIDC callback after the state expired");
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    }
    if !same(want_state, &state) {
        tracing::warn!("OIDC callback with a state that does not match the cookie");
        return failure(StatusCode::BAD_REQUEST, MSG_FAILED);
    }
    let m = match meta(cfg).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, "OIDC discovery failed at callback");
            return failure(StatusCode::BAD_GATEWAY, MSG_FAILED);
        }
    };
    let id_token = match shared::exchange_code(cfg, &m, &code, &redirect_uri(r), verifier).await {
        Ok(t) => t,
        Err(ExchangeError::Secret) => return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED),
        Err(ExchangeError::Token) => return failure(StatusCode::BAD_GATEWAY, MSG_FAILED),
    };
    let claims = match shared::validate_id_token(cfg, &m, &id_token, nonce, session::now(), jwks_min_refetch()).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "OIDC ID token refused");
            return failure(StatusCode::FORBIDDEN, MSG_FAILED);
        }
    };
    let account = match shared::account_for_claims(&r.state, cfg, &claims).await {
        Mapped::Account(a) => a,
        Mapped::StoreError => return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED),
        Mapped::NoMailbox => return failure(StatusCode::FORBIDDEN, MSG_NO_MAILBOX),
    };
    let tag = match session::current_tag(&r.state.store, &account).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!(error = %e, "store error in the OIDC sign-in");
            return failure(StatusCode::INTERNAL_SERVER_ERROR, MSG_FAILED);
        }
    };
    tracing::info!(user = %account.primary_address, "OIDC sign-in");
    // Same session as the forms logon of a private computer.
    let flags = session::FLAG_PRIVATE | session::FLAG_OIDC;
    let o = &r.state.config.owa;
    let life = session::lifetime_secs(flags, o.private_timeout_minutes, o.public_timeout_minutes, false);
    let target = format!("{}{}", ex_http::oauth::trusted_base(&r.state.config, &r.state.accepted_domains().names(), Some(&r.host)), safe_dest(dest));
    let mut resp = redirect(StatusCode::FOUND, &target.replace('\n', "%0A"));
    for (n, v) in session::issue(&key, account.id, &tag, flags, life) {
        logon::add_cookie(&mut resp, &format!("{n}={v}; path=/; secure; HttpOnly"));
    }
    clear_state_cookie(&mut resp);
    resp
}

/// The provider's `end_session_endpoint` URL for a logoff, when it has one.
pub(crate) async fn logoff_url(r: &Req) -> Option<String> {
    shared::logoff_url(config(r)?).await
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn destinations() {
        assert_eq!(safe_dest("/owa/?path=/mail"), "/owa/?path=/mail");
        for bad in ["//evil.example", "https://evil.example/", "/\\evil.example", "/owa/\r\nX: y", "owa", ""] {
            assert_eq!(safe_dest(bad), "/owa/", "{bad:?}");
        }
    }
}
