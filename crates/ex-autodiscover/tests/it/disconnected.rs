//! A disabled or removed mailbox is not found by Autodiscover (analysis/124).

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::{Disconnect, Store};
use std::sync::Arc;
use tower::ServiceExt;

async fn pox(app: &Router, user: &str, pw: &str, email: &str) -> (StatusCode, String) {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006"><Request><EMailAddress>{email}</EMailAddress><AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema></Request></Autodiscover>"#
    );
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}")));
    let req = Request::builder().method("POST").uri("/autodiscover/autodiscover.xml").header("authorization", auth).header("content-type", "text/xml").body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn a_disconnected_mailbox_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let config: Config = toml::from_str(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n",
        dir.path().display()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account("eve@example.com", "Eve", Some(&ex_auth::hash_password("pw"))).await.unwrap();
    let bob = store.create_account("bob@example.com", "Bob", Some(&ex_auth::hash_password("pw"))).await.unwrap().id;
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    async fn h(State(s): State<AppState>, req: Request) -> Response {
        ex_autodiscover::handle(s, req).await
    }
    let app = Router::new().fallback(h).with_state(state);
    let (s, body) = pox(&app, "eve@example.com", "pw", "bob@example.com").await;
    assert!(s == StatusCode::OK && body.contains("Bob"), "{s} {body}");
    store.disconnect_mailbox(bob, Disconnect::Remove).await.unwrap();
    let (s, after) = pox(&app, "eve@example.com", "pw", "bob@example.com").await;
    let (_, unknown) = pox(&app, "eve@example.com", "pw", "nobody@example.com").await;
    assert_eq!(s, StatusCode::OK, "{after}");
    assert!(!after.contains("Bob"), "{after}");
    let strip = |x: &str| x.split("ErrorCode").nth(1).map(str::to_owned);
    assert_eq!(strip(&after), strip(&unknown), "{after}\n{unknown}");
    assert_eq!(pox(&app, "bob@example.com", "pw", "bob@example.com").await.0, StatusCode::UNAUTHORIZED);
}
