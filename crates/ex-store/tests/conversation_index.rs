//! `Store::items_by_conversation` finds what hashing the subject of every item finds, whatever part of the stored ids
//! exists; the indexes serve the queries (EXPLAIN QUERY PLAN); the migration adds the column to a store that lacks it.

use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, FolderRole, Store};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, Row};
use std::collections::{BTreeSet, HashMap};

async fn plan(conn: &mut sqlx::SqliteConnection, q: &str) -> String {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {q}")))
        .fetch_all(conn)
        .await
        .unwrap();
    rows.iter()
        .map(|r| r.get::<String, _>(3))
        .collect::<Vec<_>>()
        .join(" | ")
}

async fn oracle(s: &Store, aid: i64) -> HashMap<[u8; 16], BTreeSet<i64>> {
    let mut m: HashMap<[u8; 16], BTreeSet<i64>> = HashMap::new();
    for f in s.folders_all(aid).await.unwrap() {
        for it in s.items(aid, f.id).await.unwrap() {
            m.entry(ex_store::conversation::id(&it.subject))
                .or_default()
                .insert(it.id);
        }
    }
    m
}

async fn check(s: &Store, aid: i64, label: &str) {
    let want = oracle(s, aid).await;
    for (conv, ids) in &want {
        let got: BTreeSet<i64> = s
            .items_by_conversation(aid, conv)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(&got, ids, "{label}");
    }
    assert!(
        s.items_by_conversation(aid, &[9; 16])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lookup_by_conversation_equals_hashing_every_subject() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let other = s
        .create_account("eve@example.com", "Eve", None)
        .await
        .unwrap();
    let f = fixture::populate(&s, a.id, "bob@example.com", &FixtureSpec::small())
        .await
        .unwrap();
    // Another mailbox with the same subjects must never leak in.
    let _ = fixture::populate(&s, other.id, "eve@example.com", &FixtureSpec::small())
        .await
        .unwrap();
    check(&s, a.id, "fresh").await;

    let items = s.items(a.id, f.inbox).await.unwrap();
    for (n, it) in items.iter().enumerate().take(40) {
        match n % 5 {
            0 => drop(s.move_item(a.id, it.id, f.archive).await.unwrap()),
            1 => drop(s.copy_item(a.id, it.id, f.sent).await.unwrap()),
            2 => s.delete_item(a.id, it.id).await.unwrap(),
            3 => drop(
                s.update_props(a.id, it.id, "Changed subject", &serde_json::json!({}))
                    .await
                    .unwrap(),
            ),
            _ => {}
        }
    }
    let raw = b"From: x@example.test\r\nSubject: Re: moved\r\nMessage-ID: <a@t>\r\n\r\nb\r\n";
    s.append_message(a.id, f.inbox, raw, Flags(Flags::ASSOCIATED.0), &[], None)
        .await
        .unwrap();
    let m = s
        .append_message(a.id, f.inbox, raw, Flags(0), &[], None)
        .await
        .unwrap();
    s.replace_message_content(
        a.id,
        m.id,
        b"From: x@example.test\r\nSubject: Other\r\nMessage-ID: <b@t>\r\n\r\nb\r\n",
    )
    .await
    .unwrap();
    assert!(
        s.conversations_pending().await.unwrap() > 0,
        "a changed subject is pending until the backfill"
    );
    check(&s, a.id, "mixed").await;
    fixture::clear_conversation_ids(&s).await.unwrap();
    check(&s, a.id, "none stored").await;
    let mut n = 0;
    loop {
        let k = s.backfill_conversations(37).await.unwrap();
        if k == 0 {
            break;
        }
        n += k;
    }
    assert!(n > 0);
    assert_eq!(s.conversations_pending().await.unwrap(), 0);
    check(&s, a.id, "backfilled").await;
    // Heads: the whole folder from the index, the same conversations as the rows.
    let heads = s
        .folder_conversation_heads(a.id, f.inbox)
        .await
        .unwrap()
        .unwrap();
    let rows = s.items(a.id, f.inbox).await.unwrap();
    assert_eq!(heads.len(), rows.len());
    for h in &heads {
        let it = rows.iter().find(|r| r.id == h.id).unwrap();
        assert_eq!(
            (h.conv, h.received_at, &h.item_class, h.flags),
            (
                ex_store::conversation::id(&it.subject),
                it.received_at,
                &it.item_class,
                it.flags
            )
        );
    }
    for folder in [f.inbox, f.sent, f.archive, f.deleted, f.calendar] {
        let rows = s.items(a.id, folder).await.unwrap();
        for view in [
            ex_store::ConvView::All,
            ex_store::ConvView::Unread,
            ex_store::ConvView::Flagged,
        ] {
            let mut want: HashMap<[u8; 16], chrono::DateTime<chrono::Utc>> = HashMap::new();
            for it in &rows {
                let c = it.item_class.to_ascii_lowercase();
                let message = c.starts_with("ipm.note")
                    || c.starts_with("ipm.schedule.meeting")
                    || c.starts_with("report.")
                    || c.is_empty();
                let keep = match view {
                    ex_store::ConvView::All => true,
                    ex_store::ConvView::Unread => !it.flags.contains(Flags::SEEN),
                    ex_store::ConvView::Flagged => it.flags.contains(Flags::FLAGGED),
                };
                if message && keep {
                    let e = want
                        .entry(ex_store::conversation::id(&it.subject))
                        .or_insert(it.received_at);
                    *e = (*e).max(it.received_at);
                }
            }
            let got: HashMap<_, _> = s
                .folder_conversation_last(a.id, folder, view)
                .await
                .unwrap()
                .unwrap()
                .into_iter()
                .collect();
            assert_eq!(got, want, "folder {folder} {view:?}");
        }
    }
    fixture::clear_conversation_ids(&s).await.unwrap();
    assert!(
        s.folder_conversation_heads(a.id, f.inbox)
            .await
            .unwrap()
            .is_none()
    );
    let ids: Vec<i64> = rows.iter().take(5).map(|r| r.id).collect();
    assert_eq!(s.item_times_many(a.id, &ids).await.unwrap().len(), 5);
    assert!(
        s.item_times_many(other.id, &ids).await.unwrap().is_empty(),
        "scoped by account"
    );
    let _ = FolderRole::Inbox;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queries_use_the_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let _ = fixture::populate(&s, a.id, "bob@example.com", &FixtureSpec::small())
        .await
        .unwrap();
    while s.backfill_conversations(500).await.unwrap() > 0 {}
    let mut conn = sqlx::SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(dir.path().join("store.db"))
            .read_only(true),
    )
    .await
    .unwrap();
    let by_conv = plan(
        &mut conn,
        "SELECT * FROM item WHERE account_id = 1 AND conv_id = x'00' AND (flags & 64) = 0",
    )
    .await;
    assert!(by_conv.contains("item_conv"), "{by_conv}");
    let heads = plan(&mut conn, "SELECT id, conv_id, received_at, item_class, flags FROM item WHERE account_id = 1 AND folder_id = 2 AND (flags & 64) = 0 AND conv_id IS NOT NULL").await;
    assert!(heads.contains("COVERING INDEX item_folder_conv"), "{heads}");
    let page = plan(&mut conn, "SELECT * FROM item WHERE account_id = 1 AND folder_id = 2 AND (flags & 64) = 0 ORDER BY received_at DESC, id DESC LIMIT 50 OFFSET 100").await;
    assert!(
        page.contains("item_folder_received") && !page.contains("TEMP B-TREE"),
        "{page}"
    );
    let counts = plan(&mut conn, "SELECT COUNT(*), COALESCE(SUM((flags & 1) = 0), 0), COALESCE(SUM(size), 0) FROM item WHERE account_id = 1 AND folder_id = 2 AND (flags & 64) = 0").await;
    assert!(counts.contains("COVERING INDEX"), "{counts}");
    let changed = plan(&mut conn, "SELECT * FROM item WHERE folder_id = 2 AND modseq > 5 AND (flags & 64) = 0 ORDER BY modseq, id LIMIT 513").await;
    assert!(changed.contains("item_folder_modseq"), "{changed}");
}
