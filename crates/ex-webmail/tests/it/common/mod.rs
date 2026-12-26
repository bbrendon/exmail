//! The harness of the web mail tests: the real request handler on a temp-dir store with two accounts.
#![allow(dead_code)]

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};
use ex_core::Config;
use ex_http::AppState;
use ex_store::{Flags, FolderRole, Store};
use http_body_util::BodyExt;
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

pub struct Env {
    pub dir: tempfile::TempDir,
    pub app: Router,
    pub store: Store,
    /// The server state (for calls into other protocols, e.g. EWS, on the same mailboxes).
    pub state: AppState,
}

pub async fn enabled() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {data:?}\n[webmail]\nenabled = true\n"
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

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub async fn send(env: &Env, method: Method, uri: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut b = Request::builder().method(method).uri(uri).header("host", "mail.example.com");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = env.app.clone().oneshot(b.body(Body::from(body.to_owned())).unwrap()).await.unwrap();
    let (parts, body) = resp.into_parts();
    Resp { status: parts.status, headers: parts.headers, body: body.collect().await.unwrap().to_bytes().to_vec() }
}

/// A signed-in user: the `Cookie` value and the CSRF token.
pub struct User {
    pub cookie: String,
    pub csrf: String,
}

impl User {
    /// Headers of a GET.
    pub fn get(&self) -> [(&str, &str); 1] {
        [("cookie", self.cookie.as_str())]
    }
    /// Headers of a request that changes something (cookie and CSRF token).
    pub fn write(&self) -> [(&str, &str); 2] {
        [("cookie", self.cookie.as_str()), ("x-csrf-token", self.csrf.as_str())]
    }
}

pub async fn login(env: &Env, user: &str, pw: &str) -> User {
    let body = serde_json::json!({ "username": user, "password": pw }).to_string();
    let r = send(env, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let cookie = r.headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    User { cookie, csrf: r.json()["csrfToken"].as_str().unwrap().to_owned() }
}

pub fn chrono_at(minute: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap()
}

/// Appends a message to a folder of `user`, received `minute` minutes after a fixed instant.
pub async fn deliver(env: &Env, user: &str, role: FolderRole, raw: &[u8], flags: Flags, minute: i64) -> ex_store::Item {
    let acct = env.store.account_by_address(user).await.unwrap().unwrap();
    let f = env.store.folder_by_role(acct.id, role).await.unwrap();
    env.store.append_message(acct.id, f.id, raw, flags, &[], Some(chrono_at(minute))).await.unwrap()
}
