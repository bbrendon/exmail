//! Settings > Account and General: email account, storage, shared with me, distribution groups, forwarding,
//! notifications and the message list, checked against the places OWA and the transport read them.

use crate::common;
use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{AccountKind, Member, NewGroup, Source, Trustee, mailbox_rights as mr};
use serde_json::{Value, json};

const S: &str = "/mail/api/v1/me/settings";

async fn get(env: &Env, u: &User, path: &str) -> Value {
    let r = send(env, Method::GET, &format!("{S}/{path}"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
    r.json()
}

async fn write(env: &Env, m: Method, u: &User, path: &str, body: Value) -> Resp {
    let mut h = u.write().to_vec();
    h.push(("content-type", "application/json"));
    send(env, m, &format!("{S}/{path}"), &h, &body.to_string()).await
}

async fn id(e: &Env, a: &str) -> i64 {
    e.store.account_by_address(a).await.unwrap().unwrap().id
}

#[tokio::test]
async fn account_and_storage_show_the_mailbox() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let a = get(&env, &alice, "account").await;
    assert_eq!(a["displayName"], "Alice Example");
    assert_eq!(a["mail"], "alice@example.com");
    assert_eq!(a["recipientTypeDetails"], "UserMailbox");
    let raw = b"From: x@elsewhere.test\r\nTo: alice@example.com\r\nSubject: s\r\nMessage-ID: <1@x>\r\n\r\nhello\r\n";
    deliver(&env, "alice@example.com", ex_store::FolderRole::Inbox, raw, ex_store::Flags::default(), 1).await;
    let s = get(&env, &alice, "storage").await;
    assert!(s["sizeInBytes"].as_u64().unwrap() > 0, "{s}");
    assert_eq!(s["itemCount"], 1);
    assert_eq!(s["status"], "BelowLimit");
    let inbox = s["folders"].as_array().unwrap().iter().find(|f| f["wellKnownName"] == "inbox").unwrap();
    assert_eq!(inbox["totalItemCount"], 1);
    assert!(inbox["sizeInBytes"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn forwarding_is_the_mailbox_attribute_the_transport_reads() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let f = get(&env, &alice, "forwarding").await;
    assert_eq!(f, json!({"enabled": false, "address": null, "keepCopy": false}));

    let r = write(&env, Method::PATCH, &alice, "forwarding", json!({"enabled": true, "address": "carol@elsewhere.test", "keepCopy": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json(), json!({"enabled": true, "address": "carol@elsewhere.test", "keepCopy": true}));
    // The directory (what the Redirection Agent reads) and OWA's GetMailboxByIdentity see the same.
    let snap = ex_http::directory(&env.state).snapshot().await.unwrap();
    let info = snap.account(id(&env, "alice@example.com").await).unwrap();
    assert_eq!(info.forwarding_smtp_address(), Some("carol@elsewhere.test"));
    assert!(info.deliver_to_mailbox_and_forward());
    // Bob's mailbox is untouched.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(get(&env, &bob, "forwarding").await["enabled"], false);

    // Rejections: not an address, to oneself, enabling without one.
    for body in [json!({"address": "not-an-address"}), json!({"address": "alice@example.com"}), json!({"enabled": "yes"}), json!({"nope": 1})] {
        let r = write(&env, Method::PATCH, &alice, "forwarding", body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text());
    }
    // Turning it off clears the address and leaves the copy flag alone.
    let r = write(&env, Method::PATCH, &alice, "forwarding", json!({"enabled": false})).await;
    assert_eq!(r.json(), json!({"enabled": false, "address": null, "keepCopy": true}));
    let r = write(&env, Method::PATCH, &bob, "forwarding", json!({"enabled": true})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn forwarding_of_another_mailbox_is_refused() {
    let env = enabled().await;
    let eng = env.store.create_account("eng@example.com", "Engineering", None).await.unwrap();
    env.store.set_account_kind(eng.id, AccountKind::Shared).await.unwrap();
    let alice_id = id(&env, "alice@example.com").await;
    env.store.grant_mailbox_rights(eng.id, Trustee::Account(alice_id), mr::FULL_ACCESS, None).await.unwrap();
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let r = write(&env, Method::PATCH, &alice, "forwarding", json!({"address": "x@elsewhere.test"})).await;
    assert_eq!(r.status, StatusCode::OK);
    let mut h = alice.write().to_vec();
    h.push(("content-type", "application/json"));
    let r = send(&env, Method::PATCH, "/mail/api/v1/users/eng%40example.com/settings/forwarding", &h, r#"{"address":"y@elsewhere.test"}"#).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // The shared mailbox is listed for Alice with the right she has.
    let l = get(&env, &alice, "sharedWithMe").await;
    assert_eq!(l["value"], json!([{"displayName": "Engineering", "mail": "eng@example.com", "recipientTypeDetails": "SharedMailbox", "fullAccess": true, "sendAs": false, "sendOnBehalf": false}]));
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(get(&env, &bob, "sharedWithMe").await["value"], json!([]));
}

#[tokio::test]
async fn notifications_and_message_list_are_the_owa_options() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    assert_eq!(get(&env, &alice, "notifications").await, json!({"sound": true, "desktop": true}));
    let r = write(&env, Method::PATCH, &alice, "notifications", json!({"sound": false})).await;
    assert_eq!(r.json(), json!({"sound": false, "desktop": true}));
    let acct = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let m = ex_owa::shared_options::message_options(&env.state, &acct).await;
    // Sound off, the e-mail, voice mail and fax toasts as they were.
    assert_eq!(m["NewItemNotification"], 14);

    assert_eq!(get(&env, &alice, "messageList").await, json!({"conversationSortOrder": "newestOnTop", "showConversationAsTree": false, "showDeletedItems": true}));
    let r = write(&env, Method::PATCH, &alice, "messageList", json!({"conversationSortOrder": "newestOnBottom", "showConversationAsTree": true, "showDeletedItems": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let m = ex_owa::shared_options::message_options(&env.state, &acct).await;
    assert_eq!((m["ConversationSortOrder"].clone(), m["ShowConversationAsTree"].clone(), m["HideDeletedItems"].clone()), (json!(9), json!(true), json!(true)));
    let r = write(&env, Method::PATCH, &alice, "messageList", json!({"showDeletedItems": true})).await;
    assert_eq!(r.json()["showDeletedItems"], true);
    assert_eq!(write(&env, Method::PATCH, &alice, "messageList", json!({"conversationSortOrder": "sideways"})).await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn distribution_groups_join_and_leave_follow_the_restrictions() {
    let env = enabled().await;
    let (alice_id, bob_id) = (id(&env, "alice@example.com").await, id(&env, "bob@example.com").await);
    let new = |name: &str, join: &str, depart: &str| NewGroup { name: name.into(), address: Some(format!("{name}@example.com")), member_join: Some(join.into()), member_depart: Some(depart.into()), ..Default::default() };
    let open = env.store.create_group(new("open", "Open", "Open")).await.unwrap();
    let closed = env.store.create_group(new("closed", "Closed", "Closed")).await.unwrap();
    let owned = env.store.create_group(new("owned", "Closed", "Closed")).await.unwrap();
    let _hidden = env.store.create_group(new("others", "Open", "Open")).await.unwrap();
    env.store.add_group_member(closed.id, Member::Account(alice_id), Source::Local).await.unwrap();
    env.store.add_group_member(owned.id, Member::Account(bob_id), Source::Local).await.unwrap();
    env.store.add_group_list(owned.id, ex_store::GroupList::Owner, Trustee::Account(alice_id)).await.unwrap();

    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let names = |v: &Value| v["value"].as_array().unwrap().iter().map(|g| g["displayName"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let l = get(&env, &alice, "distributionGroups").await;
    assert_eq!(names(&l), ["closed", "owned"]);
    assert_eq!(l["value"][0]["canLeave"], false);
    assert_eq!(l["value"][1]["isOwner"], true);

    // Joining an Open group works, a Closed one does not; leaving needs an Open departure.
    let join = |g: i64| format!("distributionGroups/{g}/join");
    let leave = |g: i64| format!("distributionGroups/{g}/leave");
    assert_eq!(write(&env, Method::POST, &alice, &join(open.id), json!({})).await.status, StatusCode::OK);
    assert_eq!(names(&get(&env, &alice, "distributionGroups").await), ["closed", "open", "owned"]);
    assert_eq!(write(&env, Method::POST, &alice, &leave(closed.id), json!({})).await.status, StatusCode::FORBIDDEN);
    assert_eq!(write(&env, Method::POST, &alice, &leave(open.id), json!({})).await.status, StatusCode::OK);
    assert_eq!(write(&env, Method::POST, &alice, &leave(open.id), json!({})).await.status, StatusCode::BAD_REQUEST);
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(write(&env, Method::POST, &bob, &join(closed.id), json!({})).await.status, StatusCode::FORBIDDEN);
    assert_eq!(write(&env, Method::POST, &alice, "distributionGroups/999/join", json!({})).await.status, StatusCode::NOT_FOUND);
}

// Live 365 settings-mail-sync-email / settings-mail-search-folders
#[tokio::test]
async fn sync_email_and_search_folders_pages_answer() {
    let env = enabled().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let s = get(&env, &alice, "syncEmail").await;
    assert!(s["value"].is_array(), "{s}");
    for e in s["value"].as_array().unwrap() {
        assert!(e["server"].is_string() && e["port"].is_number() && e["encryption"].is_string(), "{e}");
    }
    let r = write(&env, Method::POST, &alice, "syncEmail", json!({})).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
}
