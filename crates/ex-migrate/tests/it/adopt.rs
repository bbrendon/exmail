//! Adoption: the state of a copy is lost; `adopt` rebuilds it from the target without changing the mailbox, and the next
//! normal pass is a true delta. The source is exmail's own EWS.

use axum::{Router, extract::State};
use chrono::{TimeZone, Utc};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{AdoptReport, MailboxSpec, Migrator, Options, Report, mailbox_dir},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_pim::{CalendarItem, Contact, Task};
use ex_rules::{
    props::{PropTag, PropValue, pt},
    restrict::Restriction,
    rule::{self, RuleAction, op, state},
};
use ex_store::{Flags, FolderRole, NewItem, RuleRow, Store};
use std::{path::Path, sync::Arc, time::Duration};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";
const TARGET: &str = "alice@new.test";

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
    MailboxSpec { source: ADDR.into(), target: TARGET.into(), password: Some("newpw".into()), ..Default::default() }
}

fn mime(subject: &str, mid: Option<&str>) -> Vec<u8> {
    let mid = mid.map(|m| format!("Message-ID: <{m}>\r\n")).unwrap_or_default();
    format!("From: Bob <bob@remote.test>\r\nTo: Alice <alice@example.test>\r\nSubject: {subject}\r\n{mid}Date: Tue, 01 Dec 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nbody of {subject}\r\n").into_bytes()
}

fn subject_has(s: &str) -> Vec<u8> {
    Restriction::Content { fuzzy: 0x0001_0001, tag: PropTag::new(0x0037, pt::UNICODE), value: PropValue::Unicode(s.into()) }.to_bytes()
}

fn rule_row(name: &str, sequence: i32, cond: Vec<u8>, actions: &[RuleAction]) -> RuleRow {
    RuleRow { sequence, state: state::ENABLED, name: name.into(), provider: "ExchangeMailboxRules14".into(), condition: Some(cond), actions: Some(rule::encode_actions(actions)), ..Default::default() }
}

fn opts(state_dir: &Path) -> Options {
    Options { state_dir: state_dir.to_path_buf(), quiet: true, ..Default::default() }
}

async fn pass(src: &Source, target: &Store, state_dir: &Path) -> Report {
    let rep = Migrator::new(Some(target.clone()), opts(state_dir)).migrate_mailbox(src, &spec()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    rep
}

async fn adopt(src: &Source, target: &Store, state_dir: &Path, dry_run: bool, force: bool) -> AdoptReport {
    let rep = Migrator::new(Some(target.clone()), Options { dry_run, force, ..opts(state_dir) }).adopt_mailbox(src, &spec()).await;
    rep.print();
    rep
}

async fn folder(store: &Store, aid: i64, name: &str) -> i64 {
    let root = store.folder_by_role(aid, FolderRole::MsgFolderRoot).await.unwrap();
    store.folders(aid).await.unwrap().iter().find(|f| f.parent_id == Some(root.id) && f.display_name == name).unwrap_or_else(|| panic!("no folder {name}")).id
}

async fn subjects(store: &Store, a: i64, folder: i64) -> Vec<String> {
    let mut v: Vec<String> = store.items(a, folder).await.unwrap().into_iter().map(|i| i.subject).collect();
    v.sort();
    v
}

async fn total_items(store: &Store, a: i64) -> usize {
    let mut n = 0;
    for f in store.folders_all(a).await.unwrap() {
        n += store.items(a, f.id).await.unwrap().len();
    }
    n
}

#[tokio::test(flavor = "multi_thread")]
async fn adopt_rebuilds_a_lost_state_and_the_next_pass_is_a_true_delta() {
    let server = start_source().await;
    let s = &server.store;
    let sa = s.account_by_address(ADDR).await.unwrap().unwrap().id;
    let s_inbox = s.folder_by_role(sa, FolderRole::Inbox).await.unwrap().id;
    let s_root = s.folder_by_role(sa, FolderRole::MsgFolderRoot).await.unwrap().id;
    let s_projects = s.create_folder(sa, s_root, "Projects", "IPF.Note").await.unwrap().id;
    let s_sub = s.create_folder(sa, s_projects, "2026", "IPF.Note").await.unwrap().id;
    let s_archive = s.create_folder(sa, s_root, "Archive2026", "IPF.Note").await.unwrap().id;
    let received = Utc.with_ymd_and_hms(2026, 11, 20, 8, 15, 0).unwrap();
    for (subject, mid, flags) in [("Plain", Some("plain@remote.test"), Flags::SEEN), ("Umlaut", Some("umlaut@remote.test"), Flags(0)), ("No id", None, Flags(0)), ("Twin", Some("twin@remote.test"), Flags(0)), ("Twin", Some("twin@remote.test"), Flags(0))] {
        s.append_message(sa, s_inbox, &mime(subject, mid), flags, &[], Some(received)).await.unwrap();
    }
    s.append_message(sa, s_sub, &mime("Deep", Some("deep@remote.test")), Flags(0), &[], Some(received)).await.unwrap();
    let cal = s.folder_by_role(sa, FolderRole::Calendar).await.unwrap().id;
    let meet = CalendarItem { uid: "UID-1".into(), subject: "Planning".into(), start: Some(Utc.with_ymd_and_hms(2026, 12, 20, 9, 0, 0).unwrap()), end: Some(Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap()), ..Default::default() };
    s.create_item(sa, cal, NewItem { item_class: "IPM.Appointment".into(), subject: "Planning".into(), props: meet.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let contacts = s.folder_by_role(sa, FolderRole::Contacts).await.unwrap().id;
    let mut ct = Contact { given_name: "Anna".into(), surname: "Lee".into(), file_as: "Lee, Anna".into(), ..Default::default() };
    ct.emails.insert("EmailAddress1".into(), "anna@acme.test".into());
    s.create_item(sa, contacts, NewItem { item_class: "IPM.Contact".into(), subject: "Lee, Anna".into(), props: ct.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let tasks = s.folder_by_role(sa, FolderRole::Tasks).await.unwrap().id;
    let tk = Task { subject: "Pay invoice".into(), ..Default::default() };
    s.create_item(sa, tasks, NewItem { item_class: "IPM.Task".into(), subject: "Pay invoice".into(), props: tk.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    s.apply_rules(sa, s_inbox, false, &[rule_row("Invoices", 10, subject_has("invoice"), &[RuleAction::to_folder(op::MOVE, s_archive)]), rule_row("Spam", 20, subject_has("spam"), &[RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: rule::ActionData::None }])], &[]).await.unwrap();

    let src = source_for(&server);
    let target_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let target = Store::open(target_dir.path()).await.unwrap();

    // ---- the original copy, then its state is lost
    let first = pass(&src, &target, state_dir.path()).await;
    assert_eq!(first.totals().created, 9, "{:?}", first.totals());
    let a = target.account_by_address(TARGET).await.unwrap().unwrap().id;
    let t_inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let t_projects = folder(&target, a, "Projects").await;
    let t_cal = target.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    let mdir = mailbox_dir(state_dir.path(), ADDR);
    assert!(mdir.join("state.db").exists());
    std::fs::remove_dir_all(&mdir).unwrap();
    let inbox_rules = target.rules(a, target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id).await.unwrap();
    assert_eq!(inbox_rules.len(), 2);

    // ---- what happened since, on both sides
    s.append_message(sa, s_inbox, &mime("Brand new", Some("new@remote.test")), Flags(0), &[], Some(received)).await.unwrap();
    // On the target: a mail of the user's own, a contact, a rule; the user moved "Plain" and read "Umlaut".
    target.append_message(a, t_inbox, &mime("Written on exmail", Some("mine@new.test")), Flags::SEEN, &[], None).await.unwrap();
    let t_contacts = target.folder_by_role(a, FolderRole::Contacts).await.unwrap().id;
    let mine = Contact { given_name: "Zed".into(), surname: "Own".into(), file_as: "Own, Zed".into(), ..Default::default() };
    target.create_item(a, t_contacts, NewItem { item_class: "IPM.Contact".into(), subject: "Own, Zed".into(), props: mine.to_props(), flags: Flags::SEEN, keywords: vec![] }).await.unwrap();
    let t_items = target.items(a, t_inbox).await.unwrap();
    let plain = t_items.iter().find(|i| i.subject == "Plain").unwrap().clone();
    target.move_item(a, plain.id, t_projects).await.unwrap();
    let umlaut = t_items.iter().find(|i| i.subject == "Umlaut").unwrap().clone();
    target.set_flags(a, umlaut.id, Flags::SEEN, None).await.unwrap();
    target
        .apply_rules(a, target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id, false, &[RuleRow { provider: "RuleOrganizer".into(), ..rule_row("Mine", 99, subject_has("mine"), &[]) }], &[])
        .await
        .unwrap();
    let before_total = total_items(&target, a).await;
    let before_modseq = target.account_by_address(TARGET).await.unwrap().unwrap().modseq;
    let before_folders = target.folders_all(a).await.unwrap().len();

    // ---- a normal pass now would copy everything again: that is what adoption prevents. Dry run first.
    let dry = adopt(&src, &target, state_dir.path(), true, false).await;
    assert!(dry.ok(), "{:?}", dry.errors);
    assert!(!mdir.exists(), "a dry run writes nothing");
    assert_eq!(target.account_by_address(TARGET).await.unwrap().unwrap().modseq, before_modseq, "a dry run does not touch the mailbox");
    let inbox_line = dry.folders.iter().find(|f| f.path == "Inbox").unwrap();
    assert_eq!((inbox_line.source_items, inbox_line.matched, inbox_line.to_copy), (6, 5, 1), "{inbox_line:?}");
    // "Plain" is found in Projects; the user's mail is target-only. "No id" matches by subject and time, the twins pair one to one.
    assert_eq!(inbox_line.moved, 1);
    assert_eq!(inbox_line.target_only, 1);
    // Only "Brand new" has no counterpart.

    // ---- adoption
    let rep = adopt(&src, &target, state_dir.path(), false, false).await;
    assert!(rep.ok() && rep.state_written, "{:?}", rep.errors);
    assert!(mdir.join("state.db").exists());
    assert_eq!(target.account_by_address(TARGET).await.unwrap().unwrap().modseq, before_modseq, "adoption changes nothing in the mailbox");
    assert_eq!(total_items(&target, a).await, before_total);
    assert_eq!(target.folders_all(a).await.unwrap().len(), before_folders);
    assert_eq!((rep.rules_paired, rep.rules_to_import), (2, 0));
    // A second adoption refuses without --force.
    let again = adopt(&src, &target, state_dir.path(), false, false).await;
    assert!(!again.ok() && again.errors[0].contains("already has a state"), "{:?}", again.errors);
    assert!(mdir.join("state.db").exists());

    // ---- the next pass copies exactly the new item
    let rep = pass(&src, &target, state_dir.path()).await;
    let t = rep.totals();
    assert_eq!((t.created, t.updated, t.deleted), (1, 0, 0), "{t:?} {:?}", rep.warnings);
    assert_eq!(rep.folders_created, 0);
    assert!(rep.settings.iter().any(|x| x.contains("(0 added, 0 updated, 0 removed)")), "rules are not duplicated: {:?}", rep.settings);
    assert_eq!(target.rules(a, target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id).await.unwrap().len(), 3);
    let inbox = subjects(&target, a, t_inbox).await;
    assert_eq!(inbox, ["Brand new", "No id", "Twin", "Twin", "Umlaut", "Written on exmail"], "{inbox:?}");
    assert_eq!(subjects(&target, a, t_projects).await, ["Plain"], "the moved mail is not copied again");
    let umlaut_now = target.item(a, umlaut.id).await.unwrap();
    assert!(umlaut_now.flags.contains(Flags::SEEN), "read on exmail stays read");
    assert_eq!(subjects(&target, a, t_contacts).await, ["Lee, Anna", "Own, Zed"]);
    assert_eq!(subjects(&target, a, t_cal).await, ["Planning"]);
    assert_eq!(total_items(&target, a).await, before_total + 1);

    // ---- a deletion at the source removes its copy and only that
    let plain_src = s.items(sa, s_inbox).await.unwrap().into_iter().find(|i| i.subject == "Plain").unwrap();
    s.delete_item(sa, plain_src.id).await.unwrap();
    let rep = pass(&src, &target, state_dir.path()).await;
    let t = rep.totals();
    assert_eq!((t.created, t.updated, t.deleted), (0, 0, 1), "{t:?}");
    assert!(subjects(&target, a, t_projects).await.is_empty());
    assert!(subjects(&target, a, t_inbox).await.contains(&"Written on exmail".to_owned()));
    assert_eq!(subjects(&target, a, t_contacts).await, ["Lee, Anna", "Own, Zed"]);

    // ---- and a pass after that changes nothing
    let rep = pass(&src, &target, state_dir.path()).await;
    let t = rep.totals();
    assert_eq!((t.created, t.updated, t.deleted), (0, 0, 0), "{t:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn adopt_refuses_an_existing_state_unless_forced_and_keeps_the_old_one() {
    let server = start_source().await;
    let sa = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = server.store.folder_by_role(sa, FolderRole::Inbox).await.unwrap().id;
    server.store.append_message(sa, inbox, &mime("One", Some("one@remote.test")), Flags(0), &[], None).await.unwrap();
    let src = source_for(&server);
    let target_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let target = Store::open(target_dir.path()).await.unwrap();
    pass(&src, &target, state_dir.path()).await;
    let mdir = mailbox_dir(state_dir.path(), ADDR);
    let a = target.account_by_address(TARGET).await.unwrap().unwrap().id;
    let t_inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;

    // refused, also as a dry run, and nothing changes
    for dry in [false, true] {
        let rep = adopt(&src, &target, state_dir.path(), dry, false).await;
        assert!(!rep.ok() && rep.errors[0].contains("--force"), "{:?}", rep.errors);
    }
    // --force: a dry run keeps the files; the real run moves them aside and writes a fresh state
    let rep = adopt(&src, &target, state_dir.path(), true, true).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert!(mdir.join("state.db").exists() && std::fs::read_dir(&mdir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".bak-")));
    let rep = adopt(&src, &target, state_dir.path(), false, true).await;
    assert!(rep.ok() && rep.state_written, "{:?}", rep.errors);
    let names: Vec<String> = std::fs::read_dir(&mdir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(names.iter().any(|n| n.starts_with("state.db.bak-")), "{names:?}");
    assert!(!names.iter().any(|n| n.ends_with(".adopt")), "{names:?}");
    // the rebuilt state is complete: nothing is copied
    let rep = pass(&src, &target, state_dir.path()).await;
    assert_eq!((rep.totals().created, rep.totals().updated, rep.totals().deleted), (0, 0, 0));
    assert_eq!(subjects(&target, a, t_inbox).await, ["One"]);

    // A mail the user deleted on exmail (it is in Recoverable Items) is recognised there and not copied again.
    let one = target.items(a, t_inbox).await.unwrap()[0].id;
    target.delete_item(a, one).await.unwrap();
    std::fs::remove_dir_all(&mdir).unwrap();
    let rep = adopt(&src, &target, state_dir.path(), false, false).await;
    assert!(rep.ok() && rep.totals().to_copy == 0 && rep.totals().moved == 1, "{:?} {:?}", rep.errors, rep.totals());
    let rep = pass(&src, &target, state_dir.path()).await;
    assert_eq!(rep.totals().created, 0);
    assert!(subjects(&target, a, t_inbox).await.is_empty());
}
