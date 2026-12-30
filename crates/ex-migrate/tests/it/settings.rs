//! Folder permissions, delegates, junk e-mail lists, OWA options (signature) and posts/documents survive the copy.
//!
//! The source is exmail's own EWS (which answers `GetFolder` with `folder:PermissionSet`, `GetDelegate` and
//! `GetUserConfiguration` the way Exchange does); a layer adds what exmail does not hold the way Exchange does: the
//! `Junk E-mail Rule` message among the Inbox's associated items. The copy is read back through the target's own EWS
//! (the consumer of the data), not only from the store.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    mailbox_settings::{SrcTrustee, parse_junk_condition},
    migrate::{MailboxSpec, Migrator, Options, Report},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig},
};
use ex_rules::{
    props::{PropTag, PropValue, Style, pt},
    restrict::Restriction,
    wire::Writer,
};
use ex_store::{Flags, FolderRole, Store, Trustee, folder_rights as fr, mailbox_rights};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";
const NS_M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
const NS_T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";

#[derive(Default)]
struct Fake {
    /// The associated items of the Inbox: (item id, class, extended properties as `t:ExtendedProperty` xml).
    associated: Vec<(String, String, String)>,
    /// Subject -> the item class Exchange would report for that message (exmail's own EWS has no MIME for posts).
    classes: Vec<(String, String)>,
}

type Shared = Arc<Mutex<Fake>>;

fn soap(body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>{body}</s:Body></s:Envelope>")
}

fn xml(body: String) -> Response {
    Response::builder().status(200).header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap()
}

/// `FindItem` (Associated) and `GetItem` of those items, as Exchange answers them.
async fn layer(State(fake): State<Shared>, req: Request, next: Next) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    {
        let f = fake.lock().unwrap();
        if text.contains("<m:FindItem") && text.contains("Traversal=\"Associated\"") {
            let items: String = f.associated.iter().map(|(id, class, _)| format!("<t:Message><t:ItemId Id=\"{id}\" ChangeKey=\"c\"/><t:ItemClass>{class}</t:ItemClass></t:Message>")).collect();
            return xml(soap(&format!(
                "<m:FindItemResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages><m:FindItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
                 <m:RootFolder TotalItemsInView=\"{}\" IncludesLastItemInRange=\"true\"><t:Items>{items}</t:Items></m:RootFolder></m:FindItemResponseMessage></m:ResponseMessages></m:FindItemResponse>",
                f.associated.len()
            )));
        }
        if text.contains("<m:GetItem") && f.associated.iter().any(|(id, _, _)| text.contains(&format!("Id=\"{id}\""))) {
            let msgs: String = text
                .split("<t:ItemId Id=\"")
                .skip(1)
                .filter_map(|r| r.split('"').next())
                .filter_map(|id| f.associated.iter().find(|(i, _, _)| i == id))
                .map(|(id, class, props)| {
                    format!(
                        "<m:GetItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Message><t:ItemId Id=\"{id}\" ChangeKey=\"c\"/>\
                         <t:ItemClass>{class}</t:ItemClass>{props}</t:Message></m:Items></m:GetItemResponseMessage>"
                    )
                })
                .collect();
            return xml(soap(&format!("<m:GetItemResponse xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"><m:ResponseMessages>{msgs}</m:ResponseMessages></m:GetItemResponse>")));
        }
    }
    let resp = next.run(Request::from_parts(parts, Body::from(bytes))).await;
    if !text.contains("<m:GetItem") || !text.contains("<t:IncludeMimeContent>true</t:IncludeMimeContent>") || fake.lock().unwrap().classes.is_empty() {
        return resp;
    }
    let (mut rp, rb) = resp.into_parts();
    let out = String::from_utf8_lossy(&axum::body::to_bytes(rb, 256 << 20).await.unwrap()).into_owned();
    let f = fake.lock().unwrap();
    let mut res = String::new();
    let mut rest = out.as_str();
    while let Some(a) = rest.find("<t:Message") {
        let Some(close) = rest[a..].find("</t:Message>").map(|i| a + i + "</t:Message>".len()) else { break };
        res.push_str(&rest[..a]);
        let mut block = rest[a..close].to_owned();
        let subject = block.split("<t:Subject>").nth(1).and_then(|r| r.split("</t:Subject>").next()).unwrap_or_default().to_owned();
        if let Some((_, class)) = f.classes.iter().find(|(s, _)| *s == subject) {
            block = block.replace("<t:ItemClass>IPM.Note</t:ItemClass>", &format!("<t:ItemClass>{class}</t:ItemClass>"));
        }
        res.push_str(&block);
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

async fn start(domain: &str, accounts: &[(&str, &str)], password: &str) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.{domain}\"\ndomains = [\"{domain}\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    for (addr, name) in accounts {
        store.create_account(addr, name, Some(&ex_auth::hash_password(password))).await.unwrap();
        crate::grant_impersonation(&store, addr).await;
    }
    let fake: Shared = Default::default();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new()
        .fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await })
        .layer(axum::middleware::from_fn_with_state(fake.clone(), layer))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { store, fake, url, _dir: dir }
}

fn source_for(url: &str, user: &str, password: &str, impersonate: Option<&str>) -> Source {
    let t = Transport::new(TransportConfig {
        url: url.to_owned(),
        auth: AuthMode::Basic,
        creds: Credentials { user: user.into(), password: password.into() },
        insecure: false,
        ca_file: None,
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    Source::new(EwsClient::new(Arc::new(t), impersonate.map(str::to_owned), Throttle::default()))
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

// ---- the junk e-mail rule message (an extended rule: named property header, then the restriction)

fn content(tag: u16, v: &str) -> Restriction {
    Restriction::Content { fuzzy: 0x0001_0001, tag: PropTag::new(tag, pt::UNICODE), value: PropValue::Unicode(v.into()) }
}

/// The condition `JunkEmailRule.BuildJunkEmailRestrictionTemplate` builds, filled with lists.
fn junk_condition(blocked: &[&str], blocked_dom: &[&str], ts: &[&str], ts_dom: &[&str], tr: &[&str], tr_dom: &[&str]) -> Restriction {
    let list = |tag: u16, v: &[&str]| Restriction::Or(v.iter().map(|s| content(tag, s)).collect());
    let exist = PropTag::new(0x4076, pt::LONG);
    Restriction::And(vec![
        Restriction::Or(vec![
            list(0x0C1F, blocked),
            Restriction::And(vec![
                Restriction::Or(vec![
                    Restriction::And(vec![Restriction::Exist(exist), Restriction::Property { op: 2, tag: exist, value: PropValue::I32(-1) }]),
                    list(0x0C1F, blocked_dom),
                ]),
                Restriction::Not(Box::new(Restriction::Or(vec![list(0x0C1F, ts_dom), Restriction::Sub { object: 0x0E12, inner: Box::new(list(0x3003, tr_dom)) }]))),
            ]),
        ]),
        Restriction::Not(Box::new(Restriction::Or(vec![list(0x0C1F, ts), Restriction::Sub { object: 0x0E12, inner: Box::new(list(0x3003, tr)) }, list(0x0C1F, &["cache@contacts.test"])]))),
    ])
}

fn ext(tag: &str, ty: &str, v: &str) -> String {
    format!("<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag=\"{tag}\" PropertyType=\"{ty}\"/><t:Value>{v}</t:Value></t:ExtendedProperty>")
}

/// The restriction the way the store writes it in an extended rule (32-bit counts), as the lab's junk rule has it.
fn write_ext(w: &mut Writer, r: &Restriction) {
    match r {
        Restriction::And(v) | Restriction::Or(v) => {
            w.u8(u8::from(matches!(r, Restriction::Or(_)))).u32(v.len() as u32);
            v.iter().for_each(|c| write_ext(w, c));
        }
        Restriction::Not(i) => {
            w.u8(2);
            write_ext(w, i);
        }
        Restriction::Content { fuzzy, tag, value } => {
            w.u8(3).u32(*fuzzy).u32(tag.0).u32(tag.0);
            value.write(w, Style::Rop);
        }
        Restriction::Property { op, tag, value } => {
            w.u8(4).u8(*op).u32(tag.0).u32(tag.0);
            value.write(w, Style::Rop);
        }
        Restriction::Exist(t) => {
            w.u8(8).u32(t.0);
        }
        Restriction::Sub { object, inner } => {
            w.u8(9).u32(*object);
            write_ext(w, inner);
        }
        other => panic!("not used by the junk rule: {other:?}"),
    }
}

fn junk_message(cond: &Restriction, include_contacts: i32) -> (String, String, String) {
    let mut w = Writer::new();
    // No named properties: just the 16-bit count.
    w.u16(0);
    write_ext(&mut w, cond);
    let props = [
        ext("0x65ec", "String", "Junk E-mail Rule"),
        ext("0x65eb", "String", "JunkEmailRule"),
        ext("0x65e9", "Integer", "1"),
        ext("0x0e9a", "Binary", &B64.encode(w.into_vec())),
        ext("0x6100", "Integer", &include_contacts.to_string()),
    ]
    .concat();
    ("FAI-junk".into(), "IPM.ExtendedRule.Message".into(), props)
}

fn dict_entry(key: &str, ty: &str, v: &str) -> Value {
    json!({"key": {"type": "String", "values": [key]}, "value": {"type": ty, "values": [v]}})
}

#[test]
fn the_junk_template_of_the_test_is_the_one_the_reader_expects() {
    let c = junk_condition(&["a@b.test"], &["evil.test"], &["f@g.test"], &["g.test"], &["r@g.test"], &["lists.test"]);
    let l = parse_junk_condition(&c).unwrap();
    assert_eq!((l.blocked.len(), l.trusted_senders.len(), l.trusted_recipients.len()), (2, 2, 2));
    assert_eq!(SrcTrustee::Default, SrcTrustee::Default);
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_delegates_junk_lists_and_owa_options_are_copied() {
    let server = start("example.test", &[(ADDR, "Alice Example"), ("bob@example.test", "Bob"), ("carol@example.test", "Carol")], PW).await;
    let s = &server.store;
    let a = s.account_by_address(ADDR).await.unwrap().unwrap().id;
    let bob = s.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let carol = s.account_by_address("carol@example.test").await.unwrap().unwrap().id;
    let (inbox, calendar) = (s.folder_by_role(a, FolderRole::Inbox).await.unwrap().id, s.folder_by_role(a, FolderRole::Calendar).await.unwrap().id);
    s.set_folder_ace(inbox, Trustee::Account(bob), fr::ROLE_EDITOR).await.unwrap();
    s.set_folder_ace(inbox, Trustee::Account(carol), fr::ROLE_REVIEWER).await.unwrap();
    s.set_folder_ace(inbox, Trustee::Default, fr::ROLE_REVIEWER).await.unwrap();
    s.set_folder_ace(calendar, Trustee::Account(bob), fr::ROLE_EDITOR | fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED).await.unwrap();
    s.set_folder_ace(calendar, Trustee::Default, fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED).await.unwrap();
    // Delegates: Bob (private items, no copies) and Carol.
    s.set_config(a, "delegates", Some(&json!({"rule": "DelegatesAndMe", "users": [{"id": bob, "view_private": true, "copies": false}, {"id": carol, "view_private": false, "copies": false}]}))).await.unwrap();
    // The OWA options: the dictionary of OWA.UserOptions in the root folder.
    let root = s.folder_by_role(a, FolderRole::Root).await.unwrap().id;
    let dict = json!({"dictionary": [
        dict_entry("signaturehtml", "String", "<div>Kind regards,<br>Alice</div>"),
        dict_entry("signaturetext", "String", "Kind regards,\nAlice"),
        dict_entry("autoaddsignature", "Boolean", "true"),
        dict_entry("composefontname", "String", "Verdana"),
        dict_entry("nextselection", "Integer32", "2"),
        dict_entry("timezone", "String", "W. Europe Standard Time"),
    ], "xml": null, "binary": null, "rev": 3});
    s.set_config(a, &format!("userconfig.{root}.OWA.UserOptions"), Some(&dict)).await.unwrap();
    // The junk e-mail rule message.
    let cond = junk_condition(&["spam@bad.test"], &["evil.test"], &["friend@good.test"], &["good.test"], &["list@good.test"], &["lists.test"]);
    server.fake.lock().unwrap().associated = vec![("CFG".into(), "IPM.Configuration.Foo".into(), String::new()), junk_message(&cond, 1)];
    let src = source_for(&server.url, ADDR, PW, Some(ADDR));

    // The target already has Bob (migrated before, the old address kept as his alias); Carol is not there yet.
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let t_bob = target.create_account("bob@new.test", "Bob", None).await.unwrap().id;
    target.add_address(t_bob, "bob@example.test").await.unwrap();

    let rep = migrate(&src, &target, state_dir.path()).await;
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let t_inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    let t_cal = target.folder_by_role(t, FolderRole::Calendar).await.unwrap().id;

    // Folder permissions: Bob (by his alias) and the Default entry; Carol is reported, not guessed.
    let acl = target.folder_acl(t_inbox).await.unwrap();
    let rights = |t: Trustee| acl.iter().find(|a| a.trustee == t).map(|a| a.rights);
    assert_eq!(rights(Trustee::Account(t_bob)), Some(fr::ROLE_EDITOR), "{acl:?}");
    assert_eq!(rights(Trustee::Default), Some(fr::ROLE_REVIEWER));
    assert_eq!(acl.len(), 2, "{acl:?}");
    let cal = target.folder_acl(t_cal).await.unwrap();
    // EWS reports a calendar entry that reads everything as FullDetails: the free/busy bits it also had are not expressible.
    assert_eq!(cal.iter().find(|a| a.trustee == Trustee::Account(t_bob)).map(|a| a.rights), Some(fr::ROLE_EDITOR));
    assert_eq!(cal.iter().find(|a| a.trustee == Trustee::Default).map(|a| a.rights), Some(fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED));
    assert!(rep.warnings.iter().any(|w| w.contains("carol@example.test") && w.contains("folder permissions")), "{:?}", rep.warnings);

    // Delegates: only Bob, with his flags and the rule, and the right to send on behalf.
    let d = target.get_config(t, "delegates").await.unwrap().unwrap();
    assert_eq!(d["rule"], json!("DelegatesAndMe"));
    assert_eq!(d["users"], json!([{"id": t_bob, "view_private": true, "copies": false}]));
    let grants = target.mailbox_grants(t).await.unwrap();
    assert!(grants.iter().any(|g| g.trustee == Trustee::Account(t_bob) && g.rights & mailbox_rights::SEND_ON_BEHALF != 0), "{grants:?}");
    assert!(rep.warnings.iter().any(|w| w.contains("delegates the target does not have") && w.contains("carol@example.test")), "{:?}", rep.warnings);

    // Junk lists: addresses then domains, the rule is enabled, contacts are trusted.
    let j = target.get_config(t, "junk_email").await.unwrap().unwrap();
    assert_eq!(j["BlockedSendersAndDomains"], json!(["spam@bad.test", "evil.test"]));
    assert_eq!(j["TrustedSendersAndDomains"], json!(["friend@good.test", "good.test"]));
    assert_eq!(j["TrustedRecipientsAndDomains"], json!(["list@good.test", "lists.test"]));
    assert_eq!((j["Enabled"].clone(), j["ContactsTrusted"].clone(), j["TrustedListsOnly"].clone()), (json!(true), json!(true), json!(false)));

    // OWA options: the whole dictionary (key by key), which is where OWA's mail options are read (no copy of their own).
    let t_root = target.folder_by_role(t, FolderRole::Root).await.unwrap().id;
    let cfg = target.get_config(t, &format!("userconfig.{t_root}.OWA.UserOptions")).await.unwrap().unwrap();
    assert_eq!(cfg["dictionary"].as_array().unwrap().len(), 6);
    let entry = |k: &str| cfg["dictionary"].as_array().unwrap().iter().find(|e| e["key"]["values"][0] == k).map(|e| e["value"]["values"][0].clone());
    assert_eq!(entry("signaturehtml"), Some(json!("<div>Kind regards,<br>Alice</div>")));
    assert_eq!((entry("autoaddsignature"), entry("composefontname")), (Some(json!("true")), Some(json!("Verdana"))));
    assert!(target.get_config(t, "owa.message_options").await.unwrap().is_none());

    // Read back through the target's own EWS: the ACL, the delegates and the configuration as a client sees them.
    let t_server = {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::from_toml(&format!("hostname = \"mail.new.test\"\ndomains = [\"new.test\", \"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
        let state = AppState { config: Arc::new(config), store: target.clone(), tls: None };
        let app = Router::new().fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await }).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, dir)
    };
    let back = source_for(&t_server.0, "alice@new.test", "newpw", None);
    let dist = back.distinguished_folders().await.unwrap();
    let inbox_id = &dist.iter().find(|(n, _)| n == "inbox").unwrap().1.id;
    let acl = back.folder_permissions(&[inbox_id.as_str()]).await.unwrap().remove(0).unwrap().unwrap();
    assert!(acl.iter().any(|e| e.trustee == SrcTrustee::Address("bob@new.test".into()) && e.rights == fr::ROLE_EDITOR), "{acl:?}");
    let del = back.delegates("alice@new.test").await.unwrap();
    assert_eq!(del.rule.as_deref(), Some("DelegatesAndMe"));
    assert_eq!(del.users.len(), 1);
    assert!(del.users[0].view_private && !del.users[0].copies && del.users[0].address == "bob@new.test");
    let opts = back.user_configuration("OWA.UserOptions", "root", "Dictionary").await.unwrap().unwrap();
    let (entries, bad) = ex_migrate::mailbox_settings::parse_dictionary(&opts);
    assert_eq!((entries.len(), bad), (6, 0));

    // Again: nothing changes.
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.settings.iter().any(|s| s.contains("folder permissions") && s.contains("0 written, 0 removed")), "{:?}", rep.settings);
    assert_eq!(target.get_config(t, &format!("userconfig.{t_root}.OWA.UserOptions")).await.unwrap().unwrap()["rev"], cfg["rev"]);

    // Bob's access ends at the source, Carol's mailbox arrives: the target follows.
    s.remove_folder_ace(inbox, Trustee::Account(bob)).await.unwrap();
    s.set_config(a, "delegates", Some(&json!({"rule": "DelegatesOnly", "users": [{"id": carol, "view_private": false, "copies": false}]}))).await.unwrap();
    let t_carol = target.create_account("carol@new.test", "Carol", None).await.unwrap().id;
    target.add_address(t_carol, "carol@example.test").await.unwrap();
    migrate(&src, &target, state_dir.path()).await;
    let acl = target.folder_acl(t_inbox).await.unwrap();
    assert!(acl.iter().all(|a| a.trustee != Trustee::Account(t_bob)), "{acl:?}");
    assert_eq!(acl.iter().find(|a| a.trustee == Trustee::Account(t_carol)).map(|a| a.rights), Some(fr::ROLE_REVIEWER));
    let d = target.get_config(t, "delegates").await.unwrap().unwrap();
    assert_eq!(d["users"], json!([{"id": t_carol, "view_private": false, "copies": false}]));
    let grants = target.mailbox_grants(t).await.unwrap();
    assert!(grants.iter().all(|g| g.trustee != Trustee::Account(t_bob) || g.rights & mailbox_rights::SEND_ON_BEHALF == 0), "{grants:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_junk_rule_that_cannot_be_read_leaves_the_target_lists_alone() {
    let server = start("example.test", &[(ADDR, "Alice Example")], PW).await;
    // A message of the right name whose condition is not the junk shape.
    let bad = junk_message(&content(0x37, "x"), 0);
    server.fake.lock().unwrap().associated = vec![bad];
    let src = source_for(&server.url, ADDR, PW, Some(ADDR));
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let t = target.create_account("alice@new.test", "Alice", None).await.unwrap().id;
    target.set_config(t, "junk_email", Some(&json!({"BlockedSendersAndDomains": ["keep@me.test"]}))).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.warnings.iter().any(|w| w.contains("junk e-mail lists not copied")), "{:?}", rep.warnings);
    assert_eq!(target.get_config(t, "junk_email").await.unwrap().unwrap()["BlockedSendersAndDomains"], json!(["keep@me.test"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn posts_and_documents_keep_their_message_class_and_stay_listed() {
    let server = start("example.test", &[(ADDR, "Alice Example")], PW).await;
    let s = &server.store;
    let a = s.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let mime = |subject: &str| format!("From: Bob <bob@remote.test>\r\nTo: Alice <{ADDR}>\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\r\nbody\r\n", subject.replace(' ', "-")).into_bytes();
    for (subject, class) in [("A post", "IPM.Post"), ("A document", "IPM.Document.pdf"), ("A note", "IPM.Note")] {
        s.append_message(a, inbox, &mime(subject), Flags::SEEN, &[], None).await.unwrap();
        server.fake.lock().unwrap().classes.push((subject.into(), class.into()));
    }
    let src = source_for(&server.url, ADDR, PW, Some(ADDR));
    let (target_dir, state_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let rep = migrate(&src, &target, state_dir.path()).await;
    assert!(rep.errors.is_empty() && rep.warnings.iter().all(|w| !w.contains("A post")), "{:?}", rep.warnings);
    let t = target.account_by_address("alice@new.test").await.unwrap().unwrap().id;
    let t_inbox = target.folder_by_role(t, FolderRole::Inbox).await.unwrap().id;
    let items = target.items(t, t_inbox).await.unwrap();
    let class_of = |s: &str| items.iter().find(|i| i.subject == s).map(|i| i.item_class.clone());
    assert_eq!(class_of("A post").as_deref(), Some("IPM.Post"));
    assert_eq!(class_of("A document").as_deref(), Some("IPM.Document.pdf"));
    assert_eq!(class_of("A note").as_deref(), Some("IPM.Note"));
    // The target's own EWS still lists all three in the Inbox.
    let t_server = {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::from_toml(&format!("hostname = \"mail.new.test\"\ndomains = [\"new.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
        let state = AppState { config: Arc::new(config), store: target.clone(), tls: None };
        let app = Router::new().fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await }).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, dir)
    };
    let back = source_for(&t_server.0, "alice@new.test", "newpw", None);
    let dist = back.distinguished_folders().await.unwrap();
    let inbox_id = dist.iter().find(|(n, _)| n == "inbox").unwrap().1.id.clone();
    let sync = back.sync_items(&inbox_id, "", 100).await.unwrap();
    let classes: Vec<&str> = sync.changes.iter().map(|c| c.class.as_str()).collect();
    for c in ["IPM.Post", "IPM.Document.pdf", "IPM.Note"] {
        assert!(classes.contains(&c), "{c} is not listed: {classes:?}");
    }
}
