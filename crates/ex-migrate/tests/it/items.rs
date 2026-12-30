//! Item classes and private distribution lists: the class of a message survives the copy (reports, meeting messages,
//! posts), older copies are repaired, and distribution lists are written as `IPM.DistList` items with their members.
//! The source is exmail's EWS behind a layer that answers what it does not render itself (`DistributionList` items).

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_store::{Flags, FolderRole, MessageUpdate, NewItem, Store};
use serde_json::json;
use std::{sync::Arc, time::Duration};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";

/// `DistributionList` members the layer puts into the answer of `GetItem` for an `IPM.DistList` item.
type Members = Arc<std::sync::Mutex<String>>;

/// The answer to a `GetItem` of an `IPM.DistList` item, as Exchange gives it (`t:DistributionList`).
async fn dl_layer(State(members): State<Members>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let is_get = String::from_utf8_lossy(&bytes).contains("<m:GetItem");
    let resp = next.run(Request::from_parts(parts, Body::from(bytes))).await;
    if !is_get {
        return resp;
    }
    let (mut rp, rb) = resp.into_parts();
    let out = String::from_utf8_lossy(&axum::body::to_bytes(rb, 256 << 20).await.unwrap()).into_owned();
    let out = if out.contains("IPM.DistList") {
        let m = members.lock().unwrap().clone();
        // The item of the answer becomes a DistributionList with the members; its id and subject stay.
        let id = out.split("<t:ItemId ").nth(1).and_then(|r| r.split("/>").next()).unwrap_or_default().to_owned();
        let subject = out.split("<t:Subject>").nth(1).and_then(|r| r.split("</t:Subject>").next()).unwrap_or_default().to_owned();
        // The target's own EWS (the source of this test) answers a generic item or, since it serves contact lists, a
        // DistributionList: either is replaced.
        let (start, close) = match out.find("<t:DistributionList>") {
            Some(i) => (i, "</t:DistributionList>"),
            None => (out.find("<t:Item>").or_else(|| out.find("<t:Item ")).expect("an item element"), "</t:Item>"),
        };
        let end = out.find(close).expect("end of item") + close.len();
        format!(
            "{}<t:DistributionList><t:ItemId {id}/><t:ItemClass>IPM.DistList</t:ItemClass><t:Subject>{subject}</t:Subject><t:Categories><t:String>Team</t:String></t:Categories>\
             <t:Body BodyType=\"Text\">our list</t:Body><t:DisplayName>{subject}</t:DisplayName><t:FileAs>{subject}</t:FileAs><t:Members>{m}</t:Members></t:DistributionList>{}",
            &out[..start],
            &out[end..]
        )
    } else {
        out
    };
    rp.headers.remove("content-length");
    Response::from_parts(rp, Body::from(out))
}

struct Server {
    store: Store,
    members: Members,
    url: String,
    _dir: tempfile::TempDir,
}

async fn start_source() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let members: Members = Default::default();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new()
        .fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await })
        .layer(axum::middleware::from_fn_with_state(members.clone(), dl_layer))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { store, members, url, _dir: dir }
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

async fn state_exec(state_dir: &std::path::Path, sql: &'static str) {
    use sqlx::{Connection, Executor};
    let db = ex_migrate::migrate::mailbox_dir(state_dir, ADDR).join("state.db");
    let mut c = sqlx::SqliteConnection::connect(&format!("sqlite://{}", db.display())).await.unwrap();
    c.execute(sql).await.unwrap();
}

fn mime(subject: &str) -> Vec<u8> {
    format!("From: Bob <bob@remote.test>\r\nTo: Alice <alice@example.test>\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\r\nbody\r\n", subject.replace(' ', "-")).into_bytes()
}

async fn classes(store: &Store, a: i64, folder: i64) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = store.items(a, folder).await.unwrap().into_iter().map(|i| (i.subject, i.item_class)).collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread")]
async fn the_class_of_a_message_is_kept_and_copies_of_the_older_version_are_repaired() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = server.store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    for (subject, class) in [
        ("Plain", "IPM.Note"),
        ("Undeliverable", "REPORT.IPM.Note.NDR"),
        ("Read receipt", "REPORT.IPM.Note.IPNRN"),
        ("Signed", "IPM.Note.SMIME.MultipartSigned"),
        ("A warning", "IPM.Note.StorageQuotaWarning.Warning"),
        ("Meeting", "IPM.Schedule.Meeting.Request"),
        ("Voice", "IPM.Note.Microsoft.Voicemail.UM.CA"),
    ] {
        let item = server.store.append_message(a, inbox, &mime(subject), Flags(0), &[], None).await.unwrap();
        if class != "IPM.Note" {
            server.store.update_message(a, item.id, MessageUpdate { item_class: Some(class.into()), ..Default::default() }).await.unwrap();
        }
    }
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    migrate(&src, &target, state_dir.path()).await;
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let t_inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    let want: Vec<(String, String)> = [
        ("A warning", "IPM.Note.StorageQuotaWarning.Warning"),
        ("Meeting", "IPM.Schedule.Meeting.Request"),
        ("Plain", "IPM.Note"),
        ("Read receipt", "REPORT.IPM.Note.IPNRN"),
        ("Signed", "IPM.Note.SMIME.MultipartSigned"),
        ("Undeliverable", "REPORT.IPM.Note.NDR"),
        ("Voice", "IPM.Note.Microsoft.Voicemail.UM.CA"),
    ]
    .iter()
    .map(|(s, c)| ((*s).to_owned(), (*c).to_owned()))
    .collect();
    assert_eq!(classes(&target, t, t_inbox).await, want);

    // What the older version wrote: every message a plain note, no revision recorded.
    let items = target.items(t, t_inbox).await.unwrap();
    for i in &items {
        let class = if i.subject == "Signed" { "IPM.Note.Mine".to_owned() } else { "IPM.Note".to_owned() };
        target.update_message(t, i.id, MessageUpdate { item_class: Some(class), ..Default::default() }).await.unwrap();
    }
    state_exec(state_dir.path(), "UPDATE item SET conv_rev = 0 WHERE kind = 'mail'").await;
    let rep = migrate(&src, &target, state_dir.path()).await;
    // Six messages have a class other than IPM.Note at the source; the one the user changed on the target is left alone.
    assert_eq!(rep.class_repaired, 5);
    let mut want = want;
    want.iter_mut().find(|(s, _)| s == "Signed").unwrap().1 = "IPM.Note.Mine".into();
    assert_eq!(classes(&target, t, t_inbox).await, want);
    assert_eq!(rep.totals().created, 0);

    // Recorded: the next run does not look again.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert_eq!(rep.class_repaired, 0);
    // A class changed at the source is followed.
    let item = server.store.items(a, inbox).await.unwrap().into_iter().find(|i| i.subject == "A warning").unwrap();
    server.store.update_message(a, item.id, MessageUpdate { item_class: Some("IPM.Note".into()), ..Default::default() }).await.unwrap();
    server.store.set_flags(a, item.id, Flags::SEEN, None).await.unwrap();
    migrate(&src, &target, state_dir.path()).await;
    assert!(classes(&target, t, t_inbox).await.contains(&("A warning".into(), "IPM.Note".into())));
}

fn member(name: &str, email: &str, routing: &str, mtype: &str, id: Option<&str>) -> String {
    let id = id.map(|i| format!("<t:ItemId Id=\"{i}\" ChangeKey=\"c\"/>")).unwrap_or_default();
    format!("<t:Member><t:Mailbox><t:Name>{name}</t:Name><t:EmailAddress>{email}</t:EmailAddress><t:RoutingType>{routing}</t:RoutingType><t:MailboxType>{mtype}</t:MailboxType>{id}</t:Mailbox><t:Status>Normal</t:Status></t:Member>")
}

#[tokio::test(flavor = "multi_thread")]
async fn private_distribution_lists_are_written_as_items_with_their_members() {
    let server = start_source().await;
    let a = server.store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let contacts = server.store.folder_by_role(a, FolderRole::Contacts).await.unwrap().id;
    let c = ex_pim::Contact { display_name: "Carol".into(), emails: [("EmailAddress1".to_owned(), "carol@remote.test".to_owned())].into(), ..Default::default() };
    let carol = server.store.create_item(a, contacts, NewItem { item_class: "IPM.Contact".into(), subject: "Carol".into(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    server.store.create_item(a, contacts, NewItem { item_class: "IPM.DistList".into(), subject: "Team".into(), props: json!({}), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let carol_ews = {
        // The id the source's EWS gives the contact: the member of a list names it.
        let src = source_for(&server);
        let _ = &src;
        format!("{}", carol.id)
    };
    *server.members.lock().unwrap() = [
        member("Dave", "dave@remote.test", "SMTP", "OneOff", None),
        member("Carol", "carol@remote.test", "SMTP", "Contact", Some(&carol_ews)),
        member("Erin", "erin@example.test", "SMTP", "Mailbox", None),
    ]
    .concat();
    let src = source_for(&server);
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let t_contacts = target.folder_by_role(t, FolderRole::Contacts).await.unwrap().id;
    let items = target.items(t, t_contacts).await.unwrap();
    let dl = items.iter().find(|i| i.item_class == "IPM.DistList").expect("the list is an item");
    assert_eq!(dl.subject, "Team");
    assert!(!rep.skipped.keys().any(|k| k.contains("distribution")), "{:?}", rep.skipped);
    let p = &dl.props;
    assert_eq!(p["display_name"], "Team");
    assert_eq!(p["file_as"], "Team");
    assert_eq!(p["categories"], json!(["Team"]));
    assert_eq!(p["members"].as_array().unwrap().len(), 3);
    assert_eq!(p["members"][0], json!({"name": "Dave", "email": "dave@remote.test", "routing_type": "SMTP", "mailbox_type": "OneOff"}));
    assert_eq!(p["members"][2]["mailbox_type"], "Mailbox");
    println!("{p}");

    // A second run changes nothing.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert_eq!(rep.totals().created, 0);
    assert_eq!(target.items(t, t_contacts).await.unwrap().len(), 2);

    // An older version recorded the list without an item (`tgt_id` 0): the next run writes it.
    target.delete_item(t, dl.id).await.unwrap();
    state_exec(state_dir.path(), "UPDATE item SET tgt_id = 0 WHERE kind = 'distlist'").await;
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert_eq!(rep.distlists_repaired, 1);
    let items = target.items(t, t_contacts).await.unwrap();
    assert_eq!(items.iter().filter(|i| i.item_class == "IPM.DistList").count(), 1);
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert_eq!(rep.distlists_repaired, 0);
    assert_eq!(target.items(t, t_contacts).await.unwrap().len(), 2);
}
