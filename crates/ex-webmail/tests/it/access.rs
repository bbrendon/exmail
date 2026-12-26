//! Web mail follows `OWAEnabled` (exmail's own decision; web mail is not part of Exchange).

use crate::common;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::*;
use ex_directory::casmailbox;
use ex_store::{Flags, FolderRole, Trustee, mailbox_rights as mr};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

const CODE: &str = "ErrorWebAccessDisabled";
const RAW: &[u8] = b"From: carol@elsewhere.test\r\nTo: alice@example.com\r\nSubject: hi\r\nMessage-ID: <a1@elsewhere.test>\r\n\r\nhello\r\n";

async fn id(e: &Env, a: &str) -> i64 {
    e.store.account_by_address(a).await.unwrap().unwrap().id
}

async fn turn(e: &Env, who: &str, owa: bool) {
    let account = id(e, who).await;
    let mut s = casmailbox::edit(&e.store, account).await.unwrap();
    s.owa = owa;
    casmailbox::save(&e.store, account, &s).await.unwrap();
}

async fn sign_in(e: &Env, pw: &str) -> Resp {
    let body = json!({ "username": "alice@example.com", "password": pw }).to_string();
    send(e, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], &body).await
}

fn refused(r: &Resp) {
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], CODE);
}

async fn next_chunk(body: &mut Body) -> String {
    let f = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame()).await.expect("a chunk");
    f.map(|f| String::from_utf8_lossy(&f.unwrap().into_data().unwrap()).into_owned()).unwrap_or_default()
}

async fn events(e: &Env, uri: &str, cookie: &str) -> Body {
    let req = Request::get(uri).header("cookie", cookie).body(Body::empty()).unwrap();
    let r = e.app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let mut body = r.into_body();
    assert!(next_chunk(&mut body).await.contains("event: ready"));
    body
}

#[tokio::test]
async fn turned_off_before_sign_in() {
    let e = enabled().await;
    turn(&e, "alice@example.com", false).await;
    let r = sign_in(&e, "alice-pw").await;
    refused(&r);
    assert!(r.headers.get("set-cookie").is_none(), "no session starts");
    assert!(r.json()["error"]["message"].as_str().unwrap().contains("turned off"));
    // A wrong password says nothing about the switch.
    let r = sign_in(&e, "wrong").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Other switches and other users do not matter.
    let alice = id(&e, "alice@example.com").await;
    let mut s = casmailbox::edit(&e.store, alice).await.unwrap();
    (s.owa, s.active_sync, s.mapi, s.ecp) = (true, false, false, false);
    casmailbox::save(&e.store, alice, &s).await.unwrap();
    turn(&e, "bob@example.com", false).await;
    assert_eq!(sign_in(&e, "alice-pw").await.status, StatusCode::OK);
}

#[tokio::test]
async fn turned_off_during_a_session_and_on_again() {
    let e = enabled().await;
    let item = deliver(&e, "alice@example.com", FolderRole::Inbox, RAW, Flags::default(), 1).await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let mut stream = events(&e, "/mail/api/v1/events", &alice.cookie).await;
    turn(&e, "alice@example.com", false).await;
    let inbox = "/mail/api/v1/me/mailFolders/inbox/messages".to_owned();
    let gets = [
        "/mail/api/v1/session".to_owned(),
        "/mail/api/v1/me".to_owned(),
        "/mail/api/v1/events".to_owned(),
        "/mail/api/v1/mailboxes".to_owned(),
        "/mail/api/v1/nothing".to_owned(),
        inbox.clone(),
        format!("/mail/api/v1/me/messages/{}", item.id),
        format!("/mail/api/v1/me/messages/{}/$value", item.id),
        format!("/mail/api/v1/me/messages/{}/attachments/1/$value", item.id),
    ];
    for uri in &gets {
        refused(&send(&e, Method::GET, uri, &alice.get(), "").await);
    }
    let mut h = alice.write().to_vec();
    h.push(("content-type", "application/json"));
    let body = json!({ "message": { "subject": "x", "toRecipients": [{ "emailAddress": { "address": "bob@example.com" } }] } }).to_string();
    refused(&send(&e, Method::POST, "/mail/api/v1/me/sendMail", &h, &body).await);
    // The open stream ends at the next change instead of reporting it.
    deliver(&e, "alice@example.com", FolderRole::Inbox, RAW, Flags::default(), 2).await;
    assert_eq!(next_chunk(&mut stream).await, "event: signedOut\ndata: {}\n\n");
    assert_eq!(next_chunk(&mut stream).await, "");
    // On again: the same session works.
    turn(&e, "alice@example.com", true).await;
    for uri in ["/mail/api/v1/session", inbox.as_str()] {
        assert_eq!(send(&e, Method::GET, uri, &alice.get(), "").await.status, StatusCode::OK, "{uri}");
    }
}

#[tokio::test]
async fn signing_out_still_works_and_needs_our_own_page() {
    let e = enabled().await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    turn(&e, "alice@example.com", false).await;
    let cross = [("cookie", alice.cookie.as_str()), ("sec-fetch-site", "cross-site")];
    refused(&send(&e, Method::DELETE, "/mail/api/v1/session", &cross, "").await);
    let r = send(&e, Method::DELETE, "/mail/api/v1/session", &alice.get(), "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    turn(&e, "alice@example.com", true).await;
    assert_eq!(send(&e, Method::GET, "/mail/api/v1/session", &alice.get(), "").await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_opened_mailbox_has_its_own_switch() {
    let e = enabled().await;
    let (alice_id, bob_id) = (id(&e, "alice@example.com").await, id(&e, "bob@example.com").await);
    e.store.grant_mailbox_rights(bob_id, Trustee::Account(alice_id), mr::FULL_ACCESS, None).await.unwrap();
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let base = "/mail/api/v1/users/bob%40example.com";
    let mut stream = events(&e, &format!("{base}/notifications"), &alice.cookie).await;
    turn(&e, "bob@example.com", false).await;
    refused(&send(&e, Method::GET, base, &alice.get(), "").await);
    refused(&send(&e, Method::GET, &format!("{base}/mailFolders/inbox/messages"), &alice.get(), "").await);
    deliver(&e, "bob@example.com", FolderRole::Inbox, RAW, Flags::default(), 1).await;
    assert!(next_chunk(&mut stream).await.contains("signedOut"));
    // Her own mailbox is open to her.
    assert_eq!(send(&e, Method::GET, "/mail/api/v1/me", &alice.get(), "").await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_switch_that_cannot_be_read_refuses() {
    let e = enabled().await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    e.store.set_config(id(&e, "alice@example.com").await, "casmailbox.client", Some(&json!("not the switches"))).await.unwrap();
    for r in [send(&e, Method::GET, "/mail/api/v1/me", &alice.get(), "").await, sign_in(&e, "alice-pw").await] {
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.text());
    }
}

#[tokio::test]
async fn compose_is_bounded_by_the_senders_own_send_size() {
    let e = enabled().await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let mut h = alice.write().to_vec();
    h.push(("content-type", "application/json"));
    let big = json!({ "message": { "subject": "big", "body": { "contentType": "text", "content": "x".repeat(20 << 10) },
        "toRecipients": [{ "emailAddress": { "address": "bob@example.com" } }] } })
    .to_string();
    // No limit of her own: the organization's (10 MB) lets it through.
    let r = send(&e, Method::POST, "/mail/api/v1/me/sendMail", &h, &big).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let alice_id = id(&e, "alice@example.com").await;
    e.store.set_attr(alice_id, ex_directory::mailboxlimits::MAX_SEND, "8192", ex_store::Source::Local).await.unwrap();
    for uri in ["/mail/api/v1/me/sendMail", "/mail/api/v1/me/messages"] {
        let body = if uri.ends_with("sendMail") { big.clone() } else { serde_json::from_str::<serde_json::Value>(&big).unwrap()["message"].to_string() };
        let r = send(&e, Method::POST, uri, &h, &body).await;
        assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{uri}: {}", r.text());
    }
    // Her own limit above the organization's wins too.
    let org = ex_directory::transport::config::TransportConfig { max_send_size: Some(8192), ..Default::default() };
    ex_directory::transport::config::save(&e.store, &org).await.unwrap();
    e.store.set_attr(alice_id, ex_directory::mailboxlimits::MAX_SEND, "1048576", ex_store::Source::Local).await.unwrap();
    let r = send(&e, Method::POST, "/mail/api/v1/me/sendMail", &h, &big).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
}
