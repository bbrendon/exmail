//! Another mailbox opened by a user with FullAccess: `/mail/api/v1/users/{address}/...` and `GET /mail/api/v1/mailboxes`.

use crate::common;
use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{AccountKind, Flags, FolderRole, Member, NewGroup, Source, Trustee, mailbox_rights as mr};
use serde_json::json;

const RAW: &[u8] = b"From: carol@elsewhere.test\r\nTo: eng@example.com\r\nSubject: for engineering\r\nMessage-ID: <e1@elsewhere.test>\r\n\r\nhello\r\n";
const ENG: &str = "/mail/api/v1/users/eng%40example.com";

async fn id(e: &Env, a: &str) -> i64 {
    e.store.account_by_address(a).await.unwrap().unwrap().id
}

/// Alice, Bob and the shared mailbox `eng@`, with one message in its Inbox.
async fn env() -> (Env, i64) {
    let e = enabled().await;
    let eng = e.store.create_account("eng@example.com", "Engineering", None).await.unwrap();
    e.store.set_account_kind(eng.id, AccountKind::Shared).await.unwrap();
    deliver(&e, "eng@example.com", FolderRole::Inbox, RAW, Flags::default(), 1).await;
    (e, eng.id)
}

async fn grant(e: &Env, mailbox: i64, user: &str, rights: u32) {
    let u = id(e, user).await;
    e.store.grant_mailbox_rights(mailbox, Trustee::Account(u), rights, None).await.unwrap();
}

async fn inbox_subjects(e: &Env, base: &str, u: &User) -> Vec<String> {
    let r = send(e, Method::GET, &format!("{base}/mailFolders/inbox/messages"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap().to_owned()).collect()
}

async fn post(e: &Env, uri: &str, u: &User, body: serde_json::Value) -> Resp {
    let mut h = u.write().to_vec();
    h.push(("content-type", "application/json"));
    send(e, Method::POST, uri, &h, &body.to_string()).await
}

#[tokio::test]
async fn full_access_through_a_group_lists_and_opens_the_mailbox() {
    let (e, eng) = env().await;
    let g = e.store.create_group(NewGroup { name: "Engineers".into(), ..Default::default() }).await.unwrap();
    let alice_id = id(&e, "alice@example.com").await;
    e.store.add_group_member(g.id, Member::Account(alice_id), Source::Local).await.unwrap();
    e.store.grant_mailbox_rights(eng, Trustee::Group(g.id), mr::FULL_ACCESS, None).await.unwrap();

    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let r = send(&e, Method::GET, "/mail/api/v1/mailboxes", &alice.get(), "").await;
    assert_eq!(r.json()["value"], json!([{"displayName": "Engineering", "mail": "eng@example.com"}]));
    let r = send(&e, Method::GET, ENG, &alice.get(), "").await;
    assert_eq!(r.json()["mail"], "eng@example.com");
    assert_eq!(inbox_subjects(&e, ENG, &alice).await, ["for engineering"]);
    // Her own mailbox stays her own.
    assert!(inbox_subjects(&e, "/mail/api/v1/me", &alice).await.is_empty());
    let r = send(&e, Method::GET, "/mail/api/v1/session", &alice.get(), "").await;
    assert_eq!(r.json()["user"]["mail"], "alice@example.com");
    // Its event stream.
    use tower::ServiceExt;
    let req = axum::http::Request::get(format!("{ENG}/notifications")).header("cookie", &alice.cookie).body(axum::body::Body::empty()).unwrap();
    let r = e.app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
}

#[tokio::test]
async fn without_full_access_every_address_answers_the_same() {
    let (e, eng) = env().await;
    // SendAs alone does not open a mailbox.
    grant(&e, eng, "bob@example.com", mr::SEND_AS).await;
    let bob = login(&e, "bob@example.com", "bob-pw").await;
    let r = send(&e, Method::GET, "/mail/api/v1/mailboxes", &bob.get(), "").await;
    assert_eq!(r.json()["value"], json!([]));
    let mut answers = Vec::new();
    for who in ["eng%40example.com", "alice@example.com", "nobody@example.com", "x", "%ff"] {
        for path in ["", "/mailFolders", "/mailFolders/inbox/messages", "/notifications", "/events", "/mailboxSettings"] {
            let r = send(&e, Method::GET, &format!("/mail/api/v1/users/{who}{path}"), &bob.get(), "").await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{who}{path}");
            answers.push(r.text());
        }
    }
    assert!(answers.windows(2).all(|w| w[0] == w[1]));
    // Not signed in, and a change without the CSRF token.
    assert_eq!(send(&e, Method::GET, &format!("{ENG}/mailFolders"), &[], "").await.status, StatusCode::UNAUTHORIZED);
    grant(&e, eng, "alice@example.com", mr::FULL_ACCESS).await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    assert_eq!(send(&e, Method::POST, &format!("{ENG}/mailFolders/inbox/markAllAsRead"), &alice.get(), "").await.status, StatusCode::FORBIDDEN);
    // A right taken away counts from the next request on.
    assert_eq!(inbox_subjects(&e, ENG, &alice).await.len(), 1);
    let a = id(&e, "alice@example.com").await;
    e.store.revoke_mailbox_rights(eng, Trustee::Account(a), mr::FULL_ACCESS).await.unwrap();
    assert_eq!(send(&e, Method::GET, &format!("{ENG}/mailFolders"), &alice.get(), "").await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn sending_needs_the_users_own_right_to_send() {
    let (e, eng) = env().await;
    grant(&e, eng, "alice@example.com", mr::FULL_ACCESS).await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let to_bob = |s: &str| json!({"subject": s, "body": {"contentType": "text", "content": "x"}, "toRecipients": [{"emailAddress": {"address": "bob@example.com"}}]});
    let bob_inbox = || async {
        let b = id(&e, "bob@example.com").await;
        let f = e.store.folder_by_role(b, FolderRole::Inbox).await.unwrap();
        e.store.items(b, f.id).await.unwrap()
    };

    // FullAccess alone: no message, no later message, no meeting.
    let r = post(&e, &format!("{ENG}/sendMail"), &alice, json!({"message": to_bob("denied")})).await;
    assert_eq!((r.status, r.json()["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("ErrorSendAsDenied")), "{}", r.text());
    let mut later = to_bob("denied later");
    later["deferredSendTime"] = json!((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339());
    let d = post(&e, &format!("{ENG}/messages"), &alice, later.clone()).await;
    assert_eq!(d.status, StatusCode::CREATED, "{}", d.text());
    let send_later = format!("{ENG}/messages/{}/send", d.json()["id"].as_str().unwrap());
    assert_eq!(post(&e, &send_later, &alice, json!({})).await.status, StatusCode::FORBIDDEN);
    assert_eq!(post(&e, &format!("{ENG}/events"), &alice, json!({})).await.status, StatusCode::FORBIDDEN);
    // A read receipt goes out as the mailbox too; refusing to send one needs no right to send.
    let asks = b"From: bob@example.com\r\nTo: eng@example.com\r\nSubject: confirm\r\nDisposition-Notification-To: bob@example.com\r\nMessage-ID: <rr@example.com>\r\n\r\nhi\r\n";
    let m = deliver(&e, "eng@example.com", FolderRole::Inbox, asks, Flags(0).with(Flags::READ_RECEIPT_PENDING), 2).await;
    let receipt = format!("{ENG}/messages/{}/sendReadReceipt", m.id);
    let r = post(&e, &receipt, &alice, json!({"send": true})).await;
    assert_eq!((r.status, r.json()["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("ErrorSendAsDenied")), "{}", r.text());
    assert_eq!(post(&e, &receipt, &alice, json!({"send": false})).await.status, StatusCode::NO_CONTENT);
    assert!(bob_inbox().await.is_empty());

    // On behalf: Alice is named as the sender; still not as the mailbox itself.
    grant(&e, eng, "alice@example.com", mr::SEND_ON_BEHALF).await;
    let r = post(&e, &format!("{ENG}/sendMail"), &alice, json!({"message": to_bob("on behalf")})).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let got = bob_inbox().await;
    let raw = String::from_utf8(e.store.item_content(&got[0]).await.unwrap()).unwrap();
    assert!(raw.contains("eng@example.com") && raw.lines().any(|l| l.starts_with("Sender:") && l.contains("alice@example.com")), "{raw}");
    assert_eq!(post(&e, &send_later, &alice, json!({})).await.status, StatusCode::FORBIDDEN);

    // SendAs: from the mailbox, with the copy in its Sent Items.
    grant(&e, eng, "alice@example.com", mr::SEND_AS).await;
    let r = post(&e, &format!("{ENG}/sendMail"), &alice, json!({"message": to_bob("as eng")})).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let got = bob_inbox().await;
    let last = got.iter().find(|i| i.subject == "as eng").unwrap();
    let raw = String::from_utf8(e.store.item_content(last).await.unwrap()).unwrap();
    assert!(!raw.lines().any(|l| l.starts_with("Sender:") && l.contains("alice")), "{raw}");
    let sent = e.store.folder_by_role(eng, FolderRole::SentItems).await.unwrap();
    assert_eq!(e.store.items(eng, sent.id).await.unwrap().len(), 2);
    assert_eq!(post(&e, &send_later, &alice, json!({})).await.status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn the_client_page_is_served_below_an_address() {
    let e = enabled().await;
    for p in ["/mail/eng@example.com", "/mail/eng@example.com/", "/mail/eng%40example.com/inbox/id/5"] {
        let r = send(&e, Method::GET, p, &[], "").await;
        assert_eq!(r.status, StatusCode::OK, "{p}");
        assert!(r.headers["content-type"].to_str().unwrap().starts_with("text/html"), "{p}");
    }
    assert_eq!(send(&e, Method::GET, "/mail/static/missing@2x.js", &[], "").await.status, StatusCode::NOT_FOUND);
}

/// The From field: `GET /sendAs` lists the user's own address and the mailboxes with SendAs / SendOnBehalf, and a
/// draft whose `from` is one of them goes out from it (the transport refuses the others).
#[tokio::test]
async fn the_from_field_offers_and_sends_as_the_mailboxes_the_user_may_send_as() {
    let (e, eng) = env().await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let list = || async { send(&e, Method::GET, "/mail/api/v1/sendAs", &alice.get(), "").await.json()["value"].clone() };
    let own = list().await;
    assert_eq!(own.as_array().unwrap().len(), 1);
    assert_eq!(own[0]["mail"], "alice@example.com");

    grant(&e, eng, "alice@example.com", mr::SEND_AS).await;
    let v = list().await;
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert_eq!((v[1]["mail"].as_str(), v[1]["kind"].as_str()), (Some("eng@example.com"), Some("sendAs")));

    let draft = json!({"subject": "from eng", "from": {"emailAddress": {"address": "eng@example.com", "name": "Engineering"}}, "body": {"contentType": "text", "content": "x"}, "toRecipients": [{"emailAddress": {"address": "bob@example.com"}}]});
    let r = post(&e, "/mail/api/v1/me/messages", &alice, draft).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["from"]["emailAddress"]["address"], "eng@example.com");
    let id = r.json()["id"].as_str().unwrap().to_owned();
    let r = post(&e, &format!("/mail/api/v1/me/messages/{id}/send"), &alice, json!({})).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let b = self::id(&e, "bob@example.com").await;
    let f = e.store.folder_by_role(b, FolderRole::Inbox).await.unwrap();
    let got = e.store.items(b, f.id).await.unwrap();
    let raw = String::from_utf8(e.store.item_content(&got[0]).await.unwrap()).unwrap();
    assert!(raw.lines().any(|l| l.starts_with("From:") && l.contains("eng@example.com")), "{raw}");

    // Without the right the transport refuses.
    let bob = login(&e, "bob@example.com", "bob-pw").await;
    let draft = json!({"subject": "forged", "from": {"emailAddress": {"address": "eng@example.com"}}, "toRecipients": [{"emailAddress": {"address": "alice@example.com"}}]});
    let r = post(&e, "/mail/api/v1/me/messages", &bob, draft).await;
    let id = r.json()["id"].as_str().unwrap().to_owned();
    let r = post(&e, &format!("/mail/api/v1/me/messages/{id}/send"), &bob, json!({})).await;
    assert_eq!((r.status, r.json()["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("ErrorSendAsDenied")), "{}", r.text());
}
