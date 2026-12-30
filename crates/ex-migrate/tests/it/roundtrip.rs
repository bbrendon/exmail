//! Round trip against exmail's own EWS endpoint: seed a source store, serve it over HTTP, migrate into a second
//! store, verify, then run incremental passes after changing the source.

use axum::{Router, extract::State};
use chrono::{TimeZone, Utc};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
    verify,
};
use ex_pim::{Attendee, AttendeeKind, Body, BusyStatus, CalendarItem, Contact, Note, Oof, OofState, Person, Recurrence, RecurrencePattern, RecurrenceRange, ResponseStatus, Task, Weekday};
use ex_store::{Flags, FolderRole, NewItem, Store};
use std::{sync::Arc, time::Duration};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";

struct Server {
    store: Store,
    url: String,
    _dir: tempfile::TempDir,
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new().fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await }).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { store, url, _dir: dir }
}

fn source_for(server: &Server) -> Source {
    let t = Transport::new(TransportConfig {
        url: server.url.clone(),
        // This source is a bare axum router: without the accept loop's per-connection state it cannot do NTLM, although it
        // now offers it (the real server does it: crates/ex-server/src/ntlm_tests.rs).
        auth: AuthMode::Basic,
        creds: Credentials { user: ADDR.into(), password: PW.into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    // The account has the role, also for itself (`start_source`).
    Source::new(EwsClient::new(Arc::new(t), Some(ADDR.into()), Throttle::default()))
}

fn mime(subject: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Bob <bob@remote.test>\r\nTo: Alice <alice@example.test>\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n",
        subject.replace(' ', "-")
    )
    .into_bytes()
}

fn multipart(subject: &str) -> Vec<u8> {
    format!(
        "From: Bob <bob@remote.test>\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <mp-{subject}@remote.test>\r\nDate: Tue, 01 Dec 2026 11:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hallo <b>Welt</b></p>\r\n--b1\r\nContent-Type: application/octet-stream; name=\"data.bin\"\r\nContent-Disposition: attachment; filename=\"data.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAECAwQFBgcICQ==\r\n--b1--\r\n"
    )
    .into_bytes()
}

struct Seed {
    inbox: i64,
    cal: i64,
}

async fn seed(store: &Store) -> Seed {
    let acct = store.account_by_address(ADDR).await.unwrap().unwrap();
    let a = acct.id;
    let inbox = store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let root = store.folder_by_role(a, FolderRole::MsgFolderRoot).await.unwrap().id;
    let cal = store.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    let contacts = store.folder_by_role(a, FolderRole::Contacts).await.unwrap().id;
    let tasks = store.folder_by_role(a, FolderRole::Tasks).await.unwrap().id;
    let notes = store.folder_by_role(a, FolderRole::Notes).await.unwrap().id;
    let drafts = store.folder_by_role(a, FolderRole::Drafts).await.unwrap().id;

    // Folders: Projects/2026 and a custom calendar.
    let projects = store.create_folder(a, root, "Projects", "IPF.Note").await.unwrap();
    let sub = store.create_folder(a, projects.id, "2026", "IPF.Note").await.unwrap();
    let team_cal = store.create_folder(a, root, "Team calendar", "IPF.Appointment").await.unwrap();

    // Mail.
    let received = Utc.with_ymd_and_hms(2026, 11, 20, 8, 15, 0).unwrap();
    store.append_message(a, inbox, &mime("Plain", "hello"), Flags::SEEN, &[], Some(received)).await.unwrap();
    store.append_message(a, inbox, &mime("Grüße aus Köln", "Über 5 € – schön"), Flags(0), &["Red".to_owned(), "Work".to_owned()], Some(received)).await.unwrap();
    store.append_message(a, inbox, &multipart("With attachment"), Flags::FLAGGED.with(Flags::SEEN), &[], None).await.unwrap();
    store.append_message(a, drafts, &mime("My draft", "later"), Flags::DRAFT.with(Flags::SEEN), &[], None).await.unwrap();
    store.append_message(a, sub.id, &mime("Deep mail", "deep"), Flags(0), &[], None).await.unwrap();

    // Calendar: a meeting, an all-day event, a weekly series, one in the custom calendar.
    let c = CalendarItem {
        uid: "UID-MEET-1".into(),
        subject: "Planning".into(),
        start: Some(Utc.with_ymd_and_hms(2026, 12, 10, 9, 0, 0).unwrap()),
        end: Some(Utc.with_ymd_and_hms(2026, 12, 10, 10, 0, 0).unwrap()),
        location: "Room 4".into(),
        body: Some(Body::html("<p>Agenda</p>")),
        organizer: Some(Person { name: "Alice Example".into(), email: ADDR.into() }),
        attendees: vec![Attendee { name: "Bob".into(), email: "bob@example.test".into(), kind: AttendeeKind::Required, response: ResponseStatus::Accepted }],
        reminder_minutes: Some(15),
        busy: BusyStatus::Busy,
        is_meeting: true,
        timezone: Some("W. Europe Standard Time".into()),
        categories: vec!["Work".into()],
        ..Default::default()
    };
    store.create_item(a, cal, NewItem { item_class: "IPM.Appointment".into(), subject: "Planning".into(), props: c.to_props(), flags: Flags(0), keywords: vec!["Work".into()] }).await.unwrap();
    let allday = CalendarItem { uid: "UID-ALLDAY".into(), subject: "Holiday".into(), start: Some(Utc.with_ymd_and_hms(2026, 12, 24, 0, 0, 0).unwrap()), end: Some(Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap()), all_day: true, busy: BusyStatus::Free, ..Default::default() };
    store.create_item(a, cal, NewItem { item_class: "IPM.Appointment".into(), subject: "Holiday".into(), props: allday.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let series = CalendarItem {
        uid: "UID-SERIES".into(),
        subject: "Standup".into(),
        start: Some(Utc.with_ymd_and_hms(2026, 12, 7, 8, 30, 0).unwrap()),
        end: Some(Utc.with_ymd_and_hms(2026, 12, 7, 8, 45, 0).unwrap()),
        recurrence: Some(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![Weekday::Monday, Weekday::Thursday] }, interval: 1, range: RecurrenceRange::Count { occurrences: 20 }, first_day_of_week: Some(Weekday::Monday) }),
        ..Default::default()
    };
    store.create_item(a, cal, NewItem { item_class: "IPM.Appointment".into(), subject: "Standup".into(), props: series.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let t = CalendarItem { uid: "UID-TEAM".into(), subject: "Team offsite".into(), start: Some(Utc.with_ymd_and_hms(2026, 12, 15, 9, 0, 0).unwrap()), end: Some(Utc.with_ymd_and_hms(2026, 12, 15, 17, 0, 0).unwrap()), ..Default::default() };
    store.create_item(a, team_cal.id, NewItem { item_class: "IPM.Appointment".into(), subject: "Team offsite".into(), props: t.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();

    // Contact, task, note.
    let mut ct = Contact { given_name: "Anna".into(), surname: "Lee".into(), file_as: "Lee, Anna".into(), company_name: "ACME".into(), ..Default::default() };
    ct.emails.insert("EmailAddress1".into(), "anna@acme.test".into());
    ct.phones.insert("MobilePhone".into(), "+49 170 1".into());
    store.create_item(a, contacts, NewItem { item_class: "IPM.Contact".into(), subject: "Lee, Anna".into(), props: ct.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let tk = Task { subject: "Pay invoice".into(), importance: ex_pim::Importance::High, body: Some(Body::text("INV-1")), ..Default::default() };
    store.create_item(a, tasks, NewItem { item_class: "IPM.Task".into(), subject: "Pay invoice".into(), props: tk.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let nt = Note { subject: "Buy milk".into(), body: Some(Body::text("2 liters")), ..Default::default() };
    store.create_item(a, notes, NewItem { item_class: "IPM.StickyNote".into(), subject: "Buy milk".into(), props: nt.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();

    let mut oof = Oof { state: OofState::Enabled, internal_reply: "Away until Monday".into(), external_reply: "Away".into(), ..Default::default() };
    oof.save(store, a).await.unwrap();
    Seed { inbox, cal }
}

async fn migrate(src: &Source, target: &Store, state_dir: &std::path::Path, mb: &MailboxSpec) -> Report {
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.to_path_buf(), quiet: true, ..Default::default() });
    let rep = m.migrate_mailbox(src, mb).await;
    rep.print();
    rep
}

fn spec() -> MailboxSpec {
    MailboxSpec { source: ADDR.into(), target: "alice@new.test".into(), aliases: vec!["a.example@new.test".into()], password: Some("newpw".into()), ..Default::default() }
}

async fn folder_by_path(store: &Store, aid: i64, path: &str) -> ex_store::Folder {
    let folders = store.folders(aid).await.unwrap();
    let mut cur = store.folder_by_role(aid, FolderRole::MsgFolderRoot).await.unwrap();
    for part in path.split('/') {
        cur = folders.iter().find(|f| f.parent_id == Some(cur.id) && f.display_name.eq_ignore_ascii_case(part)).unwrap_or_else(|| panic!("no folder {path}")).clone();
    }
    cur
}

#[tokio::test(flavor = "multi_thread")]
async fn full_pass_incremental_passes_and_verify() {
    let server = start_source().await;
    let seed = seed(&server.store).await;
    let src = source_for(&server);
    let target_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let target = Store::open(target_dir.path()).await.unwrap();
    let mb = spec();

    // ---- dry run: counts, writes nothing
    {
        let m = Migrator::new(None, Options { dry_run: true, state_dir: state_dir.path().join("dry"), quiet: true, ..Default::default() });
        let rep = m.migrate_mailbox(&src, &mb).await;
        assert!(rep.ok(), "{:?}", rep.errors);
        assert!(rep.totals().created >= 12, "{:?}", rep.totals());
        assert!(!state_dir.path().join("dry").exists());
        assert!(target.account_by_address("alice@new.test").await.unwrap().is_none());
    }

    // ---- first pass
    let rep = migrate(&src, &target, state_dir.path(), &mb).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert!(rep.account_created);
    let acct = target.account_by_address("alice@new.test").await.unwrap().expect("account created");
    assert_eq!(acct.display_name, "Alice Example");
    assert!(acct.password_hash.is_some());
    assert!(target.account_by_address("a.example@new.test").await.unwrap().is_some(), "alias added");
    let a = acct.id;

    // folders and hierarchy
    let projects = folder_by_path(&target, a, "Projects").await;
    let sub = folder_by_path(&target, a, "Projects/2026").await;
    assert_eq!(sub.parent_id, Some(projects.id));
    assert_eq!(folder_by_path(&target, a, "Team calendar").await.folder_class, "IPF.Appointment");

    // mail: exact MIME, flags, categories, received date
    let inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap();
    let items = target.items(a, inbox.id).await.unwrap();
    assert_eq!(items.len(), 3);
    let by_subject = |s: &str| items.iter().find(|i| i.subject == s).unwrap_or_else(|| panic!("no mail {s}"));
    let sources = server.store.items(1, seed.inbox).await.unwrap();
    for it in &items {
        let orig = sources.iter().find(|s| s.subject == it.subject).unwrap();
        assert_eq!(target.item_content(it).await.unwrap(), server.store.item_content(orig).await.unwrap(), "MIME of {} is byte-identical", it.subject);
    }
    let plain = by_subject("Plain");
    assert!(plain.flags.contains(Flags::SEEN));
    assert_eq!(plain.received_at, Utc.with_ymd_and_hms(2026, 11, 20, 8, 15, 0).unwrap());
    let umlaut = by_subject("Grüße aus Köln");
    assert!(!umlaut.flags.contains(Flags::SEEN));
    assert_eq!(umlaut.keywords, vec!["Red", "Work"]);
    assert!(by_subject("With attachment").flags.contains(Flags::FLAGGED));
    let drafts = target.folder_by_role(a, FolderRole::Drafts).await.unwrap();
    let d = target.items(a, drafts.id).await.unwrap();
    assert_eq!(d.len(), 1);
    assert!(d[0].flags.contains(Flags::DRAFT));
    assert_eq!(target.items(a, sub.id).await.unwrap().len(), 1);

    // calendar
    let cal = target.folder_by_role(a, FolderRole::Calendar).await.unwrap();
    let cal_items = target.items(a, cal.id).await.unwrap();
    assert_eq!(cal_items.len(), 3);
    let planning_target_id = cal_items.iter().find(|i| i.subject == "Planning").unwrap().id;
    let planning = CalendarItem::from_props(&cal_items.iter().find(|i| i.subject == "Planning").unwrap().props);
    assert_eq!(planning.uid, "UID-MEET-1");
    assert_eq!(planning.location, "Room 4");
    assert_eq!(planning.start, Some(Utc.with_ymd_and_hms(2026, 12, 10, 9, 0, 0).unwrap()));
    assert_eq!(planning.reminder_minutes, Some(15));
    assert_eq!(planning.attendees.len(), 1);
    assert_eq!(planning.attendees[0].email, "bob@example.test");
    assert_eq!(planning.attendees[0].response, ResponseStatus::Accepted);
    assert_eq!(planning.organizer.as_ref().map(|o| o.email.as_str()), Some(ADDR));
    assert_eq!(planning.body.as_ref().map(|b| b.kind), Some(ex_pim::BodyKind::Html));
    assert_eq!(planning.timezone.as_deref(), Some("W. Europe Standard Time"));
    let holiday = CalendarItem::from_props(&cal_items.iter().find(|i| i.subject == "Holiday").unwrap().props);
    assert!(holiday.all_day);
    assert_eq!(holiday.busy, BusyStatus::Free);
    let standup = CalendarItem::from_props(&cal_items.iter().find(|i| i.subject == "Standup").unwrap().props);
    let r = standup.recurrence.expect("recurrence kept");
    assert_eq!(r.pattern, RecurrencePattern::Weekly { days: vec![Weekday::Monday, Weekday::Thursday] });
    assert_eq!(r.range, RecurrenceRange::Count { occurrences: 20 });
    assert_eq!(target.items(a, folder_by_path(&target, a, "Team calendar").await.id).await.unwrap().len(), 1);

    // contacts, tasks, notes
    let contacts = target.items(a, target.folder_by_role(a, FolderRole::Contacts).await.unwrap().id).await.unwrap();
    assert_eq!(contacts.len(), 1);
    let c = Contact::from_props(&contacts[0].props);
    assert_eq!((c.given_name.as_str(), c.surname.as_str(), c.company_name.as_str()), ("Anna", "Lee", "ACME"));
    assert_eq!(c.emails["EmailAddress1"], "anna@acme.test");
    assert_eq!(c.phones["MobilePhone"], "+49 170 1");
    let tasks = target.items(a, target.folder_by_role(a, FolderRole::Tasks).await.unwrap().id).await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].subject, "Pay invoice");
    assert_eq!(Task::from_props(&tasks[0].props).importance, ex_pim::Importance::High);
    let notes = target.items(a, target.folder_by_role(a, FolderRole::Notes).await.unwrap().id).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].item_class, "IPM.StickyNote");
    assert_eq!(Note::from_props(&notes[0].props).body, Some(Body::text("2 liters")));

    // OOF
    let oof = Oof::load(&target, a).await.unwrap();
    assert_eq!(oof.state, OofState::Enabled);
    assert_eq!(oof.internal_reply, "Away until Monday");

    // ---- verify: counts and samples match
    let v = verify::verify_mailbox(&src, &target, &mb, state_dir.path(), 5).await;
    v.print();
    assert!(v.ok(), "{:?} {:?}", v.problems, v.folders.iter().flat_map(|f| f.problems.clone()).collect::<Vec<_>>());
    assert!(v.folders.iter().map(|f| f.sampled).sum::<usize>() >= 12);

    // ---- a second pass without changes copies nothing
    let rep2 = migrate(&src, &target, state_dir.path(), &mb).await;
    assert!(rep2.ok(), "{:?}", rep2.errors);
    let t = rep2.totals();
    assert_eq!((t.created, t.deleted), (0, 0), "{t:?}");
    assert_eq!(target.items(a, inbox.id).await.unwrap().len(), 3);
    assert!(!rep2.account_created);

    // ---- incremental: new mail, read-state change, deletion, calendar edit, folder rename and delete
    let sa = 1;
    server.store.append_message(sa, seed.inbox, &mime("Brand new", "fresh"), Flags(0), &[], None).await.unwrap();
    let unread = sources.iter().find(|s| s.subject == "Grüße aus Köln").unwrap();
    server.store.set_flags(sa, unread.id, Flags::SEEN, None).await.unwrap();
    let gone = sources.iter().find(|s| s.subject == "Plain").unwrap();
    server.store.delete_item(sa, gone.id).await.unwrap();
    let planning_src = server.store.items(sa, seed.cal).await.unwrap().into_iter().find(|i| i.subject == "Planning").unwrap();
    let mut pc = CalendarItem::from_props(&planning_src.props);
    pc.location = "Room 9".into();
    server.store.update_props(sa, planning_src.id, "Planning v2", &{ pc.subject = "Planning v2".into(); pc.to_props() }).await.unwrap();
    let src_folders = server.store.folders(sa).await.unwrap();
    let src_projects = src_folders.iter().find(|f| f.display_name == "Projects").unwrap();
    server.store.update_folder(sa, src_projects.id, Some("Projekte"), None).await.unwrap();
    let src_team = src_folders.iter().find(|f| f.display_name == "Team calendar").unwrap();
    server.store.delete_folder(sa, src_team.id).await.unwrap();

    let rep3 = migrate(&src, &target, state_dir.path(), &mb).await;
    assert!(rep3.ok(), "{:?}", rep3.errors);
    let items = target.items(a, inbox.id).await.unwrap();
    let subjects: Vec<&str> = items.iter().map(|i| i.subject.as_str()).collect();
    assert!(subjects.contains(&"Brand new") && !subjects.contains(&"Plain"), "{subjects:?}");
    assert_eq!(items.len(), 3);
    assert!(items.iter().find(|i| i.subject == "Grüße aus Köln").unwrap().flags.contains(Flags::SEEN), "read state propagated");
    let cal_items = target.items(a, cal.id).await.unwrap();
    assert_eq!(cal_items.len(), 3, "an edited item is updated in place, not duplicated");
    let edited = cal_items.iter().find(|i| i.subject == "Planning v2").expect("calendar edit copied");
    assert_eq!(CalendarItem::from_props(&edited.props).location, "Room 9");
    assert_eq!(edited.id, planning_target_id, "same target item");
    let renamed = folder_by_path(&target, a, "Projekte/2026").await;
    assert_eq!(renamed.id, sub.id, "renamed folder keeps its items");
    assert!(target.folders(a).await.unwrap().iter().all(|f| f.display_name != "Team calendar"), "folder deleted at the source is deleted");
    assert_eq!(rep3.totals().created, 1, "{:?}", rep3.totals());

    let v = verify::verify_mailbox(&src, &target, &mb, state_dir.path(), 5).await;
    v.print();
    assert!(v.ok(), "{:?}", v.folders.iter().flat_map(|f| f.problems.clone()).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_password_is_reported_and_nothing_is_written() {
    let server = start_source().await;
    let t = Transport::new(TransportConfig {
        url: server.url.clone(),
        auth: AuthMode::Basic,
        creds: Credentials { user: ADDR.into(), password: "wrong".into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(30),
    })
    .unwrap();
    let src = Source::new(EwsClient::new(Arc::new(t), None, Throttle::default()));
    let target_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path(), &spec()).await;
    assert!(!rep.ok());
    assert!(rep.errors.iter().any(|e| e.contains("authentication failed")), "{:?}", rep.errors);
    assert!(target.accounts().await.unwrap().is_empty());
}

async fn state_exec(state_dir: &std::path::Path, sql: &'static str) {
    use sqlx::{Connection, Executor};
    let db = ex_migrate::migrate::mailbox_dir(state_dir, ADDR).join("state.db");
    let mut c = sqlx::SqliteConnection::connect(&format!("sqlite://{}", db.display())).await.unwrap();
    c.execute(sql).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_after_interruption_does_not_duplicate() {
    let server = start_source().await;
    seed(&server.store).await;
    let src = source_for(&server);
    let target_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let target = Store::open(target_dir.path()).await.unwrap();
    let mb = spec();
    assert!(migrate(&src, &target, state_dir.path(), &mb).await.ok());
    let a = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let count = |t: Store| async move {
        let mut n = 0;
        for f in t.folders(a).await.unwrap() {
            n += t.items(a, f.id).await.unwrap().len();
        }
        n
    };
    let total = count(target.clone()).await;
    assert!(total >= 11);

    // Crash after the items were written and recorded but before the sync state was saved: everything is re-listed.
    state_exec(state_dir.path(), "UPDATE folder SET sync_state = ''").await;
    let rep = migrate(&src, &target, state_dir.path(), &mb).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert_eq!(rep.totals().created + rep.totals().updated, 0, "{:?}", rep.totals());
    assert_eq!(count(target.clone()).await, total);

    // Crash between writing a message and recording it (state rows lost): messages are matched, not copied twice.
    state_exec(state_dir.path(), "DELETE FROM item WHERE kind = 'mail'; UPDATE folder SET sync_state = ''").await;
    let rep = migrate(&src, &target, state_dir.path(), &mb).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap();
    assert_eq!(target.items(a, inbox.id).await.unwrap().len(), 3, "no duplicate mails");

    // A mailbox deleted item at the source after a lost sync state is removed at the target (reconciliation).
    let sa = 1;
    let inbox_src = server.store.folder_by_role(sa, FolderRole::Inbox).await.unwrap();
    let victim = server.store.items(sa, inbox_src.id).await.unwrap().into_iter().find(|i| i.subject == "Plain").unwrap();
    server.store.delete_item(sa, victim.id).await.unwrap();
    state_exec(state_dir.path(), "UPDATE folder SET sync_state = 'garbage'").await;
    let rep = migrate(&src, &target, state_dir.path(), &mb).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert!(rep.warnings.iter().any(|w| w.contains("rejected")), "{:?}", rep.warnings);
    assert_eq!(target.items(a, inbox.id).await.unwrap().len(), 2);
}
