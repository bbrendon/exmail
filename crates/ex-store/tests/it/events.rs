//! The event history: what each change writes, one save, its retention and the mailbox's removal.

use chrono::{TimeDelta, Utc};
use ex_store::{
    Disconnect, DumpsterFolder, Flags, FolderRole, Store,
    events::{self, COPIED, CREATED, DELETED, MODIFIED, MOVED, NEW_MAIL},
};

const RAW: &[u8] = b"Subject: e\r\n\r\nx\r\n";

async fn env() -> (tempfile::TempDir, Store, i64, i64) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("ann@example.com", "Ann", None).await.unwrap().id;
    let inbox = s.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    (dir, s, a, inbox)
}

/// Kind, object, parent, old parent and the IPM mark of the events after `seq`.
async fn log(s: &Store, account: i64, seq: &mut i64) -> Vec<(i64, i64, i64, Option<i64>, bool)> {
    let rows = s.events_after(account, *seq, 1000).await.unwrap();
    *seq = s.last_event().await.unwrap();
    rows.into_iter().map(|e| (e.kind, e.object_id, e.parent_id, e.old_parent_id, e.ipm)).collect()
}

#[tokio::test]
async fn every_change_writes_its_events_and_provisioning_none() {
    let (_d, s, a, inbox) = env().await;
    let mut seq = 0;
    assert_eq!(s.last_event().await.unwrap(), 0, "a new mailbox has no events");
    let m = s.append_message(a, inbox, RAW, Flags(0), &[], None).await.unwrap().id;
    let d = s.append_delivered(a, inbox, RAW, Flags(0)).await.unwrap().id;
    assert_eq!(log(&s, a, &mut seq).await, [(CREATED, m, inbox, None, true), (CREATED, d, inbox, None, true), (NEW_MAIL, d, inbox, None, true)]);
    s.set_flags(a, m, Flags::SEEN, None).await.unwrap();
    let c = s.copy_item(a, m, inbox).await.unwrap().id;
    assert_eq!(log(&s, a, &mut seq).await, [(MODIFIED, m, inbox, None, true), (COPIED, c, inbox, Some(inbox), true)]);
    // Into Recoverable Items: a move that is of the ordinary folder; a purge there is internal.
    let dumpster = s.dumpster_folder(a, DumpsterFolder::Deletions).await.unwrap().id;
    s.delete_item(a, c).await.unwrap();
    s.purge_item(a, c).await.unwrap();
    assert_eq!(log(&s, a, &mut seq).await, [(MOVED, c, dumpster, Some(inbox), true), (DELETED, c, dumpster, None, false)]);

    let f = s.create_folder(a, inbox, "F", "").await.unwrap().id;
    let g = s.create_folder(a, inbox, "G", "").await.unwrap().id;
    s.update_folder(a, g, Some("H"), Some(f)).await.unwrap();
    s.set_folder_hidden(a, g, true).await.unwrap();
    s.set_folder_hidden(a, g, true).await.unwrap();
    s.set_folder_hidden(a, g, false).await.unwrap();
    assert_eq!(
        log(&s, a, &mut seq).await,
        [
            (CREATED, f, inbox, None, true),
            (CREATED, g, inbox, None, true),
            (MOVED, g, f, Some(inbox), true),
            (MODIFIED, g, f, None, true),
            (DELETED, g, f, None, true),
            (MODIFIED, g, f, None, true),
        ]
    );
}

#[tokio::test]
async fn one_save_reports_no_modification_of_what_it_made() {
    let (_d, s, a, inbox) = env().await;
    let old = s.append_message(a, inbox, RAW, Flags(0), &[], None).await.unwrap().id;
    let mut seq = s.last_event().await.unwrap();
    let new = events::one_save(async {
        let m = s.append_message(a, inbox, RAW, Flags(0), &[], None).await.unwrap().id;
        // Nested: still the same save.
        events::one_save(s.set_flags(a, m, Flags::SEEN, None)).await.unwrap();
        s.set_flags(a, old, Flags::SEEN, None).await.unwrap();
        m
    })
    .await;
    s.set_flags(a, new, Flags(0), None).await.unwrap();
    assert_eq!(log(&s, a, &mut seq).await, [(CREATED, new, inbox, None, true), (MODIFIED, old, inbox, None, true), (MODIFIED, new, inbox, None, true)]);
}

#[tokio::test]
async fn events_are_kept_for_seven_days() {
    let (_d, s, a, inbox) = env().await;
    assert!(s.events_kept_since(0).await.unwrap());
    s.append_message(a, inbox, RAW, Flags(0), &[], None).await.unwrap();
    s.append_message(a, inbox, RAW, Flags(0), &[], None).await.unwrap();
    assert_eq!(s.prune_events(Utc::now() + TimeDelta::days(6)).await.unwrap(), 0);
    assert!(s.events_kept_since(0).await.unwrap());
    assert_eq!(s.prune_events(Utc::now() + TimeDelta::days(8)).await.unwrap(), 2);
    // The counter goes on; who has seen the last event has missed none.
    assert_eq!(s.last_event().await.unwrap(), 2);
    assert!(!s.events_kept_since(1).await.unwrap());
    assert!(s.events_kept_since(2).await.unwrap());
    s.append_message(a, inbox, RAW, Flags(0), &[], None).await.unwrap();
    assert!(s.events_after(a, 2, 10).await.unwrap().iter().all(|e| e.seq == 3));
}

#[tokio::test]
async fn the_events_of_a_removed_mailbox_go_with_it() {
    let (_d, s, a, inbox) = env().await;
    s.append_message(a, inbox, RAW, Flags(0), &[], None).await.unwrap();
    let kept = s.disconnect_mailbox(a, Disconnect::Disable).await.unwrap();
    assert!(s.events_after(a, 0, 10).await.unwrap().is_empty());
    assert_eq!(s.events_after(kept, 0, 10).await.unwrap().len(), 1);
    s.purge_disconnected_mailbox(kept).await.unwrap();
    assert!(s.events_after(kept, 0, 10).await.unwrap().is_empty());
}
