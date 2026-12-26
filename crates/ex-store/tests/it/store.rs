use ex_store::{
    Compression, DumpsterFolder, Error, Flags, FolderRole, Limit, NewItem, QuotaKind,
    StorageLimitStatus, Store, StoreOptions,
};

const MSG: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com, carol@example.com\r\n\
Subject: Hello there\r\nMessage-ID: <1@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nBody\r\n";

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    (dir, store)
}

#[tokio::test]
async fn account_provisioning_creates_well_known_folders() {
    let (_d, s) = store().await;
    let a = s
        .create_account("Bob@Example.com", "Bob", None)
        .await
        .unwrap();
    let folders = s.folders(a.id).await.unwrap();
    assert_eq!(folders.len(), FolderRole::ALL.len());
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let top = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    assert_eq!(root.parent_id, None);
    assert_eq!(top.parent_id, Some(root.id));
    assert_eq!(inbox.parent_id, Some(top.id));
    assert_eq!(inbox.display_name, "Inbox");
    assert_eq!(
        s.folder_by_role(a.id, FolderRole::Calendar)
            .await
            .unwrap()
            .folder_class,
        "IPF.Appointment"
    );

    // Lookup is case-insensitive and works for secondary addresses.
    assert_eq!(
        s.account_by_address("bob@EXAMPLE.com")
            .await
            .unwrap()
            .unwrap()
            .id,
        a.id
    );
    s.add_address(a.id, "robert@example.com").await.unwrap();
    assert_eq!(
        s.account_by_address("Robert@example.com")
            .await
            .unwrap()
            .unwrap()
            .id,
        a.id
    );
    assert!(matches!(
        s.create_account("robert@example.com", "x", None).await,
        Err(Error::Conflict(_))
    ));
}

#[tokio::test]
async fn messages_get_summary_uids_and_content() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m1 = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let m2 = s
        .append_message(a.id, inbox.id, MSG, Flags::SEEN, &["$Label1".into()], None)
        .await
        .unwrap();
    assert_eq!((m1.uid, m2.uid), (1, 2));
    assert_eq!(m1.subject, "Hello there");
    assert_eq!(m1.from_addr, "alice@example.com");
    assert_eq!(m1.to_addrs, "bob@example.com, carol@example.com");
    assert_eq!(m1.message_id.as_deref(), Some("1@example.com"));
    assert_eq!(
        m1.sent_at.unwrap().to_rfc3339(),
        "2026-12-03T10:00:00+00:00"
    );
    assert_eq!(m1.size, MSG.len() as i64);
    assert_eq!(m1.blob, m2.blob, "identical content is stored once");
    assert_eq!(s.item_content(&m1).await.unwrap(), MSG);
    assert!(m2.flags.contains(Flags::SEEN));
    assert_eq!(m2.keywords, vec!["$Label1".to_string()]);
}

#[tokio::test]
async fn change_tracking_reports_adds_updates_moves_and_deletes() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let archive = s.folder_by_role(a.id, FolderRole::Archive).await.unwrap();

    let start = s.changes(a.id, inbox.id, 0).await.unwrap();
    assert!(start.changed.is_empty() && start.removed.is_empty());
    let base = start.modseq;

    let m1 = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let m2 = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let c = s.changes(a.id, inbox.id, base).await.unwrap();
    assert_eq!(
        c.changed.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![m1.id, m2.id]
    );
    let after_add = c.modseq;

    // Nothing new since the last call.
    assert!(
        s.changes(a.id, inbox.id, after_add)
            .await
            .unwrap()
            .changed
            .is_empty()
    );

    s.set_flags(a.id, m1.id, Flags::SEEN, None).await.unwrap();
    let moved = s.move_item(a.id, m2.id, archive.id).await.unwrap();
    assert_eq!(moved.uid, 1, "new UID in the destination folder");
    let c = s.changes(a.id, inbox.id, after_add).await.unwrap();
    assert_eq!(
        c.changed.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![m1.id]
    );
    assert_eq!(
        c.removed
            .iter()
            .map(|t| (t.item_id, t.uid))
            .collect::<Vec<_>>(),
        vec![(m2.id, 2)]
    );
    let in_archive = s.changes(a.id, archive.id, after_add).await.unwrap();
    assert_eq!(
        in_archive.changed.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![m2.id]
    );

    // Moving back: it's a change in inbox again, not a removal.
    s.move_item(a.id, m2.id, inbox.id).await.unwrap();
    let c = s.changes(a.id, inbox.id, after_add).await.unwrap();
    assert!(c.changed.iter().any(|i| i.id == m2.id));
    assert!(c.removed.is_empty());

    s.purge_item(a.id, m1.id).await.unwrap();
    let c = s.changes(a.id, inbox.id, after_add).await.unwrap();
    assert_eq!(
        c.removed.iter().map(|t| t.item_id).collect::<Vec<_>>(),
        vec![m1.id]
    );
    assert!(matches!(s.item(a.id, m1.id).await, Err(Error::NotFound)));
}

#[tokio::test]
async fn folders_create_rename_move_delete() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let (_, base) = s.folder_changes(a.id, 0).await.unwrap();

    let projects = s
        .create_folder(a.id, inbox.id, "Projects", "IPF.Note")
        .await
        .unwrap();
    let sub = s
        .create_folder(a.id, projects.id, "Rust", "IPF.Note")
        .await
        .unwrap();
    assert!(matches!(
        s.create_folder(a.id, inbox.id, "projects", "IPF.Note")
            .await,
        Err(Error::Conflict(_))
    ));
    assert!(
        s.update_folder(a.id, projects.id, None, Some(sub.id))
            .await
            .is_err(),
        "no cycles"
    );
    assert!(
        s.delete_folder(a.id, inbox.id).await.is_err(),
        "well-known folders stay"
    );

    let renamed = s
        .update_folder(a.id, projects.id, Some("Work"), None)
        .await
        .unwrap();
    assert_eq!(renamed.display_name, "Work");

    let m = s
        .append_message(a.id, sub.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.delete_folder(a.id, projects.id).await.unwrap();
    assert!(s.folder(a.id, sub.id).await.is_err());
    // The messages of a deleted folder are recoverable, not gone.
    let rec = s.item(a.id, m.id).await.unwrap();
    assert_eq!(
        rec.folder_id,
        s.dumpster_folder(a.id, DumpsterFolder::Deletions)
            .await
            .unwrap()
            .id
    );

    let (changed, _) = s.folder_changes(a.id, base).await.unwrap();
    let deleted: Vec<_> = changed.iter().filter(|f| f.deleted).map(|f| f.id).collect();
    assert_eq!(deleted, vec![projects.id, sub.id]);
}

#[tokio::test]
async fn non_mime_items_and_isolation_between_accounts() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let b = s
        .create_account("eve@example.com", "Eve", None)
        .await
        .unwrap();
    let cal = s.folder_by_role(a.id, FolderRole::Calendar).await.unwrap();
    let appt = s
        .create_item(a.id, cal.id, NewItem {
            item_class: "IPM.Appointment".into(),
            subject: "Standup".into(),
            props: serde_json::json!({"start": "2026-12-07T09:00:00Z", "end": "2026-12-07T09:15:00Z"}),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(appt.props["start"], "2026-12-07T09:00:00Z");
    assert_eq!(
        (appt.created_modseq, appt.uid, appt.folder_id),
        (appt.modseq, 1, cal.id)
    );
    assert!(s.item_content(&appt).await.is_err());

    // Another account cannot see or touch it.
    assert!(matches!(s.item(b.id, appt.id).await, Err(Error::NotFound)));
    assert!(s.set_flags(b.id, appt.id, Flags::SEEN, None).await.is_err());
    assert!(s.folder(b.id, cal.id).await.is_err());
}

#[tokio::test]
async fn change_events_are_broadcast() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut rx = s.subscribe();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let ev = rx.recv().await.unwrap();
    assert_eq!(
        (ev.account_id, ev.folder_id, ev.modseq),
        (a.id, Some(inbox.id), m.modseq)
    );
    s.set_flags(a.id, m.id, Flags::SEEN, None).await.unwrap();
    assert_eq!(rx.recv().await.unwrap().folder_id, Some(inbox.id));
    s.create_folder(a.id, inbox.id, "Sub", "IPF.Note")
        .await
        .unwrap();
    assert_eq!(rx.recv().await.unwrap().folder_id, None, "hierarchy change");
}

#[tokio::test]
async fn created_modseq_distinguishes_adds_from_changes() {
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
    assert_eq!(m.created_modseq, m.modseq);
    let since = m.modseq;
    let m2 = s.set_flags(a.id, m.id, Flags::SEEN, None).await.unwrap();
    assert!(
        m2.modseq > since && m2.created_modseq <= since,
        "a flag change is not an add"
    );
    let moved = s.move_item(a.id, m.id, archive.id).await.unwrap();
    assert!(
        moved.created_modseq > since,
        "an item moved in is an add in the destination"
    );
    let copied = s.copy_item(a.id, m.id, inbox.id).await.unwrap();
    assert_eq!(copied.created_modseq, copied.modseq);
}

#[tokio::test]
async fn counts_lookup_and_cheap_change_check() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    assert_eq!(
        s.folder_counts(a.id, inbox.id).await.unwrap(),
        Default::default()
    );
    let base = s.modseq(a.id).await.unwrap();
    assert!(!s.has_changes(a.id, inbox.id, base).await.unwrap());
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.append_message(a.id, inbox.id, MSG, Flags::SEEN, &[], None)
        .await
        .unwrap();
    let c = s.folder_counts(a.id, inbox.id).await.unwrap();
    assert_eq!((c.total, c.unread, c.size), (2, 1, 2 * MSG.len() as i64));
    assert!(s.has_changes(a.id, inbox.id, base).await.unwrap());
    assert_eq!(
        s.items_by_message_id(a.id, "<1@example.com>")
            .await
            .unwrap()
            .len(),
        2
    );
    let after = s.modseq(a.id).await.unwrap();
    s.delete_item(a.id, m.id).await.unwrap();
    assert!(
        s.has_changes(a.id, inbox.id, after).await.unwrap(),
        "deletes count as changes"
    );
}

#[tokio::test]
async fn replace_content_keeps_identity() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let drafts = s.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    let m = s
        .append_message(a.id, drafts.id, MSG, Flags::DRAFT, &[], None)
        .await
        .unwrap();
    let new = b"From: bob@example.com\r\nSubject: Edited\r\n\r\nNew body\r\n";
    let r = s.replace_message_content(a.id, m.id, new).await.unwrap();
    assert_eq!((r.id, r.uid, r.folder_id), (m.id, m.uid, m.folder_id));
    assert_eq!(r.subject, "Edited");
    assert!(r.modseq > m.modseq && r.created_modseq == m.created_modseq);
    assert_eq!(s.item_content(&r).await.unwrap(), new);
}

#[tokio::test]
async fn account_config_round_trip() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let b = s
        .create_account("eve@example.com", "Eve", None)
        .await
        .unwrap();
    assert_eq!(s.get_config(a.id, "oof").await.unwrap(), None);
    let v = serde_json::json!({"state": "Enabled", "internal": "Away"});
    s.set_config(a.id, "oof", Some(&v)).await.unwrap();
    assert_eq!(s.get_config(a.id, "oof").await.unwrap(), Some(v.clone()));
    assert_eq!(
        s.get_config(b.id, "oof").await.unwrap(),
        None,
        "per account"
    );
    s.set_config(a.id, "oof", None).await.unwrap();
    assert_eq!(s.get_config(a.id, "oof").await.unwrap(), None);
}

fn big_message(tag: &str) -> Vec<u8> {
    let mut m = format!(
        "From: bob@example.com\r\nSubject: big {tag}\r\nMessage-ID: <{tag}@example.com>\r\n\r\n"
    )
    .into_bytes();
    for i in 0..400 {
        m.extend_from_slice(format!("line {i} of a compressible message body\r\n").as_bytes());
    }
    m
}

fn blob_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    let mut stack = vec![root.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p)
            } else {
                out.push(p)
            }
        }
    }
    out
}

#[tokio::test]
async fn compression_is_optional_and_files_are_self_describing() {
    let dir = tempfile::tempdir().unwrap();
    let msg = big_message("z");
    // Written compressed...
    let s = Store::open_with(
        dir.path(),
        StoreOptions {
            compression: Compression::Zstd(3),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, &msg, Flags::default(), &[], None)
        .await
        .unwrap();
    let files = blob_files(&dir.path().join("blobs"));
    assert_eq!(files.len(), 1);
    let on_disk = std::fs::read(&files[0]).unwrap();
    assert!(
        on_disk.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) && on_disk.len() < msg.len() / 2,
        "zstd on disk"
    );
    // Two levels: blobs/ab/cd/<60 hex>.
    let rel = files[0].strip_prefix(dir.path().join("blobs")).unwrap();
    assert_eq!(rel.components().count(), 3);
    assert_eq!(s.item_content(&m).await.unwrap(), msg);
    drop(s);
    // ...still read after compression is turned off, and new files are written plain.
    let s = Store::open(dir.path()).await.unwrap();
    assert_eq!(s.item_content(&m).await.unwrap(), msg);
    let m2 = s
        .append_message(
            a.id,
            inbox.id,
            &big_message("plain"),
            Flags::default(),
            &[],
            None,
        )
        .await
        .unwrap();
    let raw = std::fs::read(
        dir.path()
            .join("blobs")
            .join(&m2.blob.clone().unwrap()[..2])
            .join(&m2.blob.clone().unwrap()[2..4])
            .join(&m2.blob.clone().unwrap()[4..]),
    )
    .unwrap();
    assert!(raw.starts_with(b"From:"));
    // Equal content is stored once whatever the setting (hash of the uncompressed bytes).
    let m3 = s
        .append_message(a.id, inbox.id, &msg, Flags::default(), &[], None)
        .await
        .unwrap();
    assert_eq!(m3.blob, m.blob);
    assert_eq!(blob_files(&dir.path().join("blobs")).len(), 2);
}

#[tokio::test]
async fn legacy_one_level_files_are_read() {
    let (dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let h = m.blob.clone().unwrap();
    let blobs = dir.path().join("blobs");
    std::fs::rename(
        blobs.join(&h[..2]).join(&h[2..4]).join(&h[4..]),
        blobs.join(&h[..2]).join(&h[2..]),
    )
    .unwrap();
    assert_eq!(s.item_content(&m).await.unwrap(), MSG);
}

#[tokio::test]
async fn garbage_collection_deletes_only_unreferenced_untouched_files() {
    let (dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let trash = s
        .create_folder(a.id, inbox.id, "Old", "IPF.Note")
        .await
        .unwrap();
    let shared = big_message("shared");
    let m1 = s
        .append_message(a.id, inbox.id, &shared, Flags::default(), &[], None)
        .await
        .unwrap();
    let m2 = s
        .append_message(a.id, inbox.id, &shared, Flags::default(), &[], None)
        .await
        .unwrap();
    let gone = s
        .append_message(
            a.id,
            inbox.id,
            &big_message("gone"),
            Flags::default(),
            &[],
            None,
        )
        .await
        .unwrap();
    let in_folder = s
        .append_message(
            a.id,
            trash.id,
            &big_message("folder"),
            Flags::default(),
            &[],
            None,
        )
        .await
        .unwrap();
    let edited = s
        .append_message(
            a.id,
            inbox.id,
            &big_message("draft v1"),
            Flags::DRAFT,
            &[],
            None,
        )
        .await
        .unwrap();
    let blobs = dir.path().join("blobs");
    assert_eq!(blob_files(&blobs).len(), 4);

    s.purge_item(a.id, m1.id).await.unwrap(); // m2 still uses the same file
    s.purge_item(a.id, gone.id).await.unwrap();
    s.delete_folder(a.id, trash.id).await.unwrap();
    s.replace_message_content(a.id, edited.id, &big_message("draft v2"))
        .await
        .unwrap();
    assert_eq!(
        blob_files(&blobs).len(),
        5,
        "nothing deleted before collection"
    );

    // Within the grace period nothing goes.
    let st = s
        .collect_garbage(std::time::Duration::from_secs(3600))
        .await
        .unwrap();
    assert_eq!(st.deleted, 0);
    // With no grace: the two unreferenced files go; the shared one, the current draft and the message of the
    // deleted folder (kept in Recoverable Items) stay.
    let st = s.collect_garbage(std::time::Duration::ZERO).await.unwrap();
    assert_eq!(st.deleted, 3 - 1, "{st:?}");
    assert_eq!(blob_files(&blobs).len(), 3);
    assert_eq!(s.item_content(&m2).await.unwrap(), shared);
    let draft = s.item(a.id, edited.id).await.unwrap();
    assert_eq!(
        s.item_content(&draft).await.unwrap(),
        big_message("draft v2")
    );
    let _ = in_folder;
    // Nothing left to examine.
    assert_eq!(
        s.collect_garbage(std::time::Duration::ZERO)
            .await
            .unwrap()
            .examined,
        0
    );
}

#[tokio::test]
async fn storing_again_rescues_a_candidate() {
    let (dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let msg = big_message("again");
    let m = s
        .append_message(a.id, inbox.id, &msg, Flags::default(), &[], None)
        .await
        .unwrap();
    s.purge_item(a.id, m.id).await.unwrap();
    // The same content arrives again before collection runs: the file must survive.
    let again = s
        .append_message(a.id, inbox.id, &msg, Flags::default(), &[], None)
        .await
        .unwrap();
    s.collect_garbage(std::time::Duration::ZERO).await.unwrap();
    assert_eq!(s.item_content(&again).await.unwrap(), msg);
    assert_eq!(blob_files(&dir.path().join("blobs")).len(), 1);
}

// ---------------------------------------------------------------------- MAPI foundation

use ex_store::{
    MessageUpdate, NAMED_ID_FIRST, NamedPropKey, NewMessage, PropBlob, SPECIAL_FOLDERS,
};
use uuid::Uuid;

#[tokio::test]
async fn special_folders_are_hidden_and_idempotent() {
    let (dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    // Not listed by the ordinary APIs, so IMAP/EAS/EWS never see them.
    assert_eq!(s.folders(a.id).await.unwrap().len(), FolderRole::ALL.len());
    let all = s.folders_all(a.id).await.unwrap();
    assert_eq!(all.len(), FolderRole::ALL.len() + SPECIAL_FOLDERS.len());
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let top = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    let cv = s.special_folder(a.id, "commonviews").await.unwrap();
    assert!(cv.hidden);
    assert_eq!(
        (cv.parent_id, cv.display_name.as_str()),
        (Some(root.id), "Common Views")
    );
    // Exchange never creates the Sync Issues tree (`DefaultFoldersCatalog`: FolderNoCreator); Outlook creates the folders and
    // records their ids in PidTagAdditionalRenEntryIds.
    for k in ["syncissues", "conflicts", "localfailures", "serverfailures"] {
        assert!(s.special_folder(a.id, k).await.is_err(), "{k}");
    }
    // DefaultFoldersCatalog: Yammer Root (with Inbound, Outbound, Feeds) and Files are in the IPM subtree, Sharing, System, the
    // Freebusy Data folder and ExchangeSyncData in the root; Quick Step Settings is made by the client (lab), not here.
    let yr = s.special_folder(a.id, "yammerroot").await.unwrap();
    assert_eq!(
        (yr.parent_id, yr.folder_class.as_str(), yr.hidden),
        (Some(top.id), "IPF", true)
    );
    for k in ["yammerinbound", "yammeroutbound", "yammerfeeds"] {
        assert_eq!(
            s.special_folder(a.id, k).await.unwrap().parent_id,
            Some(yr.id),
            "{k}"
        );
    }
    let files = s.special_folder(a.id, "files").await.unwrap();
    assert_eq!(
        (files.parent_id, files.folder_class.as_str()),
        (Some(top.id), "IPF.Files")
    );
    for k in ["syncroot", "sharing", "system", "freebusydata"] {
        assert_eq!(
            s.special_folder(a.id, k).await.unwrap().parent_id,
            Some(root.id),
            "{k}"
        );
    }
    assert!(s.special_folder(a.id, "quickstepsettings").await.is_err());
    // The people folders: the recipient cache is in Contacts, the people search folders in the root.
    let contacts = s.folder_by_role(a.id, FolderRole::Contacts).await.unwrap();
    let rc = s.special_folder(a.id, "recipientcache").await.unwrap();
    assert_eq!(
        (rc.parent_id, rc.folder_class.as_str()),
        (Some(contacts.id), "IPF.Contact.RecipientCache")
    );
    assert_eq!(
        s.special_folder(a.id, "relevantcontacts")
            .await
            .unwrap()
            .parent_id,
        Some(root.id)
    );
    for n in ex_store::PEOPLE_DISTINGUISHED {
        assert!(s.special_folder(a.id, n).await.is_ok(), "{n}");
    }
    let (changed, _) = s.folder_changes(a.id, 0).await.unwrap();
    assert!(changed.iter().all(|f| f.special.is_none()));
    // Internal folders cannot be deleted or moved.
    assert!(matches!(
        s.delete_folder(a.id, cv.id).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.update_folder(a.id, cv.id, Some("x"), None).await,
        Err(Error::Invalid(_))
    ));
    let before = s.modseq(a.id).await.unwrap();
    s.ensure_special_folders(a.id).await.unwrap();
    assert_eq!(s.folders_all(a.id).await.unwrap().len(), all.len());
    assert_eq!(s.modseq(a.id).await.unwrap(), before);

    // An account from before the feature gets them when the store is opened.
    let pool = sqlx::SqlitePool::connect(&format!(
        "sqlite://{}",
        dir.path().join("store.db").display()
    ))
    .await
    .unwrap();
    sqlx::query("DELETE FROM folder WHERE special IS NOT NULL")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    drop(s);
    let s = Store::open(dir.path()).await.unwrap();
    assert_eq!(s.folders_all(a.id).await.unwrap().len(), all.len());
}

/// `DefaultFoldersCatalog`: `GalContacts` and `RecipientCache` are `DefaultFolderCreator(Contacts)` subfolders with
/// `DefaultFolderBehavior.CreateIfMissing | RefreshIfMissing`, so a fresh mailbox has both. The validators
/// (`MatchIsHidden(true)` + `MatchContainerClass`) stamp them hidden with `ObjectClass.GalContactsFolder` /
/// `ObjectClass.RecipientCacheFolder`, and `DefaultFolderHelper.SetProperties` writes the validator properties.
#[tokio::test]
async fn fresh_mailbox_provisions_gal_and_recipient_cache_hidden_under_contacts() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let contacts = s.folder_by_role(a.id, FolderRole::Contacts).await.unwrap();
    for (key, name, class) in [
        ("galcontacts", "GAL Contacts", "IPF.Contact.GalContacts"),
        (
            "recipientcache",
            "Recipient Cache",
            "IPF.Contact.RecipientCache",
        ),
    ] {
        let f = s.special_folder(a.id, key).await.unwrap();
        assert_eq!(
            f.parent_id,
            Some(contacts.id),
            "{key} is a child of Contacts"
        );
        assert_eq!(f.display_name, name, "{key}");
        assert_eq!(f.folder_class, class, "{key}");
        assert!(f.hidden, "{key} is hidden (PidTagAttributeHidden)");
        assert!(f.role().is_none(), "{key} is a default folder, not a role");
        // Internal folders stay out of the ordinary folder list: IMAP and ActiveSync never see them.
        assert!(
            s.folders(a.id)
                .await
                .unwrap()
                .iter()
                .all(|folder| folder.id != f.id),
            "{key}"
        );
        // Both are listed by EWS FindFolder/SyncFolderHierarchy, as in the lab.
        assert!(ex_store::special_listed_by_ews(key), "{key}");
        assert!(ex_store::special_attr_hidden(key), "{key}");
    }
}

/// Exchange has no Quick Step Settings folder until the client creates it (lab: PidTagAttributeHidden false, no container
/// class). A hidden internal one from an earlier build becomes an ordinary folder, its content stays.
#[tokio::test]
async fn earlier_quick_step_settings_folder_becomes_an_ordinary_folder() {
    let (dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let top = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    let pool = sqlx::SqlitePool::connect(&format!(
        "sqlite://{}",
        dir.path().join("store.db").display()
    ))
    .await
    .unwrap();
    sqlx::query("INSERT INTO folder (account_id, parent_id, display_name, folder_class, uid_validity, modseq, hidden, special) VALUES (?, ?, 'Quick Step Settings', 'IPF.Configuration', 1, 1, 1, 'quickstepsettings')")
        .bind(a.id)
        .bind(top.id)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    drop(s);
    let s = Store::open(dir.path()).await.unwrap();
    assert!(s.special_folder(a.id, "quickstepsettings").await.is_err());
    let f = s
        .folders(a.id)
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.display_name == "Quick Step Settings")
        .expect("kept as an ordinary folder");
    assert_eq!(
        (
            f.parent_id,
            f.hidden,
            f.special.is_none(),
            f.folder_class.as_str()
        ),
        (Some(top.id), false, true, "")
    );
    let n = s.folders_all(a.id).await.unwrap().len();
    s.ensure_special_folders(a.id).await.unwrap();
    assert_eq!(s.folders_all(a.id).await.unwrap().len(), n);
}

/// PidTagAttributeHidden is a stored folder property in a client that sets it (Outlook hides the Quick Step
/// Settings folder it creates) hides the folder for every protocol, and clearing it shows the folder again. A folder a
/// client hid before the folder row followed the property is hidden when the store opens.
#[tokio::test]
async fn a_client_written_attribute_hidden_hides_the_folder() {
    let (dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let top = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    let f = s
        .create_folder(a.id, top.id, "Quick Step Settings", "")
        .await
        .unwrap();
    let hidden = |v: u8| PropBlob {
        tag: 0x10F4_000B,
        value: vec![v],
    };
    s.set_folder_overlay(a.id, f.id, &[hidden(1)], &[])
        .await
        .unwrap();
    assert!(s.folder(a.id, f.id).await.unwrap().hidden);
    s.set_folder_overlay(a.id, f.id, &[hidden(0)], &[])
        .await
        .unwrap();
    assert!(!s.folder(a.id, f.id).await.unwrap().hidden);
    s.set_folder_overlay(a.id, f.id, &[hidden(1)], &[])
        .await
        .unwrap();
    s.set_folder_overlay(a.id, f.id, &[], &[0x10F4])
        .await
        .unwrap();
    assert!(!s.folder(a.id, f.id).await.unwrap().hidden);

    // Stored as hidden by an earlier build that left the folder row visible.
    s.set_folder_overlay(a.id, f.id, &[hidden(1)], &[])
        .await
        .unwrap();
    let pool = sqlx::SqlitePool::connect(&format!(
        "sqlite://{}",
        dir.path().join("store.db").display()
    ))
    .await
    .unwrap();
    sqlx::query("UPDATE folder SET hidden = 0 WHERE id = ?")
        .bind(f.id)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    drop(s);
    let s = Store::open(dir.path()).await.unwrap();
    assert!(s.folder(a.id, f.id).await.unwrap().hidden);
}

#[tokio::test]
async fn named_property_map_is_created_on_first_use_and_per_mailbox() {
    let (_d, s) = store().await;
    let a = s.create_account("a@example.com", "A", None).await.unwrap();
    let b = s.create_account("b@example.com", "B", None).await.unwrap();
    let common = Uuid::parse_str("00062008-0000-0000-c000-000000000046").unwrap();
    let reminder_set = NamedPropKey::Lid {
        guid: common,
        lid: 0x8503,
    };
    // Exchange registers a name on first use: a fresh mailbox has no entry for it, so no-create answers 0 and
    // nothing is inserted by the lookup.
    assert_eq!(
        s.named_property_ids(a.id, std::slice::from_ref(&reminder_set), false)
            .await
            .unwrap(),
        vec![None]
    );
    assert!(s.named_properties(a.id).await.unwrap().is_empty());
    // The first create allocates the first named id and the name resolves from then on.
    let id = s
        .named_property_ids(a.id, std::slice::from_ref(&reminder_set), true)
        .await
        .unwrap()[0]
        .expect("created");
    assert_eq!(id, NAMED_ID_FIRST);
    assert_eq!(
        s.named_property_ids(a.id, std::slice::from_ref(&reminder_set), false)
            .await
            .unwrap(),
        vec![Some(id)]
    );
    assert_eq!(
        s.named_property_names(a.id, &[id, 0x1234]).await.unwrap(),
        vec![Some(reminder_set.clone()), None]
    );
    // The map is per mailbox: another mailbox registers the same name independently (and in its own order).
    assert_eq!(
        s.named_property_ids(b.id, std::slice::from_ref(&reminder_set), false)
            .await
            .unwrap(),
        vec![None]
    );
    assert_eq!(
        s.named_property_ids(b.id, std::slice::from_ref(&reminder_set), true)
            .await
            .unwrap(),
        vec![Some(NAMED_ID_FIRST)]
    );
    // Unknown names: only allocated when asked, then stable. String names are case sensitive (lab: the original keeps `X-My-Prop` and `X-MY-PROP` apart).
    let mine = NamedPropKey::Name {
        guid: Uuid::parse_str("00020329-0000-0000-c000-000000000046").unwrap(),
        name: "x-my-Prop".into(),
    };
    assert_eq!(
        s.named_property_ids(a.id, std::slice::from_ref(&mine), false)
            .await
            .unwrap(),
        vec![None]
    );
    let first = s
        .named_property_ids(a.id, std::slice::from_ref(&mine), true)
        .await
        .unwrap()[0]
        .unwrap();
    let lower = NamedPropKey::Name {
        guid: Uuid::parse_str("00020329-0000-0000-c000-000000000046").unwrap(),
        name: "X-MY-PROP".into(),
    };
    let other = s.named_property_ids(a.id, &[lower], true).await.unwrap()[0].unwrap();
    assert_ne!(other, first);
    // Not shared with the other mailbox.
    assert_eq!(
        s.named_property_ids(b.id, &[mine], false).await.unwrap(),
        vec![None]
    );
    let all = s.named_properties(a.id).await.unwrap();
    assert!(all.windows(2).all(|w| w[0].0 < w[1].0));
    assert_eq!(all.last().unwrap().0, other);
}

#[tokio::test]
async fn overlay_values_follow_the_item_and_replace_by_property_id() {
    let (_d, s) = store().await;
    let a = s.create_account("a@example.com", "A", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let drafts = s.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let t_str = 0x1000_001Fu32;
    let t_str8 = 0x1000_001Eu32;
    let t_long = 0x1001_0003u32;
    let it = s
        .set_item_overlay(
            a.id,
            m.id,
            &[
                PropBlob {
                    tag: t_str,
                    value: b"a\0".to_vec(),
                },
                PropBlob {
                    tag: t_long,
                    value: vec![1, 0, 0, 0],
                },
            ],
            &[],
        )
        .await
        .unwrap();
    assert!(it.modseq > m.modseq);
    // Same property id with another type replaces the value.
    s.set_item_overlay(
        a.id,
        m.id,
        &[PropBlob {
            tag: t_str8,
            value: b"b\0".to_vec(),
        }],
        &[],
    )
    .await
    .unwrap();
    let ov = s.item_overlay(a.id, m.id).await.unwrap();
    assert_eq!(
        ov,
        vec![
            PropBlob {
                tag: t_str8,
                value: b"b\0".to_vec()
            },
            PropBlob {
                tag: t_long,
                value: vec![1, 0, 0, 0]
            }
        ]
    );
    // Copies carry the overlay; moves keep it; the folder map has both.
    let c = s.copy_item(a.id, m.id, drafts.id).await.unwrap();
    assert_eq!(s.item_overlay(a.id, c.id).await.unwrap(), ov);
    let moved = s.move_item(a.id, m.id, drafts.id).await.unwrap();
    assert_eq!(
        s.folder_item_overlays(a.id, drafts.id).await.unwrap().len(),
        2
    );
    // Deleting by id removes whatever type is stored; deleting the item removes everything.
    s.set_item_overlay(a.id, m.id, &[], &[0x1000])
        .await
        .unwrap();
    assert_eq!(s.item_overlay(a.id, m.id).await.unwrap().len(), 1);
    s.purge_item(a.id, moved.id).await.unwrap();
    assert!(s.item_overlay(a.id, m.id).await.unwrap().is_empty());
    // Another account cannot read it.
    let b = s.create_account("b@example.com", "B", None).await.unwrap();
    assert!(s.item_overlay(b.id, c.id).await.unwrap().is_empty());
    // Folder overlay.
    s.set_folder_overlay(
        a.id,
        inbox.id,
        &[PropBlob {
            tag: t_str,
            value: b"c\0".to_vec(),
        }],
        &[],
    )
    .await
    .unwrap();
    assert_eq!(s.folder_overlay(a.id, inbox.id).await.unwrap().len(), 1);
    s.set_folder_overlay(a.id, inbox.id, &[], &[0x1000])
        .await
        .unwrap();
    assert!(s.folder_overlay(a.id, inbox.id).await.unwrap().is_empty());
}

/// A hierarchy download reads PidTagAssociatedContentCount of every folder (a stored folder column,
/// `PropertySchemaPopulation` maps AssociatedMessageCount64 to the Folder table's HiddenItemCount). A mailbox of 100 000
/// migrated items with 77 folders took 54 s to answer Outlook's first hierarchy synchronization because the FAI count
/// walked every item of the mailbox through an account_id index; it must go through the folder's index.
#[tokio::test]
async fn the_fai_count_of_a_folder_reads_only_that_folder() {
    use sqlx::Row;
    let (d, s) = store().await;
    let a = s.create_account("a@example.com", "A", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let sub = s
        .create_folder(a.id, inbox.id, "Accounting", "IPF.Note")
        .await
        .unwrap();
    for _ in 0..3 {
        s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
            .await
            .unwrap();
    }
    for (folder, n) in [(inbox.id, 2), (sub.id, 1)] {
        for i in 0..n {
            s.create_message(
                a.id,
                folder,
                NewMessage {
                    item_class: "IPM.Configuration.View".into(),
                    subject: format!("cfg {i}"),
                    associated: true,
                    props: serde_json::json!({}),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
    }
    assert_eq!(
        s.folder_counts_filtered(a.id, inbox.id, true)
            .await
            .unwrap()
            .total,
        2
    );
    assert_eq!(
        s.folder_counts_filtered(a.id, sub.id, true)
            .await
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        s.folder_counts_filtered(a.id, inbox.id, false)
            .await
            .unwrap()
            .total,
        3
    );
    assert_eq!(
        s.folder_counts_filtered(a.id, sub.id, false)
            .await
            .unwrap()
            .total,
        0
    );

    let pool =
        sqlx::SqlitePool::connect(&format!("sqlite://{}", d.path().join("store.db").display()))
            .await
            .unwrap();
    let plan: String = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {}",
        ex_store::FAI_COUNTS_SQL
            .replacen('?', "1", 1)
            .replacen('?', "1", 1)
    )))
    .fetch_all(&pool)
    .await
    .unwrap()
    .iter()
    .map(|r| r.get::<String, _>(3))
    .collect::<Vec<_>>()
    .join(" | ");
    assert!(plan.contains("item_folder_flags (folder_id=?)"), "{plan}");
}

#[tokio::test]
async fn associated_messages_stay_out_of_the_other_protocols_view() {
    let (_d, s) = store().await;
    let a = s.create_account("a@example.com", "A", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let mut events = s.subscribe();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let fai = s
        .create_message(
            a.id,
            inbox.id,
            NewMessage {
                item_class: "IPM.Configuration.Autocomplete".into(),
                subject: "cfg".into(),
                associated: true,
                props: serde_json::json!({}),
                overlay: vec![PropBlob {
                    tag: 0x6001_0003,
                    value: vec![9, 0, 0, 0],
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(fai.flags.contains(Flags::ASSOCIATED));
    let _ = events.recv().await.unwrap();
    assert!(events.try_recv().is_err(), "FAI changes are not broadcast");
    assert_eq!(s.items(a.id, inbox.id).await.unwrap().len(), 1);
    assert_eq!(s.folder_counts(a.id, inbox.id).await.unwrap().total, 1);
    assert_eq!(s.changes(a.id, inbox.id, 0).await.unwrap().changed.len(), 1);
    assert!(!s.has_changes(a.id, inbox.id, m.modseq).await.unwrap());
    assert_eq!(
        s.items_filtered(a.id, inbox.id, Some(true))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        s.items_filtered(a.id, inbox.id, None).await.unwrap().len(),
        2
    );
    assert_eq!(
        s.folder_counts_filtered(a.id, inbox.id, true)
            .await
            .unwrap()
            .total,
        1
    );
    // An update cannot clear the FAI bit; deleting leaves no tombstone for others.
    let up = s
        .update_message(
            a.id,
            fai.id,
            MessageUpdate {
                flags: Some(Flags::SEEN),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(up.flags.contains(Flags::ASSOCIATED) && up.flags.contains(Flags::SEEN));
    s.delete_message(a.id, fai.id).await.unwrap();
    assert!(
        s.changes(a.id, inbox.id, 0)
            .await
            .unwrap()
            .removed
            .is_empty()
    );
    assert!(
        s.items_filtered(a.id, inbox.id, Some(true))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn create_and_update_messages_in_one_change() {
    let (_d, s) = store().await;
    let a = s.create_account("a@example.com", "A", None).await.unwrap();
    let drafts = s.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    let m = s
        .create_message(
            a.id,
            drafts.id,
            NewMessage {
                item_class: "IPM.Note".into(),
                flags: Flags::DRAFT,
                raw: Some(MSG.to_vec()),
                keywords: vec!["Blue".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (m.subject.as_str(), m.item_class.as_str(), m.created_modseq),
        ("Hello there", "IPM.Note", m.modseq)
    );
    assert_eq!(m.keywords, vec!["Blue".to_owned()]);
    let new_raw =
        b"From: a@example.com\r\nTo: b@example.com\r\nSubject: Edited\r\n\r\nx\r\n".to_vec();
    let up = s
        .update_message(
            a.id,
            m.id,
            MessageUpdate {
                raw: Some(new_raw.clone()),
                item_class: Some("IPM.Note.Custom".into()),
                flags: Some(Flags::DRAFT.with(Flags::SEEN)),
                overlay_set: vec![PropBlob {
                    tag: 0x0017_0003,
                    value: vec![2, 0, 0, 0],
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (
            up.subject.as_str(),
            up.item_class.as_str(),
            up.created_modseq
        ),
        ("Edited", "IPM.Note.Custom", m.created_modseq)
    );
    assert_eq!(up.modseq, m.modseq + 1);
    assert_eq!(s.item_content(&up).await.unwrap(), new_raw);
    // A non-MIME item: subject and JSON props.
    let c = s
        .create_message(
            a.id,
            drafts.id,
            NewMessage {
                item_class: "IPM.Contact".into(),
                subject: "Ann".into(),
                props: serde_json::json!({"given_name": "Ann"}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let c2 = s
        .update_message(
            a.id,
            c.id,
            MessageUpdate {
                subject: Some("Ann Lee".into()),
                props: Some(serde_json::json!({"given_name": "Ann", "surname": "Lee"})),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(c2.subject, "Ann Lee");
    assert_eq!(c2.props["surname"], "Lee");
    // MIME content cannot be set on a non-MIME item.
    assert!(matches!(
        s.update_message(
            a.id,
            c.id,
            MessageUpdate {
                raw: Some(MSG.to_vec()),
                ..Default::default()
            }
        )
        .await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn ics_change_numbers_separate_content_from_read_state() {
    use ex_store::MessageUpdate;
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let drafts = s.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap();
    assert_eq!((ics.meta.change_cn, ics.meta.read_cn), (m.modseq, 0));
    assert!(ics.meta.src_key.is_none());

    // Read flag only: read_cn moves, change_cn stays.
    let r = s.set_flags(a.id, m.id, Flags::SEEN, None).await.unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap();
    assert_eq!((ics.meta.change_cn, ics.meta.read_cn), (m.modseq, r.modseq));

    // Another flag: a content change.
    let f = s
        .set_flags(a.id, m.id, Flags::SEEN.with(Flags::FLAGGED), None)
        .await
        .unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap();
    assert_eq!((ics.meta.change_cn, ics.meta.read_cn), (f.modseq, r.modseq));

    // update_message that flips only the read flag does not count as a content change; one with a subject does.
    let u = s
        .update_message(
            a.id,
            m.id,
            MessageUpdate {
                flags: Some(Flags::FLAGGED),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap();
    assert_eq!((ics.meta.change_cn, ics.meta.read_cn), (f.modseq, u.modseq));
    let u2 = s
        .update_message(
            a.id,
            m.id,
            MessageUpdate {
                subject: Some("New".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        s.item_ics(a.id, m.id).await.unwrap().meta.change_cn,
        u2.modseq
    );

    // A move is a content change (the item is new in the destination folder).
    let mv = s.move_item(a.id, m.id, drafts.id).await.unwrap();
    assert_eq!(
        s.item_ics(a.id, m.id).await.unwrap().meta.change_cn,
        mv.modseq
    );

    // ics_items filters by FAI-ness and reports the folder's modseq snapshot.
    let (snap, items) = s.ics_items(a.id, drafts.id, Some(false)).await.unwrap();
    assert_eq!(items.len(), 1);
    assert!(snap >= mv.modseq);
    assert!(
        s.ics_items(a.id, drafts.id, Some(true))
            .await
            .unwrap()
            .1
            .is_empty()
    );
}

#[tokio::test]
async fn ics_identity_lookup_and_staleness() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.set_item_identity(a.id, m.id, b"src", b"chg", b"pcl")
        .await
        .unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap();
    assert_eq!(ics.meta.src_key.as_deref(), Some(&b"src"[..]));
    assert!(ics.meta.identity_fresh());
    assert_eq!(
        s.item_by_source_key(a.id, b"src").await.unwrap(),
        Some(m.id)
    );
    assert_eq!(s.item_by_source_key(a.id, b"other").await.unwrap(), None);
    // A later change makes the stored change key stale, but the source key keeps naming the item.
    s.set_flags(a.id, m.id, Flags::FLAGGED, None).await.unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap();
    assert!(!ics.meta.identity_fresh());
    assert_eq!(
        s.item_by_source_key(a.id, b"src").await.unwrap(),
        Some(m.id)
    );
    // Folders.
    s.set_folder_identity(a.id, inbox.id, b"fsrc", b"fchg", b"fpcl")
        .await
        .unwrap();
    assert_eq!(
        s.folder_by_source_key(a.id, b"fsrc").await.unwrap(),
        Some(inbox.id)
    );
    assert!(
        s.folder_ics(a.id, inbox.id)
            .await
            .unwrap()
            .meta
            .identity_fresh()
    );
}

#[tokio::test]
async fn replica_ids_are_unique_and_share_the_change_number_sequence() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let first = s.allocate_replica_ids(a.id, 5).await.unwrap();
    let second = s.allocate_replica_ids(a.id, 1).await.unwrap();
    assert_eq!(second, first + 5);
    let cn = s.allocate_change_number(a.id).await.unwrap();
    assert_eq!(cn as u64, second + 1);
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    assert!(
        m.modseq as u64 > second + 1,
        "later changes sort after allocated ids"
    );
}

#[tokio::test]
async fn times_and_creator_are_stored_per_object() {
    use ex_store::MessageUpdate;
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let delivered = chrono::DateTime::parse_from_rfc3339("2020-01-02T03:04:05Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], Some(delivered))
        .await
        .unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap().meta;
    // Created now, not at the delivery time.
    let now = chrono::Utc::now().timestamp_millis();
    assert!(
        (now - ics.created_ms).abs() < 60_000,
        "created {} now {}",
        ics.created_ms,
        now
    );
    assert_eq!(ics.created_ms, ics.modified_ms);
    assert_eq!(ics.creator, None);

    // A read flip leaves the modification time alone; a content change moves it.
    s.set_item_times(a.id, m.id, Some(1_000), Some(2_000))
        .await
        .unwrap();
    s.set_flags(a.id, m.id, Flags::SEEN, None).await.unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap().meta;
    assert_eq!((ics.created_ms, ics.modified_ms), (1_000, 2_000));
    s.update_message(
        a.id,
        m.id,
        MessageUpdate {
            subject: Some("Changed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ics = s.item_ics(a.id, m.id).await.unwrap().meta;
    assert_eq!(ics.created_ms, 1_000);
    assert!(ics.modified_ms > 2_000);

    s.set_item_creator(a.id, m.id, a.id).await.unwrap();
    assert_eq!(
        s.item_ics(a.id, m.id).await.unwrap().meta.creator,
        Some(a.id)
    );

    // Folders: created once, modified when they change.
    let f = s.folder_ics(a.id, inbox.id).await.unwrap().meta;
    assert!(f.created_ms > 0 && f.modified_ms >= f.created_ms);
    s.set_folder_times(a.id, inbox.id, Some(5), Some(6))
        .await
        .unwrap();
    let f = s.folder_ics(a.id, inbox.id).await.unwrap().meta;
    assert_eq!((f.created_ms, f.modified_ms), (5, 6));
    s.set_folder_hidden(a.id, inbox.id, true).await.unwrap();
    assert!(
        s.folder_ics(a.id, inbox.id).await.unwrap().meta.modified_ms > 6,
        "a folder change moves the modification time"
    );
}

#[tokio::test]
async fn working_hours_default_then_stored() {
    use ex_store::{WorkingHours, work_days};
    let (_d, s) = store().await;
    let a = s
        .create_account("wh@example.com", "WH", None)
        .await
        .unwrap();
    let w = s.working_hours(a.id).await.unwrap();
    assert!(w.is_default);
    assert_eq!(
        (w.days, w.start_minutes, w.end_minutes),
        (work_days::WORK_WEEK, 480, 1020)
    );
    let mut mine = w.clone();
    mine.days = work_days::MONDAY | work_days::SATURDAY;
    mine.start_minutes = 600;
    mine.time_zone.name = "W. Europe Standard Time".into();
    mine.time_zone.bias = -60;
    // A zone without daylight saving time is written with the empty SYSTEMTIME (`00:00:00`, `00/00/00`).
    for t in [&mut mine.time_zone.standard, &mut mine.time_zone.daylight] {
        t.time = "00:00:00".into();
        t.date = "00/00/00".into();
    }
    mine.is_default = false;
    s.set_working_hours(a.id, &mine).await.unwrap();
    assert_eq!(s.working_hours(a.id).await.unwrap(), mine);
    // A second write replaces the configuration message instead of adding one.
    mine.end_minutes = 1080;
    s.set_working_hours(a.id, &mine).await.unwrap();
    assert_eq!(s.working_hours(a.id).await.unwrap(), mine);
    let _: Option<WorkingHours> = None;
}

// ---------------------------------------------------------------------------------- quotas and Recoverable Items

#[tokio::test]
async fn delete_goes_to_recoverable_items_and_is_purged_after_the_retention() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m = s
        .append_message(
            a.id,
            inbox.id,
            MSG,
            Flags::SEEN.with(Flags::DELETED),
            &[],
            None,
        )
        .await
        .unwrap();
    let before = s.usage(a.id).await.unwrap();
    assert_eq!(
        (before.items, before.size, before.deleted_items),
        (1, MSG.len() as u64, 0)
    );
    let base = s.changes(a.id, inbox.id, 0).await.unwrap().modseq;

    s.delete_item(a.id, m.id).await.unwrap();
    // Gone for every folder view, announced as a removal, counted as deleted items.
    assert!(s.items(a.id, inbox.id).await.unwrap().is_empty());
    let ch = s.changes(a.id, inbox.id, base).await.unwrap();
    assert_eq!(ch.removed.len(), 1);
    let u = s.usage(a.id).await.unwrap();
    assert_eq!(
        (u.items, u.size, u.deleted_items, u.deleted_size),
        (0, 0, 1, MSG.len() as u64)
    );
    assert!(
        s.items_by_message_id(a.id, "1@example.com")
            .await
            .unwrap()
            .is_empty(),
        "the dumpster is not searched"
    );
    let d = s
        .dumpster_items(a.id, DumpsterFolder::Deletions)
        .await
        .unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].original_folder, Some(inbox.id));
    assert!(
        !d[0].item.flags.contains(Flags::DELETED),
        "the expunge mark is dropped"
    );
    // Hidden from the normal hierarchy; MAPI lists it.
    let names: Vec<String> = s
        .folders(a.id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.display_name)
        .collect();
    assert!(
        !names
            .iter()
            .any(|n| n == "Recoverable Items" || n == "Deletions")
    );
    let all: Vec<String> = s
        .folders_all(a.id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.display_name)
        .collect();
    for n in ["Recoverable Items", "Deletions", "Purges", "Versions"] {
        assert!(all.iter().any(|x| x == n), "{n}");
    }

    // Not yet expired, then expired with the default 14 days.
    assert_eq!(
        s.purge_expired(chrono::Utc::now() + chrono::Duration::days(13))
            .await
            .unwrap()
            .purged,
        0
    );
    assert_eq!(
        s.purge_expired(chrono::Utc::now() + chrono::Duration::days(15))
            .await
            .unwrap()
            .purged,
        1
    );
    assert!(s.item(a.id, m.id).await.is_err());
    assert_eq!(s.usage(a.id).await.unwrap(), Default::default());

    // A mailbox with its own retention.
    s.set_attr(
        a.id,
        "retention.use_database_defaults",
        "false",
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    s.set_attr(
        a.id,
        "retention.deleted_items_seconds",
        "3600",
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.delete_item(a.id, m.id).await.unwrap();
    assert_eq!(
        s.purge_expired(chrono::Utc::now() + chrono::Duration::hours(2))
            .await
            .unwrap()
            .purged,
        1
    );
}

#[tokio::test]
async fn litigation_hold_keeps_expired_dumpster_items_in_purges() {
    // Under an absolute litigation hold an expired item moves to Purges.
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    s.set_attr(
        a.id,
        ex_store::quota::attrs::LITIGATION_HOLD,
        "true",
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.delete_item(a.id, m.id).await.unwrap();
    let late = chrono::Utc::now() + chrono::Duration::days(15);
    let st = s.purge_expired(late).await.unwrap();
    assert_eq!((st.purged, st.moved_to_purges), (0, 1));
    assert_eq!(
        s.dumpster_items(a.id, DumpsterFolder::Purges)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        s.dumpster_items(a.id, DumpsterFolder::Deletions)
            .await
            .unwrap()
            .is_empty()
    );
    // Purges is left alone, and the hold ending lets the item expire.
    let st = s.purge_expired(late).await.unwrap();
    assert_eq!((st.purged, st.moved_to_purges), (0, 0));
    s.set_attr(
        a.id,
        ex_store::quota::attrs::LITIGATION_HOLD,
        "false",
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    assert_eq!(s.purge_expired(late).await.unwrap().purged, 1);
}

/// Calendar Logging; `GetOrCreateDefaultFolder` makes the others under the root, once, outside the mailbox usage.
#[tokio::test]
async fn the_audit_folders_are_made_on_demand_in_the_dumpster_tree() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let root = s.special_folder(a.id, "recoverableitems").await.unwrap();
    let children = |all: Vec<ex_store::Folder>| {
        let mut v: Vec<String> = all
            .into_iter()
            .filter(|f| f.parent_id == Some(root.id))
            .map(|f| f.display_name)
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        children(s.folders_all(a.id).await.unwrap()),
        ["Calendar Logging", "Deletions", "Purges", "Versions"]
    );
    for (name, key, display) in [
        ("recoverableitemsdiscoveryholds", "rdiscoveryholds", "DiscoveryHolds"),
        ("audits", "raudits", "Audits"),
        ("AdminAuditLogs", "radminauditlogs", "AdminAuditLogs"),
    ] {
        let f = s.default_folder_on_demand(a.id, name).await.unwrap().unwrap();
        assert_eq!(
            (f.parent_id, f.display_name.as_str(), f.folder_class.as_str()),
            (Some(root.id), display, "")
        );
        assert_eq!(s.special_folder(a.id, key).await.unwrap().id, f.id);
        assert_eq!(s.default_folder_on_demand(a.id, name).await.unwrap().unwrap().id, f.id);
    }
    assert_eq!(children(s.folders_all(a.id).await.unwrap()).len(), 7);
    assert!(!s.folders(a.id).await.unwrap().iter().any(|f| f.display_name == "Audits"));
    // Their contents are dumpster contents: not counted in the mailbox usage.
    let audits = s.special_folder(a.id, "raudits").await.unwrap();
    let before = s.usage(a.id).await.unwrap();
    s.append_message(a.id, audits.id, MSG, Flags::default(), &[], None).await.unwrap();
    assert_eq!(s.usage(a.id).await.unwrap().size, before.size);
}

#[tokio::test]
async fn deleting_from_recoverable_items_destroys_and_recover_restores() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m1 = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let m2 = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.delete_item(a.id, m1.id).await.unwrap();
    s.delete_item(a.id, m2.id).await.unwrap();
    let back = s.recover_item(a.id, m1.id, None).await.unwrap();
    assert_eq!(back.folder_id, inbox.id);
    assert_eq!(s.usage(a.id).await.unwrap().items, 1);
    s.delete_item(a.id, m2.id).await.unwrap(); // already in the dumpster: destroyed
    assert!(matches!(s.item(a.id, m2.id).await, Err(Error::NotFound)));
    assert_eq!(s.usage(a.id).await.unwrap().deleted_items, 0);
    assert!(
        s.recover_item(a.id, m1.id, Some(inbox.id)).await.is_err(),
        "not in Recoverable Items"
    );
}

#[tokio::test]
async fn recoverable_items_quota_blocks_further_deletes() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    s.set_attr(
        a.id,
        "quota.recoverable_items",
        &(MSG.len() as u64 + 10).to_string(),
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    let m1 = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let m2 = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.delete_item(a.id, m1.id).await.unwrap();
    assert!(matches!(
        s.delete_item(a.id, m2.id).await,
        Err(Error::QuotaExceeded(QuotaKind::RecoverableItems))
    ));
    assert_eq!(s.items(a.id, inbox.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn quota_limits_status_and_checks() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    // A new mailbox uses the database defaults Exchange SE ships with.
    let q = s.effective_quotas(a.id).await.unwrap();
    assert_eq!(q.issue_warning, Limit::bytes(2_039_480_320));
    assert_eq!(q.prohibit_send, Limit::bytes(2_147_483_648));
    assert_eq!(q.prohibit_send_receive, Limit::bytes(2_469_396_480));
    assert_eq!(q.recoverable_items, Limit::bytes(32_212_254_720));
    assert_eq!(q.recoverable_items_warning, Limit::bytes(21_474_836_480));
    assert_eq!(
        s.deleted_item_retention(a.id).await.unwrap().as_secs(),
        14 * 86_400
    );
    let own = s.mailbox_quotas(a.id).await.unwrap();
    assert!(own.use_database_defaults);
    assert_eq!(
        own.prohibit_send,
        Limit::UNLIMITED,
        "the mailbox's own values read Unlimited while the defaults apply"
    );

    // The mailbox's own limits only count once UseDatabaseQuotaDefaults is false.
    let n = MSG.len() as u64;
    for (k, v) in [
        ("quota.issue_warning", n),
        ("quota.prohibit_send", 2 * n),
        ("quota.prohibit_send_receive", 3 * n),
    ] {
        s.set_attr(a.id, k, &v.to_string(), ex_store::Source::Local)
            .await
            .unwrap();
    }
    assert_eq!(
        s.effective_quotas(a.id).await.unwrap().prohibit_send,
        Limit::bytes(2_147_483_648)
    );
    s.set_attr(
        a.id,
        "quota.use_database_defaults",
        "false",
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    assert_eq!(
        s.storage_limit_status(a.id).await.unwrap(),
        StorageLimitStatus::BelowLimit
    );
    s.check_receive_quota(a.id, n).await.unwrap();
    s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    assert_eq!(
        s.storage_limit_status(a.id).await.unwrap(),
        StorageLimitStatus::IssueWarning
    );
    s.check_send_quota(a.id).await.unwrap(); // 2n is not over 2n
    s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    assert_eq!(
        s.storage_limit_status(a.id).await.unwrap(),
        StorageLimitStatus::ProhibitSend
    );
    assert!(matches!(
        s.check_send_quota(a.id).await,
        Err(Error::QuotaExceeded(QuotaKind::ProhibitSend))
    ));
    s.check_receive_quota(a.id, 0).await.unwrap(); // 3n is not over 3n
    s.check_receive_quota(a.id, n).await.unwrap(); // the incoming size does not count (`Quota.Check`)
    s.append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    assert!(matches!(
        s.check_receive_quota(a.id, 0).await,
        Err(Error::QuotaExceeded(QuotaKind::ProhibitSendReceive))
    ));
    assert_eq!(
        s.storage_limit_status(a.id).await.unwrap(),
        StorageLimitStatus::MailboxDisabled
    );

    // The report goes out once a day for the highest limit exceeded.
    assert_eq!(
        s.quota_report_due(a.id).await.unwrap(),
        Some(ex_store::QuotaMessageClass::SendReceive)
    );
    assert_eq!(s.quota_report_due(a.id).await.unwrap(), None);
}

#[tokio::test]
async fn copy_checks_the_mailbox_quota_a_move_does_not() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let sent = s.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    // A move keeps the size (TopMessage.Move
    // only changes the folder), so the same over-quota mailbox accepts it.
    s.set_attr(
        a.id,
        "quota.use_database_defaults",
        "false",
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    s.set_attr(
        a.id,
        "quota.prohibit_send_receive",
        "10",
        ex_store::Source::Local,
    )
    .await
    .unwrap();
    assert!(matches!(
        s.copy_item(a.id, m.id, sent.id).await,
        Err(Error::QuotaExceeded(QuotaKind::ProhibitSendReceive))
    ));
    assert_eq!(s.items(a.id, sent.id).await.unwrap().len(), 0);
    s.move_item(a.id, m.id, sent.id).await.unwrap();
    assert_eq!(s.items(a.id, sent.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn usage_follows_moves_resizes_and_deletes() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let sent = s.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
    let m = s
        .append_message(a.id, inbox.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    s.move_item(a.id, m.id, sent.id).await.unwrap();
    s.copy_item(a.id, m.id, inbox.id).await.unwrap();
    assert_eq!(s.usage(a.id).await.unwrap().items, 2);
    s.replace_message_content(a.id, m.id, b"Subject: x\r\n\r\nshort\r\n")
        .await
        .unwrap();
    assert_eq!(s.usage(a.id).await.unwrap().size, MSG.len() as u64 + 21);
    s.delete_folder(
        a.id,
        s.create_folder(a.id, inbox.id, "Tmp", "IPF.Note")
            .await
            .unwrap()
            .id,
    )
    .await
    .unwrap();
    s.purge_item(a.id, m.id).await.unwrap();
    assert_eq!(s.usage(a.id).await.unwrap().items, 1);
}

#[tokio::test]
async fn public_folder_read_state_is_per_user() {
    let (_d, s) = store().await;
    let alice = s
        .create_account("alice@example.com", "Alice", None)
        .await
        .unwrap();
    let bob = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let pf = s
        .create_public_folder(s.public_root().await.unwrap().id, "Notices", "IPF.Note")
        .await
        .unwrap();
    let public = s.public_account_id().await.unwrap().unwrap();
    let m1 = s
        .append_message(public, pf.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    let m2 = s
        .append_message(public, pf.id, MSG, Flags::default(), &[], None)
        .await
        .unwrap();
    assert_eq!(
        s.public_folder_counts(alice.id, pf.id)
            .await
            .unwrap()
            .unread,
        2
    );
    s.set_public_read(alice.id, m1.id, true).await.unwrap();
    assert_eq!(
        s.public_folder_counts(alice.id, pf.id)
            .await
            .unwrap()
            .unread,
        1
    );
    assert_eq!(
        s.public_folder_counts(bob.id, pf.id).await.unwrap().unread,
        2,
        "Bob's state is his own"
    );
    assert!(
        s.public_item_read(alice.id, m1.id).await.unwrap()
            && !s.public_item_read(bob.id, m1.id).await.unwrap()
    );
    let view = s.public_items_for_user(alice.id, pf.id).await.unwrap();
    assert_eq!(
        view.iter().map(|(i, r)| (i.id, *r)).collect::<Vec<_>>(),
        vec![(m1.id, true), (m2.id, false)]
    );
    s.set_public_read(alice.id, m1.id, false).await.unwrap();
    assert_eq!(
        s.public_folder_counts(alice.id, pf.id)
            .await
            .unwrap()
            .unread,
        2
    );
    assert!(s.set_public_read(alice.id, 99_999, true).await.is_err());
}

/// Imap4Mailbox lists every folder whose IsHidden is not true. The lab lists Conversation History once a MAPI client has logged
/// on; a fresh mailbox has no Sync Issues tree (Exchange never creates it, `DefaultFoldersCatalog`: `FolderNoCreator`); a folder
/// the client hid stays hidden.
#[tokio::test]
async fn logon_reveals_conversation_history_only() {
    let (_dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let visible = |s: &Store| {
        let s = s.clone();
        async move {
            s.folders_all(a.id)
                .await
                .unwrap()
                .into_iter()
                .filter(|f| !f.hidden)
                .map(|f| f.display_name)
                .collect::<Vec<_>>()
        }
    };
    let before = visible(&s).await;
    assert!(
        !before
            .iter()
            .any(|n| n == "Conversation History" || n == "Sync Issues"),
        "{before:?}"
    );
    assert!(s.reveal_logon_folders(a.id).await.unwrap());
    let after = visible(&s).await;
    assert!(
        after.iter().any(|x| x == "Conversation History"),
        "{after:?}"
    );
    for n in [
        "Sync Issues",
        "Conflicts",
        "Local Failures",
        "Server Failures",
    ] {
        assert!(
            !after.iter().any(|x| x == n),
            "{n} must not be created: {after:?}"
        );
    }
    assert!(!after.iter().any(|n| n == "Archive"), "{after:?}");
    assert!(!s.reveal_logon_folders(a.id).await.unwrap());
}

/// Outlook creates the four folders and writes their entry ids into PidTagAdditionalRenEntryIds (`Ex12MultivalueEntryIdStrategy`:
/// 0 Conflicts, 1 SyncIssues, 2 LocalFailures, 3 ServerFailures). That write makes them the default folders; a folder under the
/// wrong parent or a folder with a role is not adopted.
#[tokio::test]
async fn sync_issue_folders_are_registered_from_the_client_created_tree() {
    let (_dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let top = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    let sync = s
        .create_folder(a.id, top.id, "Sync Issues", "IPF.Note")
        .await
        .unwrap();
    let conflicts = s
        .create_folder(a.id, sync.id, "Conflicts", "IPF.Note")
        .await
        .unwrap();
    let local = s
        .create_folder(a.id, sync.id, "Local Failures", "IPF.Note")
        .await
        .unwrap();
    let server = s
        .create_folder(a.id, sync.id, "Server Failures", "IPF.Note")
        .await
        .unwrap();
    let elsewhere = s
        .create_folder(a.id, top.id, "Elsewhere", "IPF.Note")
        .await
        .unwrap();
    // Writing the pointers of a folder that is not below Sync Issues adopts nothing.
    assert!(
        !s.register_sync_issue_folders(a.id, &[("conflicts", elsewhere.id)])
            .await
            .unwrap()
    );
    assert!(s.special_folder(a.id, "conflicts").await.is_err());
    assert!(
        s.register_sync_issue_folders(
            a.id,
            &[
                ("conflicts", conflicts.id),
                ("syncissues", sync.id),
                ("localfailures", local.id),
                ("serverfailures", server.id)
            ]
        )
        .await
        .unwrap()
    );
    for (key, id) in [
        ("syncissues", sync.id),
        ("conflicts", conflicts.id),
        ("localfailures", local.id),
        ("serverfailures", server.id),
    ] {
        let f = s.special_folder(a.id, key).await.unwrap();
        assert_eq!(f.id, id, "{key}");
        assert!(!f.hidden, "{key}");
    }
    // The same pointers again take no change number.
    assert!(
        !s.register_sync_issue_folders(
            a.id,
            &[("syncissues", sync.id), ("conflicts", conflicts.id)]
        )
        .await
        .unwrap()
    );
}

#[tokio::test]
async fn logon_does_not_reveal_a_folder_the_client_hid() {
    let (_dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    assert!(s.reveal_logon_folders(a.id).await.unwrap());
    let ch = s
        .folder_by_role(a.id, FolderRole::ConversationHistory)
        .await
        .unwrap();
    s.set_folder_overlay(
        a.id,
        ch.id,
        &[ex_store::PropBlob {
            tag: 0x10F4_000B,
            value: vec![1],
        }],
        &[],
    )
    .await
    .unwrap();
    assert!(!s.reveal_logon_folders(a.id).await.unwrap());
    assert!(s.folder(a.id, ch.id).await.unwrap().hidden);
}

/// A transaction that read and then wrote used to fail with SQLITE_BUSY_SNAPSHOT (517, "database is locked") when another
/// writer committed in between, whatever the busy timeout. Writers now begin with BEGIN IMMEDIATE and wait their turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writers_never_see_database_is_locked() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let s = std::sync::Arc::new(s);
    let mut tasks = Vec::new();
    for n in 0..8 {
        let s = s.clone();
        let (aid, fid) = (a.id, inbox.id);
        tasks.push(tokio::spawn(async move {
            // The longest a call waited, and where: a failure has to say what failed and after how long.
            let mut slowest = (std::time::Duration::ZERO, "");
            for round in 0..25 {
                macro_rules! timed {
                    ($what:literal, $call:expr) => {{
                        let started = std::time::Instant::now();
                        $call.await.map_err(|e| format!("writer {n} round {round}: {} failed after {:?}: {e}", $what, started.elapsed()))?;
                        slowest = slowest.max((started.elapsed(), $what));
                    }};
                }
                timed!("append", s.append_message(aid, fid, MSG, Flags::default(), &[], None));
                timed!("ensure_special_folders", s.ensure_special_folders(aid));
                timed!("reveal_logon_folders", s.reveal_logon_folders(aid));
            }
            Ok::<_, String>(slowest)
        }));
    }
    let mut slowest = (std::time::Duration::ZERO, "");
    let mut errors = Vec::new();
    for t in tasks {
        match t.await.unwrap() {
            Ok(s) => slowest = slowest.max(s),
            Err(e) => errors.push(e),
        }
    }
    println!("slowest call: {} {:?}", slowest.1, slowest.0);
    // One line, so that a log filtered for "panicked" lines still has it after the location.
    assert!(errors.is_empty(), "panicked writers: {}", errors.join("; "));
}

#[tokio::test]
async fn durability_full_is_the_default_and_blobs_survive_roundtrip() {
    use ex_store::Durability;
    assert_eq!(StoreOptions::default().durability, Durability::Full);
    for d in [Durability::Full, Durability::Normal] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open_with(
            dir.path(),
            StoreOptions {
                durability: d,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let a = s
            .create_account("bob@example.com", "Bob", None)
            .await
            .unwrap();
        let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
        let msg = big_message("d");
        let m = s
            .append_message(a.id, inbox.id, &msg, Flags::default(), &[], None)
            .await
            .unwrap();
        // The same message again takes the "file exists" path (touch, fsync in Full mode).
        let m2 = s
            .append_message(a.id, inbox.id, &msg, Flags::default(), &[], None)
            .await
            .unwrap();
        assert_eq!(m.blob, m2.blob);
        assert_eq!(s.item_content(&m).await.unwrap(), msg);
        // No temp files are left behind.
        assert!(
            blob_files(&dir.path().join("blobs")).iter().all(|p| !p
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with('.'))
        );
    }
}

/// `cargo test -p ex-store --release --test store -- --ignored --nocapture delivery_cost`
#[tokio::test]
#[ignore]
async fn delivery_cost_normal_vs_full() {
    use ex_store::Durability;
    let n = 300;
    for d in [Durability::Normal, Durability::Full] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open_with(
            dir.path(),
            StoreOptions {
                durability: d,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let a = s
            .create_account("bob@example.com", "Bob", None)
            .await
            .unwrap();
        let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
        let t = std::time::Instant::now();
        for i in 0..n {
            s.append_message(
                a.id,
                inbox.id,
                &big_message(&format!("m{i}")),
                Flags::default(),
                &[],
                None,
            )
            .await
            .unwrap();
        }
        let e = t.elapsed();
        println!(
            "{d:?}: {n} messages in {e:?} ({:.2} ms each)",
            e.as_secs_f64() * 1000.0 / n as f64
        );
    }
}

/// DefaultFoldersCatalog (lab, fresh mailbox): the folders made when the mailbox session is first opened, with their parent, class
/// and the key the protocols map to; the listing for EWS has them, IMAP and ActiveSync (`folders`) none.
#[tokio::test]
async fn fresh_hierarchy_has_the_catalog_default_folders() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let want: &[(&str, &str, &str)] = &[
        ("graphstore", "GraphStore", ""),
        ("pace", "PACE", ""),
        ("xrmprojects", "XrmProjects", ""),
        ("orionnotes", "Orion Notes", "IPF.Task"),
        ("meetingspaces", "MeetingSapces", ""),
        ("mailboxassociation", "MailboxAssociations", ""),
        (
            "passthroughsearch",
            "Pass-Through Search Results",
            "IPF.StoreItem.PassThroughSearchResults",
        ),
        (
            "defaultfolderhistory",
            "DefaultFoldersChangeHistory",
            "IPM.DefaultFolderHistoryItem",
        ),
        ("sharing", "Sharing", "IPF.Note"),
        ("commonviews", "Common Views", ""),
    ];
    for (key, name, class) in want {
        let f = s.special_folder(a.id, key).await.unwrap();
        assert_eq!(
            (
                f.parent_id,
                f.display_name.as_str(),
                f.folder_class.as_str()
            ),
            (Some(root.id), *name, *class),
            "{key}"
        );
        assert!(f.hidden && f.listed_by_ews(), "{key}");
    }
    let gs = s.special_folder(a.id, "graphstore").await.unwrap();
    assert_eq!(
        s.special_folder(a.id, "graphedges")
            .await
            .unwrap()
            .parent_id,
        Some(gs.id)
    );
    // Lazily created ones are not there.
    for n in ["Clutter", "Scheduled", "Reminders"] {
        assert!(
            s.folders_all(a.id)
                .await
                .unwrap()
                .iter()
                .all(|f| f.display_name != n),
            "{n}"
        );
    }
    assert!(
        s.folders(a.id)
            .await
            .unwrap()
            .iter()
            .all(|f| f.special.is_none())
    );
    let (ews, _) = s.folder_changes_ews(a.id, 0).await.unwrap();
    assert!(ews.iter().any(|f| f.display_name == "GraphStore"));
    let (plain, _) = s.folder_changes(a.id, 0).await.unwrap();
    assert!(plain.iter().all(|f| f.special.is_none()));
}

/// A mailbox from an earlier build gets the new folders when the store opens, its old classes are corrected, and a same-named
/// folder a user made is left alone while the default folder takes the next name (`DefaultFolderHelper` name candidates).
#[tokio::test]
async fn upgrade_adds_missing_default_folders_fixes_classes_and_avoids_name_conflicts() {
    let (dir, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let n = s.folders_all(a.id).await.unwrap().len();
    let pool = sqlx::SqlitePool::connect(&format!(
        "sqlite://{}",
        dir.path().join("store.db").display()
    ))
    .await
    .unwrap();
    sqlx::query("DELETE FROM folder WHERE special IN ('graphedges','graphstore','xrmprojects','pace','delvenotifications')").execute(&pool).await.unwrap();
    sqlx::query("UPDATE folder SET folder_class = 'IPF.Note' WHERE special = 'commonviews'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE folder SET folder_class = 'IPF.Custom' WHERE special = 'finder'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO folder (account_id, parent_id, display_name, folder_class, uid_validity, modseq, hidden) VALUES (?, ?, 'xrmprojects', 'IPF.Note', 1, 1, 0)")
        .bind(a.id)
        .bind(root.id)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    drop(s);
    let s = Store::open(dir.path()).await.unwrap();
    assert_eq!(s.folders_all(a.id).await.unwrap().len(), n + 1);
    assert_eq!(
        s.special_folder(a.id, "commonviews")
            .await
            .unwrap()
            .folder_class,
        ""
    );
    assert_eq!(
        s.special_folder(a.id, "finder").await.unwrap().folder_class,
        "IPF.Custom",
        "a class a client wrote stays"
    );
    assert_eq!(
        s.special_folder(a.id, "xrmprojects")
            .await
            .unwrap()
            .display_name,
        "XrmProjects1"
    );
    let user = s
        .folders(a.id)
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.display_name == "xrmprojects")
        .unwrap();
    assert!(user.special.is_none() && !user.hidden);
    let gs = s.special_folder(a.id, "graphstore").await.unwrap();
    assert_eq!(
        s.special_folder(a.id, "graphedges")
            .await
            .unwrap()
            .parent_id,
        Some(gs.id)
    );
    let before = s.modseq(a.id).await.unwrap();
    s.ensure_special_folders(a.id).await.unwrap();
    assert_eq!(
        (
            s.folders_all(a.id).await.unwrap().len(),
            s.modseq(a.id).await.unwrap()
        ),
        (n + 1, before)
    );
}

/// `GetOrCreateDefaultFolder` for the folders made on request: created once, a same-named folder of the right class is the default
/// folder, one of another class makes the default folder "Scheduled1".
#[tokio::test]
async fn default_folders_on_demand() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let top = s
        .folder_by_role(a.id, FolderRole::MsgFolderRoot)
        .await
        .unwrap();
    assert!(
        s.default_folder_on_demand(a.id, "inbox")
            .await
            .unwrap()
            .is_none()
    );
    let c = s
        .default_folder_on_demand(a.id, "Clutter")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (c.parent_id, c.folder_class.as_str(), c.hidden),
        (Some(top.id), "IPF.Note", false)
    );
    assert_eq!(
        s.default_folder_on_demand(a.id, "clutter")
            .await
            .unwrap()
            .unwrap()
            .id,
        c.id
    );
    let own = s
        .create_folder(a.id, top.id, "Scheduled", "IPF.Appointment")
        .await
        .unwrap();
    let sch = s
        .default_folder_on_demand(a.id, "scheduled")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (sch.display_name.as_str(), sch.id != own.id),
        ("Scheduled1", true)
    );
    let ch = s
        .default_folder_on_demand(a.id, "conversationhistory")
        .await
        .unwrap()
        .unwrap();
    assert!(!ch.hidden);
    let vm = s
        .default_folder_on_demand(a.id, "voicemail")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        s.default_folder_on_demand(a.id, "voicemail")
            .await
            .unwrap()
            .unwrap()
            .id,
        vm.id
    );
}

/// `Quota.Check` then refuses a write once the archive is over it.
#[tokio::test]
async fn archive_quota_applies_to_the_archive_mailbox() {
    let (_d, s) = store().await;
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let link = s.enable_archive(a.id, None, "Archive").await.unwrap();
    let inbox = s.folder_by_role(link.archive_id, FolderRole::Inbox).await.unwrap();
    // Default: 100 GB / 90 GB, the owner's own (unlimited) limits do not leak in.
    let q = s.effective_quotas(link.archive_id).await.unwrap();
    assert_eq!(q.prohibit_send_receive, Limit::bytes(100 * 1024 * 1024 * 1024));
    assert_eq!(q.prohibit_send, q.prohibit_send_receive);
    assert_eq!(q.issue_warning, Limit::bytes(90 * 1024 * 1024 * 1024));
    s.append_message(link.archive_id, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let n = s.usage(link.archive_id).await.unwrap().size;
    assert!(n > 0);
    let set = |k: &'static str, v: String| {
        let s = s.clone();
        async move { s.set_attr(a.id, k, &v, ex_store::Source::Local).await.unwrap() }
    };
    // A database default of the primary does not matter; ArchiveQuota = size is not over.
    set("quota.use_database_defaults", "true".into()).await;
    set(ex_store::ARCHIVE_WARNING_QUOTA_ATTR, (n - 1).to_string()).await;
    set(ex_store::ARCHIVE_QUOTA_ATTR, n.to_string()).await;
    s.check_storage_shutoff(link.archive_id).await.unwrap();
    assert_eq!(s.storage_limit_status(link.archive_id).await.unwrap(), StorageLimitStatus::IssueWarning);
    // the primary mailbox is unaffected
    assert_eq!(s.storage_limit_status(a.id).await.unwrap(), StorageLimitStatus::BelowLimit);
    s.append_message(link.archive_id, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    assert!(matches!(s.check_storage_shutoff(link.archive_id).await, Err(Error::QuotaExceeded(QuotaKind::ProhibitSendReceive))));
    assert!(matches!(
        s.copy_item(link.archive_id, s.items(link.archive_id, inbox.id).await.unwrap()[0].id, inbox.id).await,
        Err(Error::QuotaExceeded(QuotaKind::ProhibitSendReceive))
    ));
    s.check_storage_shutoff(a.id).await.unwrap();
    // Unlimited lifts it.
    set(ex_store::ARCHIVE_QUOTA_ATTR, "unlimited".into()).await;
    s.check_storage_shutoff(link.archive_id).await.unwrap();
}

/// A logon clears the logoff time and writes the logon
/// time when it is empty or more than a minute old; a logoff writes the logoff time under the same rule.
#[tokio::test]
async fn logon_and_logoff_times_follow_the_one_minute_rule() {
    use chrono::{Duration, TimeZone, Utc};
    let (_d, s) = store().await;
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    assert_eq!(s.mailbox_activity(a.id).await.unwrap(), Default::default());
    let t0 = Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap();
    s.record_logon_at(a.id, t0).await.unwrap();
    let m = s.mailbox_activity(a.id).await.unwrap();
    assert_eq!((m.last_logon, m.last_logoff), (Some(t0), None));
    s.record_logoff_at(a.id, t0 + Duration::seconds(5)).await.unwrap();
    assert_eq!(s.mailbox_activity(a.id).await.unwrap().last_logoff, Some(t0 + Duration::seconds(5)));
    // Within a minute: the logon time stays, the logoff time is cleared again.
    s.record_logon_at(a.id, t0 + Duration::seconds(50)).await.unwrap();
    let m = s.mailbox_activity(a.id).await.unwrap();
    assert_eq!((m.last_logon, m.last_logoff), (Some(t0), None));
    // A logoff is written when empty, and kept for a minute.
    s.record_logoff_at(a.id, t0 + Duration::seconds(55)).await.unwrap();
    s.record_logoff_at(a.id, t0 + Duration::seconds(100)).await.unwrap();
    assert_eq!(s.mailbox_activity(a.id).await.unwrap().last_logoff, Some(t0 + Duration::seconds(55)));
    s.record_logoff_at(a.id, t0 + Duration::seconds(116)).await.unwrap();
    assert_eq!(s.mailbox_activity(a.id).await.unwrap().last_logoff, Some(t0 + Duration::seconds(116)));
    // More than a minute after the last logon: updated.
    s.record_logon_at(a.id, t0 + Duration::seconds(121)).await.unwrap();
    let m = s.mailbox_activity(a.id).await.unwrap();
    assert_eq!((m.last_logon, m.last_logoff), (Some(t0 + Duration::seconds(121)), None));
}

/// A request-based session (EWS, EAS, OWA) logs on when it opens and logs off when it has been idle for the protocol's
/// session time; a request in between keeps it open.
#[tokio::test]
async fn request_sessions_log_off_after_the_idle_time() {
    use ex_store::activity::SessionKind;
    use std::time::Duration;
    let (_d, s) = store().await;
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let idle = Duration::from_millis(300);
    s.record_session_for(a.id, SessionKind::Ews, idle).await;
    let m = s.mailbox_activity(a.id).await.unwrap();
    assert!(m.last_logon.is_some() && m.last_logoff.is_none());
    tokio::time::sleep(Duration::from_millis(200)).await;
    s.record_session_for(a.id, SessionKind::Ews, idle).await; // keeps it open
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(s.mailbox_activity(a.id).await.unwrap().last_logoff.is_none());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let m = s.mailbox_activity(a.id).await.unwrap();
    assert!(m.last_logoff.is_some_and(|off| m.last_logon.is_some_and(|on| off >= on)), "{m:?}");
}

#[tokio::test]
async fn public_folder_limits_are_enforced_and_inherited() {
    use ex_store::pflimits::*;
    let (_d, s) = store().await;
    let root = s.public_root().await.unwrap();
    let public = s.public_account().await.unwrap().id;
    let f = s.create_public_folder(root.id, "Top", "IPF.Note").await.unwrap();
    let mail = |n: usize| format!("Subject: x\r\n\r\n{}", "a".repeat(n)).into_bytes();
    // Without own values there is no limit.
    let first = s.append_message(public, f.id, &mail(3 << 20), Flags::default(), &[], None).await.unwrap();

    // ProhibitPostQuota: refused only when the folder is already over it.
    s.set_pf_limits(f.id, &[(PROHIBIT_POST, 4096)], &[]).await.unwrap();
    s.append_message(public, f.id, &mail(2 << 20), Flags::default(), &[], None).await.unwrap();
    let e = s.append_message(public, f.id, &mail(1), Flags::default(), &[], None).await.unwrap_err();
    assert!(matches!(e, ex_store::Error::QuotaExceeded(ex_store::QuotaKind::PublicFolder)), "{e}");
    // A copy is not held to the quota (PerformMailboxShapeQuotaCheck: only a new message of a public folder).
    let copy = s.copy_item(public, first.id, f.id).await.unwrap();
    s.purge_item(public, copy.id).await.unwrap();
    s.set_pf_limits(f.id, &[(PROHIBIT_POST, -1), (MAX_ITEM, 1024)], &[]).await.unwrap();

    // MaxItemSize: an excess up to 1 MB is accepted.
    s.append_message(public, f.id, &mail(1 << 20), Flags::default(), &[], None).await.unwrap();
    s.append_message(public, f.id, &mail((2 << 20) - 100), Flags::default(), &[], None).await.unwrap();
    let e = s.append_message(public, f.id, &mail(3 << 20), Flags::default(), &[], None).await.unwrap_err();
    assert!(matches!(e, ex_store::Error::QuotaExceeded(ex_store::QuotaKind::PublicFolderItemSize)), "{e}");

    // A new folder takes the sizes, the retention and the read state of its parent, not the age limit.
    s.set_pf_limits(f.id, &[(AGE_LIMIT, 86400), (RETENTION, 2 * 86400), (DISABLE_PER_USER_READ, 1)], &[]).await.unwrap();
    let sub = s.create_public_folder(f.id, "Sub", "IPF.Note").await.unwrap();
    let l = s.pf_limits(sub.id).await.unwrap();
    assert_eq!((l.max_item_kb, l.retention_secs, l.age_limit_secs, l.per_user_read_disabled), (Some(1024), Some(172_800), None, true));

    // One read state for everybody when the state is not per user.
    let (_, a) = (0, s.create_account("u@example.test", "U", None).await.unwrap());
    let item = s.append_message(public, sub.id, &mail(10), Flags::default(), &[], None).await.unwrap();
    s.set_public_read(a.id, item.id, true).await.unwrap();
    assert!(s.item(public, item.id).await.unwrap().flags.contains(Flags::SEEN));
    assert!(s.public_item_read(a.id + 1000, item.id).await.unwrap());
    assert_eq!(s.public_folder_counts(a.id, sub.id).await.unwrap().unread, 0);

    // The age limit moves old items to Recoverable Items, the folder's retention then destroys them.
    let count = |id| {
        let s = s.clone();
        async move { s.items(public, id).await.unwrap().len() }
    };
    let now = chrono::Utc::now();
    s.purge_expired(now + chrono::Duration::hours(12)).await.unwrap();
    assert_eq!(count(f.id).await, 4);
    s.purge_expired(now + chrono::Duration::days(2)).await.unwrap();
    assert_eq!(count(f.id).await, 0);
    assert_eq!(count(sub.id).await, 1, "a folder without an age limit keeps its items");
    let late = s.purge_expired(now + chrono::Duration::days(5)).await.unwrap();
    assert!(late.purged >= 4, "{late:?}");
}

#[tokio::test]
async fn public_folder_values_a_client_stored_delete_nothing_and_negative_values_are_not_set() {
    use ex_store::pflimits::*;
    let (_d, s) = store().await;
    let root = s.public_root().await.unwrap();
    let public = s.public_account().await.unwrap().id;
    let f = s.create_public_folder(root.id, "Old", "IPF.Note").await.unwrap();
    let kept = s.append_message(public, f.id, b"Subject: a\r\n\r\nx", Flags::default(), &[], None).await.unwrap();
    let gone = s.append_message(public, f.id, b"Subject: b\r\n\r\nx", Flags::default(), &[], None).await.unwrap();
    s.delete_item(public, gone.id).await.unwrap();

    // What MAPI and EWS could store before the limits existed: an age limit of 1 s, a retention of 0, a quota of 0.
    let raw = |tag, v: i32| ex_store::PropBlob { tag, value: v.to_le_bytes().to_vec() };
    s.set_folder_overlay(public, f.id, &[raw(AGE_LIMIT, 1), raw(RETENTION, 0), raw(PROHIBIT_POST, 0)], &[]).await.unwrap();
    assert_eq!(s.pf_limits(f.id).await.unwrap(), PfLimits::default());
    s.append_message(public, f.id, b"Subject: c\r\n\r\nx", Flags::default(), &[], None).await.unwrap();
    let now = chrono::Utc::now();
    let report = s.purge_expired(now + chrono::Duration::days(1)).await.unwrap();
    assert_eq!(report.purged, 0, "{report:?}");
    assert_eq!(s.items(public, f.id).await.unwrap().len(), 2);
    let sub = s.create_public_folder(f.id, "Sub", "IPF.Note").await.unwrap();
    assert_eq!(s.pf_limits(sub.id).await.unwrap(), PfLimits::default(), "raw values are not inherited");

    // A negative value is not set: the database retention (14 days) applies, the item is neither aged out nor destroyed.
    s.set_pf_limits(f.id, &[(AGE_LIMIT, -1), (RETENTION, -1)], &[]).await.unwrap();
    let report = s.purge_expired(now + chrono::Duration::days(1)).await.unwrap();
    assert_eq!(report.purged, 0, "{report:?}");
    assert_eq!(s.items(public, f.id).await.unwrap().len(), 2);
    let report = s.purge_expired(now + chrono::Duration::days(30)).await.unwrap();
    assert_eq!(report.purged, 1, "the database retention destroys the deleted item: {report:?}");

    // A later save is held to MaxItemSize too.
    let big = format!("Subject: d\r\n\r\n{}", "a".repeat(3 << 20));
    s.set_pf_limits(f.id, &[(MAX_ITEM, 1024)], &[]).await.unwrap();
    let e = s.replace_message_content(public, kept.id, big.as_bytes()).await.unwrap_err();
    assert!(matches!(e, ex_store::Error::QuotaExceeded(ex_store::QuotaKind::PublicFolderItemSize)), "{e}");
}

#[tokio::test]
async fn public_folder_max_item_size_is_capped_by_the_folder_mailbox() {
    use ex_store::pflimits::MAX_ITEM;
    let (_d, s) = store().await;
    let root = s.public_root().await.unwrap();
    let public = s.public_account().await.unwrap().id;
    let f = s.create_public_folder(root.id, "Big", "IPF.Note").await.unwrap();
    let mail = |mb: usize| format!("Subject: x\r\n\r\n{}", "a".repeat(mb << 20)).into_bytes();
    let post = |raw: Vec<u8>| {
        let s = s.clone();
        async move { s.append_message(public, f.id, &raw, Flags::default(), &[], None).await }
    };
    // No own value: not checked, as before.
    post(mail(14)).await.unwrap();
    // 50 MB on the folder, but the organization's 10 MB holds for the folder mailbox.
    s.set_pf_limits(f.id, &[(MAX_ITEM, 50 * 1024)], &[]).await.unwrap();
    post(mail(10)).await.unwrap();
    assert!(post(mail(14)).await.is_err());
    // The mailbox's own limits replace the organization's; the larger of send and receive counts.
    for (name, v) in [("limits.max_send_size", 1u64 << 20), ("limits.max_receive_size", 20 << 20)] {
        s.set_attr(public, name, &v.to_string(), ex_store::Source::Local).await.unwrap();
    }
    post(mail(14)).await.unwrap();
    s.set_attr(public, "limits.max_receive_size", &(1u64 << 20).to_string(), ex_store::Source::Local).await.unwrap();
    assert!(post(mail(3)).await.is_err());
}
