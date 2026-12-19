//! `LastModifiedTime` is the stored modification time of the item, not its delivery time.

use crate::tests::{call, env};
use ex_store::{Flags, FolderRole, MessageUpdate};

const PINNED: &str = "2020-09-13T12:26:40Z";
const PINNED_MS: i64 = 1_600_000_000_000;

const MSG: &[u8] = b"From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: modtime\r\nMessage-ID: <m1@remote.test>\r\n\r\nbody\r\n";

#[tokio::test]
async fn item_last_modified_time_follows_the_item() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let item = store.append_message(a.id, inbox.id, MSG, Flags(0), &[], None).await.unwrap();
    store.set_item_times(a.id, item.id, Some(PINNED_MS), Some(PINNED_MS)).await.unwrap();
    let id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false }, item.id);
    let get = format!(
        r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:LastModifiedTime"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
    );
    let pinned = format!("<t:LastModifiedTime>{PINNED}</t:LastModifiedTime>");
    assert!(call(&e, &get).await.1.contains(&pinned));
    store.set_flags(a.id, item.id, Flags::SEEN, None).await.unwrap();
    assert!(call(&e, &get).await.1.contains(&pinned), "a read flip is not a modification");
    store.update_message(a.id, item.id, MessageUpdate { subject: Some("changed".into()), ..Default::default() }).await.unwrap();
    let text = call(&e, &get).await.1;
    assert!(text.contains("<t:LastModifiedTime>") && !text.contains(PINNED), "a change moves it: {text}");
}

/// The latest modification time of the items.
#[tokio::test]
async fn conversation_last_modified_time_is_the_latest_modification() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let item = store.append_message(a.id, inbox.id, MSG, Flags(0), &[], None).await.unwrap();
    store.set_item_times(a.id, item.id, Some(PINNED_MS), Some(PINNED_MS)).await.unwrap();
    let find = r#"<m:FindConversation><m:ConversationShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="conversation:LastModifiedTime"/></t:AdditionalProperties></m:ConversationShape><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId></m:FindConversation>"#;
    let pinned = format!("<t:LastModifiedTime>{PINNED}</t:LastModifiedTime>");
    assert!(call(&e, find).await.1.contains(&pinned));
    store.set_flags(a.id, item.id, Flags::SEEN, None).await.unwrap();
    assert!(call(&e, find).await.1.contains(&pinned), "a read flip is not a modification");
    store.update_message(a.id, item.id, MessageUpdate { subject: Some("modtime".into()), keywords: Some(vec!["Blue".into()]), ..Default::default() }).await.unwrap();
    let text = call(&e, find).await.1;
    assert!(text.contains("<t:LastModifiedTime>") && !text.contains(PINNED), "{text}");
}
