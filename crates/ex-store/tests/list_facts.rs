//! The side table a message list sorts and filters on: rows follow the content they were read from.

use ex_store::{Flags, FolderRole, ListFacts, ListQuery, Store};

fn mime(subject: &str) -> Vec<u8> {
    format!("From: Carol <carol@example.net>\r\nTo: alice@example.com\r\nSubject: {subject}\r\n\r\nHello.\r\n").into_bytes()
}

#[tokio::test]
async fn facts_are_kept_until_the_content_changes() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("alice@example.com", "Alice", None).await.unwrap();
    let b = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let one = s.append_message(a.id, inbox.id, &mime("one"), Flags::default(), &[], None).await.unwrap();
    let two = s.append_message(a.id, inbox.id, &mime("two"), Flags::SEEN, &[], None).await.unwrap();

    // Both are pending; another mailbox sees none of them.
    let pending = s.list_pending(a.id, inbox.id, 10).await.unwrap();
    assert_eq!(pending.len(), 2);
    assert!(s.list_pending(b.id, inbox.id, 10).await.unwrap().is_empty());
    assert!(s.list_rows(b.id, inbox.id, ListQuery::default(), &[]).await.unwrap().is_empty());
    assert_eq!(s.list_pending_after(one.id, 10).await.unwrap().iter().map(|p| p.0).collect::<Vec<_>>(), [two.id]);

    let facts = ListFacts { from_name: "Carol".into(), importance: 2, has_attachments: true, recipients: "alice@example.com".into(), ..Default::default() };
    let rows: Vec<_> = pending.iter().map(|(id, blob)| (*id, blob.clone(), facts.clone())).collect();
    s.put_list_facts(&rows).await.unwrap();
    // Facts of other content than the message has now are not taken.
    s.put_list_facts(&[(one.id, "00".repeat(32), ListFacts { from_name: "stale".into(), ..Default::default() })]).await.unwrap();
    assert!(s.list_pending(a.id, inbox.id, 10).await.unwrap().is_empty());
    let all = s.list_rows(a.id, inbox.id, ListQuery { subject: true, size: true, ..Default::default() }, &[]).await.unwrap();
    assert!(all.iter().all(|r| r.known && r.from_name == "Carol" && r.importance == 2 && r.has_attachments && r.size > 0), "{all:?}");

    // Unread only, and unread or one of the kept ids.
    let unread = ListQuery { unread: true, ..Default::default() };
    let ids = |v: Vec<ex_store::ListRow>| v.into_iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(ids(s.list_rows(a.id, inbox.id, unread, &[]).await.unwrap()), [one.id]);
    assert_eq!(ids(s.list_rows(a.id, inbox.id, unread, &[two.id]).await.unwrap()).len(), 2);

    // A flag change keeps the row.
    s.set_flags(a.id, one.id, Flags::SEEN, None).await.unwrap();
    assert!(s.list_pending(a.id, inbox.id, 10).await.unwrap().is_empty());
}
