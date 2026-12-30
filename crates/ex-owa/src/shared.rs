//! What the other web front end that sits behind the same forms logon (`/ecp`, crate `ex-ecp`) reuses from OWA.
//!
//! Both virtual directories are behind the same `FbaModule` of the front end, so the cookies, the redirect
//! to the logon page and the session renewal are the OWA ones. Nothing here changes what `/owa` does.

use crate::{Req, session};
use axum::{
    http::{HeaderMap, Method},
    response::Response,
};
use ex_http::AppState;
use ex_store::Account;

/// A request that passed the logon check (cookies or HTTP authentication).
pub struct Authed {
    pub account: Account,
    /// Set when the request came with valid logon cookies.
    pub session: Option<session::Session>,
    /// The request is something the user did, which renews the session.
    pub user_activity: bool,
}

/// `FbaModule` for a request that is not under `/owa`: the account of the logon cookies (or of the `Authorization`
/// header), or the answer the front end gives without them (redirect to the logon form for a GET, 440 otherwise).
pub async fn authenticate(state: &AppState, method: &Method, path: &str, query: &str, host: &str, headers: &HeaderMap) -> Result<Authed, Response> {
    let r = Req {
        state: state.clone(),
        method: method.clone(),
        path: path.to_owned(),
        lpath: path.to_ascii_lowercase().trim_end_matches('/').to_owned(),
        query: query.to_owned(),
        headers: headers.clone(),
        host: host.to_owned(),
        scheme: "https",
    };
    crate::authenticate(&r).await.map(|a| Authed { account: a.account, session: a.session, user_activity: crate::adfs::is_user_activity(&r) })
}

/// The `Set-Cookie` values that renew the logon cookies once half of their lifetime has passed (`FbaModule` re-issue).
pub fn renewal_cookies(state: &AppState, a: &Authed) -> Vec<String> {
    let Some(s) = a.session.as_ref().filter(|s| s.flags & session::FLAG_ADFS == 0 && a.user_activity) else { return Vec::new() };
    let o = &state.config.owa;
    let life = session::lifetime_secs(s.flags, o.private_timeout_minutes, o.public_timeout_minutes, false);
    if !s.needs_reissue(life) {
        return Vec::new();
    }
    let key = session::key(&state.config.data_dir);
    session::issue(&key, a.account.id, &s.pwtag, s.flags, life)
        .into_iter()
        .map(|(n, v)| format!("{n}={v}; path=/; secure; HttpOnly"))
        .collect()
}

/// The server's signing key (same file as the logon cookies).
pub fn key(state: &AppState) -> Vec<u8> {
    session::key(&state.config.data_dir)
}

/// A signed token: `base64(payload).mac` bound to `domain`.
pub fn seal(key: &[u8], domain: &str, payload: &str) -> String {
    session::seal(key, domain, payload)
}

/// The payload of a token made by [`seal`] with the same key and domain.
pub fn open(key: &[u8], domain: &str, token: &str) -> Option<String> {
    session::open(key, domain, token)
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    session::now()
}

/// `HttpResponse.Redirect`: 302 with the "Object moved" body.
pub fn redirect(to: &str) -> Response {
    crate::redirect(axum::http::StatusCode::FOUND, to)
}

/// `Set-Cookie` values that end the logon (`FbaModule.RemoveCadataCookies`, as the logoff answer of OWA sends them).
pub fn logoff_cookies() -> Vec<String> {
    ["cadata", "cadataKey", "cadataIV", "cadataSig", "cadataTTL"]
        .iter()
        .map(|n| format!("{n}=; expires=Sun, 22-Dec-1996 04:35:25 GMT; path=/;SameSite=None; secure"))
        .collect()
}
