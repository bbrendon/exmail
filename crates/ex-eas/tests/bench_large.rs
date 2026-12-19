//! Timings of ActiveSync requests on a mailbox of about 102,000 items (the first migrated mailbox), through the router:
//! `EXMAIL_BENCH_DIR=<dir> cargo test --release -p ex-eas --test bench_large -- --ignored --nocapture`.
//! The fixture (`ex_store::fixture`) is generated into `<dir>` once and reused; `EXMAIL_BENCH_SMALL=1` uses a small one.
//! Every line `BENCH <operation> <ms> rows=<item rows loaded by the store listing calls>`.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, ITEM_ROWS_LOADED};
use ex_wbxml::{
    Element, decode, encode,
    tags::{airsync as a, folderhierarchy as fh, getitemestimate as ge, ping as pg},
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tower::ServiceExt;

const USER: &str = "perf@example.test";

fn t(tag: ex_wbxml::Tag, v: impl ToString) -> Element {
    Element::text(tag, v)
}

fn basic() -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{USER}:secret")))
}

/// A new device per run: the device state of an earlier run (options, known items) would change what is measured.
fn device() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| format!("B{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()))
}

fn post(cmd: &str, body: &Element) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/Microsoft-Server-ActiveSync?Cmd={cmd}&User={USER}&DeviceId={}&DeviceType=iPhone", device()))
        .header(header::AUTHORIZATION, basic())
        .header("MS-ASProtocolVersion", "14.1")
        .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml")
        .body(Body::from(encode(body)))
        .unwrap()
}

async fn call(app: &Router, cmd: &str, body: &Element) -> (Option<Element>, usize) {
    let r = app.clone().oneshot(post(cmd, body)).await.unwrap();
    let (parts, body) = r.into_parts();
    assert_eq!(parts.status, StatusCode::OK, "{cmd}");
    let b = axum::body::to_bytes(body, 1 << 28).await.unwrap();
    let n = b.len();
    (if b.is_empty() { None } else { Some(decode(&b).unwrap()) }, n)
}

fn coll(key: &str, id: &str, extra: Vec<Element>) -> Element {
    Element::new(a::COLLECTION).with(t(a::SYNC_KEY, key)).with(t(a::COLLECTION_ID, id)).with_all(extra)
}

fn sync_req(c: Element) -> Element {
    Element::new(a::SYNC).with(Element::new(a::COLLECTIONS).with(c))
}

fn first(resp: &Element) -> &Element {
    resp.find(a::COLLECTIONS).unwrap().find(a::COLLECTION).unwrap()
}

fn report(label: &str, t0: Instant, extra: &str, n: usize) {
    println!("BENCH {label} {}ms rows={} bytes={n} {extra}", t0.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
}

fn commands(c: &Element) -> usize {
    c.find(a::COMMANDS).map_or(0, |x| x.children.len())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn bench_large_mailbox() {
    let dir = std::path::PathBuf::from(std::env::var("EXMAIL_BENCH_DIR").expect("EXMAIL_BENCH_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let spec = if std::env::var("EXMAIL_BENCH_SMALL").is_ok() { FixtureSpec::small() } else { FixtureSpec::full() };
    let t0 = Instant::now();
    let (store, fx) = fixture::build(&dir, &spec, &ex_auth::hash_password("secret")).await.unwrap();
    println!("BENCH fixture ready in {:?}", t0.elapsed());
    let config = Config::from_toml(&format!("hostname = \"mail.example.com\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir)).unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new().fallback(move |req: axum::extract::Request| {
        let state = state.clone();
        async move { ex_eas::handle(state, req).await }
    });
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);

    // FolderSync.
    let t0 = Instant::now();
    let (r, n) = call(&app, "FolderSync", &Element::new(fh::FOLDER_SYNC).with(t(fh::SYNC_KEY, "0"))).await;
    report("FolderSync key 0", t0, "", n);
    let r = r.unwrap();
    let ids: std::collections::HashMap<String, String> =
        r.find(fh::CHANGES).unwrap().find_all(fh::ADD).map(|f| (f.text_of(fh::DISPLAY_NAME).unwrap().to_owned(), f.text_of(fh::SERVER_ID).unwrap().to_owned())).collect();
    let (inbox, cal) = (ids["Inbox"].clone(), ids["Calendar"].clone());
    let key_of = |c: &Element| c.text_of(a::SYNC_KEY).unwrap().to_owned();
    let win = || t(a::WINDOW_SIZE, 100);
    let filt = |ft: i64| Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, ft));

    // Initial sync without a filter: key 0, then the first window, then the second.
    for (label, folder, opts) in [("Inbox no filter", inbox.clone(), None), ("Inbox FilterType=4 (2 weeks)", inbox.clone(), Some(4)), ("Calendar", cal.clone(), None)] {
        // Options come after GetChanges and WindowSize in a Collection.
        let o = |extra: Vec<Element>| -> Vec<Element> { extra.into_iter().chain(opts.map(|f| vec![filt(f)]).unwrap_or_default()).collect() };
        let t0 = Instant::now();
        let (r, n) = call(&app, "Sync", &sync_req(coll("0", &folder, o(vec![])))).await;
        report(&format!("Sync {label}: key 0"), t0, "", n);
        let mut key = key_of(first(r.as_ref().unwrap()));
        let mut page = 0;
        loop {
            page += 1;
            let t0 = Instant::now();
            let (r, n) = call(&app, "Sync", &sync_req(coll(&key, &folder, o(vec![t(a::GET_CHANGES, 1), win()])))).await;
            let r = r.unwrap();
            let c = first(&r);
            let more = c.has(a::MORE_AVAILABLE);
            if page <= 2 || !more {
                report(&format!("Sync {label}: initial window page {page}"), t0, &format!("cmds={} more={more}", commands(c)), n);
            }
            key = key_of(c);
            if !more || page >= 25 {
                break;
            }
        }
        if page >= 25 {
            continue;
        }
        // Everything is synced: incremental with nothing new, then with 10 changes.
        let t0 = Instant::now();
        let (r, n) = call(&app, "Sync", &sync_req(coll(&key, &folder, o(vec![t(a::GET_CHANGES, 1), win()])))).await;
        report(&format!("Sync {label}: incremental, no changes"), t0, &format!("empty={}", r.is_none()), n);
        let fid: i64 = folder.parse().unwrap_or(0);
        let _ = fid;
        let items = store.items_page_by_received(fx.account_id, if folder == inbox { fx.inbox } else { fx.calendar }, true, true, 0, 10).await.unwrap();
        for i in &items {
            store.set_flags(fx.account_id, i.id, i.flags.with(Flags::FLAGGED), None).await.unwrap();
        }
        ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
        let t0 = Instant::now();
        let (r, n) = call(&app, "Sync", &sync_req(coll(&key, &folder, o(vec![t(a::GET_CHANGES, 1), win()])))).await;
        let r = r.unwrap();
        report(&format!("Sync {label}: incremental, 10 changes"), t0, &format!("cmds={}", commands(first(&r))), n);
        key = key_of(first(&r));

        // GetItemEstimate and Ping on the synced collection.
        let est = Element::new(ge::GET_ITEM_ESTIMATE).with(
            Element::new(ge::COLLECTIONS).with(Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, &key)).with(t(ge::COLLECTION_ID, &folder)).with_all(o(vec![]))),
        );
        let t0 = Instant::now();
        let (r, n) = call(&app, "GetItemEstimate", &est).await;
        let e = r.unwrap().find(ge::RESPONSE).and_then(|x| x.find(ge::COLLECTION).and_then(|c| c.text_of(ge::ESTIMATE).map(str::to_owned)));
        report(&format!("GetItemEstimate {label} (in sync)"), t0, &format!("estimate={e:?}"), n);
        if folder == inbox {
            let ping = Element::new(pg::PING)
                .with(t(pg::HEARTBEAT_INTERVAL, 60))
                .with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &folder)).with(t(pg::CLASS, "Email"))));
            let req = post("Ping", &ping);
            let app2 = app.clone();
            ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
            let h = tokio::spawn(async move { app2.oneshot(req).await.unwrap() });
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
            let t0 = Instant::now();
            let raw: &[u8] = b"From: A <a@example.test>\r\nTo: perf@example.test\r\nSubject: new\r\nMessage-ID: <ping@example.test>\r\n\r\nx\r\n";
            store.append_message(fx.account_id, fx.inbox, raw, Flags::default(), &[], None).await.unwrap();
            let r = h.await.unwrap();
            let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            report("Ping: a message arrives -> response", t0, &format!("status={:?}", decode(&body).ok().and_then(|x| x.text_of(pg::STATUS).map(str::to_owned))), body.len());
        }
    }
}
