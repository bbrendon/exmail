//! Deferred delivery through EWS: a message with `PidTagDeferredSendTime` (0x3FEF) ahead of now stays in the Outbox
//! until then.

use crate::tests::{Env, call_as, codes, env};
use chrono::{DateTime, Utc};
use ex_store::FolderRole;

const A: &str = "alice@example.test";
const B: &str = "bob@example.test";

async fn account(e: &Env, address: &str) -> i64 {
    e.state.store.account_by_address(address).await.unwrap().unwrap().id
}

async fn count(e: &Env, address: &str, role: FolderRole) -> usize {
    let a = account(e, address).await;
    let f = e.state.store.folder_by_role(a, role).await.unwrap().id;
    e.state.store.items(a, f).await.unwrap().len()
}

fn ext(at: DateTime<Utc>) -> String {
    format!(
        r#"<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x3FEF" PropertyType="SystemTime"/><t:Value>{}</t:Value></t:ExtendedProperty>"#,
        at.format("%Y-%m-%dT%H:%M:%SZ")
    )
}

async fn create(e: &Env, disposition: &str, at: DateTime<Utc>) {
    let (_, text, d) = call_as(
        e,
        A,
        &format!(
            r#"<m:CreateItem MessageDisposition="{disposition}"><m:Items><t:Message><t:Subject>later</t:Subject><t:Body BodyType="Text">x</t:Body>{}<t:BccRecipients><t:Mailbox><t:EmailAddress>{B}</t:EmailAddress></t:Mailbox></t:BccRecipients></t:Message></m:Items></m:CreateItem>"#,
            ext(at)
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_and_save_copy_with_a_deferred_time_is_held_then_sent() {
    let e = env().await;
    let at = Utc::now() + chrono::Duration::hours(1);
    create(&e, "SendAndSaveCopy", at).await;
    assert_eq!(count(&e, A, FolderRole::Outbox).await, 1);
    assert_eq!(count(&e, A, FolderRole::SentItems).await, 0);
    assert_eq!(ex_smtp::deferred::send_due(&e.state, Utc::now()).await, 0);
    assert_eq!(count(&e, B, FolderRole::Inbox).await, 0);
    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::minutes(1)).await, 1);
    assert_eq!(count(&e, B, FolderRole::Inbox).await, 1, "the Bcc recipient got it");
    assert_eq!(count(&e, A, FolderRole::Outbox).await, 0);
    assert_eq!(count(&e, A, FolderRole::SentItems).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_only_keeps_no_copy_and_a_deleted_hold_is_cancelled() {
    let e = env().await;
    let at = Utc::now() + chrono::Duration::hours(1);
    create(&e, "SendOnly", at).await;
    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::minutes(1)).await, 1);
    assert_eq!(count(&e, B, FolderRole::Inbox).await, 1);
    assert_eq!(count(&e, A, FolderRole::SentItems).await, 0);

    create(&e, "SendAndSaveCopy", at).await;
    let a = account(&e, A).await;
    let outbox = e.state.store.folder_by_role(a, FolderRole::Outbox).await.unwrap().id;
    let id = e.state.store.items(a, outbox).await.unwrap()[0].id;
    e.state.store.purge_item(a, id).await.unwrap();
    assert_eq!(ex_smtp::deferred::send_due(&e.state, at + chrono::Duration::minutes(1)).await, 0);
    assert_eq!(count(&e, B, FolderRole::Inbox).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_past_deferred_time_sends_at_once() {
    let e = env().await;
    create(&e, "SendAndSaveCopy", Utc::now() - chrono::Duration::hours(1)).await;
    assert_eq!(count(&e, A, FolderRole::Outbox).await, 0);
    assert_eq!(count(&e, A, FolderRole::SentItems).await, 1);
}
