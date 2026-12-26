//! A disabled or removed mailbox can't be opened over the webmail (analysis/124).

use axum::http::{Method, StatusCode};
use crate::common::*;
use ex_store::Disconnect;

#[tokio::test]
async fn a_disconnected_mailbox_cannot_be_opened() {
    let env = enabled().await;
    let user = login(&env, "bob@example.com", "bob-pw").await;
    let r = send(&env, Method::GET, "/mail/api/v1/session", &user.get(), "").await;
    assert_eq!(r.status, StatusCode::OK);
    let bob = env.store.account_by_address("bob@example.com").await.unwrap().unwrap().id;
    env.store.disconnect_mailbox(bob, Disconnect::Disable).await.unwrap();
    let r = send(&env, Method::GET, "/mail/api/v1/session", &user.get(), "").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
    let body = serde_json::json!({ "username": "bob@example.com", "password": "bob-pw" }).to_string();
    let r = send(&env, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], &body).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
}
