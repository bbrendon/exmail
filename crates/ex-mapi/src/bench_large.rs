//! Timings of MAPI/HTTP sessions on a mailbox of about 102,000 items (the first migrated mailbox):
//! `EXMAIL_BENCH_DIR=<dir> cargo test --release -p ex-mapi bench_large_mailbox -- --ignored --nocapture`.
//! The fixture (`ex_store::fixture`) is generated into `<dir>` once and reused; `EXMAIL_BENCH_SMALL=1` uses a small one.
//! Every line `BENCH <operation> <ms> rows=<item rows loaded by the store listing calls>`.

use crate::env::{Env as MapiEnv, Folders};
use crate::ext::{self, Encoding, RopBuffer};
use crate::ics::{IcsState, Idset};
use crate::ics_sync::{self, EXTRA_CN, EXTRA_EID, EXTRA_MESSAGE_SIZE, SYNC_FAI, SYNC_NORMAL, SYNC_PROGRESS, SYNC_READ_STATE, SYNC_UNICODE, SyncCfg};
use crate::ids::{MailboxIdentity, StoreId, fid_for_folder_row, mid_for_item_row};
use crate::named::NamedMap;
use crate::props::PropTag;
use crate::ptags as t;
use crate::rights::Access;
use crate::rop::INVALID_HANDLE;
use crate::ropids as id;
use crate::scenario_tests::{Ol, contents_table, hdr, hierarchy_table, open_folder, query_rows, set_columns, sort_table};
use crate::tests::{EMSMDB, Env, PW, connect, execute_body, logon_rop, mapi};
use crate::wire::{Reader, Writer};
use ex_core::Config;
use ex_http::AppState;
use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, FolderRole, ITEM_ROWS_LOADED};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

const USER: &str = "perf@example.test";

fn report(label: &str, t0: Instant, extra: &str) {
    println!("BENCH {label} {}ms rows={} {extra}", t0.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
}

/// The mailbox environment the MAPI handlers run in (`Folders::load` is what a logon pays for).
async fn mapi_env(e: &Env, acct: i64) -> MapiEnv {
    let identity = Arc::new(MailboxIdentity::new(acct, USER, "Perf User", "mail.example.test"));
    let named = NamedMap::default();
    named.load(&e.state.store, acct).await;
    let folders = Arc::new(Folders::load(&e.state.store, acct).await.unwrap());
    let access = Arc::new(Access::owner(acct, "Perf User".into(), identity.address_book_entry_id()));
    MapiEnv { state: e.state.clone(), identity, named: Arc::new(named), folders, cpid: 1252, access, public: false }
}

/// The synchronization a cached-mode Outlook configures (`ics` above): contents, read state, FAI and normal
/// messages, progress, EID/CN/size.
fn sync_cfg(folder: i64) -> SyncCfg {
    SyncCfg {
        contents: true,
        folder,
        flags: SYNC_UNICODE | SYNC_READ_STATE | SYNC_FAI | SYNC_NORMAL | SYNC_PROGRESS,
        extra: EXTRA_EID | EXTRA_MESSAGE_SIZE | EXTRA_CN,
        send_options: 1, // SEND_UNICODE
        restriction: None,
        tags: Vec::new(),
    }
}

/// A FindRow from the beginning for a message whose subject contains `needle` (a content restriction).
fn find_row(idx: u8, needle: &str) -> Vec<u8> {
    let res = crate::scenario_tests::content_restriction(t::SUBJECT, needle);
    let mut w = Writer::new();
    hdr(&mut w, id::FIND_ROW, idx, None);
    w.u8(0).u16(res.len() as u16).bytes(&res).u8(0).u16(0);
    w.into_vec()
}

fn seek_row(idx: u8, offset: i32) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SEEK_ROW, idx, None);
    w.u8(0).i32(offset).u8(1);
    w.into_vec()
}

/// One ICS contents download (initial or with `st`): Configure, state upload and the first `calls` GetBuffer calls.
async fn ics(e: &Env, ol: &mut Ol<'_>, folder: StoreId, st: &IcsState, calls: usize) -> (usize, bool) {
    let _ = e;
    let mut w = Writer::new();
    w.u8(id::OPEN_FOLDER).u8(0).u8(0).u8(8);
    folder.write(&mut w);
    w.u8(0);
    // Unicode | ReadState | FAI | Normal | Progress, extra: EID | CN.
    w.u8(id::SYNCHRONIZATION_CONFIGURE).u8(0).u8(8).u8(9).u8(1).u8(0).u16(0x0001 | 0x0008 | 0x0010 | 0x0020 | 0x8000).u16(0).u32(1 | 4).u16(0);
    let out = ol.exec(w.into_vec()).await;
    assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), 0, "configure");
    // The state goes up in pieces that fit one Execute (a request carries at most 32 KB of ROPs).
    for (tag, bytes) in st.properties(true) {
        if bytes.is_empty() {
            continue;
        }
        let mut w = Writer::new();
        w.u8(id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_BEGIN).u8(0).u8(9).u32(tag).u32(bytes.len() as u32);
        ol.exec(w.into_vec()).await;
        for part in bytes.chunks(0x4000) {
            let mut w = Writer::new();
            w.u8(id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_CONTINUE).u8(0).u8(9).u32(part.len() as u32).bytes(part);
            ol.exec(w.into_vec()).await;
        }
        ol.exec(vec![id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_END, 0, 9]).await;
    }
    let (mut total, mut done) = (0, false);
    for _ in 0..calls {
        let mut w = Writer::new();
        w.u8(id::FAST_TRANSFER_SOURCE_GET_BUFFER).u8(0).u8(9).u16(0x2000);
        let out = ol.exec(w.into_vec()).await;
        assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), 0, "get buffer");
        total += out.len();
        if u16::from_le_bytes(out[6..8].try_into().unwrap()) == 3 {
            done = true;
            break;
        }
    }
    ol.exec(vec![id::RELEASE, 0, 9]).await;
    ol.hs[9] = INVALID_HANDLE;
    ol.exec(vec![id::RELEASE, 0, 8]).await;
    ol.hs[8] = INVALID_HANDLE;
    (total, done)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn bench_large_mailbox() {
    let dir = std::path::PathBuf::from(std::env::var("EXMAIL_BENCH_DIR").expect("EXMAIL_BENCH_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let spec = if std::env::var("EXMAIL_BENCH_SMALL").is_ok() { FixtureSpec::small() } else { FixtureSpec::full() };
    let t0 = Instant::now();
    let (store, fx) = fixture::build(&dir, &spec, &ex_auth::hash_password(PW)).await.unwrap();
    println!("BENCH fixture ready in {:?}", t0.elapsed());
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir)).unwrap();
    let e = Env { state: AppState { config: Arc::new(config), store: store.clone(), tls: None }, _dir: tempfile::tempdir().unwrap() };
    let _ = (connect, logon_rop, execute_body, mapi, EMSMDB, Encoding::PLAIN, ext::parse_chain, RopBuffer::parse, Reader::new, PropTag::new, mid_for_item_row);
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);

    let t0 = Instant::now();
    let mut ol = Ol::start(&e, USER).await;
    report("Logon", t0, "");
    let inbox = ol.inbox();
    let cols = [t::MID, t::SUBJECT, t::MESSAGE_DELIVERY_TIME, t::MESSAGE_FLAGS, t::MESSAGE_SIZE];

    // Outlook online mode: open the Inbox, contents table, columns, sort by delivery time, the first 50 rows.
    let t0 = Instant::now();
    let mut req = open_folder(0, 1, inbox);
    req.extend(contents_table(1, 2, 0));
    req.extend(set_columns(2, &cols));
    req.extend(sort_table(2, t::MESSAGE_DELIVERY_TIME, true));
    req.extend(query_rows(2, true, 50));
    let out = ol.exec(req).await;
    report("Inbox: open contents table + SetColumns + SortTable + QueryRows(50)", t0, &format!("bytes={}", out.len()));
    let t0 = Instant::now();
    let out = ol.exec(query_rows(2, true, 50)).await;
    report("Inbox: QueryRows next 50 (table loaded)", t0, &format!("bytes={}", out.len()));
    let t0 = Instant::now();
    let mut req = seek_row(2, 30_000);
    req.extend(query_rows(2, true, 50));
    let out = ol.exec(req).await;
    report("Inbox: SeekRow 30000 + QueryRows(50)", t0, &format!("bytes={}", out.len()));
    let t0 = Instant::now();
    let out = ol.exec(find_row(2, "Invoice 40213")).await;
    report("Inbox: FindRow subject contains 'Invoice 40213'", t0, &format!("bytes={}", out.len()));

    // A change in another folder, then a change in the Inbox, then a read.
    let sent_items = store.items_page_by_received(fx.account_id, fx.sent, true, true, 0, 1).await.unwrap();
    store.set_flags(fx.account_id, sent_items[0].id, sent_items[0].flags.with(Flags::FLAGGED), None).await.unwrap();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let out = ol.exec(query_rows(2, true, 50)).await;
    report("Inbox: QueryRows after a change in Sent Items", t0, &format!("bytes={}", out.len()));
    let first = store.items_page_by_received(fx.account_id, fx.inbox, true, true, 0, 1).await.unwrap();
    store.set_flags(fx.account_id, first[0].id, first[0].flags.with(Flags::FLAGGED), None).await.unwrap();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let out = ol.exec(query_rows(2, true, 50)).await;
    report("Inbox: QueryRows after a flag change in the Inbox", t0, &format!("bytes={}", out.len()));
    let raw: &[u8] = b"From: A <a@example.test>\r\nTo: perf@example.test\r\nSubject: new\r\nMessage-ID: <mapi@example.test>\r\n\r\nx\r\n";
    store.append_message(fx.account_id, fx.inbox, raw, Flags::default(), &[], None).await.unwrap();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let out = ol.exec(query_rows(2, true, 50)).await;
    report("Inbox: QueryRows after a new message", t0, &format!("bytes={}", out.len()));
    // Notification handling per store change (a table with notifications on is what Outlook keeps open).
    for i in 0..5 {
        let m = store.append_message(fx.account_id, fx.inbox, raw, Flags::default(), &[], None).await.unwrap();
        ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
        let t0 = Instant::now();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let out = ol.exec(vec![]).await;
        report(&format!("Inbox: empty Execute after message {i} (notification pump; includes 200ms wait)"), t0, &format!("bytes={} id={}", out.len(), m.id));
    }

    // Cached mode: ICS contents sync of the Inbox, first 40 buffers of 8 KiB, and the no-change incremental one.
    let g = crate::ids::MailboxIdentity::new(fx.account_id, USER, "Perf User", "mail.example.test").repl_guid;
    let t0 = Instant::now();
    let (bytes, done) = ics(&e, &mut ol, inbox, &IcsState::default(), 40).await;
    report("ICS Inbox initial: Configure + 40 GetBuffer(8K)", t0, &format!("bytes={bytes} done={done}"));
    let (modseq, items) = store.ics_items(fx.account_id, fx.inbox, None).await.unwrap();
    let mut st = IcsState::default();
    let all = Idset::from_ranges([(1, modseq as u64)]);
    st.seen.insert(g, all.clone());
    st.seen_fai.insert(g, all.clone());
    st.read.insert(g, all);
    st.given.insert(g, Idset::from_values(items.iter().map(|i| mid_for_item_row(i.item.id).globcnt)));
    let t0 = Instant::now();
    let (bytes, done) = ics(&e, &mut ol, inbox, &st, 40).await;
    report("ICS Inbox incremental, nothing changed", t0, &format!("bytes={bytes} done={done}"));
    for i in items.iter().rev().take(10) {
        store.set_flags(fx.account_id, i.item.id, i.item.flags.with(Flags::FLAGGED), None).await.unwrap();
    }
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let (bytes, done) = ics(&e, &mut ol, inbox, &st, 40).await;
    report("ICS Inbox incremental, 10 changed", t0, &format!("bytes={bytes} done={done}"));

    // The plan alone (no stream read): an initial download, then the incremental one its final state allows. The
    // initial plan tells how many messages the store reads before the first buffer can be produced.
    let menv = mapi_env(&e, fx.account_id).await;
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let (generator, _head, planned) = ics_sync::plan(&menv, sync_cfg(fx.inbox), &IcsState::default()).await.unwrap();
    report("ICS Inbox plan (initial, empty client state)", t0, &format!("steps={}", generator.steps_total()));
    drop(generator);
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let (generator, _head, _same) = ics_sync::plan(&menv, sync_cfg(fx.inbox), &planned).await.unwrap();
    report("ICS Inbox plan (incremental, nothing changed)", t0, &format!("steps={}", generator.steps_total()));
    drop(generator);

    // SetReadFlags on a folder of 12,000 messages (Deleted Items): an empty list (every message), then the ids of 2,000 of
    // them, marking read and unread, with a table on the folder open (it is told about the changes).
    let deleted = StoreId::from_wire((crate::ids::fid_for_folder_row(fx.deleted)).to_wire());
    let mut req = open_folder(0, 3, deleted);
    req.extend(contents_table(3, 4, 0));
    req.extend(set_columns(4, &cols));
    req.extend(query_rows(4, true, 50));
    ol.exec(req).await;
    let set_read = |flags: u8, ids: &[StoreId]| {
        let mut w = Writer::new();
        hdr(&mut w, id::SET_READ_FLAGS, 3, None);
        w.u8(0).u8(flags).u16(ids.len() as u16);
        for i in ids {
            i.write(&mut w);
        }
        w.into_vec()
    };
    let some: Vec<StoreId> = store.items_page_by_received(fx.account_id, fx.deleted, true, true, 100, 2000).await.unwrap().iter().map(|i| mid_for_item_row(i.id)).collect();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let out = ol.exec(set_read(0x04, &some)).await;
    report("SetReadFlags (clear read) 2000 ids on Deleted Items", t0, &format!("bytes={}", out.len()));
    let t0 = Instant::now();
    let out = ol.exec(set_read(0, &some)).await;
    report("SetReadFlags (read) 2000 ids on Deleted Items", t0, &format!("bytes={}", out.len()));
    // Let the pump task see the earlier changes, then drain them, so the measurements below start clean.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let _ = ol.exec(vec![]).await;
    let total = store.folder_counts(fx.account_id, fx.deleted).await.unwrap().total;
    let t0 = Instant::now();
    let out = ol.exec(set_read(0x04, &[])).await;
    report("SetReadFlags (clear read) empty list on Deleted Items", t0, &format!("bytes={}", out.len()));
    // The notification pump of the whole folder: after the store event reaches the session, one Execute has to turn
    // the changes into RopNotify responses (and table row events) for every registration.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let out = ol.exec(vec![]).await;
    report(&format!("Notification pump after a read change of {total} Deleted Items"), t0, &format!("bytes={}", out.len()));
    let t0 = Instant::now();
    let out = ol.exec(set_read(0, &[])).await;
    report("SetReadFlags (read) empty list on Deleted Items", t0, &format!("bytes={}", out.len()));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let out = ol.exec(vec![]).await;
    report(&format!("Notification pump after an unread change of {total} Deleted Items"), t0, &format!("bytes={}", out.len()));
    let t0 = Instant::now();
    let out = ol.exec(query_rows(4, true, 50)).await;
    report("Deleted Items: QueryRows after the changes", t0, &format!("bytes={}", out.len()));
}

/// Logon and the first folder list of a mailbox with many folders: `cargo test --release -p ex-mapi
/// bench_many_folders -- --ignored --nocapture`. Uses its own small fixture (no `EXMAIL_BENCH_DIR` needed).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn bench_many_folders() {
    const FOLDERS: usize = 2000;
    let dir = tempfile::tempdir().unwrap();
    let (store, fx) = fixture::build(dir.path(), &FixtureSpec::small(), &ex_auth::hash_password(PW)).await.unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let e = Env { state: AppState { config: Arc::new(config), store: store.clone(), tls: None }, _dir: tempfile::tempdir().unwrap() };
    let ipm = store.folder_by_role(fx.account_id, FolderRole::MsgFolderRoot).await.unwrap();
    let t0 = Instant::now();
    for i in 0..FOLDERS {
        store.create_folder(fx.account_id, ipm.id, &format!("Bench Folder {i:05}"), "IPF.Note").await.unwrap();
    }
    println!("BENCH create {FOLDERS} folders {}ms", t0.elapsed().as_millis());
    // Logon: Folders::load and the 13 well-known folder ids.
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let mut ol = Ol::start(&e, USER).await;
    report(&format!("Logon with {FOLDERS} folders"), t0, "");
    // The first folder list: the hierarchy table of the IPM subtree, opened and its first page (50 rows, what a
    // client's first QueryRows carries), then the rest in pages.
    let ipm_fid = StoreId::from_wire(fid_for_folder_row(ipm.id).to_wire());
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let mut req = open_folder(0, 1, ipm_fid);
    req.extend(hierarchy_table(1, 2, 0));
    req.extend(set_columns(2, &[t::FOLDER_ID, t::DISPLAY_NAME, t::CONTENT_COUNT, t::SUBFOLDERS]));
    req.extend(query_rows(2, true, 50));
    let out = ol.exec(req).await;
    report(&format!("Hierarchy table: open + first QueryRows(50) of {FOLDERS} folders"), t0, &format!("bytes={}", out.len()));
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let t0 = Instant::now();
    let mut pages = 0;
    loop {
        let out = ol.exec(query_rows(2, true, 50)).await;
        pages += 1;
        if out.len() < 60 || pages > FOLDERS / 50 + 4 {
            break;
        }
    }
    report(&format!("Hierarchy table: the remaining pages ({pages})"), t0, "");
    // A reload of the folder index (every request after a change does one) with many folders.
    let t0 = Instant::now();
    let env = mapi_env(&e, fx.account_id).await;
    report(&format!("Folders::load with {FOLDERS} folders"), t0, &format!("folders={}", env.folders.by_id.len()));
    // A second session's logon, from the same on-disk store.
    let t0 = Instant::now();
    let _ol2 = Ol::start(&e, USER).await;
    report("Logon with many folders (second session)", t0, "");
}
