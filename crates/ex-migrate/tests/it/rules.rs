//! Inbox rules over EWS: imported into the target's rule table, kept in step on later passes, never duplicated, and
//! executed at delivery. The source is exmail's own EWS (it renders its rule table the way Exchange's GetInboxRules does).

use axum::{Router, extract::State};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_rules::{
    props::{PropTag, PropValue, pt},
    restrict::Restriction,
    rule::{self, ActionData, RuleAction, op, state},
};
use ex_store::{Flags, FolderRole, RuleRow, Store};
use std::{sync::Arc, time::Duration};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";

struct Server {
    store: Store,
    url: String,
    _dir: tempfile::TempDir,
}

/// An EWS endpoint over `store` (basic authentication).
async fn serve_ews(store: &Store, dir: &std::path::Path, domain: &str) -> String {
    let config = Config::from_toml(&format!("hostname = \"mail.{domain}\"\ndomains = [\"{domain}\"]\ndata_dir = {dir:?}\n")).unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new().fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await }).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn client(url: String, user: &str, password: &str) -> Source {
    let t = Transport::new(TransportConfig {
        url,
        auth: AuthMode::Basic,
        creds: Credentials { user: user.into(), password: password.into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    Source::new(EwsClient::new(Arc::new(t), Some(user.into()), Throttle::default()))
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let url = serve_ews(&store, dir.path(), "example.test").await;
    Server { store, url, _dir: dir }
}

fn spec() -> MailboxSpec {
    MailboxSpec { source: ADDR.into(), target: "alice@new.test".into(), password: Some("newpw".into()), ..Default::default() }
}

async fn migrate(src: &Source, target: &Store, state_dir: &std::path::Path, skip_settings: bool) -> Report {
    let m = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.to_path_buf(), quiet: true, skip_settings, ..Default::default() });
    let rep = m.migrate_mailbox(src, &spec()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    rep
}

async fn folder(store: &Store, aid: i64, name: &str) -> i64 {
    let root = store.folder_by_role(aid, FolderRole::MsgFolderRoot).await.unwrap();
    store.folders(aid).await.unwrap().iter().find(|f| f.parent_id == Some(root.id) && f.display_name == name).unwrap_or_else(|| panic!("no folder {name}")).id
}

fn subject_has(s: &str) -> Vec<u8> {
    Restriction::Content { fuzzy: 0x0001_0001, tag: PropTag::new(0x0037, pt::UNICODE), value: PropValue::Unicode(s.into()) }.to_bytes()
}

fn src_rule(name: &str, sequence: i32, st: i32, cond: Option<Vec<u8>>, actions: &[RuleAction]) -> RuleRow {
    RuleRow { sequence, state: st, name: name.into(), provider: "ExchangeMailboxRules14".into(), condition: cond, actions: Some(rule::encode_actions(actions)), ..Default::default() }
}

fn none(kind: u8) -> RuleAction {
    RuleAction { kind, flavor: 0, flags: 0, data: ActionData::None }
}

async fn send(state: &AppState, subject: &str) {
    let bob = state.store.account_by_address("bob@new.test").await.unwrap().unwrap();
    let raw = format!("From: bob@new.test\r\nTo: alice@new.test\r\nSubject: {subject}\r\nMessage-ID: <{}@new.test>\r\n\r\nhello\r\n", subject.replace(' ', "-"));
    ex_smtp::submit(state, &bob, raw.as_bytes(), &["alice@new.test".to_owned()]).await.unwrap();
}

async fn subjects(store: &Store, a: i64, folder: i64) -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = store.items(a, folder).await.unwrap().into_iter().map(|i| (i.subject, i.flags.contains(Flags::SEEN))).collect();
    v.sort();
    v
}

fn names(rows: &[RuleRow]) -> Vec<&str> {
    rows.iter().map(|r| r.name.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_are_imported_kept_in_step_never_duplicated_and_run_at_delivery() {
    let server = start_source().await;
    let sa = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let s_inbox = server.store.folder_by_role(sa, FolderRole::Inbox).await.unwrap().id;
    let s_root = server.store.folder_by_role(sa, FolderRole::MsgFolderRoot).await.unwrap().id;
    let s_projects = server.store.create_folder(sa, s_root, "Projects", "IPF.Note").await.unwrap().id;
    let s_archive = server.store.create_folder(sa, s_root, "Archive2026", "IPF.Note").await.unwrap().id;
    let on = state::ENABLED;
    server
        .store
        .apply_rules(
            sa,
            s_inbox,
            false,
            &[
                src_rule("Invoices", 10, on | state::EXIT_AFTER_EXECUTION, Some(subject_has("invoice")), &[RuleAction::to_folder(op::MOVE, s_archive), none(op::MARK_AS_READ)]),
                src_rule("Old copy", 20, 0, None, &[RuleAction::to_folder(op::COPY, s_projects)]),
                src_rule("Drop spam", 30, on | state::EXIT_AFTER_EXECUTION, Some(subject_has("spam")), &[none(op::DELETE)]),
                // A condition EWS cannot express: the source reports the rule as IsNotSupported.
                src_rule("Odd one", 40, on, Some(Restriction::Exist(PropTag::new(0x0037, pt::UNICODE)).to_bytes()), &[RuleAction::to_folder(op::MOVE, s_archive)]),
            ],
            &[],
        )
        .await
        .unwrap();
    let src = client(server.url.clone(), ADDR, PW);
    let target_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let target = Store::open(target_dir.path()).await.unwrap();

    // ---- dry run: reports, writes nothing
    {
        let m = Migrator::new(None, Options { dry_run: true, state_dir: state_dir.path().join("dry"), quiet: true, ..Default::default() });
        let rep = m.migrate_mailbox(&src, &spec()).await;
        assert!(rep.settings.iter().any(|s| s.contains("4 inbox rule(s): 3 would be imported, 1 reported")), "{:?} {:?}", rep.settings, rep.warnings);
    }

    // ---- first pass
    let rep = migrate(&src, &target, state_dir.path(), false).await;
    assert!(rep.settings.iter().any(|s| s.contains("3 inbox rule(s) imported (3 added, 0 updated, 0 removed), 1 not importable")), "{:?}", rep.settings);
    assert!(rep.warnings.iter().any(|w| w.contains("'Odd one' not imported") && w.contains("IsNotSupported")), "{:?}", rep.warnings);
    let a = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let t_archive = folder(&target, a, "Archive2026").await;
    let t_projects = folder(&target, a, "Projects").await;
    let rows = target.rules(a, inbox).await.unwrap();
    assert_eq!(names(&rows), ["Invoices", "Old copy", "Drop spam"]);
    assert_eq!(rows.iter().map(|r| r.sequence).collect::<Vec<_>>(), [10, 11, 12]);
    assert_eq!(rows.iter().map(|r| r.state).collect::<Vec<_>>(), [on | state::EXIT_AFTER_EXECUTION, 0, on | state::EXIT_AFTER_EXECUTION], "disabled stays disabled");
    // The MAPI rule table shape: provider, restriction, actions naming the TARGET folder rows.
    assert_eq!(rows[0].provider, "ExchangeMailboxRules14");
    let acts = rule::parse_actions(rows[0].actions.as_deref().unwrap()).unwrap();
    // The migration reads the source through EWS, which serialises rule actions in RuleActionsType schema order
    // (MarkAsRead precedes MoveToFolder), not the MAPI order the source stored.
    assert_eq!(acts[0].kind, op::MARK_AS_READ);
    assert_eq!((acts[1].kind, acts[1].folder_row()), (op::MOVE, Some(t_archive)));
    let acts = rule::parse_actions(rows[1].actions.as_deref().unwrap()).unwrap();
    assert_eq!((acts[0].kind, acts[0].folder_row()), (op::COPY, Some(t_projects)));
    let cond = Restriction::read(&mut ex_rules::wire::Reader::new(rows[0].condition.as_deref().unwrap())).unwrap();
    assert!(matches!(cond, Restriction::Content { value: PropValue::Unicode(ref s), .. } if s == "invoice"), "{cond:?}");
    // The export is kept, including the rule that was not imported.
    let json = std::fs::read_to_string(ex_migrate::migrate::mailbox_dir(state_dir.path(), ADDR).join("inbox-rules.json")).unwrap();
    assert!(json.contains("Odd one") && json.contains("Invoices"));
    // Outlook on the web reads the rules through EWS: every imported rule shows, none as IsNotSupported.
    crate::grant_impersonation(&target, "alice@new.test").await;
    let ews = client(serve_ews(&target, target_dir.path(), "new.test").await, "alice@new.test", "newpw");
    let shown = ews.inbox_rules("alice@new.test").await.unwrap();
    let shown = ex_migrate::rules::source_rules(&shown);
    assert_eq!(shown.iter().map(|r| (r.name.as_str(), r.enabled, r.not_supported)).collect::<Vec<_>>(), [("Invoices", true, false), ("Old copy", false, false), ("Drop spam", true, false)]);

    // Delivery applies them.
    let config = Config::from_toml(&format!("hostname = \"mail.new.test\"\ndomains = [\"new.test\"]\ndata_dir = {:?}\n", target_dir.path())).unwrap();
    let st = AppState { config: Arc::new(config), store: target.clone(), tls: None };
    target.create_account("bob@new.test", "Bob", None).await.unwrap();
    send(&st, "Your invoice 7").await;
    send(&st, "buy spam now").await;
    send(&st, "hello there").await;
    assert_eq!(subjects(&target, a, t_archive).await, [("Your invoice 7".to_owned(), true)]);
    assert_eq!(subjects(&target, a, inbox).await, [("hello there".to_owned(), false)]);

    // ---- later pass: the user added a rule on exmail; the source edited one, dropped one and added one.
    let mine = src_rule("Mine", 99, on, None, &[none(op::MARK_AS_READ)]);
    target.apply_rules(a, inbox, false, &[RuleRow { provider: "RuleOrganizer".into(), ..mine }], &[]).await.unwrap();
    let s_rows = server.store.rules(sa, s_inbox).await.unwrap();
    let mut invoices = s_rows.iter().find(|r| r.name == "Invoices").unwrap().clone();
    invoices.condition = Some(subject_has("receipt"));
    let old = s_rows.iter().find(|r| r.name == "Old copy").unwrap().id;
    let boss = ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("boss@remote.test".into()))]]);
    let forward = src_rule("Forward boss", 35, on, Some(subject_has("urgent")), &[RuleAction { kind: op::FORWARD, flavor: 0, flags: 0, data: boss }]);
    server.store.apply_rules(sa, s_inbox, false, &[invoices, forward], &[old]).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path(), false).await;
    assert!(rep.settings.iter().any(|s| s.contains("(1 added, 1 updated, 1 removed)")), "{:?}", rep.settings);
    let rows2 = target.rules(a, inbox).await.unwrap();
    assert_eq!(names(&rows2), ["Invoices", "Drop spam", "Forward boss", "Mine"]);
    assert_eq!(rows2[0].id, rows[0].id, "updated in place, not duplicated");
    assert_eq!(rows2[1].id, rows[2].id);
    send(&st, "Your receipt 8").await;
    send(&st, "another invoice").await;
    assert_eq!(subjects(&target, a, t_archive).await, [("Your invoice 7".to_owned(), true), ("Your receipt 8".to_owned(), true)]);
    assert_eq!(subjects(&target, a, inbox).await.len(), 2, "the old condition no longer matches (the user's own rule marks them read)");

    // ---- nothing changed: nothing is rewritten.
    let before = target.rules(a, inbox).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path(), false).await;
    assert!(rep.settings.iter().any(|s| s.contains("(0 added, 0 updated, 0 removed)")), "{:?}", rep.settings);
    assert_eq!(target.rules(a, inbox).await.unwrap(), before);

    // ---- --skip-settings leaves the rules alone, even when the source changed.
    let spam = server.store.rules(sa, s_inbox).await.unwrap().iter().find(|r| r.name == "Drop spam").unwrap().id;
    server.store.apply_rules(sa, s_inbox, false, &[], &[spam]).await.unwrap();
    migrate(&src, &target, state_dir.path(), true).await;
    assert_eq!(target.rules(a, inbox).await.unwrap(), before);

    // ---- the source dropped a rule: it goes; the user's own rule stays.
    let rep = migrate(&src, &target, state_dir.path(), false).await;
    assert!(rep.settings.iter().any(|s| s.contains("(0 added, 0 updated, 1 removed)")), "{:?}", rep.settings);
    assert_eq!(names(&target.rules(a, inbox).await.unwrap()), ["Invoices", "Forward boss", "Mine"]);
}
