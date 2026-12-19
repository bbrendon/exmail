//! The stored message size (`PidTagMessageSize`) every protocol reads, the conversation index of a non-MIME item and
//! the folder changes that include deleted internal folders.

use ex_store::{Flags, FolderRole, NewMessage, Store};
use sqlx::Connection;

async fn sql(dir: &tempfile::TempDir, q: &str) {
    let mut c = sqlx::SqliteConnection::connect(&format!(
        "sqlite://{}",
        dir.path().join("store.db").display()
    ))
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(q.to_owned()))
        .execute(&mut c)
        .await
        .unwrap();
}

async fn open() -> (tempfile::TempDir, Store, i64) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    (dir, s, a.id)
}

const MAIL: &[u8] = b"From: a@example.com\r\nTo: bob@example.com, c@example.com\r\nSubject: hi\r\nMessage-ID: <1@x>\r\n\r\nhello there\r\n";

#[tokio::test]
async fn every_item_has_one_stored_size_that_follows_flags_and_content() {
    let (_d, s, aid) = open().await;
    let inbox = s.folder_by_role(aid, FolderRole::Inbox).await.unwrap().id;
    let it = s
        .append_message(aid, inbox, MAIL, Flags::default(), &[], None)
        .await
        .unwrap();
    let base = s.message_size(aid, it.id).await.unwrap();
    // The MIME plus the header block, the native body and the two recipients.
    assert!(base > it.size + 2000, "{base} {}", it.size);
    // An answered message carries the last-verb properties, the first category its property (lab: +608).
    s.set_flags(aid, it.id, Flags::ANSWERED, Some(&["Red".to_owned()]))
        .await
        .unwrap();
    assert_eq!(s.message_size(aid, it.id).await.unwrap(), base + 300 + 608);
    // The IMAP/POP listing reads the same value.
    let row = s
        .imap_index(aid, inbox)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.id == it.id)
        .unwrap();
    assert_eq!(row.size, base + 908);
    // A copy has the size of its source; replaced content recomputes it.
    let copy = s
        .copy_item(
            aid,
            it.id,
            s.folder_by_role(aid, FolderRole::Drafts).await.unwrap().id,
        )
        .await
        .unwrap();
    assert_eq!(s.message_size(aid, copy.id).await.unwrap(), base + 908);
    let bigger = [MAIL, "x".repeat(500).as_bytes()].concat();
    s.replace_message_content(aid, it.id, &bigger)
        .await
        .unwrap();
    assert!(s.message_size(aid, it.id).await.unwrap() > base + 908 + 500);
    assert!(s.message_size(aid, 9999).await.is_err());
}

#[tokio::test]
async fn a_property_item_has_a_stored_size_too_and_old_rows_are_backfilled() {
    let (d, s, aid) = open().await;
    let cal = s
        .folder_by_role(aid, FolderRole::Calendar)
        .await
        .unwrap()
        .id;
    let mk = |subject: &str, p: serde_json::Value| NewMessage {
        item_class: "IPM.Appointment".into(),
        subject: subject.into(),
        props: p,
        ..Default::default()
    };
    let small = s
        .create_message(aid, cal, mk("a", serde_json::json!({ "location": "x" })))
        .await
        .unwrap();
    let big = s
        .create_message(
            aid,
            cal,
            mk("a", serde_json::json!({ "location": "x".repeat(300) })),
        )
        .await
        .unwrap();
    let (a, b) = (
        s.message_size(aid, small.id).await.unwrap(),
        s.message_size(aid, big.id).await.unwrap(),
    );
    assert_eq!(b - a, 2 * 299);
    // update_props moves it.
    s.update_props(aid, small.id, "a", &serde_json::json!({ "location": "xx" }))
        .await
        .unwrap();
    assert_eq!(s.message_size(aid, small.id).await.unwrap(), a + 2);
    // A row written before the column (NULL) reports its stored form until the backfill fills it in.
    sql(&d, "UPDATE item SET msg_size = NULL").await;
    assert_eq!(s.message_size(aid, big.id).await.unwrap(), big.size);
    assert!(s.backfill_message_sizes(10).await.unwrap() >= 2);
    assert_eq!(s.message_size(aid, big.id).await.unwrap(), b);
    assert_eq!(s.backfill_message_sizes(10).await.unwrap(), 0);
}

#[tokio::test]
async fn a_non_mime_item_gets_the_store_conversation_index() {
    let (_d, s, aid) = open().await;
    let cal = s
        .folder_by_role(aid, FolderRole::Calendar)
        .await
        .unwrap()
        .id;
    let it = s
        .create_message(
            aid,
            cal,
            NewMessage {
                item_class: "IPM.Appointment".into(),
                subject: "m".into(),
                props: serde_json::json!({}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let idx = it.conv_index.unwrap();
    assert_eq!(idx.len(), 22);
    // The top FILETIME byte (0x01 until 2057) is not stored: the lab's meeting messages begin `Ad`, not `AQH`.
    assert_eq!(idx[1], 0xdd);
}

#[tokio::test]
async fn folder_changes_all_lists_deleted_internal_folders() {
    let (d, s, aid) = open().await;
    let root = s
        .folder_by_role(aid, FolderRole::MsgFolderRoot)
        .await
        .unwrap()
        .id;
    let f = s
        .create_folder(aid, root, "Sync Issues", "IPF.Note")
        .await
        .unwrap();
    assert!(
        s.register_sync_issue_folders(aid, &[("syncissues", f.id)])
            .await
            .unwrap()
    );
    let (_, before) = s.folder_changes(aid, 0).await.unwrap();
    // The ordinary listings leave the internal folder out.
    assert!(
        s.folder_changes(aid, 0)
            .await
            .unwrap()
            .0
            .iter()
            .all(|x| x.id != f.id)
    );
    let (all, _) = s.folder_changes_all(aid, 0).await.unwrap();
    assert!(
        all.iter()
            .any(|x| x.id == f.id && x.special.as_deref() == Some("syncissues") && !x.deleted)
    );
    // Deleted (as a MAPI client does): the change stays visible.
    sql(
        &d,
        &format!(
            "UPDATE folder SET deleted = 1, modseq = {} WHERE id = {}",
            before + 1,
            f.id
        ),
    )
    .await;
    let (changed, _) = s.folder_changes_all(aid, before).await.unwrap();
    assert!(changed.iter().any(|x| x.id == f.id && x.deleted));
    assert!(
        s.folder_changes(aid, before)
            .await
            .unwrap()
            .0
            .iter()
            .all(|x| x.id != f.id)
    );
}
