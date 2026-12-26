//! `item.modified_ms` (migration 0007) is the one stored last-modification time; these tests cover the accessor
//! protocol code uses and an upgrade of a database created by the older migrations.

use ex_store::{Flags, FolderRole, MessageUpdate, Store};
use sqlx::sqlite::SqliteConnectOptions;

const MSG: &[u8] = b"From: a@example.com\r\nTo: bob@example.com\r\nSubject: hi\r\nMessage-ID: <1@example.com>\r\n\r\nbody\r\n";

#[tokio::test]
async fn times_follow_content_changes_not_read_flips() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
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

    // Created now; the delivery time stays in received_at.
    let t = s.item_times(a.id, m.id).await.unwrap();
    assert!((chrono::Utc::now() - t.modified).num_seconds().abs() < 60);
    assert_eq!(t.created, t.modified);

    s.set_item_times(a.id, m.id, Some(1_000), Some(2_000))
        .await
        .unwrap();
    s.set_flags(a.id, m.id, Flags::SEEN, None).await.unwrap();
    assert_eq!(
        s.item_times(a.id, m.id)
            .await
            .unwrap()
            .modified
            .timestamp_millis(),
        2_000,
        "a read flip is not a modification"
    );
    // Categories, subject and content are.
    s.set_flags(a.id, m.id, Flags::SEEN, Some(&["Blue".to_owned()]))
        .await
        .unwrap();
    assert!(
        s.item_times(a.id, m.id)
            .await
            .unwrap()
            .modified
            .timestamp_millis()
            > 2_000
    );
    s.set_item_times(a.id, m.id, None, Some(2_000))
        .await
        .unwrap();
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
    assert!(
        s.item_times(a.id, m.id)
            .await
            .unwrap()
            .modified
            .timestamp_millis()
            > 2_000
    );
    s.set_item_times(a.id, m.id, None, Some(2_000))
        .await
        .unwrap();
    s.replace_message_content(
        a.id,
        m.id,
        b"From: a@example.com\r\nSubject: new\r\n\r\nother\r\n",
    )
    .await
    .unwrap();
    assert!(
        s.item_times(a.id, m.id)
            .await
            .unwrap()
            .modified
            .timestamp_millis()
            > 2_000
    );

    // The map is scoped by account and folder.
    let all = s.folder_item_times(a.id, inbox.id).await.unwrap();
    assert!(all.contains_key(&m.id));
    let other = s
        .create_account("eve@example.com", "Eve", None)
        .await
        .unwrap();
    assert!(
        s.folder_item_times(other.id, inbox.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.item_times(other.id, m.id).await.is_err());
}

/// A database made by migrations 0001..=0006 with mail in it gets its times from `received_at` (0007), and the
/// accessor then reports them.
#[tokio::test]
async fn upgrade_backfills_times_from_received_at() {
    let dir = tempfile::tempdir().unwrap();
    let opts = SqliteConnectOptions::new()
        .filename(dir.path().join("store.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    let mut m = sqlx::migrate!("./migrations");
    m.migrations = m
        .migrations
        .iter()
        .filter(|x| x.version <= 6)
        .cloned()
        .collect();
    m.run(&pool).await.unwrap();
    sqlx::query("INSERT INTO account (id, primary_address, display_name, created_at) VALUES (1, 'bob@example.com', 'Bob', '2020-01-01T00:00:00Z')").execute(&pool).await.unwrap();
    for (id, parent, name, role) in [
        (1, None, "Root", "root"),
        (2, Some(1), "Top", "msgfolderroot"),
        (3, Some(2), "Inbox", "inbox"),
    ] {
        sqlx::query("INSERT INTO folder (id, account_id, parent_id, display_name, folder_class, role, uid_validity, modseq) VALUES (?, 1, ?, ?, 'IPF.Note', ?, 1, 1)")
            .bind(id)
            .bind(parent)
            .bind(name)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
    }
    for i in 1..=50 {
        sqlx::query("INSERT INTO item (account_id, folder_id, uid, item_class, subject, received_at, size, modseq) VALUES (1, 3, ?, 'IPM.Note', 's', '2021-03-04T05:06:07+00:00', 10, ?)")
            .bind(i)
            .bind(i)
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;

    let s = Store::open(dir.path()).await.unwrap();
    let times = s.folder_item_times(1, 3).await.unwrap();
    assert_eq!(times.len(), 50);
    let want = chrono::DateTime::parse_from_rfc3339("2021-03-04T05:06:07Z")
        .unwrap()
        .timestamp_millis();
    // 0007 derives the value through julianday(), a float: a millisecond of rounding is possible.
    for t in times.values() {
        assert!((t.modified.timestamp_millis() - want).abs() <= 2);
        assert!((t.created.timestamp_millis() - want).abs() <= 2);
    }
}
