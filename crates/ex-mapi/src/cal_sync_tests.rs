//! Cached-mode Outlook's first download of a large Calendar: Outlook's RopSynchronizationConfigure (lab recording
//! `cached-first-sync`) and RopFastTransferSourceGetBuffer with BufferSize 0xBABE / MaximumBufferSize 0x7BC0, on a
//! generated calendar of single appointments and recurring series with exceptions, deleted occurrences and attachments.
//!
//! Timing: `EXMAIL_CAL_N=13900 cargo test --release -p ex-mapi bench_calendar_sync -- --ignored --nocapture`.

use crate::ext::{self, Encoding, RopBuffer};
use crate::ids::{StoreId, fid_for_folder_row};
use crate::ropids as id;
use crate::scenario_tests::{ALICE, Ol, open_folder};
use crate::tests::{EMSMDB, Env, env, execute_body, mapi};
use crate::wire::{Reader, Writer};
use base64::Engine as _;
use chrono::{Duration, TimeZone, Utc};
use ex_pim::{Attendee, AttendeeKind, Body, BusyStatus, CalendarException, CalendarItem, Person, PimAttachment, Recurrence, RecurrencePattern, RecurrenceRange, ResponseStatus, Weekday};
use ex_store::{Flags, FolderRole, NewItem};
use std::time::{Duration as StdDuration, Instant};

/// A small deterministic generator (the fixture must be the same in every run).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const WORDS: &[&str] = &["budget", "review", "planning", "status", "customer", "release", "design", "team", "quarterly", "sync", "project", "offsite", "training", "interview", "roadmap", "support"];

fn words(r: &mut Rng, n: usize) -> String {
    (0..n).map(|_| WORDS[r.below(WORDS.len() as u64) as usize]).collect::<Vec<_>>().join(" ")
}

/// One appointment of the generated calendar: every fourth one a weekly series (some with exceptions, deleted
/// occurrences and an attachment), HTML bodies, 1 to 8 attendees.
fn appointment(r: &mut Rng, i: usize) -> CalendarItem {
    let base = Utc.with_ymd_and_hms(2022, 1, 3, 8, 0, 0).unwrap();
    let start = base + Duration::days(r.below(1400) as i64) + Duration::minutes(30 * r.below(18) as i64);
    let end = start + Duration::minutes(30 * (1 + r.below(4) as i64));
    let attendees = (0..1 + r.below(8))
        .map(|k| Attendee { name: format!("Person {k} {}", r.below(500)), email: format!("p{}@partner{}.test", r.below(5000), r.below(20)), kind: if k % 3 == 2 { AttendeeKind::Optional } else { AttendeeKind::Required }, response: ResponseStatus::Accepted })
        .collect::<Vec<_>>();
    let body = format!("<html><body><p>{}</p><p>{}</p><p>Dial-in: +41 44 000 {:04}</p></body></html>", words(r, 40), words(r, 60), r.below(10000));
    let mut c = CalendarItem {
        uid: format!("{:016x}{:016x}", r.next(), r.next()),
        subject: format!("{} {i}", words(r, 3)),
        start: Some(start),
        end: Some(end),
        location: format!("Room {}", r.below(80)),
        body: Some(Body::html(body)),
        organizer: Some(Person { name: "Alice Example".into(), email: ALICE.into() }),
        is_meeting: !attendees.is_empty(),
        attendees,
        reminder_minutes: Some(15),
        busy: BusyStatus::Busy,
        timezone: Some("W. Europe Standard Time".into()),
        dtstamp: Some(start - Duration::days(7)),
        sequence: r.below(3) as u32,
        ..Default::default()
    };
    if i.is_multiple_of(4) {
        let days = [Weekday::Monday, Weekday::Tuesday, Weekday::Wednesday, Weekday::Thursday, Weekday::Friday];
        let day = days[r.below(5) as usize];
        let range = if r.below(3) == 0 { RecurrenceRange::NoEnd } else { RecurrenceRange::Count { occurrences: 10 + r.below(80) as u32 } };
        c.recurrence = Some(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![day] }, interval: 1, range, first_day_of_week: Some(Weekday::Monday) });
        // Occurrences of a weekly series: the first one on or after the start on that day; exceptions move some of them.
        let first = start + Duration::days(((day as i64) - i64::from(chrono::Datelike::weekday(&start).num_days_from_sunday()) + 7) % 7);
        for k in 0..r.below(6) {
            let orig = first + Duration::weeks(1 + 2 * k as i64);
            if k == 3 {
                c.deleted_occurrences.push(orig);
                continue;
            }
            c.exceptions.push(CalendarException {
                original_start: Some(orig),
                start: Some(orig + Duration::hours(1)),
                end: Some(orig + Duration::hours(2)),
                subject: if k % 2 == 0 { format!("{} (moved)", c.subject) } else { String::new() },
                location: if k == 1 { "Room 99".into() } else { String::new() },
                body: (k == 2).then(|| Body::html(format!("<p>{}</p>", words(r, 30)))),
                busy: BusyStatus::Busy,
                reminder_minutes: Some(15),
                ..Default::default()
            });
        }
        if i.is_multiple_of(16) {
            let data: Vec<u8> = (0..2000 + r.below(6000)).map(|_| r.next() as u8).collect();
            c.attachments.push(PimAttachment { name: format!("agenda-{i}.pdf"), content_type: "application/pdf".into(), size: data.len() as u64, data: base64::engine::general_purpose::STANDARD.encode(&data), ..Default::default() });
        }
    }
    c
}

/// Fills Alice's Calendar with `n` generated appointments; returns the folder's FID.
async fn calendar_fixture(e: &Env, n: usize) -> StoreId {
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap();
    let cal = store.folder_by_role(acct.id, FolderRole::Calendar).await.unwrap();
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    for i in 0..n {
        let c = appointment(&mut r, i);
        store.create_item(acct.id, cal.id, NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: c.to_props(), flags: Flags::SEEN, keywords: Vec::new() }).await.unwrap();
    }
    StoreId::from_wire(fid_for_folder_row(cal.id).to_wire())
}

/// Executes ROPs with the Execute flags given (`ext::EXEC_CHAIN` lets the server chain response buffers); returns the
/// ROP responses of every response buffer of the chain, in order.
async fn exec_chain(ol: &mut Ol<'_>, rops: Vec<u8>, flags: u32, max_out: u32) -> Vec<Vec<u8>> {
    let mut body = execute_body(rops, ol.hs.clone(), flags, Encoding::PLAIN);
    // RopBufferSize, the most the response may hold.
    let n = body.len();
    body[n - 8..n - 4].copy_from_slice(&max_out.to_le_bytes());
    let r = mapi(ol.e, ol.user, EMSMDB, "Execute", &[("MapiContext", &ol.ctx), ("MapiSequence", &ol.seq)], body).await;
    assert_eq!(r.code(), 0, "execute response code");
    ol.seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    let mut b = Reader::new(body);
    assert_eq!((b.u32().unwrap(), b.u32().unwrap(), b.u32().unwrap()), (0, 0, 0));
    let n = b.u32().unwrap() as usize;
    let chain = b.bytes(n).unwrap();
    let mut out = Vec::new();
    for payload in ext::parse_chain(chain).unwrap() {
        let rb = RopBuffer::parse(&payload).unwrap();
        ol.hs = rb.handles;
        out.push(rb.rops);
    }
    out
}

/// The GetBuffer responses of one response buffer: (status, data) of each.
fn get_buffer_results(rops: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut r = Reader::new(rops);
    let mut out = Vec::new();
    while !r.is_empty() {
        let rop = r.u8().unwrap();
        if rop != id::FAST_TRANSFER_SOURCE_GET_BUFFER {
            break;
        }
        let _idx = r.u8().unwrap();
        assert_eq!(r.u32().unwrap(), 0, "GetBuffer result");
        let status = r.u16().unwrap();
        let (_done, _total, _reserved) = (r.u16().unwrap(), r.u16().unwrap(), r.u8().unwrap());
        let n = r.u16().unwrap() as usize;
        out.push((status, r.bytes(n).unwrap().to_vec()));
    }
    out
}

/// What one complete download returned.
pub(crate) struct Download {
    pub(crate) stream: Vec<u8>,
    /// Execute requests that carried a GetBuffer, the time of each, and the GetBuffer responses (all buffers).
    pub(crate) executes: Vec<StdDuration>,
    pub(crate) buffers: usize,
    pub(crate) first: StdDuration,
}

/// Outlook's contents download of a folder (lab `cached-first-sync`): RopOpenFolder, RopSynchronizationConfigure with
/// Outlook's flags and property list, then RopFastTransferSourceGetBuffer(0xBABE, max) until the stream is done.
pub(crate) async fn outlook_download(ol: &mut Ol<'_>, folder: StoreId, exec_flags: u32, max: u16) -> Download {
    outlook_download_in(ol, folder, exec_flags, max, OUTLOOK_MAX_OUT).await
}

/// RopBufferSize of the Execute requests (assumed: the lab answered one request with 554 KB, so at least that much;
/// Exchange caps a chained response at 1 MB).
const OUTLOOK_MAX_OUT: u32 = 0x10_0000;

async fn outlook_download_in(ol: &mut Ol<'_>, folder: StoreId, exec_flags: u32, max: u16, max_out: u32) -> Download {
    let mut w = Writer::new();
    w.bytes(&open_folder(0, 1, folder));
    // Contents; SendOptions Unicode|RecoverMode|ForceUnicode|PartialItem; SynchronizationFlags Unicode|ReadState|FAI|
    // Normal|NoForeignIdentifiers|BestBody|Progress; extra EID|CN|OrderByDeliveryTime; the excluded properties.
    w.u8(id::SYNCHRONIZATION_CONFIGURE).u8(0).u8(1).u8(2).u8(1).u8(0x1D).u16(0xA139).u16(0).u32(0x0D);
    let tags: [u32; 9] = [0x1000_001F, 0x1006_0003, 0x1007_0003, 0x1008_001F, 0x1010_0003, 0x1011_0003, 0x3FF8_001F, 0x3FF9_0102, 0x300F_0102];
    w.u16(tags.len() as u16);
    for t in tags {
        w.u32(t);
    }
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    r.bytes(2).unwrap();
    assert_eq!(r.u32().unwrap(), 0, "open folder");
    let mut d = Download { stream: Vec::new(), executes: Vec::new(), buffers: 0, first: StdDuration::ZERO };
    loop {
        let mut w = Writer::new();
        w.u8(id::FAST_TRANSFER_SOURCE_GET_BUFFER).u8(0).u8(2).u16(0xBABE).u16(max);
        let t0 = Instant::now();
        let resp = exec_chain(ol, w.into_vec(), exec_flags, max_out).await;
        let el = t0.elapsed();
        if d.executes.is_empty() {
            d.first = el;
        }
        d.executes.push(el);
        let mut done = false;
        for rops in resp {
            for (status, data) in get_buffer_results(&rops) {
                d.buffers += 1;
                d.stream.extend_from_slice(&data);
                done |= status == 3;
            }
        }
        if done {
            break;
        }
        assert!(d.executes.len() < 1_000_000, "download does not end");
    }
    ol.exec(vec![id::RELEASE, 0, 2]).await;
    ol.exec(vec![id::RELEASE, 0, 1]).await;
    d
}

/// The batched reads of a download (sizes and property overlays a chunk of messages at a time) give the stream the
/// per-message reads gave, for appointments, a message with client-set properties and an FAI message.
#[tokio::test]
async fn calendar_download_batched_reads_keep_the_stream() {
    use crate::props::PropValue;
    let e = env().await;
    let cal = calendar_fixture(&e, 70).await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap();
    let folder = store.folder_by_role(acct.id, FolderRole::Calendar).await.unwrap();
    let (_, items) = store.ics_items(acct.id, folder.id, None).await.unwrap();
    for it in items.iter().take(5) {
        let set = [crate::pv::to_blob(0x8000, &PropValue::Unicode("x".into())), crate::pv::to_blob(0x3A40, &PropValue::Bool(true)), crate::pv::to_blob(0x0E07, &PropValue::I32(1))];
        store.set_item_overlay(acct.id, it.item.id, &set, &[]).await.unwrap();
    }
    let fai = NewItem { item_class: "IPM.Configuration.Calendar".into(), subject: String::new(), props: serde_json::json!({}), flags: Flags(Flags::ASSOCIATED.0 | Flags::SEEN.0), keywords: Vec::new() };
    let fai = store.create_item(acct.id, folder.id, fai).await.unwrap();
    store.set_item_overlay(acct.id, fai.id, &[crate::pv::to_blob(0x7C07, &PropValue::Binary(vec![1, 2, 3]))], &[]).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    crate::ics_sync::PER_MESSAGE_READS.store(true, std::sync::atomic::Ordering::Relaxed);
    let reference = outlook_download(&mut ol, cal, 0, 0x7BC0).await;
    crate::ics_sync::PER_MESSAGE_READS.store(false, std::sync::atomic::Ordering::Relaxed);
    let batched = outlook_download(&mut ol, cal, 0, 0x7BC0).await;
    assert!(reference.stream.len() > 100_000, "{}", reference.stream.len());
    assert!(reference.stream.windows(3).any(|w| w == [1, 2, 3]), "the FAI message's overlay is in the stream");
    assert_eq!(batched.stream, reference.stream);
}

/// The bytes of a download do not depend on how the client asks for them: one buffer per request or chained buffers
/// of up to 0x7BC0 bytes, or small buffers.
#[tokio::test]
async fn calendar_download_stream_is_independent_of_buffering() {
    let e = env().await;
    let cal = calendar_fixture(&e, 80).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let single = outlook_download(&mut ol, cal, 0, 0x7BC0).await;
    let chained = outlook_download(&mut ol, cal, ext::EXEC_CHAIN, 0x7BC0).await;
    let small = outlook_download(&mut ol, cal, 0, 0x1000).await;
    let plain = outlook_download_in(&mut ol, cal, ext::EXEC_CHAIN | ext::EXEC_NO_COMPRESSION | ext::EXEC_NO_XOR_MAGIC, 0x7BC0, 0x30000).await;
    let compressed = outlook_download_in(&mut ol, cal, ext::EXEC_CHAIN, 0x7BC0, 0x30000).await;
    assert!(single.stream.len() > 100_000, "{}", single.stream.len());
    assert_eq!(chained.stream, single.stream);
    assert_eq!(small.stream, single.stream);
    assert_eq!(plain.stream, single.stream);
    assert_eq!(compressed.stream, single.stream);
    // Exchange (ExchangeDispatch.Execute): without the Chain flag one buffer per Execute; with it, the response is
    // filled with further GetBuffer passes, one ROP buffer each, up to the end of the stream.
    assert_eq!(single.executes.len(), single.buffers);
    assert!(chained.buffers > 3 && chained.executes.len() < chained.buffers / 3, "{} Executes, {} buffers", chained.executes.len(), chained.buffers);
    // The room of a chained response counts the buffers as sent: compressed ones leave room for more.
    assert!(plain.executes.len() < plain.buffers, "{} Executes, {} buffers", plain.executes.len(), plain.buffers);
    assert!(compressed.executes.len() < plain.executes.len(), "compressed {} Executes, plain {}", compressed.executes.len(), plain.executes.len());
}

/// With `EXMAIL_BENCH_DIR`, the Calendar (13,900 appointments) of the large mailbox of `bench_large` (about 106,000
/// items, generated there once and reused); else a mailbox with only the generated calendar of `EXMAIL_CAL_N`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn bench_calendar_sync() {
    let t0 = Instant::now();
    let (e, user, cal, n) = match std::env::var("EXMAIL_BENCH_DIR") {
        Ok(dir) => {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (store, fx) = ex_store::fixture::build(&dir, &ex_store::fixture::FixtureSpec::full(), &ex_auth::hash_password(crate::tests::PW)).await.unwrap();
            let config = ex_core::Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {dir:?}\n")).unwrap();
            let e = Env { state: ex_http::AppState { config: std::sync::Arc::new(config), store: store.clone(), tls: None }, _dir: tempfile::tempdir().unwrap() };
            let n = store.folder_counts(fx.account_id, fx.calendar).await.unwrap().total as usize;
            (e, "perf@example.test", StoreId::from_wire(fid_for_folder_row(fx.calendar).to_wire()), n)
        }
        Err(_) => {
            let n: usize = std::env::var("EXMAIL_CAL_N").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
            let e = env().await;
            let cal = calendar_fixture(&e, n).await;
            (e, ALICE, cal, n)
        }
    };
    println!("BENCH calendar of {n} appointments ready in {:?}", t0.elapsed());
    let mut ol = Ol::start(&e, user).await;
    for (label, flags) in [("one buffer per Execute", 0), ("chained Execute", ext::EXEC_CHAIN)] {
        let t0 = Instant::now();
        let d = outlook_download(&mut ol, cal, flags, 0x7BC0).await;
        let total = t0.elapsed();
        let per_exec = total.as_secs_f64() * 1000.0 / d.executes.len() as f64;
        let per_buf = total.as_secs_f64() * 1000.0 / d.buffers as f64;
        let max = d.executes.iter().max().copied().unwrap_or_default();
        println!(
            "BENCH calendar {label}: total {:.2}s, {} bytes, {} Executes, {} buffers, {:.1} ms/Execute, {:.1} ms/buffer, first Execute {:?}, slowest {:?}, {:.0} items/s, {:.1} items/buffer",
            total.as_secs_f64(),
            d.stream.len(),
            d.executes.len(),
            d.buffers,
            per_exec,
            per_buf,
            d.first,
            max,
            n as f64 / total.as_secs_f64(),
            n as f64 / d.buffers as f64,
        );
    }
}
