//! Follow-up flags (with their dates) and mail reminders survive the copy.
//!
//! The source is exmail's own EWS; a layer puts the `Flag` element and the reminder elements Exchange sends into the
//! `GetItem` answer of the messages it names. The values land in the message's MAPI property overlay, where Exchange
//! keeps them (`Item.SetFlagInternal` / `CompleteFlagInternal` / `ClearFlag`, `Reminder.SetReminderTo`).

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use chrono::{DateTime, TimeZone, Utc};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_store::{Flags, FolderRole, NamedPropKey, PropBlob, Store};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";

const PSETID_COMMON: u128 = 0x0006_2008_0000_0000_c000_0000_0000_0046;
const PSETID_TASK: u128 = 0x0006_2003_0000_0000_c000_0000_0000_0046;

/// Subject -> (the `Flag` element, extra elements to add to the message).
#[derive(Default)]
struct Fake {
    mail: HashMap<String, (String, String)>,
}

type Shared = Arc<Mutex<Fake>>;

fn between<'a>(s: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let a = s.find(from)? + from.len();
    let b = s[a..].find(to)? + a;
    Some(&s[a..b])
}

async fn rewrite(State(fake): State<Shared>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let resp = next.run(Request::from_parts(parts, Body::from(bytes))).await;
    if !text.contains("<m:GetItem") || !text.contains("<t:IncludeMimeContent>true</t:IncludeMimeContent>") {
        return resp;
    }
    let (mut rp, rb) = resp.into_parts();
    let out = String::from_utf8_lossy(&axum::body::to_bytes(rb, 256 << 20).await.unwrap()).into_owned();
    let f = fake.lock().unwrap();
    let mut res = String::new();
    let mut rest = out.as_str();
    while let Some(a) = rest.find("<t:Message") {
        let open = a + rest[a..].find('>').map_or(0, |i| i + 1);
        let Some(close) = rest[open..].find("</t:Message>").map(|i| open + i + "</t:Message>".len()) else { break };
        res.push_str(&rest[..a]);
        let block = &rest[a..close];
        let subject = between(block, "<t:Subject>", "</t:Subject>").unwrap_or_default();
        let mut b = block.to_owned();
        if let Some((flag, extra)) = f.mail.get(subject) {
            // Replace the flag the source rendered with the one Exchange would have sent.
            if let (Some(s), Some(e)) = (b.find("<t:Flag>"), b.find("</t:Flag>")) {
                b.replace_range(s..e + "</t:Flag>".len(), flag);
            }
            if !extra.is_empty()
                && let Some(at) = b.rfind("</t:Message>")
            {
                b.insert_str(at, extra);
            }
        }
        res.push_str(&b);
        rest = &rest[close..];
    }
    res.push_str(rest);
    rp.headers.remove("content-length");
    Response::from_parts(rp, Body::from(res))
}

struct Server {
    store: Store,
    fake: Shared,
    url: String,
    _dir: tempfile::TempDir,
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let fake: Shared = Default::default();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new()
        .fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await })
        .layer(axum::middleware::from_fn_with_state(fake.clone(), rewrite))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { store, fake, url, _dir: dir }
}

fn source_for(server: &Server) -> Source {
    let t = Transport::new(TransportConfig {
        url: server.url.clone(),
        auth: AuthMode::Basic,
        creds: Credentials { user: ADDR.into(), password: PW.into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    Source::new(EwsClient::new(Arc::new(t), Some(ADDR.into()), Throttle::default()))
}

fn spec() -> MailboxSpec {
    MailboxSpec { source: ADDR.into(), target: "alice@new.test".into(), password: Some("newpw".into()), ..Default::default() }
}

async fn migrate(src: &Source, target: &Store, state_dir: &std::path::Path) -> Report {
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.to_path_buf(), quiet: true, ..Default::default() });
    let rep = m.migrate_mailbox(src, &spec()).await;
    rep.print();
    assert!(rep.ok(), "{:?}", rep.errors);
    rep
}

fn mime(subject: &str) -> Vec<u8> {
    format!("From: Bob <bob@remote.test>\r\nTo: Alice <alice@example.test>\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\r\nbody\r\n", subject.replace(' ', "-"))
        .into_bytes()
}

fn utc(y: i32, mo: u32, d: u32, h: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, 0, 0).unwrap()
}

fn flag(status: &str, dates: &str) -> String {
    format!("<t:Flag><t:FlagStatus>{status}</t:FlagStatus>{dates}</t:Flag>")
}

fn value(p: &PropBlob) -> ex_rules::props::PropValue {
    let mut r = ex_rules::wire::Reader::new(&p.value);
    ex_rules::props::PropValue::read(&mut r, (p.tag & 0xFFFF) as u16, ex_rules::props::Style::Nspi).unwrap()
}

fn at(ov: &[PropBlob], id: u16) -> Option<&PropBlob> {
    ov.iter().find(|p| (p.tag >> 16) as u16 == id)
}

fn int_prop(ov: &[PropBlob], id: u16) -> Option<i32> {
    match value(at(ov, id)?) {
        ex_rules::props::PropValue::I32(v) => Some(v),
        _ => None,
    }
}

fn sys_prop(ov: &[PropBlob], id: u16) -> Option<u64> {
    match value(at(ov, id)?) {
        ex_rules::props::PropValue::SysTime(v) => Some(v),
        _ => None,
    }
}

fn bool_prop(ov: &[PropBlob], id: u16) -> Option<bool> {
    match value(at(ov, id)?) {
        ex_rules::props::PropValue::Bool(v) => Some(v),
        _ => None,
    }
}

/// 100 ns ticks since 1601-01-01, the `PtypTime` value.
fn filetime(t: DateTime<Utc>) -> u64 {
    (t.timestamp() + 11_644_473_600) as u64 * 10_000_000 + u64::from(t.timestamp_subsec_nanos() / 100)
}

fn named_id(all: &[(u16, NamedPropKey)], guid: u128, lid: u32) -> Option<u16> {
    all.iter().find(|(_, k)| matches!(k, NamedPropKey::Lid { guid: g, lid: l } if g.as_u128() == guid && *l == lid)).map(|(id, _)| *id)
}

#[tokio::test(flavor = "multi_thread")]
async fn flag_dates_and_mail_reminders_are_kept_in_the_message_properties() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = server.store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    for subject in ["Plain", "Flagged due", "Complete flag"] {
        let flags = if subject == "Flagged due" { Flags::FLAGGED.with(Flags::SEEN) } else { Flags::SEEN };
        server.store.append_message(a, inbox, &mime(subject), flags, &[], None).await.unwrap();
    }
    let flagged_source = server.store.items(a, inbox).await.unwrap().into_iter().find(|i| i.subject == "Flagged due").unwrap();
    {
        let mut f = server.fake.lock().unwrap();
        f.mail.insert(
            "Flagged due".into(),
            (
                flag("Flagged", "<t:StartDate>2026-12-02T00:00:00Z</t:StartDate><t:DueDate>2026-12-05T00:00:00Z</t:DueDate>"),
                "<t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderDueBy>2026-12-04T08:00:00Z</t:ReminderDueBy>\
                 <t:ReminderMinutesBeforeStart>30</t:ReminderMinutesBeforeStart>"
                    .into(),
            ),
        );
        f.mail.insert("Complete flag".into(), (flag("Complete", "<t:CompleteDate>2026-12-06T12:00:00Z</t:CompleteDate>"), String::new()));
    }
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    migrate(&src, &target, state_dir.path()).await;

    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let t_inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    let items = target.items(t, t_inbox).await.unwrap();
    let by = |s: &str| items.iter().find(|i| i.subject == s).cloned().unwrap_or_else(|| panic!("no mail {s}"));
    let named = target.named_properties(t).await.unwrap();

    // A flagged message: FlagStatus, the icon and IsToDoItem; StartDate / DueDate are the flag's dates, and the
    // reminder is ReminderSet / ReminderDueBy / ReminderDelta plus the signal time.
    let msg = by("Flagged due");
    assert!(msg.flags.contains(Flags::FLAGGED));
    let ov = target.item_overlay(t, msg.id).await.unwrap();
    assert_eq!(int_prop(&ov, 0x1090), Some(2), "{ov:?}");
    assert_eq!(int_prop(&ov, 0x1095), Some(6));
    assert_eq!(int_prop(&ov, 0x0E2B), Some(1));
    assert_eq!(int_prop(&ov, 0x0E17), Some(2));
    let start = named_id(&named, PSETID_COMMON, 0x8516).expect("CommonStart registered");
    let due = named_id(&named, PSETID_COMMON, 0x8517).expect("CommonEnd registered");
    assert_eq!(sys_prop(&ov, start), Some(filetime(utc(2026, 12, 2, 0))));
    assert_eq!(sys_prop(&ov, due), Some(filetime(utc(2026, 12, 5, 0))));
    let set = named_id(&named, PSETID_COMMON, 0x8503).expect("ReminderSet registered");
    let time = named_id(&named, PSETID_COMMON, 0x8502).expect("ReminderTime registered");
    let delta = named_id(&named, PSETID_COMMON, 0x8501).expect("ReminderDelta registered");
    let signal = named_id(&named, PSETID_COMMON, 0x8560).expect("ReminderSignalTime registered");
    assert_eq!(bool_prop(&ov, set), Some(true));
    assert_eq!(sys_prop(&ov, time), Some(filetime(utc(2026, 12, 4, 8))));
    assert_eq!(int_prop(&ov, delta), Some(30));
    assert_eq!(sys_prop(&ov, signal), Some(filetime(utc(2026, 12, 4, 8) - chrono::Duration::minutes(30))));

    // A completed flag: FlagStatus Complete, FlagCompleteTime, the completion date, IsComplete and 100 %.
    let msg = by("Complete flag");
    let ov = target.item_overlay(t, msg.id).await.unwrap();
    assert_eq!(int_prop(&ov, 0x1090), Some(1), "{ov:?}");
    assert_eq!(sys_prop(&ov, 0x1091), Some(filetime(utc(2026, 12, 6, 12))));
    assert_eq!(int_prop(&ov, 0x1095), None, "a completed flag has no follow-up icon");
    let completed = named_id(&named, PSETID_TASK, 0x810F).expect("TaskDateCompleted registered");
    let is_complete = named_id(&named, PSETID_TASK, 0x811C).expect("IsComplete registered");
    let percent = named_id(&named, PSETID_TASK, 0x8102).expect("PercentComplete registered");
    assert_eq!(sys_prop(&ov, completed), Some(filetime(utc(2026, 12, 6, 0))));
    assert_eq!(bool_prop(&ov, is_complete), Some(true));
    assert!(matches!(value(at(&ov, percent).unwrap()), ex_rules::props::PropValue::F64(v) if (v - 1.0).abs() < 1e-9));
    assert!(!msg.flags.contains(Flags::FLAGGED), "the store's flagged bit has no complete state");

    // A message that never had a flag or a reminder gets nothing.
    assert!(target.item_overlay(t, by("Plain").id).await.unwrap().is_empty());

    // Clearing the flag and the reminder at the source removes all of it from the message properties.
    server.store.set_flags(a, flagged_source.id, Flags::SEEN, Some(&[])).await.unwrap();
    {
        let mut f = server.fake.lock().unwrap();
        f.mail.insert("Flagged due".into(), (flag("NotFlagged", ""), String::new()));
    }
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.totals().updated >= 1, "{:?}", rep.totals());
    let ov = target.item_overlay(t, by("Flagged due").id).await.unwrap();
    assert!(ov.is_empty(), "the cleared flag and reminder are gone: {ov:?}");
}
