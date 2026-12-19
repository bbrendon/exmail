//! Opening a store of about 102,000 items made before migrations 0018 / 0019 (the bench fixture copied from a store the
//! old build wrote): how long the migrations and the conversation-id backfill take.
//! `EXMAIL_MIGRATION_DIR=<copy of the fixture dir> cargo test --release -p ex-store --test bench_migration -- --ignored --nocapture`

use ex_store::{Store, StoreOptions};
use std::time::Instant;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn migration_and_backfill_time() {
    let dir = std::path::PathBuf::from(
        std::env::var("EXMAIL_MIGRATION_DIR").expect("EXMAIL_MIGRATION_DIR"),
    );
    let t = Instant::now();
    let s = Store::open_with(
        &dir,
        StoreOptions {
            no_background_index: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    println!(
        "MIGRATION open (migrations 0018, 0019 applied): {:?}",
        t.elapsed()
    );
    let pending = s.conversations_pending().await.unwrap();
    println!("MIGRATION pending conversation ids: {pending}");
    // The longest a protocol waits for the writer lock while the backfill runs: one batch.
    let (mut worst, mut batches, t) = (std::time::Duration::ZERO, 0, Instant::now());
    loop {
        let b = Instant::now();
        let n = s.backfill_conversations(500).await.unwrap();
        if n == 0 {
            break;
        }
        worst = worst.max(b.elapsed());
        batches += 1;
    }
    println!(
        "MIGRATION backfill: {batches} batches of 500, {:?} in all (the background task adds 20 ms between batches), longest batch {worst:?}",
        t.elapsed()
    );
    assert_eq!(s.conversations_pending().await.unwrap(), 0);
}
