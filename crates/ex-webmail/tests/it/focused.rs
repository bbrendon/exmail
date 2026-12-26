//! Focused / Other through the web mail API: the list filter (messages and conversations), PATCH and "Always move"
//! overrides, the per-mailbox switch and the Other tab's unread count.

use crate::common;

use axum::http::{Method, StatusCode};
use common::*;
use ex_store::{Flags, FolderRole};
use serde_json::{Value, json};

const INBOX: &str = "/mail/api/v1/me/mailFolders/inbox";
const A: &str = "alice@example.com";

fn mail(from: &str, subject: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: {A}\r\nSubject: {subject}\r\nMessage-ID: <{}@example.net>\r\n\r\nbody\r\n", subject.replace(' ', ".")).into_bytes()
}

fn subjects(v: &Value) -> Vec<String> {
    v["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap().to_owned()).collect()
}

async fn list(env: &Env, u: &User, kind: &str, class: Option<&str>) -> Value {
    let f = class.map(|c| format!("&$filter=inferenceClassification%20eq%20%27{c}%27")).unwrap_or_default();
    let r = send(env, Method::GET, &format!("{INBOX}/{kind}?$top=50{f}"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()
}

#[tokio::test]
async fn lists_filter_by_class_and_patch_moves_a_message() {
    let env = enabled().await;
    let u = login(&env, A, "alice-pw").await;
    deliver(&env, A, FolderRole::Inbox, &mail("Carol <carol@example.net>", "Hello"), Flags::default(), 1).await;
    let news = deliver(&env, A, FolderRole::Inbox, &mail("News <news@shop.example>", "Weekly deals"), Flags::default(), 2).await;
    env.store.set_item_classification(news.account_id, news.id, Some(true)).await.unwrap();

    assert_eq!(subjects(&list(&env, &u, "messages", Some("focused")).await), ["Hello"]);
    assert_eq!(subjects(&list(&env, &u, "messages", Some("other")).await), ["Weekly deals"]);
    assert_eq!(subjects(&list(&env, &u, "messages", None).await), ["Weekly deals", "Hello"]);
    let other = list(&env, &u, "messages", Some("other")).await;
    assert_eq!(other["value"][0]["inferenceClassification"], "other");
    // Conversation view takes the same filter.
    assert_eq!(list(&env, &u, "conversations", Some("other")).await["value"].as_array().unwrap().len(), 1);
    assert_eq!(list(&env, &u, "conversations", Some("focused")).await["value"][0]["message"]["subject"], "Hello");
    // Anything but that filter is refused.
    let r = send(&env, Method::GET, &format!("{INBOX}/messages?$filter=isRead%20eq%20true"), &u.get(), "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // The Other tab's unread count is on the Inbox.
    assert_eq!(send(&env, Method::GET, INBOX, &u.get(), "").await.json()["unreadOtherItemCount"], 1);

    // Move to Focused (what the context menu's "Move to Focused" does), and back.
    let r = send(&env, Method::PATCH, &format!("/mail/api/v1/me/messages/{}", news.id), &u.write(), &json!({ "inferenceClassification": "focused" }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inferenceClassification"], "focused");
    assert!(list(&env, &u, "messages", Some("other")).await["value"].as_array().unwrap().is_empty());
    assert_eq!(send(&env, Method::GET, INBOX, &u.get(), "").await.json()["unreadOtherItemCount"], 0);
    let r = send(&env, Method::PATCH, &format!("/mail/api/v1/me/messages/{}", news.id), &u.write(), &json!({ "inferenceClassification": "sideways" }).to_string()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn always_move_stores_an_override_and_moves_the_senders_messages() {
    let env = enabled().await;
    let u = login(&env, A, "alice-pw").await;
    deliver(&env, A, FolderRole::Inbox, &mail("Carol <carol@example.net>", "Hello"), Flags::default(), 1).await;
    deliver(&env, A, FolderRole::Inbox, &mail("News <news@shop.example>", "Deals one"), Flags::default(), 2).await;
    deliver(&env, A, FolderRole::Inbox, &mail("News <news@shop.example>", "Deals two"), Flags::default(), 3).await;
    // Another sender whose address merely contains the first one's.
    deliver(&env, A, FolderRole::Inbox, &mail("Joe <joenews@shop.example>", "Not the same"), Flags::default(), 5).await;
    deliver(&env, "bob@example.com", FolderRole::Inbox, &mail("News <news@shop.example>", "Bob's deals"), Flags::default(), 4).await;

    let body = json!({ "classifyAs": "other", "senderEmailAddress": { "address": "News@Shop.example" } }).to_string();
    let r = send(&env, Method::POST, "/mail/api/v1/me/inferenceClassification/overrides", &u.write(), &body).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(subjects(&list(&env, &u, "messages", Some("other")).await), ["Deals two", "Deals one"]);
    assert_eq!(subjects(&list(&env, &u, "messages", Some("focused")).await), ["Not the same", "Hello"]);
    // Exchange's storage: the Inbox's `Inference.Classification.Overrides` stream configuration (a FAI message).
    let inbox = env.store.folder_by_role(env.store.account_by_address(A).await.unwrap().unwrap().id, FolderRole::Inbox).await.unwrap();
    let fai = env.store.items_filtered(inbox.account_id, inbox.id, Some(true)).await.unwrap();
    assert!(fai.iter().any(|i| i.item_class == "IPM.Configuration.Inference.Classification.Overrides"));
    let all = send(&env, Method::GET, "/mail/api/v1/me/inferenceClassification/overrides", &u.get(), "").await.json();
    assert_eq!(all["value"][0]["id"], "news@shop.example");
    assert_eq!(all["value"][0]["classifyAs"], "other");
    // Bob's mailbox is untouched.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert!(list(&env, &bob, "messages", Some("other")).await["value"].as_array().unwrap().is_empty());

    let r = send(&env, Method::DELETE, "/mail/api/v1/me/inferenceClassification/overrides/news%40shop.example", &u.write(), "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let all = send(&env, Method::GET, "/mail/api/v1/me/inferenceClassification/overrides", &u.get(), "").await.json();
    assert!(all["value"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn the_focused_inbox_switch_is_per_mailbox() {
    let env = enabled().await;
    let u = login(&env, A, "alice-pw").await;
    async fn page(env: &Env, u: &User) -> Value {
        send(env, Method::GET, "/mail/api/v1/me/settings/layout", &u.get(), "").await.json()
    }
    assert_eq!(page(&env, &u).await["focusedInbox"], true, "on by default");
    let r = send(&env, Method::PATCH, "/mail/api/v1/me/settings/layout", &u.write(), &json!({ "focusedInbox": false }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(page(&env, &u).await["focusedInbox"], false);
    // Exchange's storage: the Inbox's dictionary configuration `Inference.FocusedInbox`, as EWS reads it.
    let account = env.store.account_by_address(A).await.unwrap().unwrap();
    let req = r#"<m:GetUserConfiguration xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types"><m:UserConfigurationName Name="Inference.FocusedInbox"><t:DistinguishedFolderId Id="inbox"/></m:UserConfigurationName><m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties></m:GetUserConfiguration>"#;
    let out = ex_ews::run_operation(env.state.clone(), account, "Exchange2016", req.as_bytes()).await.unwrap();
    let out = out.clone();
    assert!(out.contains("Inference.IsFocusedInboxDefaultOn") && out.contains("false"), "{out}");
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(page(&env, &bob).await["focusedInbox"], true);
}

/// Pinned messages come first within a Focused / Other view, and the paging still covers each message once.
#[tokio::test]
async fn pinned_messages_lead_inside_the_class_filter() {
    let env = enabled().await;
    let u = login(&env, A, "alice-pw").await;
    let mut ids = vec![];
    for (i, (from, subj)) in [("Carol <carol@example.net>", "F1"), ("Dan <dan@example.net>", "F2"), ("News <news@shop.example>", "O1"), ("Ads <ads@shop.example>", "O2"), ("Ads <ads@shop.example>", "O3")].into_iter().enumerate() {
        let it = deliver(&env, A, FolderRole::Inbox, &mail(from, subj), Flags::default(), i as i64 + 1).await;
        if subj.starts_with('O') {
            env.store.set_item_classification(it.account_id, it.id, Some(true)).await.unwrap();
        }
        ids.push(it.id);
    }
    // Pin the oldest of each class.
    for id in [ids[0], ids[2]] {
        let r = send(&env, Method::PATCH, &format!("/mail/api/v1/me/messages/{id}"), &u.write(), r#"{"isPinned":true}"#).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    assert_eq!(subjects(&list(&env, &u, "messages", Some("focused")).await), ["F1", "F2"]);
    assert_eq!(subjects(&list(&env, &u, "messages", Some("other")).await), ["O1", "O3", "O2"]);
    let page = send(&env, Method::GET, &format!("{INBOX}/messages?$top=2&$skip=1&$filter=inferenceClassification%20eq%20%27other%27"), &u.get(), "").await.json();
    assert_eq!(subjects(&page), ["O3", "O2"]);
}
