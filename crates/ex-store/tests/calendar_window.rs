//! `Store::calendar_window` (migration 0021): the generated `cal_*` columns follow `props` on every write, the statement uses the
//! indexes, a store made before the migration gets the columns and indexes when it is opened, and (ignored) what the migration
//! costs on a mailbox of about 102,000 items.
//! `cargo test --release -p ex-store --test calendar_window -- --ignored --nocapture`

use chrono::{DateTime, Utc};
use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, FolderRole, NewItem, Store, StoreOptions};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, Row};
use std::time::Instant;

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

async fn add(s: &Store, aid: i64, folder: i64, class: &str, props: serde_json::Value) -> i64 {
    s.create_item(
        aid,
        folder,
        NewItem {
            item_class: class.into(),
            subject: "x".into(),
            props,
            flags: Flags(0),
            keywords: vec![],
        },
    )
    .await
    .unwrap()
    .id
}

fn ids(v: Vec<ex_store::Item>) -> Vec<i64> {
    v.into_iter().map(|i| i.id).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_window_holds_what_can_intersect_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let cal = s
        .folder_by_role(a.id, FolderRole::Calendar)
        .await
        .unwrap()
        .id;
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let c = "IPM.Appointment";
    let inside = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2027-03-03T10:00:00Z", "end": "2027-03-03T11:00:00Z"}),
    )
    .await;
    let before = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2027-02-03T10:00:00Z", "end": "2027-02-03T11:00:00Z"}),
    )
    .await;
    let after = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2027-05-03T10:00:00Z", "end": "2027-05-03T11:00:00Z"}),
    )
    .await;
    let crossing = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2027-02-28T22:00:00+00:00", "end": "2027-03-01T02:00:00.500Z"}),
    )
    .await;
    let long = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2020-01-01T00:00:00Z", "end": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let offset = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2027-03-03T12:00:00+05:30", "end": "2027-03-03T13:00:00+05:30"}),
    )
    .await;
    let no_end = add(&s, a.id, cal, c, json!({"start": "2027-03-04T00:00:00Z"})).await;
    let end_first = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2027-03-05T00:00:00Z", "end": "2027-03-04T00:00:00Z"}),
    )
    .await;
    let series = add(&s, a.id, cal, c, json!({"start": "2019-01-01T09:00:00Z", "end": "2019-01-01T10:00:00Z", "recurrence": {"pattern": {"type": "daily"}, "interval": 1, "range": {"type": "no_end"}}})).await;
    let null_series = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2019-01-01T09:00:00Z", "end": "2019-01-01T10:00:00Z", "recurrence": null}),
    )
    .await;
    let no_start = add(&s, a.id, cal, c, json!({"subject": "no start"})).await;
    let bad_start = add(&s, a.id, cal, c, json!({"start": "soon"})).await;
    let other_class = add(&s, a.id, cal, "IPM.Note", json!({})).await;
    let elsewhere = add(
        &s,
        a.id,
        inbox,
        c,
        json!({"start": "2027-03-03T10:00:00Z", "end": "2027-03-03T11:00:00Z"}),
    )
    .await;
    let got = ids(s
        .calendar_window(
            a.id,
            cal,
            t("2027-03-01T00:00:00Z"),
            t("2027-04-01T00:00:00Z"),
        )
        .await
        .unwrap());
    let want = [
        inside, crossing, long, offset, no_end, end_first, series, no_start, bad_start,
    ];
    for w in want {
        assert!(got.contains(&w), "item {w} should be a candidate: {got:?}");
    }
    for n in [before, after, null_series, other_class, elsewhere] {
        assert!(
            !got.contains(&n),
            "item {n} cannot be in the window: {got:?}"
        );
    }
    assert!(got.windows(2).all(|p| p[0] < p[1]), "in uid order");
    // The columns follow the properties on update, move and delete.
    s.update_props(
        a.id,
        before,
        "x",
        &json!({"start": "2027-03-10T10:00:00Z", "end": "2027-03-10T11:00:00Z"}),
    )
    .await
    .unwrap();
    s.update_props(
        a.id,
        inside,
        "x",
        &json!({"start": "2027-06-10T10:00:00Z", "end": "2027-06-10T11:00:00Z"}),
    )
    .await
    .unwrap();
    let got = ids(s
        .calendar_window(
            a.id,
            cal,
            t("2027-03-01T00:00:00Z"),
            t("2027-04-01T00:00:00Z"),
        )
        .await
        .unwrap());
    assert!(got.contains(&before) && !got.contains(&inside), "{got:?}");
    s.delete_item(a.id, before).await.unwrap();
    let got = ids(s
        .calendar_window(
            a.id,
            cal,
            t("2027-03-01T00:00:00Z"),
            t("2027-04-01T00:00:00Z"),
        )
        .await
        .unwrap());
    assert!(!got.contains(&before), "{got:?}");
    // The edge: an item that ends where the window starts, or starts where it ends, is a candidate (the caller decides).
    let edge = add(
        &s,
        a.id,
        cal,
        c,
        json!({"start": "2028-01-01T00:00:00Z", "end": "2028-01-01T01:00:00Z"}),
    )
    .await;
    let got = ids(s
        .calendar_window(
            a.id,
            cal,
            t("2027-12-31T23:00:00Z"),
            t("2028-01-01T00:00:00Z"),
        )
        .await
        .unwrap());
    assert!(got.contains(&edge), "{got:?}");
    let got = ids(s
        .calendar_window(
            a.id,
            cal,
            t("2028-01-01T01:00:00Z"),
            t("2028-01-02T00:00:00Z"),
        )
        .await
        .unwrap());
    assert!(got.contains(&edge), "{got:?}");
    let got = ids(s
        .calendar_window(
            a.id,
            cal,
            t("2028-01-01T01:00:02Z"),
            t("2028-01-02T00:00:00Z"),
        )
        .await
        .unwrap());
    assert!(!got.contains(&edge), "{got:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_statement_uses_the_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let _ = fixture::populate(&s, a.id, "bob@example.com", &FixtureSpec::small())
        .await
        .unwrap();
    let mut conn = sqlx::SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(dir.path().join("store.db"))
            .read_only(true),
    )
    .await
    .unwrap();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {}",
        ex_store::CALENDAR_WINDOW_SQL
            .replace("?1", "1")
            .replace("?2", "2")
            .replace("?3", "3")
            .replace("?4", "4")
    )))
    .fetch_all(&mut conn)
    .await
    .unwrap();
    let plan: String = rows
        .iter()
        .map(|r| r.get::<String, _>(3))
        .collect::<Vec<_>>()
        .join(" | ");
    for ix in ["item_cal_range", "item_cal_recurring", "item_cal_nostart"] {
        assert!(plan.contains(ix), "{ix} not used: {plan}");
    }
    assert!(!plan.contains("SCAN item"), "{plan}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_from_before_the_migration_gets_the_columns_when_opened() {
    let dir = tempfile::tempdir().unwrap();
    let (aid, cal, item) = {
        let s = Store::open(dir.path()).await.unwrap();
        let a = s
            .create_account("bob@example.com", "Bob", None)
            .await
            .unwrap();
        let cal = s
            .folder_by_role(a.id, FolderRole::Calendar)
            .await
            .unwrap()
            .id;
        let item = add(
            &s,
            a.id,
            cal,
            "IPM.Appointment",
            json!({"start": "2027-03-03T10:00:00Z", "end": "2027-03-03T11:00:00Z"}),
        )
        .await;
        (a.id, cal, item)
    };
    // Make it the store the previous build wrote: no columns, no indexes, migration 0021 not recorded.
    let mut conn = sqlx::SqliteConnection::connect_with(
        &SqliteConnectOptions::new().filename(dir.path().join("store.db")),
    )
    .await
    .unwrap();
    for q in [
        "DROP INDEX item_cal_range",
        "DROP INDEX item_cal_recurring",
        "DROP INDEX item_cal_nostart",
        "ALTER TABLE item DROP COLUMN cal_end",
        "ALTER TABLE item DROP COLUMN cal_start",
        "ALTER TABLE item DROP COLUMN cal_recurring",
        "DELETE FROM _sqlx_migrations WHERE version = 21",
    ] {
        sqlx::query(q).execute(&mut conn).await.unwrap();
    }
    conn.close().await.unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let got = ids(s
        .calendar_window(
            aid,
            cal,
            t("2027-03-01T00:00:00Z"),
            t("2027-04-01T00:00:00Z"),
        )
        .await
        .unwrap());
    assert_eq!(got, vec![item]);
    assert!(
        s.calendar_window(
            aid,
            cal,
            t("2027-06-01T00:00:00Z"),
            t("2027-07-01T00:00:00Z")
        )
        .await
        .unwrap()
        .is_empty()
    );
}

/// What the migration costs on the first migrated mailbox (about 102,000 items, 13,900 of them appointments), and the window query on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn migration_time_and_window_query_on_a_large_mailbox() {
    let dir = tempfile::tempdir().unwrap();
    let spec = if std::env::var("EXMAIL_BENCH_SMALL").is_ok() {
        FixtureSpec::small()
    } else {
        FixtureSpec::full()
    };
    let t0 = Instant::now();
    let (store, fx) = fixture::build(dir.path(), &spec, "x").await.unwrap();
    println!("CALWINDOW fixture built in {:?}", t0.elapsed());
    let n = store.items(fx.account_id, fx.calendar).await.unwrap().len();
    drop(store);
    let mut conn = sqlx::SqliteConnection::connect_with(
        &SqliteConnectOptions::new().filename(dir.path().join("store.db")),
    )
    .await
    .unwrap();
    for q in [
        "DROP INDEX item_cal_range",
        "DROP INDEX item_cal_recurring",
        "DROP INDEX item_cal_nostart",
        "ALTER TABLE item DROP COLUMN cal_end",
        "ALTER TABLE item DROP COLUMN cal_start",
        "ALTER TABLE item DROP COLUMN cal_recurring",
        "DELETE FROM _sqlx_migrations WHERE version = 21",
    ] {
        sqlx::query(q).execute(&mut conn).await.unwrap();
    }
    conn.close().await.unwrap();
    let t1 = Instant::now();
    let s = Store::open_with(
        dir.path(),
        StoreOptions {
            no_background_index: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    println!(
        "CALWINDOW open with migration 0021 applied to {n} appointments among the mailbox's items: {:?}",
        t1.elapsed()
    );
    let (from, to) = (t("2026-12-01T00:00:00Z"), t("2026-12-08T00:00:00Z"));
    let mut best_old = u128::MAX;
    let mut best_new = u128::MAX;
    let mut rows = 0;
    for _ in 0..5 {
        let a = Instant::now();
        let all = s.items(fx.account_id, fx.calendar).await.unwrap();
        best_old = best_old.min(a.elapsed().as_micros());
        assert_eq!(all.len(), n);
        let b = Instant::now();
        let w = s
            .calendar_window(fx.account_id, fx.calendar, from, to)
            .await
            .unwrap();
        best_new = best_new.min(b.elapsed().as_micros());
        rows = w.len();
    }
    println!(
        "CALWINDOW week window: {rows} of {n} rows; Store::items {best_old} us, Store::calendar_window {best_new} us"
    );
}
