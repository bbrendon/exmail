//! The additional modern web mail client at `/mail/`.
//!
//! Not part of an owner-approved addition (analysis/94-webmail-plan.md) that runs next to the Exchange
//! clone's `/owa/` on the same mailboxes. Nothing here changes how any Exchange virtual directory behaves.
//!
//! * `/mail/api/v1/...`: a small JSON API shaped like Microsoft Graph's mail resources ([`api`], [`messages`]), and
//!   a Server-Sent Events stream of mailbox changes ([`events`]).
//! * `/mail/assets/...`: owner-provided files from `[webmail] assets_dir` ([`files`]).
//! * everything else under `/mail/`: the embedded front-end bundle, with the single-page-app fallback to
//!   `index.html` ([`files`]).
//!
//! The server routes `/mail/` here only when `[webmail] enabled` ([`claims`]); otherwise the path is not routed at
//! all and answers exactly as it did before this crate existed.

/// `Ok` value, or return the error answer.
macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

mod access;
mod account;
mod api;
mod calendar;
mod categories;
mod compose;
mod conversations;
mod event;
mod events;
mod files;
mod focused;
mod folders;
mod junk;
mod mailboxes;
mod messages;
mod oidc;
mod people;
mod contactlists;
mod receipts;
mod retention;
mod rules;
mod schedule;
mod search;
mod searchfolders;
mod session;
mod settings;
mod tasks;
mod sharing;
mod sweep;
mod viewconfig;
mod view;

pub use view::spawn_list_index;

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_core::Config;
use ex_http::AppState;

/// The virtual directory, as the cookie path and every link use it.
pub const VDIR: &str = "/mail";

/// True when this request belongs to the web mail client: `[webmail] enabled` and the first path segment is
/// `mail` (any case; a differently cased path is redirected to `/mail/`). False leaves routing as it was.
pub fn claims(config: &Config, path: &str) -> bool {
    config.webmail.enabled && first_segment(path).eq_ignore_ascii_case("mail")
}

fn first_segment(path: &str) -> &str {
    path.trim_start_matches('/').split('/').next().unwrap_or("")
}

/// Handles a request under `/mail`. Called only for paths [`claims`] accepted; a disabled client answers like an
/// unrouted path anyway (defence in depth).
pub async fn handle(state: AppState, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if !claims(&state.config, &path) {
        return not_routed();
    }
    // `claims` checked that the first segment is the four ASCII letters `mail`, in some case.
    let rest = path.trim_start_matches('/').get(4..).unwrap_or("");
    // The session cookie's path is case-sensitive (`/mail/`): send other spellings, and `/mail` itself, there.
    if !path.starts_with("/mail/") {
        let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
        let target = if rest.is_empty() { format!("{VDIR}/{query}") } else { format!("{VDIR}{rest}{query}") };
        return redirect(&target);
    }
    let (parts, body) = req.into_parts();
    if rest.starts_with("/auth/") {
        let r = oidc::handle(&state, &parts, &rest["/auth".len()..]).await;
        return secure_headers(r);
    }
    if rest == "/api" || rest.starts_with("/api/") {
        let mut r = api::handle(&state, parts, body, &rest["/api".len()..]).await;
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return secure_headers(r);
    }
    secure_headers(files::serve(&state, &parts.method, rest).await)
}

/// What an unrouted path answers (IIS: no virtual directory and no file there): an empty 404 with only `Server`.
fn not_routed() -> Response {
    let mut r = StatusCode::NOT_FOUND.into_response();
    r.headers_mut().insert(header::SERVER, HeaderValue::from_static("Microsoft-IIS/10.0"));
    r
}

fn redirect(target: &str) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::MOVED_PERMANENTLY;
    match HeaderValue::from_str(target) {
        Ok(v) => {
            r.headers_mut().insert(header::LOCATION, v);
            r
        }
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

/// Headers on every answer of the client: no MIME sniffing, no framing, no referrer to other sites.
fn secure_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    r
}
