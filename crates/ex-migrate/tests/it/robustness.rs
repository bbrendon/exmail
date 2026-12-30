//! What a real, old Exchange does that exmail's own EWS never will: characters XML 1.0 forbids, responses that cannot
//! be parsed, legacy-DN recipients in rules, throttling answers. The source is exmail's EWS behind a layer that
//! rewrites requests and responses the way those servers answer.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use chrono::{TimeZone, Utc};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_pim::CalendarItem;
use ex_store::{Flags, FolderRole, NewItem, Store};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";

#[derive(Default)]
struct Fake {
    /// Full-shape `GetItem` answers that hold this subject carry forbidden characters.
    inject_for: Option<String>,
    /// Full-shape `GetItem` answers that hold this subject are not XML.
    garble_full_for: Option<String>,
    /// Every `GetItem` answer that holds this subject is not XML (the metadata read as well).
    garble_all_for: Option<String>,
    /// `GetInboxRules` answers with these rules.
    rules: Option<String>,
    /// Lower-case legacy DN -> SMTP address; unknown DNs do not resolve.
    directory: HashMap<String, String>,
    /// `ResolveNames` of the mailbox itself lists this `x500:` proxy address.
    own_x500: Option<String>,
    /// Legacy DNs `ResolveNames` was asked for.
    resolve_calls: Vec<String>,
    /// The next request is answered with `ErrorServerBusy` and this `BackOffMilliseconds`.
    busy_once_ms: Option<u64>,
}

type Shared = Arc<Mutex<Fake>>;

const NS_M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
const NS_T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";

fn soap(body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>{body}</s:Body></s:Envelope>")
}

fn xml_response(status: u16, body: String) -> Response {
    Response::builder().status(status).header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap()
}

async fn rewrite(State(fake): State<Shared>, req: Request, next: Next) -> Response {
    let (mut parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    parts.headers.remove("accept-encoding");
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let is = |op: &str| text.contains(&format!("<m:{op}"));
    {
        let mut f = fake.lock().unwrap();
        if let Some(ms) = f.busy_once_ms.take() {
            return xml_response(
                500,
                soap(&format!(
                    "<s:Fault><faultcode xmlns:a=\"{NS_T}\">a:ErrorServerBusy</faultcode><faultstring>busy</faultstring><detail><e:ResponseCode xmlns:e=\"{NS_M}\">ErrorServerBusy</e:ResponseCode>\
                     <t:MessageXml xmlns:t=\"{NS_T}\"><t:Value Name=\"BackOffMilliseconds\">{ms}</t:Value></t:MessageXml></detail></s:Fault>"
                )),
            );
        }
        if is("GetInboxRules")
            && let Some(rules) = &f.rules
        {
            return xml_response(
                200,
                soap(&format!(
                    "<m:GetInboxRulesResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\" ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
                     <m:OutlookRuleBlobExists>false</m:OutlookRuleBlobExists><m:InboxRules>{rules}</m:InboxRules></m:GetInboxRulesResponse>"
                )),
            );
        }
        if is("ResolveNames")
            && let Some(entry) = text.split("<m:UnresolvedEntry>").nth(1).and_then(|r| r.split("</m:UnresolvedEntry>").next())        {
            if let Some(x) = f.own_x500.clone()
                && entry == ADDR
            {
                let msg = format!(
                    "<m:ResolveNamesResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:ResolutionSet TotalItemsInView=\"1\" IncludesLastItemInRange=\"true\">\
                     <t:Resolution><t:Mailbox><t:Name>Alice Example</t:Name><t:EmailAddress>{ADDR}</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType><t:MailboxType>Mailbox</t:MailboxType></t:Mailbox>\
                     <t:Contact><t:DisplayName>Alice Example</t:DisplayName><t:EmailAddresses><t:Entry Key=\"EmailAddress1\">SMTP:{ADDR}</t:Entry><t:Entry Key=\"EmailAddress2\">x500:{x}</t:Entry></t:EmailAddresses></t:Contact></t:Resolution></m:ResolutionSet></m:ResolveNamesResponseMessage>"
                );
                return xml_response(200, soap(&format!("<m:ResolveNamesResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msg}</m:ResponseMessages></m:ResolveNamesResponse>")));
            }
            let dn = entry.replace("&amp;", "&").to_ascii_lowercase();
            if dn.starts_with("/o=") {
                f.resolve_calls.push(dn.clone());
            }
            let msg = match f.directory.get(&dn) {
                Some(smtp) => {
                    // A name lookup answers with the display name that was asked for; a DN lookup with a person.
                    let name = if dn.starts_with("/o=") { "Someone" } else { entry };
                    format!(
                    "<m:ResolveNamesResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:ResolutionSet TotalItemsInView=\"1\" IncludesLastItemInRange=\"true\">\
                     <t:Resolution><t:Mailbox><t:Name>{name}</t:Name><t:EmailAddress>{smtp}</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType><t:MailboxType>Mailbox</t:MailboxType></t:Mailbox></t:Resolution></m:ResolutionSet></m:ResolveNamesResponseMessage>"
                    )
                }
                None => "<m:ResolveNamesResponseMessage ResponseClass=\"Error\"><m:MessageText>none</m:MessageText><m:ResponseCode>ErrorNameResolutionNoResults</m:ResponseCode></m:ResolveNamesResponseMessage>".to_owned(),
            };
            return xml_response(200, soap(&format!("<m:ResolveNamesResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msg}</m:ResponseMessages></m:ResolveNamesResponse>")));
        }
    }
    let resp = next.run(Request::from_parts(parts, Body::from(bytes))).await;
    if !is("GetItem") {
        return resp;
    }
    let (mut rp, rb) = resp.into_parts();
    let mut out = String::from_utf8_lossy(&axum::body::to_bytes(rb, 256 << 20).await.unwrap()).into_owned();
    let full = text.contains("item:Body");
    {
        let f = fake.lock().unwrap();
        if let Some(s) = &f.inject_for
            && full
            && out.contains(&format!(">{s}<"))
        {
            // Two references in the text and one in an attribute (what made the real server's answers unparseable).
            let before = out.clone();
            out = out.replacen(&format!("<t:Subject>{s}</t:Subject>"), &format!("<t:Subject Note=\"x&#x0;y\">{}&#x0;{}&#x1F;</t:Subject>", &s[..4], &s[4..]), 1);
            assert_ne!(before, out, "the subject was not found in the response");
        }
        let hit = |what: &Option<String>| what.as_ref().is_some_and(|s| out.contains(&format!(">{s}<")));
        if (full && hit(&f.garble_full_for)) || hit(&f.garble_all_for) {
            out = out.replacen("</s:Body>", "<", 1).replace("<t:Subject>", "<t:Subject");
        }
    }
    rp.headers.remove("content-length");
    Response::from_parts(rp, Body::from(out))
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
    rep
}

async fn seed_calendar(store: &Store, names: &[&str]) {
    let a = store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let cal = store.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    for (i, n) in names.iter().enumerate() {
        let c = CalendarItem {
            uid: format!("UID-{n}"),
            subject: (*n).into(),
            start: Some(Utc.with_ymd_and_hms(2026, 12, 10 + i as u32, 9, 0, 0).unwrap()),
            end: Some(Utc.with_ymd_and_hms(2026, 12, 10 + i as u32, 10, 0, 0).unwrap()),
            ..Default::default()
        };
        store.create_item(a, cal, NewItem { item_class: "IPM.Appointment".into(), subject: (*n).into(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    }
}

async fn calendar_subjects(target: &Store) -> Vec<String> {
    let a = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let cal = target.folder_by_role(a, FolderRole::Calendar).await.unwrap().id;
    let mut v: Vec<String> = target.items(a, cal).await.unwrap().into_iter().map(|i| i.subject).collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread")]
async fn forbidden_characters_in_a_response_cost_the_characters_not_the_item() {
    let server = start_source().await;
    seed_calendar(&server.store, &["Alpha", "Planning", "Zulu"]).await;
    server.fake.lock().unwrap().inject_for = Some("Planning".into());
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    // All three items arrive in one GetItem batch; only the bad item is touched, and it lost only the characters.
    assert_eq!(calendar_subjects(&target).await, vec!["Alpha", "Planning", "Zulu"]);
    let w: Vec<&String> = rep.warnings.iter().filter(|w| w.contains("invalid character")).collect();
    assert_eq!(w.len(), 1, "{:?}", rep.warnings);
    assert!(w[0].contains("\"Planning\"") && w[0].contains("3 invalid character(s) removed") && w[0].contains("Calendar"), "{}", w[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_that_cannot_be_parsed_loses_only_its_item_names_it_and_the_next_run_copies_it() {
    let server = start_source().await;
    seed_calendar(&server.store, &["Alpha", "Planning", "Zulu"]).await;
    server.fake.lock().unwrap().garble_full_for = Some("Planning".into());
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(!rep.ok());
    assert_eq!(calendar_subjects(&target).await, vec!["Alpha", "Zulu"], "the batch was retried item by item");
    assert_eq!(rep.errors.len(), 1, "{:?}", rep.errors);
    // The line says which item it is: subject, start, folder.
    assert!(rep.errors[0].contains("\"Planning\", starts 2026-12-11 09:00") && rep.errors[0].starts_with("Calendar: item "), "{}", rep.errors[0]);
    assert_eq!(rep.failed_items, 1);

    // The failed item is not recorded as done, and a run that fails to read it again keeps it recorded and says so.
    server.fake.lock().unwrap().garble_all_for = Some("Planning".into());
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(!rep.ok());
    assert!(rep.errors.iter().any(|e| e.contains("Planning") || e.contains("could not be read")), "{:?}", rep.errors);
    assert_eq!(rep.failed_items, 1);
    assert_eq!(calendar_subjects(&target).await, vec!["Alpha", "Zulu"]);

    // The source is healthy again: the next run copies the item, nothing is duplicated, nothing stays failed.
    {
        let mut f = server.fake.lock().unwrap();
        f.garble_all_for = None;
        f.garble_full_for = None;
    }
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    assert_eq!(rep.failed_items, 0);
    assert_eq!(calendar_subjects(&target).await, vec!["Alpha", "Planning", "Zulu"]);
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok() && rep.totals().created == 0, "{:?}", rep.totals());
    assert_eq!(calendar_subjects(&target).await.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_whose_description_cannot_be_read_either_says_so() {
    let server = start_source().await;
    seed_calendar(&server.store, &["Planning"]).await;
    server.fake.lock().unwrap().garble_all_for = Some("Planning".into());
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert_eq!(rep.errors.len(), 1, "{:?}", rep.errors);
    assert!(rep.errors[0].contains("subject and date could not be read either"), "{}", rep.errors[0]);
    assert_eq!(rep.failed_items, 1);
}

const DN_BOB: &str = "/o=FirstOrganization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=bob";
const DN_GROUP: &str = "/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=Accounting";
const DN_GONE: &str = "/o=FirstOrganization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=gone";

fn rule(id: &str, name: &str, prio: u32, dn: &str) -> String {
    format!(
        "<t:Rule><t:RuleId>{id}</t:RuleId><t:DisplayName>{name}</t:DisplayName><t:Priority>{prio}</t:Priority><t:IsEnabled>true</t:IsEnabled>\
         <t:Conditions><t:SentToAddresses><t:Address><t:Name>X</t:Name><t:EmailAddress>{dn}</t:EmailAddress><t:RoutingType>EX</t:RoutingType></t:Address></t:SentToAddresses></t:Conditions>\
         <t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions></t:Rule>"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_naming_legacy_dns_are_imported_with_the_resolved_smtp_address() {
    let server = start_source().await;
    {
        let mut f = server.fake.lock().unwrap();
        f.rules = Some(format!("{}{}{}", rule("R1", "Dispatch", 1, DN_BOB), rule("R2", "Dispatch 2", 2, DN_BOB), rule("R3", "Gone", 3, DN_GONE)));
        f.directory.insert(DN_BOB.to_ascii_lowercase(), "bob@example.test".into());
    }
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let a = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let rows = target.rules(a, inbox).await.unwrap();
    let mut names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    names.sort();
    assert_eq!(names, vec!["Dispatch", "Dispatch 2"], "{:?}", rep.warnings);
    for r in &rows {
        let c = r.condition.as_deref().unwrap();
        assert!(c.windows(b"SMTP:BOB@EXAMPLE.TEST".len()).any(|w| w == b"SMTP:BOB@EXAMPLE.TEST"), "the rule matches on the SMTP address");
    }
    // The address that does not resolve (a deleted recipient) keeps a warning that says so.
    let w: Vec<&String> = rep.warnings.iter().filter(|w| w.contains("inbox rule 'Gone'")).collect();
    assert_eq!(w.len(), 1, "{:?}", rep.warnings);
    assert!(w[0].contains("EX address") && w[0].contains("did not resolve"), "{}", w[0]);
    // Each DN was looked up once for the run, although two rules name the same one.
    let calls = server.fake.lock().unwrap().resolve_calls.clone();
    assert_eq!(calls.len(), 2, "{calls:?}");
}

// A group whose legacyExchangeDN the address book no longer knows by that DN is found by the name in the DN.
#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_dn_the_address_book_does_not_know_is_resolved_by_its_name() {
    let server = start_source().await;
    {
        let mut f = server.fake.lock().unwrap();
        f.rules = Some(format!("{}{}", rule("R1", "Accounting", 1, DN_GROUP), rule("R2", "Gone", 2, DN_GONE)));
        f.directory.insert("accounting".into(), "accounting@example.test".into());
    }
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let a = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let rows = target.rules(a, inbox).await.unwrap();
    assert_eq!(rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), vec!["Accounting"], "{:?}", rep.warnings);
    let c = rows[0].condition.as_deref().unwrap();
    assert!(c.windows(b"SMTP:ACCOUNTING@EXAMPLE.TEST".len()).any(|w| w == b"SMTP:ACCOUNTING@EXAMPLE.TEST"));
    assert!(rep.warnings.iter().any(|w| w.contains("inbox rule 'Gone'") && w.contains("did not resolve")), "{:?}", rep.warnings);
}

// Exchange keeps the old LegacyExchangeDN of a moved mailbox as an x500 proxy address: the `x500:` entries of its address book
// entry are kept on the target account (a local one: the `x500_addresses` attribute).
#[tokio::test(flavor = "multi_thread")]
async fn the_source_legacy_dn_of_the_mailbox_is_kept_as_an_x500_address() {
    let server = start_source().await;
    let own_dn = "/o=Old/ou=First Administrative Group/cn=Recipients/cn=alice".to_owned();
    server.fake.lock().unwrap().own_x500 = Some(own_dn.clone());
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.ok(), "{:?}", rep.errors);
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let attr = target.attrs(t).await.unwrap().into_iter().find(|x| x.name == "x500_addresses").unwrap_or_else(|| panic!("no x500 attribute: {:?}", server.fake.lock().unwrap().resolve_calls));
    assert!(attr.value.split('\n').any(|d| d.eq_ignore_ascii_case(&own_dn)), "{}", attr.value);
    assert_eq!(attr.source, ex_store::Source::Local);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_wait_follows_the_servers_backoff_hint() {
    let server = start_source().await;
    server.fake.lock().unwrap().busy_once_ms = Some(1300);
    let src = source_for(&server);
    let t = Instant::now();
    src.sync_hierarchy("").await.unwrap();
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(1300) && took < Duration::from_secs(8), "{took:?}");
    assert_eq!(src.client.requests.load(std::sync::atomic::Ordering::Relaxed), 2);
}

// ---------------------------------------------------------------------------- the command line

struct Cli {
    root: tempfile::TempDir,
}

impl Cli {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("pw"), format!("{PW}\n")).unwrap();
        Self { root }
    }
    async fn run(&self, server: &Server, extra: &[&str]) -> (Option<i32>, String, String) {
        let o = tokio::process::Command::new(env!("CARGO_BIN_EXE_exmail-migrate"))
            .args(["--ews-url", &server.url, "--admin-user", ADDR, "--auth", "basic", "--admin-password-file"])
            .arg(self.root.path().join("pw"))
            .arg("--data-dir")
            .arg(self.root.path().join("data"))
            .arg("--state-dir")
            .arg(self.root.path().join("state"))
            .args(["--mailbox", &format!("{ADDR}=alice@new.test"), "--progress", "none"])
            .arg("migrate")
            .args(extra)
            .env_remove("EXMAIL_CONFIG")
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_are_listed_once_deleted_items_is_copied_and_left_out_folders_are_named() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let deleted = server.store.folder_by_role(a, FolderRole::DeletedItems).await.unwrap().id;
    let inbox = server.store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let root = server.store.folder_by_role(a, FolderRole::MsgFolderRoot).await.unwrap().id;
    let mail = |n: &str| format!("From: b@remote.test\r\nTo: alice@example.test\r\nSubject: {n}\r\nMessage-ID: <{n}@remote.test>\r\n\r\nbody\r\n");
    server.store.append_message(a, deleted, mail("gone").as_bytes(), Flags(0), &[], None).await.unwrap();
    server.store.append_message(a, inbox, mail("kept").as_bytes(), Flags(0), &[], None).await.unwrap();
    let sub = server.store.create_folder(a, deleted, "Hiri Suggested Contacts", "IPF.Contact").await.unwrap();
    let ct = ex_pim::Contact { given_name: "Anna".into(), surname: "Lee".into(), ..Default::default() };
    server.store.create_item(a, sub.id, NewItem { item_class: "IPM.Contact".into(), subject: "Lee, Anna".into(), props: ct.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let old = server.store.create_folder(a, root, "Old stuff", "IPF.Note").await.unwrap();
    server.store.append_message(a, old.id, mail("old").as_bytes(), Flags(0), &[], None).await.unwrap();

    let cli = Cli::new();
    let (code, out, err) = cli.run(&server, &["--exclude-folder", "Old stuff"]).await;
    assert_eq!(code, Some(0), "{out}\n{err}");
    // Deleted Items is copied together with its subfolder, each folder line appears once.
    let lines: Vec<&str> = err.lines().filter(|l| l.starts_with("  ") && l.contains(": +")).collect();
    for p in ["Deleted Items", "Deleted Items/Hiri Suggested Contacts", "Inbox"] {
        assert_eq!(lines.iter().filter(|l| l.starts_with(&format!("  {p}: +"))).count(), 1, "{p}:\n{err}");
    }
    assert!(lines.iter().any(|l| l.starts_with("  Deleted Items: +1 ")), "{err}");
    // What was left out on purpose is named once, with the reason, on stderr and in the report.
    assert!(err.lines().filter(|l| l.contains("folders not copied on purpose:")).count() == 1, "{err}");
    assert!(err.contains("Old stuff (excluded by --exclude-folder)"), "{err}");
    assert!(out.contains("   folders not copied on purpose: ") && out.contains("Old stuff (excluded by --exclude-folder)"), "{out}");
    assert!(!out.contains("\nitems:"), "no failed item, no extra summary line:\n{out}");

    // A resumed run prints no line for the folders with nothing new and still names the folders left out.
    let (code, out, err) = cli.run(&server, &["--exclude-folder", "Old stuff"]).await;
    assert_eq!(code, Some(0), "{out}\n{err}");
    assert!(!err.lines().any(|l| l.starts_with("  ") && l.contains(": +0 ~0 -0")), "{err}");
    assert!(err.contains("folder(s) had nothing new"), "{err}");
    assert!(err.contains("Old stuff (excluded by --exclude-folder)"), "{err}");

    // Dropping the exclusion copies the folder on the next run.
    let (code, out, err) = cli.run(&server, &[]).await;
    assert_eq!(code, Some(0), "{out}\n{err}");
    assert!(err.lines().any(|l| l.starts_with("  Old stuff: +1 ")), "{err}");
    assert!(!out.contains("folders not copied on purpose: Old stuff"), "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_summary_counts_failed_items_and_a_second_run_retries_them() {
    let server = start_source().await;
    seed_calendar(&server.store, &["Alpha", "Planning"]).await;
    server.fake.lock().unwrap().garble_full_for = Some("Planning".into());
    let cli = Cli::new();
    let (code, out, _err) = cli.run(&server, &[]).await;
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("1 mailbox(es): 0 ok, 1 with errors"), "{out}");
    assert!(out.contains("items: 1 copied in this run, 1 failed. Run the same command again to retry the 1 failed item(s)"), "{out}");
    assert!(out.contains("\"Planning\", starts 2026-12-11 09:00"), "{out}");

    server.fake.lock().unwrap().garble_full_for = None;
    let (code, out, _err) = cli.run(&server, &[]).await;
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("1 mailbox(es): 1 ok, 0 with errors"), "{out}");
}
