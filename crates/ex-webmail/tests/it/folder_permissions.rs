//! "Sharing and permissions" of a mail folder: `/me/mailFolders/{id}/permissions` writes the folder's permission table
//! (the one EWS and MAPI read), and the sign-in sessions are kept in the data directory's own database.

use crate::common;
use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{AccountKind, Trustee, folder_rights as fr};
use serde_json::{Value, json};

async fn call(e: &Env, u: &User, m: Method, path: &str, body: Option<Value>) -> Resp {
    let mut h = u.write().to_vec();
    h.push(("content-type", "application/json"));
    send(e, m, &format!("/mail/api/v1{path}"), &h, &body.map(|b| b.to_string()).unwrap_or_default()).await
}

async fn inbox(e: &Env, account: &str) -> i64 {
    let a = e.store.account_by_address(account).await.unwrap().unwrap();
    e.store.folder_by_role(a.id, ex_store::FolderRole::Inbox).await.unwrap().id
}

#[tokio::test]
async fn mail_folder_permissions_use_exchange_levels_and_the_shared_table() {
    let e = enabled().await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let url = "/me/mailFolders/inbox/permissions";
    let list = call(&e, &alice, Method::GET, url, None).await.json();
    assert!(list["value"].as_array().unwrap().iter().all(|v| v["kind"] != "user"));
    // A fresh folder lists Default and Anonymous with level None (Exchange always lists them).
    assert_eq!(list["value"][0]["id"], "default");
    assert_eq!(list["value"][0]["role"], "none");
    assert_eq!(list["value"][1]["id"], "anonymous");
    assert_eq!(list["value"][1]["role"], "none");
    // Exchange `FolderPermissionContext`: no entry is `MemberRights.None`, so "Folder visible" is off for Default.
    assert_eq!(list["value"][0]["rights"]["folderVisible"], false);
    assert_eq!(list["allowedRoles"][0], "owner");

    // A level: the stored rights are Exchange's role mask, as EWS and MAPI read them.
    let r = call(&e, &alice, Method::POST, url, Some(json!({"emailAddress": {"address": "bob@example.com"}, "role": "publishingEditor"}))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["role"], "publishingEditor");
    let bob = e.store.account_by_address("bob@example.com").await.unwrap().unwrap();
    let f = inbox(&e, "alice@example.com").await;
    let acl = e.store.folder_acl(f).await.unwrap();
    assert!(acl.iter().any(|a| a.trustee == Trustee::Account(bob.id) && a.rights == fr::ROLE_PUBLISHING_EDITOR));
    // Twice is a conflict; a change is a PATCH.
    assert_eq!(call(&e, &alice, Method::POST, url, Some(json!({"emailAddress": {"address": "bob@example.com"}, "role": "reviewer"}))).await.status, StatusCode::CONFLICT);
    let r = call(&e, &alice, Method::PATCH, &format!("{url}/bob@example.com"), Some(json!({"role": "reviewer"}))).await.json();
    assert_eq!(r["role"], "reviewer");
    assert_eq!(r["rights"]["read"], "fullDetails");
    // Custom: check boxes.
    let custom = json!({"role": "custom", "rights": {"folderVisible": true, "createItems": true, "read": "fullDetails", "edit": "own", "delete": "all"}});
    let r = call(&e, &alice, Method::PATCH, &format!("{url}/bob@example.com"), Some(custom)).await.json();
    assert_eq!(r["role"], "custom");
    let want = fr::VISIBLE | fr::CREATE | fr::READ_ANY | fr::EDIT_OWNED | fr::DELETE_ANY | fr::DELETE_OWNED;
    assert_eq!(e.store.folder_acl(f).await.unwrap().iter().find(|a| a.trustee == Trustee::Account(bob.id)).unwrap().rights, want);
    // Default is listed, can be set to None, cannot be removed.
    e.store.set_folder_ace(f, Trustee::Default, fr::ROLE_NONE).await.unwrap();
    let list = call(&e, &alice, Method::GET, url, None).await.json();
    assert_eq!(list["value"][0]["id"], "default");
    assert_eq!(list["value"][0]["role"], "none");
    // A stored Folder visible (0x400) is shown as stored: level None, box ticked.
    assert_eq!(list["value"][0]["rights"]["folderVisible"], true);
    assert_eq!(call(&e, &alice, Method::DELETE, &format!("{url}/default"), None).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(call(&e, &alice, Method::PATCH, &format!("{url}/default"), Some(json!({"role": "reviewer"}))).await.status, StatusCode::OK);
    // Bad input.
    for bad in [json!({"emailAddress": {"address": "nobody@example.com"}, "role": "editor"}), json!({"emailAddress": {"address": "alice@example.com"}, "role": "editor"}), json!({"emailAddress": {"address": "bob@example.com"}, "role": "freeBusyRead"}), json!({"emailAddress": {"address": "bob@example.com"}, "role": "custom", "rights": {"edit": "sometimes"}})] {
        assert!(call(&e, &alice, Method::POST, url, Some(bad)).await.status.is_client_error());
    }
    // Remove.
    assert_eq!(call(&e, &alice, Method::DELETE, &format!("{url}/bob@example.com"), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(call(&e, &alice, Method::DELETE, &format!("{url}/bob@example.com"), None).await.status, StatusCode::NOT_FOUND);
    // Bob cannot reach Alice's folder through his own session: the id is his own mailbox's.
    let b = login(&e, "bob@example.com", "bob-pw").await;
    assert_eq!(call(&e, &b, Method::GET, &format!("/me/mailFolders/{f}/permissions"), None).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn full_access_sessions_cannot_change_folder_permissions() {
    let e = enabled().await;
    let eng = e.store.create_account("eng@example.com", "Engineering", None).await.unwrap();
    e.store.set_account_kind(eng.id, AccountKind::Shared).await.unwrap();
    let alice = e.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    e.store.grant_mailbox_rights(eng.id, Trustee::Account(alice.id), ex_store::mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let a = login(&e, "alice@example.com", "alice-pw").await;
    let url = "/users/eng%40example.com/mailFolders/inbox/permissions";
    assert_eq!(call(&e, &a, Method::GET, url, None).await.status, StatusCode::OK);
    let r = call(&e, &a, Method::POST, url, Some(json!({"emailAddress": {"address": "bob@example.com"}, "role": "reviewer"}))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(call(&e, &a, Method::DELETE, &format!("{url}/bob@example.com"), None).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn signing_out_ends_the_stored_session_and_the_token_is_not_on_disk() {
    let e = enabled().await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    assert_eq!(send(&e, Method::GET, "/mail/api/v1/me", &alice.get(), "").await.status, StatusCode::OK);
    let token = alice.cookie.split_once('=').unwrap().1.to_owned();
    let dir = e.dir.path().join("data/webmail");
    assert!(dir.join("sessions.db").exists());
    for f in std::fs::read_dir(&dir).unwrap() {
        let bytes = std::fs::read(f.unwrap().path()).unwrap();
        assert!(!bytes.windows(token.len()).any(|w| w == token.as_bytes()), "token in clear");
    }
    assert_eq!(call(&e, &alice, Method::DELETE, "/session", None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(send(&e, Method::GET, "/mail/api/v1/me", &alice.get(), "").await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_flag_reminder_is_stored_as_the_reminder_properties_of_the_message() {
    let e = enabled().await;
    let alice = login(&e, "alice@example.com", "alice-pw").await;
    let raw = b"From: bob@example.com\r\nTo: alice@example.com\r\nSubject: remind\r\nMessage-ID: <rem@x>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\r\nhi\r\n";
    let item = deliver(&e, "alice@example.com", ex_store::FolderRole::Inbox, raw, ex_store::Flags::default(), 0).await;
    let acct = e.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let url = format!("/me/messages/{}", item.id);
    let r = call(&e, &alice, Method::PATCH, &url, Some(json!({"flag": {"flagStatus": "flagged"}, "reminderDateTime": {"dateTime": "2026-12-20T09:00:00", "timeZone": "UTC"}}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let n = e.store.item_overlay(acct.id, item.id).await.unwrap().len();
    let r = call(&e, &alice, Method::PATCH, &url, Some(json!({"reminderDateTime": null}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(e.store.item_overlay(acct.id, item.id).await.unwrap().len(), n - 3);
}
