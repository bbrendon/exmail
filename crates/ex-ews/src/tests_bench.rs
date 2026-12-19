//! Timings of the whole-folder operations on a mailbox of about 102,000 items (the first migrated mailbox):
//! `EXMAIL_BENCH_DIR=<dir> cargo test --release -p ex-ews bench_large_mailbox -- --ignored --nocapture`.
//! The fixture (`ex_store::fixture`) is generated into `<dir>` once and reused; `EXMAIL_BENCH_SMALL=1` uses a small one.
//! Every line `BENCH <operation> <ms> rows=<item rows loaded by the store listing calls>`.

use crate::tests::{all, call_as, env_over, first};
use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, ITEM_ROWS_LOADED};
use std::sync::atomic::Ordering;
use std::time::Instant;

const USER: &str = "perf@example.test";

async fn timed(e: &crate::tests::Env, label: &str, body: &str) -> (String, crate::xml::Node) {
    let mut best = u128::MAX;
    let mut out = None;
    let mut rows = 0;
    for run in 0..3 {
        ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
        let t = Instant::now();
        let (st, text, doc) = call_as(e, USER, body).await;
        let ms = t.elapsed().as_millis();
        assert_eq!(st, axum::http::StatusCode::OK, "{label}: {text}");
        assert!(!text.contains("ResponseClass=\"Error\"") && !text.contains("<faultstring"), "{label}: {text}");
        if run == 0 {
            println!("BENCH {label} first={ms}ms rows={}", ITEM_ROWS_LOADED.load(Ordering::Relaxed));
        }
        rows = ITEM_ROWS_LOADED.load(Ordering::Relaxed);
        best = best.min(ms);
        out = Some((text, doc));
    }
    println!("BENCH {label} best={best}ms rows={rows}");
    out.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn bench_large_mailbox() {
    let dir = std::path::PathBuf::from(std::env::var("EXMAIL_BENCH_DIR").expect("EXMAIL_BENCH_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let spec = if std::env::var("EXMAIL_BENCH_SMALL").is_ok() { FixtureSpec::small() } else { FixtureSpec::full() };
    let t = Instant::now();
    let (store, fx) = fixture::build(&dir, &spec, &ex_auth::hash_password("secret")).await.unwrap();
    println!("BENCH fixture ready in {:?}", t.elapsed());
    let e = env_over(store.clone(), &dir);
    println!("BENCH pending conversation ids: {}", store.conversations_pending().await.unwrap_or(-1));

    // OWA: the conversation list of the Inbox, 25 rows, newest first.
    let shape = r#"<t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="conversation:ConversationTopic"/><t:FieldURI FieldURI="conversation:UniqueSenders"/><t:FieldURI FieldURI="conversation:LastDeliveryTime"/><t:FieldURI FieldURI="conversation:MessageCount"/><t:FieldURI FieldURI="conversation:UnreadCount"/><t:FieldURI FieldURI="conversation:Preview"/><t:FieldURI FieldURI="conversation:GlobalMessageCount"/><t:FieldURI FieldURI="conversation:GlobalUnreadCount"/><t:FieldURI FieldURI="conversation:HasAttachments"/><t:FieldURI FieldURI="conversation:Importance"/><t:FieldURI FieldURI="conversation:ItemIds"/><t:FieldURI FieldURI="conversation:GlobalItemIds"/></t:AdditionalProperties>"#;
    let find_conv = format!(
        r#"<m:FindConversation><m:IndexedPageItemView MaxEntriesReturned="25" Offset="0" BasePoint="Beginning"/><m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="conversation:LastDeliveryTime"/></t:FieldOrder></m:SortOrder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:ConversationShape>{shape}</m:ConversationShape></m:FindConversation>"#
    );
    let (_, d) = timed(&e, "FindConversation inbox first page (25)", &find_conv).await;
    let convs: Vec<String> = all(&d, "ConversationId").iter().take(10).map(|n| n.attr("Id").unwrap_or_default().to_owned()).collect();
    let find_conv_sent = find_conv.replace("\"inbox\"", "\"sentitems\"");
    timed(&e, "FindConversation sentitems first page (25)", &find_conv_sent).await;

    // OWA prefetch: GetConversationItems of the first 10 conversations, one after another.
    let get = |id: &str| {
        format!(
            r#"<m:GetConversationItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="item:DateTimeReceived"/><t:FieldURI FieldURI="conversation:LastModifiedTime"/></t:AdditionalProperties></m:ItemShape><m:FoldersToIgnore><t:DistinguishedFolderId Id="deleteditems"/></m:FoldersToIgnore><m:SortOrder>DateOrderDescending</m:SortOrder><m:Conversations><t:Conversation><t:ConversationId Id="{id}"/></t:Conversation></m:Conversations></m:GetConversationItems>"#
        )
    };
    let t = Instant::now();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let mut first_ms = 0;
    for (i, c) in convs.iter().enumerate() {
        let t1 = Instant::now();
        let (st, text, _) = call_as(&e, USER, &get(c)).await;
        assert_eq!(st, axum::http::StatusCode::OK, "{text}");
        assert!(text.contains("ConversationNode"), "{text}");
        if i == 0 {
            first_ms = t1.elapsed().as_millis();
        }
    }
    println!("BENCH GetConversationItems x{} first={first_ms}ms total={}ms rows={}", convs.len(), t.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));

    // FindItem: the first page and a deep page of the Inbox (newest first).
    let find_item = |off: usize| {
        format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="item:DateTimeReceived"/><t:FieldURI FieldURI="message:From"/><t:FieldURI FieldURI="message:IsRead"/><t:FieldURI FieldURI="item:Size"/></t:AdditionalProperties></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="50" Offset="{off}" BasePoint="Beginning"/><m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="item:DateTimeReceived"/></t:FieldOrder></m:SortOrder><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#
        )
    };
    let (_, d) = timed(&e, "FindItem inbox first page (50, received desc)", &find_item(0)).await;
    timed(&e, "FindItem inbox deep page (offset 30000, 50)", &find_item(30000)).await;
    let item_id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    timed(&e, "FindItem inbox default view (no sort, 50)", &find_item(0).replace(r#"<m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="item:DateTimeReceived"/></t:FieldOrder></m:SortOrder>"#, "")).await;
    timed(
        &e,
        "GetItem",
        &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{item_id}"/></m:ItemIds></m:GetItem>"#),
    )
    .await;

    // FindFolder with counts.
    timed(
        &e,
        "FindFolder deep with counts",
        r#"<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#,
    )
    .await;
    timed(&e, "GetFolder inbox counts", r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder>"#).await;

    // SyncFolderItems: a full sync from zero (pages of 512), then incremental.
    let sync = |state: &str| {
        format!(
            r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="inbox"/></m:SyncFolderId>{}<m:MaxChangesReturned>512</m:MaxChangesReturned></m:SyncFolderItems>"#,
            if state.is_empty() { String::new() } else { format!("<m:SyncState>{state}</m:SyncState>") }
        )
    };
    let (mut state, mut pages) = (String::new(), 0);
    let t = Instant::now();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let mut first_page = 0;
    loop {
        let t1 = Instant::now();
        let (st, text, d) = call_as(&e, USER, &sync(&state)).await;
        assert_eq!(st, axum::http::StatusCode::OK, "{text}");
        if pages == 0 {
            first_page = t1.elapsed().as_millis();
        }
        pages += 1;
        state = first(&d, "SyncState").trimmed().to_owned();
        if first(&d, "IncludesLastItemInRange").trimmed() == "true" || pages >= 200 {
            break;
        }
    }
    println!("BENCH SyncFolderItems inbox from zero: {pages} pages first={first_page}ms total={}ms rows={}", t.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
    timed(&e, "SyncFolderItems incremental, no changes", &sync(&state)).await;
    let inbox = store.items(fx.account_id, fx.inbox).await.unwrap();
    for it in inbox.iter().rev().take(10) {
        store.set_flags(fx.account_id, it.id, Flags(it.flags.0 ^ Flags::SEEN.0), None).await.unwrap();
    }
    let (_, d) = timed(&e, "SyncFolderItems incremental, 10 changes", &sync(&state)).await;
    assert_eq!(all(&d, "Update").len(), 10);
}
