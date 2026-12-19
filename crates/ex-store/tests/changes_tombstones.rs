//! `Store::changes` reports only what happened after `since` — removals included.

use ex_store::{Flags, FolderRole, Store};

const MSG: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Hello\r\nMessage-ID: <1@example.com>\r\n\
Date: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nBody\r\n";

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    (dir, store)
}

fn removed(c: &ex_store::Changes) -> Vec<i64> {
    c.removed.iter().map(|t| t.item_id).collect()
}

#[tokio::test]
async fn removals_only_after_since() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let archive = s.folder_by_role(a.id, FolderRole::Archive).await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(
            s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
                .await
                .unwrap()
                .id,
        );
    }
    // Hard delete, soft delete (to Recoverable Items) and a move out of the folder.
    s.purge_item(a.id, ids[0]).await.unwrap();
    let after_purge = s.changes(a.id, inbox.id, 0).await.unwrap().modseq;
    s.delete_item(a.id, ids[1]).await.unwrap();
    let after_soft = s.changes(a.id, inbox.id, 0).await.unwrap().modseq;
    s.move_item(a.id, ids[2], archive.id).await.unwrap();
    let after_move = s.changes(a.id, inbox.id, 0).await.unwrap().modseq;

    let all = s.changes(a.id, inbox.id, 0).await.unwrap();
    assert_eq!(removed(&all), vec![ids[0], ids[1], ids[2]]);
    assert_eq!(
        removed(&s.changes(a.id, inbox.id, after_purge).await.unwrap()),
        vec![ids[1], ids[2]]
    );
    assert_eq!(
        removed(&s.changes(a.id, inbox.id, after_soft).await.unwrap()),
        vec![ids[2]]
    );
    let c = s.changes(a.id, inbox.id, after_move).await.unwrap();
    assert!(
        c.removed.is_empty(),
        "nothing was removed after {after_move}: {:?}",
        c.removed
    );
    assert!(c.changed.is_empty());
    // The move is a change (not a removal) in the destination.
    let dest = s.changes(a.id, archive.id, after_soft).await.unwrap();
    assert_eq!(
        dest.changed.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![ids[2]]
    );
    assert!(dest.removed.is_empty());
    // Same through the limited variant.
    assert!(
        s.changes_limited(a.id, inbox.id, after_move, 10)
            .await
            .unwrap()
            .removed
            .is_empty()
    );
    assert_eq!(
        removed(
            &s.changes_limited(a.id, inbox.id, after_soft, 10)
                .await
                .unwrap()
        ),
        vec![ids[2]]
    );
}

/// ActiveSync walks a mail folder by delivery time, newest first, and resumes at the delivery time of the last
/// operation sent. A removal keeps the delivery time of the item it removes.
#[tokio::test]
async fn delivery_order_is_newest_first_with_a_time_cursor_and_a_snapshot() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let base = chrono::Utc::now() - chrono::Duration::days(10);
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(
            s.append_message(
                a.id,
                inbox.id,
                MSG,
                Flags::default(),
                &[],
                Some(base + chrono::Duration::hours(i)),
            )
            .await
            .unwrap(),
        );
    }
    // Hard delete the second-oldest message (delivered at base+1h).
    s.purge_item(a.id, ids[1].id).await.unwrap();

    let page = s
        .changes_page_by_delivery(a.id, inbox.id, 0, None, None, 10, None)
        .await
        .unwrap();
    assert_eq!(
        page.changed.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![ids[4].id, ids[3].id, ids[2].id, ids[0].id]
    );
    assert_eq!(removed(&page), vec![ids[1].id]);
    assert_eq!(
        page.removed[0].received_at,
        base + chrono::Duration::hours(1)
    );

    // The page cursor is the delivery time of the last operation sent.
    let at = page.changed[1].received_at;
    let next = s
        .changes_page_by_delivery(a.id, inbox.id, 0, None, Some(at), 2, None)
        .await
        .unwrap();
    assert_eq!(
        next.changed.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![ids[3].id, ids[2].id]
    );

    // A snapshot bounds the page by modseq: mail delivered after it is not part of the first walk.
    let snapshot = page.modseq;
    let newer = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let old = s
        .changes_page_by_delivery(a.id, inbox.id, 0, Some(snapshot), None, 10, None)
        .await
        .unwrap();
    assert!(!old.changed.iter().any(|i| i.id == newer.id));
}

#[tokio::test]
async fn moved_back_item_is_not_a_removal() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let archive = s.folder_by_role(a.id, FolderRole::Archive).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let base = s.changes(a.id, inbox.id, 0).await.unwrap().modseq;
    s.move_item(a.id, m.id, archive.id).await.unwrap();
    s.move_item(a.id, m.id, inbox.id).await.unwrap();
    let c = s.changes(a.id, inbox.id, base).await.unwrap();
    assert!(c.removed.is_empty());
    assert_eq!(c.changed.len(), 1);
}
