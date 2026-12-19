//! `Store::set_flags_many` does what one `set_flags` per item does, in one transaction.

use ex_store::{Flags, FolderRole, Store};

const MSG: &[u8] = b"From: A <a@example.com>\r\nTo: b@example.com\r\nSubject: Hi\r\nMessage-ID: <1@example.com>\r\n\r\nBody\r\n";

#[tokio::test]
async fn many_flag_changes_in_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(
            s.append_message(
                a.id,
                inbox.id,
                MSG,
                Flags::default(),
                &["$Label1".to_owned()],
                None,
            )
            .await
            .unwrap()
            .id,
        );
    }
    let base = s.changes(a.id, inbox.id, 0).await.unwrap().modseq;
    let mut rx = s.subscribe();
    let n = s
        .set_flags_many(
            a.id,
            &[
                (ids[0], Flags::SEEN),
                (ids[2], Flags::SEEN.with(Flags::FLAGGED)),
                (9999, Flags::SEEN),
                (ids[4], Flags::default()),
            ],
        )
        .await
        .unwrap();
    assert_eq!(n, 3, "the id that does not exist is skipped");
    assert_eq!(s.item(a.id, ids[0]).await.unwrap().flags, Flags::SEEN);
    assert_eq!(
        s.item(a.id, ids[2]).await.unwrap().flags,
        Flags::SEEN.with(Flags::FLAGGED)
    );
    assert_eq!(s.item(a.id, ids[1]).await.unwrap().flags, Flags::default());
    // The keywords stay; every changed item has its own, increasing modseq and shows up in the folder's changes.
    assert_eq!(
        s.item(a.id, ids[0]).await.unwrap().keywords,
        vec!["$Label1".to_owned()]
    );
    // The flagged item's detail properties are written after the commit (a later modseq, as one `set_flags` gives it).
    let c = s.changes(a.id, inbox.id, base).await.unwrap();
    let mut got: Vec<i64> = c.changed.iter().map(|i| i.id).collect();
    got.sort_unstable();
    assert_eq!(got, vec![ids[0], ids[2], ids[4]]);
    assert!(c.changed.windows(2).all(|w| w[0].modseq < w[1].modseq));
    assert_eq!(c.modseq, c.changed.last().unwrap().modseq);
    // The folder is told once for the batch and once for the detail properties; the last event carries the last modseq.
    let mut last = None;
    while let Ok(ev) = rx.try_recv() {
        assert_eq!((ev.account_id, ev.folder_id), (a.id, Some(inbox.id)));
        last = Some(ev.modseq);
    }
    assert_eq!(last, Some(c.modseq));
    assert_eq!(s.set_flags_many(a.id, &[]).await.unwrap(), 0);
}

/// The usage trigger only moves the totals for a folder, size or hard-delete change; a read-flag change leaves
/// them alone, and the totals still follow the changes that matter.
#[tokio::test]
async fn read_flag_changes_keep_usage_and_hard_delete_updates_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(
            s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
                .await
                .unwrap()
                .id,
        );
    }
    let before = s.usage(a.id).await.unwrap();
    assert_eq!(before.items, 3);
    let updates: Vec<_> = ids.iter().map(|id| (*id, Flags::SEEN)).collect();
    s.set_flags_many(a.id, &updates).await.unwrap();
    let after = s.usage(a.id).await.unwrap();
    assert_eq!((after.items, after.size), (before.items, before.size));
    s.purge_item(a.id, ids[0]).await.unwrap();
    assert_eq!(s.usage(a.id).await.unwrap().items, 2);
}

#[tokio::test]
async fn items_page_and_newest_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    for _ in 0..5 {
        s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
            .await
            .unwrap();
    }
    let all = s.items(a.id, inbox.id).await.unwrap();
    let p1 = s.items_page(a.id, inbox.id, 0, 2).await.unwrap();
    let p2 = s.items_page(a.id, inbox.id, p1[1].uid, 2).await.unwrap();
    let p3 = s.items_page(a.id, inbox.id, p2[1].uid, 2).await.unwrap();
    let ids: Vec<_> = p1.iter().chain(&p2).chain(&p3).map(|i| i.id).collect();
    assert_eq!(ids, all.iter().map(|i| i.id).collect::<Vec<_>>());
    let newest = s.items_newest(a.id, inbox.id, 2).await.unwrap();
    assert_eq!(
        newest.iter().map(|i| i.id).collect::<Vec<_>>(),
        all[3..].iter().map(|i| i.id).collect::<Vec<_>>()
    );
}
