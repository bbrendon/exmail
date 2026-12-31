//! Duplicate delivery detection (the store's `DeliveredTo` table).

use chrono::{DateTime, TimeDelta, Utc};
use ex_store::{DuplicateScope, Error, Flags, FolderRole, Item, Result, Store};

fn message(id: &str, date: DateTime<Utc>, body: &str) -> Vec<u8> {
    let id = if id.is_empty() { String::new() } else { format!("Message-ID: <{id}>\r\n") };
    format!("From: a@remote.test\r\nTo: bob@example.com\r\nSubject: s\r\nDate: {}\r\n{id}\r\n{body}\r\n", date.to_rfc2822()).into_bytes()
}

async fn deliver(s: &Store, account: i64, folder: i64, raw: &[u8], scope: DuplicateScope) -> Result<Item> {
    s.deliver_message(account, folder, raw, Flags::default(), &[], false, scope).await
}

#[tokio::test]
async fn a_second_copy_is_refused_per_mailbox_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let bob = s.create_account("bob@example.com", "Bob", None).await.unwrap().id;
    let eve = s.create_account("eve@example.com", "Eve", None).await.unwrap().id;
    let inbox = s.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
    let junk = s.folder_by_role(bob, FolderRole::JunkEmail).await.unwrap().id;
    let eves = s.folder_by_role(eve, FolderRole::Inbox).await.unwrap().id;
    let now = Utc::now();
    let mailbox = DuplicateScope::Mailbox;

    deliver(&s, bob, inbox, &message("one@x", now, "first"), mailbox).await.unwrap();
    let before = s.modseq(bob).await.unwrap();
    // The copies differ, as the two of a message sent to a user and to a group do; the folder does not matter.
    for folder in [inbox, junk] {
        assert!(matches!(deliver(&s, bob, folder, &message("one@x", now, "second"), mailbox).await, Err(Error::DuplicateDelivery)));
    }
    assert_eq!(s.modseq(bob).await.unwrap(), before, "clients see no change");
    assert_eq!(s.items(bob, inbox).await.unwrap().len(), 1);
    assert!(s.items(bob, junk).await.unwrap().is_empty());
    let gc = s.collect_garbage(std::time::Duration::ZERO).await.unwrap();
    assert_eq!(gc.deleted, 1, "the file of the refused copy");

    // Another mailbox, Message-ID or Date is another delivery; so is every message without a Message-ID.
    deliver(&s, eve, eves, &message("one@x", now, "first"), mailbox).await.unwrap();
    deliver(&s, bob, inbox, &message("two@x", now, "first"), mailbox).await.unwrap();
    deliver(&s, bob, inbox, &message("one@x", now + TimeDelta::seconds(1), "first"), mailbox).await.unwrap();
    for _ in 0..2 {
        deliver(&s, bob, inbox, &message("", now, "no id"), mailbox).await.unwrap();
    }
    // What a client stores itself is no delivery.
    s.append_message(bob, inbox, &message("one@x", now, "first"), Flags::default(), &[], None).await.unwrap();
    assert_eq!(s.items(bob, inbox).await.unwrap().len(), 6);
}

#[tokio::test]
async fn a_deleted_message_is_still_remembered_until_its_date_is_seven_days_old() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let bob = s.create_account("bob@example.com", "Bob", None).await.unwrap().id;
    let inbox = s.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
    let now = Utc::now();
    let raw = message("one@x", now, "x");
    let mailbox = DuplicateScope::Mailbox;
    let item = deliver(&s, bob, inbox, &raw, mailbox).await.unwrap();
    s.delete_item(bob, item.id).await.unwrap();
    assert_eq!(s.clean_delivered_to(now + TimeDelta::days(6)).await.unwrap(), 0);
    assert!(matches!(deliver(&s, bob, inbox, &raw, mailbox).await, Err(Error::DuplicateDelivery)));
    assert_eq!(s.clean_delivered_to(now + TimeDelta::days(8)).await.unwrap(), 1);
    deliver(&s, bob, inbox, &raw, mailbox).await.unwrap();
    // Dated more than seven days ahead: never remembered.
    for _ in 0..2 {
        deliver(&s, bob, inbox, &message("far@x", now + TimeDelta::days(8), "x"), mailbox).await.unwrap();
    }
}

#[tokio::test]
async fn folders_of_a_public_folder_mailbox_are_apart() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("pf@example.com", "PF", None).await.unwrap().id;
    let one = s.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let two = s.folder_by_role(a, FolderRole::Archive).await.unwrap().id;
    let raw = message("one@x", Utc::now(), "x");
    deliver(&s, a, one, &raw, DuplicateScope::Folder).await.unwrap();
    deliver(&s, a, two, &raw, DuplicateScope::Folder).await.unwrap();
    assert!(matches!(deliver(&s, a, two, &raw, DuplicateScope::Folder).await, Err(Error::DuplicateDelivery)));
}

#[tokio::test(flavor = "multi_thread")]
async fn copies_that_arrive_at_once_are_stored_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let bob = s.create_account("bob@example.com", "Bob", None).await.unwrap().id;
    let inbox = s.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
    let now = Utc::now();
    let tasks: Vec<_> = (0..8)
        .map(|i| {
            let s = s.clone();
            tokio::spawn(async move { deliver(&s, bob, inbox, &message("one@x", now, &i.to_string()), DuplicateScope::Mailbox).await.is_ok() })
        })
        .collect();
    let mut stored = 0;
    for t in tasks {
        stored += usize::from(t.await.unwrap());
    }
    assert_eq!((stored, s.items(bob, inbox).await.unwrap().len()), (1, 1));
}
