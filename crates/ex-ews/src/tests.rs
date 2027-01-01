//! HTTP-level tests: real SOAP envelopes through `handle`, against a temp-dir store.

use crate::{
    handle,
    xml::{self, Node},
};
use axum::{body::Body, extract::Request, http::StatusCode};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_core::Config;
use ex_http::AppState;
use ex_store::{Flags, FolderRole, Store};
use std::sync::Arc;

pub(crate) const PW: &str = "secret";
const NS: &str = r#"xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types""#;

pub(crate) struct Env {
    pub(crate) state: AppState,
    _dir: Option<tempfile::TempDir>,
}

pub(crate) async fn env() -> Env {
    env_with("").await
}

/// `env` with more configuration (TOML tables) appended.
pub(crate) async fn env_with(extra: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n{extra}\n",
        dir.path()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password(PW);
    store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    Env { state: AppState { config: Arc::new(config), store, tls: None }, _dir: Some(dir) }
}

pub(crate) fn envelope(version: Option<&str>, body: &str) -> String {
    let header = version.map(|v| format!(r#"<t:RequestServerVersion Version="{v}"/>"#)).unwrap_or_default();
    format!(r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope {NS}><s:Header>{header}</s:Header><s:Body>{body}</s:Body></s:Envelope>"#)
}

pub(crate) fn basic(user: &str, pw: &str) -> String {
    format!("Basic {}", B64.encode(format!("{user}:{pw}")))
}

pub(crate) async fn send(e: &Env, method: &str, path: &str, auth: Option<String>, body: String) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(a) = auth {
        b = b.header("authorization", a);
    }
    let req = b.header("content-type", "text/xml; charset=utf-8").body(Body::from(body)).unwrap();
    let resp = handle(e.state.clone(), req).await;
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    (parts.status, parts.headers, String::from_utf8_lossy(&bytes).into_owned())
}

/// POST as `user` with the Exchange2013_SP1 version header; parses the response.
pub(crate) async fn call_as(e: &Env, user: &str, body: &str) -> (StatusCode, String, Node) {
    let (st, _, text) = send(e, "POST", "/EWS/Exchange.asmx", Some(basic(user, PW)), envelope(Some("Exchange2013_SP1"), body)).await;
    let doc = xml::parse(text.as_bytes()).unwrap_or_else(|er| panic!("bad response xml: {er}\n{text}"));
    // EWS_DUMP=<dir> keeps every response for offline XSD validation.
    if let Ok(dir) = std::env::var("EWS_DUMP") {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let op = body.trim_start_matches("<m:").split(|c: char| !c.is_alphanumeric()).next().unwrap_or("x");
        let _ = std::fs::write(format!("{dir}/{op}-{}-{n}.xml", std::process::id()), &text);
    }
    (st, text, doc)
}

/// A call as alice with the given `RequestServerVersion`.
pub(crate) async fn call_ver(e: &Env, version: &str, body: &str) -> (Node, String) {
    let (_, _, text) = send(e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), envelope(Some(version), body)).await;
    (xml::parse(text.as_bytes()).unwrap_or_else(|er| panic!("bad response xml: {er}\n{text}")), text)
}

pub(crate) async fn call(e: &Env, body: &str) -> (Node, String) {
    let (st, text, doc) = call_as(e, "alice@example.test", body).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    (doc, text)
}

fn find_all<'a>(n: &'a Node, name: &str, out: &mut Vec<&'a Node>) {
    if n.name == name {
        out.push(n);
    }
    for c in &n.children {
        find_all(c, name, out);
    }
}

pub(crate) fn all<'a>(n: &'a Node, name: &str) -> Vec<&'a Node> {
    let mut v = Vec::new();
    find_all(n, name, &mut v);
    v
}

pub(crate) fn first<'a>(n: &'a Node, name: &str) -> &'a Node {
    all(n, name).into_iter().next().unwrap_or_else(|| panic!("no <{name}> in {n:?}"))
}

pub(crate) fn codes(n: &Node) -> Vec<String> {
    all(n, "ResponseCode").iter().map(|c| c.trimmed().to_owned()).collect()
}

pub(crate) fn subjects(n: &Node) -> Vec<String> {
    all(n, "Subject").iter().map(|c| c.trimmed().to_owned()).collect()
}

pub(crate) async fn folder_id(e: &Env, name: &str) -> String {
    let (d, _) = call(
        e,
        &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{name}"/></m:FolderIds></m:GetFolder>"#),
    )
    .await;
    first(&d, "FolderId").attr("Id").unwrap().to_owned()
}

fn raw_msg(subject: &str, from: &str, to: &str, body: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x.test>\r\nDate: Mon, 01 Jan 2024 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n").into_bytes()
}

async fn alice(e: &Env) -> ex_store::Account {
    e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap()
}

async fn put(e: &Env, role: FolderRole, subject: &str) -> ex_store::Item {
    let a = alice(e).await;
    let f = e.state.store.folder_by_role(a.id, role).await.unwrap();
    e.state.store.append_message(a.id, f.id, &raw_msg(subject, "carol@remote.test", "alice@example.test", &format!("body of {subject}")), Flags(0), &[], None).await.unwrap()
}

/// [`put`] as mail that arrives: only that raises a NewMailEvent.
async fn deliver(e: &Env, subject: &str) -> ex_store::Item {
    let a = alice(e).await;
    let f = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    e.state.store.append_delivered(a.id, f.id, &raw_msg(subject, "carol@remote.test", "alice@example.test", &format!("body of {subject}")), Flags(0)).await.unwrap()
}

#[tokio::test]
async fn server_version_info_header() {
    let e = env().await;
    let body = r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder>"#;
    let (st, text, _) = call_as(&e, "alice@example.test", body).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        text.contains(r#"MajorVersion="15" MinorVersion="2" MajorBuildNumber="2562" MinorBuildNumber="57" Version="V2017_07_11""#),
        "{text}"
    );
    // No RequestServerVersion header: treated as Exchange2007, Version attribute omitted.
    let (st, h, text) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), envelope(None, body)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(text.contains(r#"MinorBuildNumber="57""#) && !text.contains("Version=\"V2017"), "{text}");
    assert_eq!(h["cache-control"], "private");
    // Live capture: a default namespace on ServerVersionInfo and the xsi/xsd declarations on the body.
    assert!(text.contains(r#"xmlns:h="http://schemas.microsoft.com/exchange/services/2006/types" xmlns="http://schemas.microsoft.com/exchange/services/2006/types""#), "{text}");
    assert!(text.contains(r#"<s:Body xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema">"#), "{text}");
    // Unknown version => ErrorInvalidRequest fault without ServerVersionInfo (live capture, Exchange2099).
    // Lab: V2_83, v2016_11_07 and 2016_11_07 (no ExchangeVersionType member) fault the same way.
    for v in ["Exchange1999", "Exchange2099", "exchange2016", "V2018_01_08", "V2_83", "v2016_11_07", "2016_11_07"] {
        let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), envelope(Some(v), body)).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
        assert!(text.contains("a:ErrorInvalidRequest") && text.contains("<faultstring xml:lang=\"en-US\">The request is invalid.</faultstring>"), "{text}");
        assert!(!text.contains("ServerVersionInfo"), "{text}");
    }
    // Duplicate RequestServerVersion headers.
    let dup = format!(r#"<s:Envelope {NS}><s:Header><t:RequestServerVersion Version="Exchange2016"/><t:RequestServerVersion Version="Exchange2016"/></s:Header><s:Body>{body}</s:Body></s:Envelope>"#);
    let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), dup).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(text.contains("a:ErrorDuplicateSOAPHeader") && text.contains("A duplicate SOAP header was received."), "{text}");
    // Unknown operation and unknown DistinguishedFolderId: the same ErrorInvalidRequest fault.
    let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), envelope(Some("Exchange2016"), "<m:NoSuchOperation/>")).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(text.contains("a:ErrorInvalidRequest") && text.contains(">The request is invalid.<"), "{text}");
    let bogus = body.replace(r#"Id="inbox""#, r#"Id="bogus""#);
    let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), envelope(Some("Exchange2016"), &bogus)).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(text.contains("a:ErrorInvalidRequest"), "{text}");
}

#[tokio::test]
async fn auth_required_and_static_files() {
    let e = env().await;
    let b = envelope(Some("Exchange2013"), "<m:GetFolder/>");
    let (st, h, _) = send(&e, "POST", "/EWS/Exchange.asmx", None, b.clone()).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert!(h.contains_key("www-authenticate"));
    let (st, ..) = send(&e, "POST", "/ews/exchange.asmx", Some(basic("alice@example.test", "wrong")), b.clone()).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // Live capture: an authenticated empty POST is a bare 400.
    let (st, ..) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), String::new()).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, ..) = send(&e, "GET", "/EWS/Exchange.asmx", None, String::new()).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // GET Exchange.asmx is the ASMX help page; ?wsdl redirects to Services.wsdl, which serves the WSDL.
    let (st, h, page) = send(&e, "GET", "/EWS/Exchange.asmx", Some(basic("bob@example.test", PW)), String::new()).await;
    assert_eq!(st, StatusCode::OK);
    assert!(h["content-type"].to_str().unwrap().starts_with("text/html") && page.contains("You have created a service."), "{page}");
    assert_eq!(h["cache-control"], "private");
    let (st, h, _) = send(&e, "HEAD", "/EWS/Exchange.asmx", Some(basic("bob@example.test", PW)), String::new()).await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(h["location"], "/ews/Services.wsdl");
    assert_eq!((h["x-wssecurity-enabled"].to_str().unwrap(), h["x-wssecurity-for"].to_str().unwrap(), h["x-oauth-enabled"].to_str().unwrap()), ("True", "None", "False"));
    let (st, h, _) = send(&e, "GET", "/EWS/Exchange.asmx?wsdl", Some(basic("bob@example.test", PW)), String::new()).await;
    assert_eq!(st, StatusCode::TEMPORARY_REDIRECT);
    assert!(h["location"].to_str().unwrap().ends_with("/EWS/Services.wsdl"));
    let (st, _, disco) = send(&e, "GET", "/EWS/Exchange.asmx?disco", Some(basic("bob@example.test", PW)), String::new()).await;
    assert_eq!(st, StatusCode::OK);
    assert!(disco.contains("<discovery"));
    let (st, _, wsdl) = send(&e, "GET", "/EWS/Services.wsdl", Some(basic("bob@example.test", PW)), String::new()).await;
    assert_eq!(st, StatusCode::OK);
    assert!(wsdl.contains("definitions"));
    let (st, h, _) = send(&e, "PUT", "/EWS/Exchange.asmx", Some(basic("bob@example.test", PW)), "x".into()).await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
    assert!(h.contains_key("allow"));
    let (st, _, xsd) = send(&e, "GET", "/EWS/Types.xsd", Some(basic("bob@example.test", PW)), String::new()).await;
    assert_eq!(st, StatusCode::OK);
    assert!(xsd.contains("schema"));
}

#[tokio::test]
async fn malformed_xml_is_an_empty_400() {
    // Live capture: malformed XML, a non-SOAP root and an empty SOAP body are all a bare HTTP 400.
    let e = env().await;
    for b in ["<s:Envelope><oops", "<not-soap/>", r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body/></s:Envelope>"#] {
        let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), b.into()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{b}");
        assert!(text.is_empty(), "{text}");
    }
}

#[tokio::test]
async fn faults_still_answer_500_with_the_same_codes_after_diagnostic_logging() {
    // Diagnostic logging only: an unknown version, an operation outside the messages namespace and an unsupported
    // operation keep their HTTP 500 faults.
    let e = env().await;
    let auth = || Some(basic("alice@example.test", PW));
    let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", auth(), envelope(Some("Exchange1999"), "<m:GetFolder/>")).await;
    assert_eq!((st, text.contains("ErrorInvalidRequest")), (StatusCode::INTERNAL_SERVER_ERROR, true), "{text}");
    let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", auth(), envelope(Some("Exchange2013_SP1"), "<t:GetFolder/>")).await;
    assert_eq!((st, text.contains("ErrorInvalidRequest")), (StatusCode::INTERNAL_SERVER_ERROR, true), "{text}");
    let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", auth(), envelope(Some("Exchange2013_SP1"), "<m:NoSuchOperationRequest/>")).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(text.contains("<s:Fault>") || text.contains(":Fault>"), "{text}");
    assert_eq!(crate::clip(&"a\nb".repeat(200), 80).chars().count(), 80);
    assert!(!crate::clip("x\ny", 80).contains('\n'));
}

#[tokio::test]
async fn get_folder_inbox_by_distinguished_id() {
    let e = env().await;
    put(&e, FolderRole::Inbox, "one").await;
    let s = put(&e, FolderRole::Inbox, "two").await;
    e.state.store.set_flags(alice(&e).await.id, s.id, Flags::SEEN, None).await.unwrap();
    let (d, _) = call(
        &e,
        r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/><t:DistinguishedFolderId Id="calendar"/><t:DistinguishedFolderId Id="adminauditlogs"/></m:FolderIds></m:GetFolder>"#,
    )
    .await;
    let msgs = all(&d, "GetFolderResponseMessage");
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].attr("ResponseClass"), Some("Success"));
    let inbox = first(msgs[0], "Folder");
    assert_eq!(inbox.t_text("DisplayName"), Some("Inbox"));
    assert_eq!(inbox.t_text("TotalCount"), Some("2"));
    assert_eq!(inbox.t_text("UnreadCount"), Some("1"));
    // Live capture: Default has no FolderClass / ParentFolderId / EffectiveRights.
    assert_eq!(inbox.t_text("FolderClass"), None);
    assert!(inbox.t("ParentFolderId").is_none() && inbox.t("EffectiveRights").is_none());
    let id = inbox.t("FolderId").unwrap().attr("Id").unwrap();
    assert!(id.starts_with("AAMk"), "{id}");
    assert!(inbox.t("FolderId").unwrap().attr("ChangeKey").is_some());
    // Calendar folder has its own element and no UnreadCount.
    let cal = first(msgs[1], "CalendarFolder");
    assert_eq!(cal.t_text("DisplayName"), Some("Calendar"));
    assert!(cal.t("UnreadCount").is_none());
    // A valid but unsupported distinguished folder.
    assert_eq!(msgs[2].attr("ResponseClass"), Some("Error"));
    assert_eq!(first(msgs[2], "ResponseCode").trimmed(), "ErrorAccessDenied");
    // By FolderId round trip.
    let (d2, _) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id="{id}"/></m:FolderIds></m:GetFolder>"#)).await;
    assert_eq!(codes(&d2), vec!["NoError"]);
}

#[tokio::test]
async fn find_folder_deep_and_shallow() {
    let e = env().await;
    let inbox = folder_id(&e, "inbox").await;
    call(&e, &format!(r#"<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{inbox}"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>Sub</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#)).await;
    let find = |trav: &str| {
        format!(r#"<m:FindFolder Traversal="{trav}"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#)
    };
    let (shallow, _) = call(&e, &find("Shallow")).await;
    let (deep, _) = call(&e, &find("Deep")).await;
    let names = |d: &Node| all(d, "DisplayName").iter().map(|n| n.trimmed().to_owned()).collect::<Vec<_>>();
    let s = names(&shallow);
    let dp = names(&deep);
    assert!(s.contains(&"Inbox".to_owned()) && s.contains(&"Sent Items".to_owned()) && s.contains(&"Calendar".to_owned()));
    assert!(!s.contains(&"Sub".to_owned()));
    assert!(dp.contains(&"Sub".to_owned()));
    // The deep listing also holds the children of the hidden IPM folders a fresh Exchange mailbox has (lab: Yammer Root's Feeds,
    // Inbound and Outbound, GAL Contacts and Recipient Cache under Contacts).
    assert_eq!(dp.len(), s.len() + 1 + 5, "{dp:?}");
    for n in ["Yammer Root", "Files", "ExternalContacts", "Conversation Action Settings", "Feeds", "Recipient Cache", "GAL Contacts"] {
        assert!(dp.contains(&n.to_owned()), "{n} in {dp:?}");
    }
    let root = first(&deep, "RootFolder");
    assert_eq!(root.attr("IncludesLastItemInRange"), Some("true"));
    assert_eq!(root.attr("TotalItemsInView"), Some(dp.len().to_string().as_str()));
    let inbox_el = all(&deep, "Folder").into_iter().find(|f| f.t_text("DisplayName") == Some("Inbox")).unwrap();
    assert_eq!(inbox_el.t_text("ChildFolderCount"), Some("1"));
}

/// Lab (reatest2, a mailbox no feature has touched): FindFolder of `root` lists the system folders DefaultFoldersCatalog creates when
/// a mailbox session is first opened, with the container class and element the lab shows, although IMAP and ActiveSync never list
/// them. GetFolder by distinguished id and by the listed id works for them.
#[tokio::test]
async fn find_folder_root_lists_the_default_folders_a_fresh_mailbox_has() {
    let e = env().await;
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>AllProperties</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="root"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let rf = first(&d, "RootFolder");
    let mut got: Vec<(String, String, String)> = Vec::new();
    for f in rf.t("Folders").unwrap().children.iter() {
        got.push((f.name.clone(), f.t_text("DisplayName").unwrap_or("").to_owned(), f.t_text("FolderClass").unwrap_or("").to_owned()));
    }
    let find = |n: &str| got.iter().find(|(_, d, _)| d == n).unwrap_or_else(|| panic!("{n} listed in {got:?}")).clone();
    for n in [
        "BrokerSubscriptions", "CalendarItemSnapshots", "CalendarSharingCacheCollection", "Common Views", "Deferred Action", "ExchangeSyncData", "FileCollectionCache",
        "Finder", "Folder Memberships", "Freebusy Data", "GraphStore", "GraphEdges", "Inference", "Location", "MailboxAssociations", "MeetingSapces", "O365 Suite Notifications",
        "O365 Suite Storage", "PACE", "DelveNotifications", "ParkedMessages", "PdpProfile", "PdpProfileV2", "PeopleConnect", "PeopleInsights", "Schedule", "ShardRelevancyFolder",
        "Shortcuts", "System", "TemporarySaves", "UserSocialActivityNotifications", "Views", "XrmActivityClientInstrumentation", "XrmActivityServerInstrumentation",
        "XrmActivityStream", "XrmDeletedItems", "XrmInsights", "XrmProjects", "Recoverable Items",
    ] {
        let (el, _, class) = find(n);
        assert_eq!((el.as_str(), class.as_str()), ("Folder", ""), "{n}");
    }
    assert_eq!(find("Sharing").2, "IPF.Note");
    assert_eq!(find("Orion Notes"), ("TasksFolder".to_owned(), "Orion Notes".to_owned(), "IPF.Task".to_owned()));
    assert_eq!(find("Pass-Through Search Results").2, "IPF.StoreItem.PassThroughSearchResults");
    assert_eq!(find("SmsAndChatsSync").2, "IPF.SmsAndChatsSync");
    assert_eq!(find("DefaultFoldersChangeHistory").2, "IPM.DefaultFolderHistoryItem");
    assert_eq!(find("Spooler Queue").0, "SearchFolder");
    // The features Exchange creates when they are first used are not there.
    for n in ["Reminders", "To-Do Search", "Favorites", "My Contacts", "People I Know", "Clutter", "Scheduled", "Conversation History", "Sync Issues", "Tracked Mail Processing", "Calendar Version Store"] {
        assert!(!got.iter().any(|(_, d, _)| d == n), "{n} must not be listed in a fresh mailbox: {got:?}");
    }
    // Every listed folder can be read back by the id the listing gave.
    let ids: Vec<String> = rf.t("Folders").unwrap().children.iter().map(|f| f.t("FolderId").unwrap().attr("Id").unwrap().to_owned()).collect();
    let by_id = ids.iter().map(|i| format!(r#"<t:FolderId Id="{i}"/>"#)).collect::<String>();
    let (g, _) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds>{by_id}</m:FolderIds></m:GetFolder>"#)).await;
    assert!(codes(&g).iter().all(|c| c == "NoError"), "{:?}", codes(&g));
    // The distinguished ids of the new default folders resolve.
    for dn in ["peopleconnect", "inference", "temporarysaves", "orionnotes", "searchfolders", "root", "msgfolderroot"] {
        let (g, _) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{dn}"/></m:FolderIds></m:GetFolder>"#)).await;
        assert_eq!(codes(&g), vec!["NoError"], "{dn}");
    }
    // IMAP and ActiveSync keep their hierarchy: the store lists none of them.
    let a = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    assert!(e.state.store.folders(a.id).await.unwrap().iter().all(|f| f.special.is_none()));
}

/// A
/// second request returns the same folder.
#[tokio::test]
async fn get_folder_creates_the_default_folders_exchange_creates_on_request() {
    let e = env().await;
    let get = |dn: &'static str| {
        let e = &e;
        async move {
            let (d, _) = call(e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{dn}"/></m:FolderIds></m:GetFolder>"#)).await;
            assert_eq!(codes(&d), vec!["NoError"], "{dn}");
            let el = d.children.iter().find(|_| true).map(|_| ()).is_some();
            let _ = el;
            let f = all(&d, "Folders")[0].children[0].clone();
            (f.name.clone(), f.t_text("DisplayName").unwrap().to_owned(), f.t("FolderId").unwrap().attr("Id").unwrap().to_owned())
        }
    };
    let a = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    assert!(e.state.store.folders(a.id).await.unwrap().iter().all(|f| !matches!(f.display_name.as_str(), "Scheduled" | "Clutter")));
    for (dn, name, element) in [("conversationhistory", "Conversation History", "Folder"), ("scheduled", "Scheduled", "Folder"), ("clutter", "Clutter", "Folder"), ("voicemail", "Voice Mail", "SearchFolder")] {
        let first = get(dn).await;
        assert_eq!((first.0.as_str(), first.1.as_str()), (element, name), "{dn}");
        assert_eq!(get(dn).await, first, "{dn} twice");
    }
    // They are ordinary visible folders now (lab: Scheduled and Clutter are listed in the IPM subtree).
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let names: Vec<String> = all(&d, "DisplayName").iter().map(|n| n.trimmed().to_owned()).collect();
    for n in ["Conversation History", "Scheduled", "Clutter"] {
        assert!(names.contains(&n.to_owned()), "{n} in {names:?}");
    }
    // A delegate does not create them in somebody else's mailbox.
    let (_, _, d) = call_as(&e, "bob@example.test", r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="clutter"><t:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:FolderIds></m:GetFolder>"#).await;
    assert_ne!(codes(&d), vec!["NoError"]);
    let b = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    assert!(e.state.store.folders(b.id).await.unwrap().iter().all(|f| f.display_name != "Clutter"));
}

#[tokio::test]
async fn live_folder_shapes_order_and_root() {
    // Pins what the lab (Exchange 15.2.2562.57) returned in analysis/live/ews-ntlm.txt.
    let e = env().await;
    let inbox = folder_id(&e, "inbox").await;
    call(&e, &format!(r#"<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{inbox}"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>zSub</t:DisplayName></t:Folder><t:Folder><t:DisplayName>aSub</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#)).await;
    let (deep, _) = call(&e, r#"<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let names: Vec<String> = all(&deep, "DisplayName").iter().map(|n| n.trimmed().to_owned()).collect();
    // Depth first, siblings sorted by name; children directly after their parent.
    let pos = |n: &str| names.iter().position(|x| x == n).unwrap();
    assert_eq!(names[..2], ["Calendar", "Contacts"], "{names:?}");
    assert_eq!((pos("Inbox") + 1, pos("aSub"), pos("zSub")), (pos("aSub"), pos("aSub"), pos("aSub") + 1), "{names:?}");
    let nested = ["Feeds", "Inbound", "Outbound", "Recipient Cache", "GAL Contacts"];
    let mut top: Vec<&String> = names.iter().filter(|n| !n.ends_with("Sub") && !nested.contains(&n.as_str())).collect();
    let sorted = { let mut t = top.clone(); t.sort_by_key(|n| n.to_lowercase()); t };
    assert_eq!(top.split_off(0), sorted);
    // No IndexedPagingOffset without an IndexedPageFolderView; Default shape without ParentFolderId/FolderClass.
    let rf = first(&deep, "RootFolder");
    assert!(rf.attr("IndexedPagingOffset").is_none() && rf.attr("TotalItemsInView").is_some());
    let cal = first(&deep, "CalendarFolder");
    assert!(cal.t("ParentFolderId").is_none() && cal.t("FolderClass").is_none() && cal.t("UnreadCount").is_none());
    let (paged, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:IndexedPageFolderView MaxEntriesReturned="3" Offset="0" BasePoint="Beginning"/><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let rf = first(&paged, "RootFolder");
    assert_eq!((rf.attr("IndexedPagingOffset"), rf.attr("IncludesLastItemInRange")), (Some("3"), Some("false")));
    // AllProperties adds ParentFolderId, FolderClass, EffectiveRights; root and msgfolderroot have no class,
    // `root` has an empty name; Tasks folders carry UnreadCount, Calendar/Contacts do not.
    let (d, _) = call(&e, r#"<m:GetFolder><m:FolderShape><t:BaseShape>AllProperties</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/><t:DistinguishedFolderId Id="root"/><t:DistinguishedFolderId Id="msgfolderroot"/><t:DistinguishedFolderId Id="tasks"/><t:DistinguishedFolderId Id="publicfoldersroot"/></m:FolderIds></m:GetFolder>"#).await;
    let msgs = all(&d, "GetFolderResponseMessage");
    let inbox_el = first(msgs[0], "Folder");
    assert_eq!(inbox_el.t_text("FolderClass"), Some("IPF.Note"));
    assert!(inbox_el.t("ParentFolderId").is_some() && inbox_el.t("EffectiveRights").is_some());
    let root = first(msgs[1], "Folder");
    assert!(root.t("FolderClass").is_none());
    assert_eq!(root.t("DisplayName").map(|n| n.trimmed()), Some(""));
    let mfr = first(msgs[2], "Folder");
    assert!(mfr.t("FolderClass").is_none());
    assert_eq!(mfr.t_text("DisplayName"), Some("Top of Information Store"));
    assert_eq!(first(msgs[3], "TasksFolder").t_text("UnreadCount"), Some("0"));
    assert_eq!(first(msgs[4], "ResponseCode").trimmed(), "ErrorNoPublicFolderReplicaAvailable");
    assert_eq!(first(msgs[4], "MessageText").trimmed(), "There are no public folder servers available.");
    // Folder ids: garbage and the all-zero id are "malformed".
    let (d, _) = call(&e, r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="AAAAAA=="/></m:ItemIds></m:GetItem>"#).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidIdMalformed"]);
    assert_eq!(first(&d, "MessageText").trimmed(), "Id is malformed.");
}

#[tokio::test]
async fn live_item_default_shapes() {
    // Live capture: Default FindItem/SyncFolderItems omit ItemClass, ParentFolderId, DateTimeReceived, Importance,
    // recipients and InternetMessageId; GetItem Default adds Body (IsTruncated), ResponseObjects and recipients.
    let e = env().await;
    let item = put(&e, FolderRole::Inbox, "shape").await;
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    let m = first(&d, "Message");
    let tags: Vec<&str> = m.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(tags, ["ItemId", "Subject", "Sensitivity", "Size", "DateTimeSent", "DateTimeCreated", "HasAttachments", "IsAssociated", "From", "IsRead"]);
    let id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false }, item.id);
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    let m = first(&d, "Message");
    let tags: Vec<&str> = m.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        tags,
        ["ItemId", "Subject", "Sensitivity", "Body", "Size", "DateTimeSent", "DateTimeCreated", "ResponseObjects", "HasAttachments", "IsAssociated", "ToRecipients", "IsReadReceiptRequested", "From", "IsRead"]
    );
    assert_eq!(m.t("Body").unwrap().attr("IsTruncated"), Some("false"));
}

#[tokio::test]
async fn create_folder_then_sync_hierarchy() {
    let e = env().await;
    let sync = |state: &str| {
        format!(r#"<m:SyncFolderHierarchy><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:SyncFolderId><t:DistinguishedFolderId Id="msgfolderroot"/></m:SyncFolderId>{}</m:SyncFolderHierarchy>"#,
            if state.is_empty() { String::new() } else { format!("<m:SyncState>{state}</m:SyncState>") })
    };
    let (d, _) = call(&e, &sync("")).await;
    let creates = all(&d, "Create");
    assert!(creates.len() >= 10, "{}", creates.len());
    assert!(creates.iter().any(|c| first(c, "DisplayName").trimmed() == "Inbox"));
    assert_eq!(first(&d, "IncludesLastFolderInRange").trimmed(), "true");
    let state = first(&d, "SyncState").trimmed().to_owned();

    // Nothing changed.
    let (d, _) = call(&e, &sync(&state)).await;
    assert!(all(&d, "Create").is_empty() && all(&d, "Update").is_empty() && all(&d, "Delete").is_empty());
    let state = first(&d, "SyncState").trimmed().to_owned();

    let root = folder_id(&e, "msgfolderroot").await;
    let (c, _) = call(&e, &format!(r#"<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{root}"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>Projects</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#)).await;
    assert_eq!(codes(&c), vec!["NoError"]);
    let new_id = first(&c, "FolderId").attr("Id").unwrap().to_owned();
    // Duplicate name.
    let (dup, _) = call(&e, &format!(r#"<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{root}"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>projects</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#)).await;
    assert_eq!(codes(&dup), vec!["ErrorFolderExists"]);

    let (d, _) = call(&e, &sync(&state)).await;
    let creates = all(&d, "Create");
    assert_eq!(creates.len(), 1);
    assert_eq!(first(creates[0], "DisplayName").trimmed(), "Projects");
    assert_eq!(first(creates[0], "FolderId").attr("Id"), Some(new_id.as_str()));
    let state = first(&d, "SyncState").trimmed().to_owned();

    // Rename => Update, delete => Delete.
    let (u, _) = call(&e, &format!(r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{new_id}"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:DisplayName"/><t:Folder><t:DisplayName>Work</t:DisplayName></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#)).await;
    assert_eq!(codes(&u), vec!["NoError"]);
    let (d, _) = call(&e, &sync(&state)).await;
    assert_eq!(all(&d, "Update").len(), 1);
    assert_eq!(first(first(&d, "Update"), "DisplayName").trimmed(), "Work");
    let state = first(&d, "SyncState").trimmed().to_owned();
    let (x, _) = call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{new_id}"/></m:FolderIds></m:DeleteFolder>"#)).await;
    assert_eq!(codes(&x), vec!["NoError"]);
    let (d, _) = call(&e, &sync(&state)).await;
    assert_eq!(all(&d, "Delete").len(), 1);
    assert_eq!(first(first(&d, "Delete"), "FolderId").attr("Id"), Some(new_id.as_str()));
    // Distinguished folders cannot be deleted; bad state is rejected.
    let inbox = folder_id(&e, "inbox").await;
    let (x, _) = call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{inbox}"/></m:FolderIds></m:DeleteFolder>"#)).await;
    assert_eq!(codes(&x), vec!["ErrorDeleteDistinguishedFolder"]);
    let (bad, _) = call(&e, &sync("AAAA")).await;
    assert_eq!(codes(&bad), vec!["ErrorInvalidSyncStateData"]);
}

fn find_item_req(extra_view: &str, restriction: &str, sort: &str) -> String {
    format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape>{extra_view}{restriction}{sort}<m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#)
}

#[tokio::test]
async fn find_item_paging_sort_and_restriction() {
    let e = env().await;
    let a = alice(&e).await;
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    for i in 1..=5 {
        let t = chrono::Utc::now() - chrono::Duration::minutes(100 - i);
        let it = e.state.store.append_message(a.id, inbox.id, &raw_msg(&format!("msg{i}"), "carol@remote.test", "alice@example.test", "hello"), Flags(0), &[], Some(t)).await.unwrap();
        if i == 2 {
            e.state.store.set_flags(a.id, it.id, Flags::SEEN, None).await.unwrap();
        }
    }
    let sort = r#"<m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="item:DateTimeReceived"/></t:FieldOrder></m:SortOrder>"#;
    let (d, _) = call(&e, &find_item_req(r#"<m:IndexedPageItemView MaxEntriesReturned="2" Offset="0" BasePoint="Beginning"/>"#, "", sort)).await;
    assert_eq!(subjects(&d), vec!["msg5", "msg4"]);
    let root = first(&d, "RootFolder");
    assert_eq!(root.attr("TotalItemsInView"), Some("5"));
    assert_eq!(root.attr("IncludesLastItemInRange"), Some("false"));
    assert_eq!(root.attr("IndexedPagingOffset"), Some("2"));
    let (d, _) = call(&e, &find_item_req(r#"<m:IndexedPageItemView MaxEntriesReturned="2" Offset="4" BasePoint="Beginning"/>"#, "", sort)).await;
    assert_eq!(subjects(&d), vec!["msg1"]);
    assert_eq!(first(&d, "RootFolder").attr("IncludesLastItemInRange"), Some("true"));
    // Newest first by default (lab), Default shape has no Body but has IsRead.
    let (d, _) = call(&e, &find_item_req("", "", "")).await;
    assert_eq!(subjects(&d), vec!["msg5", "msg4", "msg3", "msg2", "msg1"]);
    assert!(all(first(&d, "Items"), "Body").is_empty());
    // IsRead == false
    let r = r#"<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="message:IsRead"/><t:FieldURIOrConstant><t:Constant Value="false"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>"#;
    let (d, _) = call(&e, &find_item_req("", r, "")).await;
    assert_eq!(subjects(&d), vec!["msg5", "msg4", "msg3", "msg1"]);
    // Contains on subject, combined with And/Not.
    let r = r#"<m:Restriction><t:And><t:Contains ContainmentMode="Substring" ComparisonMode="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/><t:Constant Value="MSG"/></t:Contains><t:Not><t:IsEqualTo><t:FieldURI FieldURI="item:Subject"/><t:FieldURIOrConstant><t:Constant Value="msg3"/></t:FieldURIOrConstant></t:IsEqualTo></t:Not></t:And></m:Restriction>"#;
    let (d, _) = call(&e, &find_item_req("", r, "")).await;
    assert_eq!(subjects(&d), vec!["msg5", "msg4", "msg2", "msg1"]);
    // Contains on the From address, requiring the sender.
    let r = r#"<m:Restriction><t:Contains ContainmentMode="Substring" ComparisonMode="IgnoreCase"><t:FieldURI FieldURI="message:From"/><t:Constant Value="carol@"/></t:Contains></m:Restriction>"#;
    let (d, _) = call(&e, &find_item_req("", r, "")).await;
    assert_eq!(subjects(&d).len(), 5);
}

#[tokio::test]
async fn get_item_with_mime_content_and_body() {
    let e = env().await;
    let item = put(&e, FolderRole::Inbox, "mime").await;
    let a = alice(&e).await;
    let raw = e.state.store.item_content(&item).await.unwrap();
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let id = crate::ids::encode_item(&ids, item.id);
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let msg = first(&d, "Message");
    let mc = msg.t("MimeContent").unwrap();
    assert_eq!(mc.attr("CharacterSet"), Some("UTF-8"));
    assert_eq!(B64.decode(mc.trimmed()).unwrap(), raw);
    // MimeContent is the first child, then ItemId (XSD order).
    assert_eq!(msg.children[0].name, "MimeContent");
    assert_eq!(msg.children[1].name, "ItemId");
    assert_eq!(msg.t_text("Subject"), Some("mime"));
    assert_eq!(msg.t("Body").unwrap().attr("BodyType"), Some("Text"));
    assert!(msg.t("Body").unwrap().text.contains("body of mime"));
    assert_eq!(msg.t_text("IsRead"), Some("false"));
    assert_eq!(msg.t("From").unwrap().t("Mailbox").unwrap().t_text("EmailAddress"), Some("carol@remote.test"));
    assert_eq!(msg.t("ToRecipients").unwrap().children.len(), 1);
    // HTML request converts the text body.
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:BodyType>HTML</t:BodyType><t:AdditionalProperties><t:FieldURI FieldURI="item:Body"/><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    let msg = first(&d, "Message");
    assert_eq!(msg.t("Body").unwrap().attr("BodyType"), Some("HTML"));
    assert!(msg.t("Body").unwrap().text.contains("<html>"));
    assert!(msg.t("DateTimeReceived").is_none());
}

#[tokio::test]
async fn update_item_is_read_and_change_key() {
    let e = env().await;
    let item = put(&e, FolderRole::Inbox, "upd").await;
    let a = alice(&e).await;
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let id = crate::ids::encode_item(&ids, item.id);
    let ck0 = crate::ids::change_key(&ids.guid, crate::ids::Kind::Item, item.modseq);
    let upd = |ck: &str, read: bool, cats: &str| {
        format!(r#"<m:UpdateItem ConflictResolution="NeverOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}" ChangeKey="{ck}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="message:IsRead"/><t:Message><t:IsRead>{read}</t:IsRead></t:Message></t:SetItemField>{cats}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)
    };
    let cats = r#"<t:SetItemField><t:FieldURI FieldURI="item:Categories"/><t:Message><t:Categories><t:String>Red</t:String><t:String>Blue</t:String></t:Categories></t:Message></t:SetItemField>"#;
    let (d, _) = call(&e, &upd(&ck0, true, cats)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let ck1 = first(&d, "ItemId").attr("ChangeKey").unwrap().to_owned();
    assert_ne!(ck0, ck1);
    let stored = e.state.store.item(a.id, item.id).await.unwrap();
    assert!(stored.flags.contains(Flags::SEEN));
    assert_eq!(stored.keywords, vec!["Red", "Blue"]);
    // A stale change key with NeverOverwrite conflicts.
    let (d, _) = call(&e, &upd(&ck0, false, "")).await;
    assert_eq!(codes(&d), vec!["ErrorIrresolvableConflict"]);
    let (d, _) = call(&e, &upd(&ck1, false, "")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(!e.state.store.item(a.id, item.id).await.unwrap().flags.contains(Flags::SEEN));
}

#[tokio::test]
async fn move_copy_and_delete_item() {
    let e = env().await;
    let a = alice(&e).await;
    let item = put(&e, FolderRole::Inbox, "mv").await;
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let id = crate::ids::encode_item(&ids, item.id);
    let drafts = folder_id(&e, "drafts").await;
    let (d, _) = call(&e, &format!(r#"<m:MoveItem><m:ToFolderId><t:FolderId Id="{drafts}"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:MoveItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let moved_id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let dr = e.state.store.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    assert_eq!(e.state.store.items(a.id, dr.id).await.unwrap().len(), 1);
    let (d, _) = call(&e, &format!(r#"<m:CopyItem><m:ToFolderId><t:DistinguishedFolderId Id="inbox"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{moved_id}"/></m:ItemIds></m:CopyItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let copy_id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    assert_ne!(copy_id, moved_id);
    // SoftDelete / MoveToDeletedItems go to Deleted Items, HardDelete removes.
    let (d, _) = call(&e, &format!(r#"<m:DeleteItem DeleteType="MoveToDeletedItems"><m:ItemIds><t:ItemId Id="{moved_id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let del = e.state.store.folder_by_role(a.id, FolderRole::DeletedItems).await.unwrap();
    assert_eq!(e.state.store.items(a.id, del.id).await.unwrap().len(), 1);
    // The move gave the item a new id; the one from before names nothing any more.
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{moved_id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorItemNotFound"]);
    let moved_id = crate::ids::encode_stamped(&ids, crate::ids::Kind::Item, e.state.store.items(a.id, del.id).await.unwrap()[0].id, crate::ids::stamp_of(e.state.store.items(a.id, del.id).await.unwrap()[0].created_modseq), &[]);
    let (d, _) = call(&e, &format!(r#"<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{copy_id}"/><t:ItemId Id="{moved_id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError", "NoError"]);
    assert!(e.state.store.items(a.id, del.id).await.unwrap().is_empty());
    let (d, _) = call(&e, &format!(r#"<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{copy_id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorItemNotFound"]);
}

/// Exchange (lab, reatest2): `recoverableitems*` distinguished folders; SoftDelete keeps the item in Deletions, HardDelete destroys
/// it, a delete inside Recoverable Items destroys it, MoveItem out of Deletions recovers the item, MoveToDeletedItems on an item in
/// Deletions moves it to Deleted Items, EmptyFolder follows DeleteType.
#[tokio::test]
async fn recoverable_items_folders_soft_hard_delete_and_recovery() {
    let e = env().await;
    let a = alice(&e).await;
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let id_of = |i: &ex_store::Item| crate::ids::encode_item(&ids, i.id);
    let (r1, r2, r3, r4) = (put(&e, FolderRole::Inbox, "ri1").await, put(&e, FolderRole::Inbox, "ri2").await, put(&e, FolderRole::Inbox, "ri3").await, put(&e, FolderRole::Inbox, "ri4").await);
    let del = |dt: &str, i: &ex_store::Item| format!(r#"<m:DeleteItem DeleteType="{dt}"><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:DeleteItem>"#, id_of(i));
    let find = |f: &str| format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="{f}"/></m:ParentFolderIds></m:FindItem>"#);

    let (d, _) = call(&e, &del("SoftDelete", &r1)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, &del("HardDelete", &r2)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(e.state.store.item(a.id, r2.id).await.is_err(), "HardDelete destroys the item");
    let (d, _) = call(&e, &find("recoverableitemsdeletions")).await;
    assert_eq!(subjects(&d), vec!["ri1"]);
    let (d, _) = call(&e, &find("inbox")).await;
    assert_eq!(subjects(&d), vec!["ri4", "ri3"]);

    // The folders: root with its children, Deletions with the count.
    let (d, _) = call(
        &e,
        r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="recoverableitemsroot"/><t:DistinguishedFolderId Id="recoverableitemsdeletions"/><t:DistinguishedFolderId Id="recoverableitemspurges"/><t:DistinguishedFolderId Id="recoverableitemsversions"/></m:FolderIds></m:GetFolder>"#,
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"; 4]);
    let folders = all(&d, "Folder");
    assert_eq!(folders[0].t_text("DisplayName"), Some("Recoverable Items"));
    assert_eq!(folders[0].t_text("ChildFolderCount"), Some("3"));
    assert_eq!(folders[1].t_text("DisplayName"), Some("Deletions"));
    assert_eq!(folders[1].t_text("TotalCount"), Some("1"));
    assert_eq!(folders[2].t_text("TotalCount"), Some("0"));
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/></t:AdditionalProperties></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="recoverableitemsroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    assert_eq!(all(&d, "DisplayName").iter().map(|n| n.trimmed()).collect::<Vec<_>>(), vec!["Deletions", "Purges", "Versions"]);
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/></t:AdditionalProperties></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="root"/></m:ParentFolderIds></m:FindFolder>"#).await;
    assert!(all(&d, "DisplayName").iter().any(|n| n.trimmed() == "Recoverable Items"));
    // The dumpster's folders cannot be deleted, renamed or moved into.
    let ri = first(&call(&e, r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="recoverableitemsdeletions"/></m:FolderIds></m:GetFolder>"#).await.0, "FolderId").attr("Id").unwrap().to_owned();
    let (d, _) = call(&e, &format!(r#"<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{ri}"/></m:FolderIds></m:DeleteFolder>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorDeleteDistinguishedFolder"]);

    // The item in Deletions is addressable by its id; recovery is a MoveItem out of Deletions.
    let (d, _) = call(&e, &format!(r#"<m:MoveItem><m:ToFolderId><t:DistinguishedFolderId Id="drafts"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:MoveItem>"#, id_of(&r1))).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, &find("recoverableitemsdeletions")).await;
    assert!(subjects(&d).is_empty());
    let (d, _) = call(&e, &find("drafts")).await;
    assert_eq!(subjects(&d), vec!["ri1"]);

    // Soft delete again; inside Deletions a SoftDelete destroys the item (no Purges entry).
    call(&e, &del("SoftDelete", &r1)).await;
    let (d, _) = call(&e, &del("SoftDelete", &r1)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(e.state.store.item(a.id, r1.id).await.is_err());
    assert!(e.state.store.dumpster_items(a.id, ex_store::DumpsterFolder::Purges).await.unwrap().is_empty());

    // MoveToDeletedItems on an item in Deletions moves it to Deleted Items; on one already there it keeps it there.
    call(&e, &del("SoftDelete", &r3)).await;
    let (d, _) = call(&e, &del("MoveToDeletedItems", &r3)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let deleted = e.state.store.folder_by_role(a.id, FolderRole::DeletedItems).await.unwrap();
    assert_eq!(e.state.store.item(a.id, r3.id).await.unwrap().folder_id, deleted.id);
    let (d, _) = call(&e, &del("MoveToDeletedItems", &r3)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(e.state.store.item(a.id, r3.id).await.unwrap().folder_id, deleted.id);

    // EmptyFolder: SoftDelete keeps the items in Deletions, HardDelete destroys them.
    let inbox = folder_id(&e, "inbox").await;
    let empty = |dt: &str| format!(r#"<m:EmptyFolder DeleteType="{dt}" DeleteSubFolders="false"><m:FolderIds><t:FolderId Id="{inbox}"/></m:FolderIds></m:EmptyFolder>"#);
    let (d, _) = call(&e, &empty("SoftDelete")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(e.state.store.item(a.id, r4.id).await.unwrap().folder_id, e.state.store.dumpster_folder(a.id, ex_store::DumpsterFolder::Deletions).await.unwrap().id);
    let r5 = put(&e, FolderRole::Inbox, "ri5").await;
    let (d, _) = call(&e, &empty("HardDelete")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(e.state.store.item(a.id, r5.id).await.is_err());
}

/// An associated item can only be hard deleted (`DeleteItem.ExecuteCommandValidations`).
#[tokio::test]
async fn deleting_an_associated_item_needs_hard_delete() {
    let e = env().await;
    let a = alice(&e).await;
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let fai = e.state.store.append_message(a.id, inbox.id, &raw_msg("fai", "carol@remote.test", "alice@example.test", "x"), Flags::ASSOCIATED, &[], None).await.unwrap();
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let id = crate::ids::encode_item(&ids, fai.id);
    for dt in ["SoftDelete", "MoveToDeletedItems"] {
        let (d, _) = call(&e, &format!(r#"<m:DeleteItem DeleteType="{dt}"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:DeleteItem>"#)).await;
        assert_eq!(codes(&d), vec!["ErrorInvalidOperation"]);
    }
    let (d, _) = call(&e, &format!(r#"<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:DeleteItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
}

/// Creating over the ProhibitSendReceive limit and sending over the ProhibitSend limit fail with ErrorQuotaExceeded.
#[tokio::test]
async fn quota_limits_map_to_error_quota_exceeded() {
    let e = env().await;
    let a = alice(&e).await;
    put(&e, FolderRole::Inbox, "fill").await;
    let s = &e.state.store;
    let set = |k: &'static str, v: &'static str| async move { s.set_attr(a.id, k, v, ex_store::Source::Local).await.unwrap() };
    set("quota.use_database_defaults", "false").await;
    set("quota.issue_warning", "1").await;
    set("quota.prohibit_send", "2").await;
    set("quota.prohibit_send_receive", "3").await;
    let save = format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items>{}</m:Items></m:CreateItem>"#, message_xml("draft", "bob@example.test", ""));
    let send = format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items>{}</m:Items></m:CreateItem>"#, message_xml("out", "bob@example.test", ""));
    let (d, _) = call(&e, &save).await;
    assert_eq!(codes(&d), vec!["ErrorQuotaExceeded"]);
    let (d, _) = call(&e, &send).await;
    assert_eq!(codes(&d), vec!["ErrorQuotaExceeded"]);
    // Between the two limits the owner may still write, but not send.
    set("quota.prohibit_send_receive", "1000000").await;
    let (d, _) = call(&e, &save).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, &send).await;
    assert_eq!(codes(&d), vec!["ErrorQuotaExceeded"]);
}

#[tokio::test]
async fn sync_folder_items_initial_and_incremental() {
    let e = env().await;
    let a = alice(&e).await;
    for i in 1..=3 {
        put(&e, FolderRole::Inbox, &format!("s{i}")).await;
    }
    let sync = |state: &str, max: u32| {
        format!(r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="inbox"/></m:SyncFolderId>{}<m:MaxChangesReturned>{max}</m:MaxChangesReturned></m:SyncFolderItems>"#,
            if state.is_empty() { String::new() } else { format!("<m:SyncState>{state}</m:SyncState>") })
    };
    // Paged initial sync.
    let (d, _) = call(&e, &sync("", 2)).await;
    assert_eq!(all(&d, "Create").len(), 2);
    assert_eq!(first(&d, "IncludesLastItemInRange").trimmed(), "false");
    let state = first(&d, "SyncState").trimmed().to_owned();
    let (d, _) = call(&e, &sync(&state, 2)).await;
    assert_eq!(all(&d, "Create").len(), 1);
    assert_eq!(first(&d, "IncludesLastItemInRange").trimmed(), "true");
    let state = first(&d, "SyncState").trimmed().to_owned();
    // Unchanged.
    let (d, _) = call(&e, &sync(&state, 10)).await;
    assert!(all(&d, "Create").is_empty() && all(&d, "Delete").is_empty() && all(&d, "Update").is_empty());
    assert_eq!(first(&d, "IncludesLastItemInRange").trimmed(), "true");
    let state = first(&d, "SyncState").trimmed().to_owned();
    // New message + flag change + delete.
    let new = put(&e, FolderRole::Inbox, "s4").await;
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let items = e.state.store.items(a.id, inbox.id).await.unwrap();
    e.state.store.set_flags(a.id, items[0].id, Flags::SEEN, None).await.unwrap();
    e.state.store.delete_item(a.id, items[1].id).await.unwrap();
    let (d, _) = call(&e, &sync(&state, 10)).await;
    assert_eq!(all(&d, "Create").len(), 1);
    assert_eq!(all(&d, "Update").len(), 1);
    assert_eq!(all(&d, "Delete").len(), 1);
    let created = first(first(&d, "Create"), "ItemId").attr("Id").unwrap().to_owned();
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    assert_eq!(created, crate::ids::encode_stamped(&ids, crate::ids::Kind::Item, new.id, crate::ids::stamp_of(new.created_modseq), &[]));
    // State from another folder is rejected.
    let state = first(&d, "SyncState").trimmed().to_owned();
    let other = format!(r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="drafts"/></m:SyncFolderId><m:SyncState>{state}</m:SyncState><m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>"#);
    let (d, _) = call(&e, &other).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidSyncStateData"]);
}

pub(crate) fn message_xml(subject: &str, to: &str, extra: &str) -> String {
    format!(r#"<t:Message><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">Hello there</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>{to}</t:EmailAddress></t:Mailbox></t:ToRecipients>{extra}</t:Message>"#)
}

#[tokio::test]
async fn create_item_send_and_save_copy_to_local_user() {
    let e = env().await;
    let a = alice(&e).await;
    let b = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let (d, _) = call(&e, &format!(r#"<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId><m:Items>{}</m:Items></m:CreateItem>"#, message_xml("Greetings", "bob@example.test", ""))).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let inbox = e.state.store.folder_by_role(b.id, FolderRole::Inbox).await.unwrap();
    let got = e.state.store.items(b.id, inbox.id).await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].subject, "Greetings");
    assert_eq!(got[0].from_addr, "alice@example.test");
    let sent = e.state.store.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
    let copy = e.state.store.items(a.id, sent.id).await.unwrap();
    assert_eq!(copy.len(), 1);
    assert!(copy[0].flags.contains(Flags::SEEN));
    // SendOnly leaves no copy.
    let (d, _) = call(&e, &format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items>{}</m:Items></m:CreateItem>"#, message_xml("Second", "bob@example.test", ""))).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(e.state.store.items(a.id, sent.id).await.unwrap().len(), 1);
    assert_eq!(e.state.store.items(b.id, inbox.id).await.unwrap().len(), 2);
    // Sending as somebody else is refused.
    let (d, _) = call(&e, &format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items>{}</m:Items></m:CreateItem>"#, message_xml("Spoof", "bob@example.test", "<t:From><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></t:From>"))).await;
    assert_eq!(codes(&d), vec!["ErrorSendAsDenied"]);
}

/// A Sender header in MimeContent neither speaks for the message nor gets past a delivery restriction, and is not
/// delivered (lab 2026-12-24: CreateItem SendAndSaveCopy with From self and another Sender goes out without it).
#[tokio::test]
async fn a_sender_header_in_mime_content_never_decides() {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    let carol = e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let create = |head: &str| {
        let mime = format!("{head}To: bob@example.test\r\nSubject: m\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nx\r\n");
        format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:MimeContent CharacterSet="UTF-8">{}</t:MimeContent></t:Message></m:Items></m:CreateItem>"#, B64.encode(mime))
    };
    let forged = "From: alice@example.test\r\nSender: carol@example.test\r\n";
    let (d, _) = call(&e, &create(forged)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let got = e.state.store.items(bob.id, inbox.id).await.unwrap();
    let raw = String::from_utf8(e.state.store.item_content(&got[0]).await.unwrap()).unwrap();
    assert!(raw.contains("From: Alice <alice@example.test>") && !raw.contains("Sender:") && !raw.contains("carol"), "{raw}");
    // Only carol may write to bob: naming her as the Sender does not make the message hers.
    e.state.store.set_attr(bob.id, ex_store::attrs::ACCEPT_SENDERS, &format!("account:{}", carol.id), ex_store::Source::Local).await.unwrap();
    let before = e.state.store.items(bob.id, inbox.id).await.unwrap().len();
    let (d, _) = call(&e, &create(forged)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(e.state.store.items(bob.id, inbox.id).await.unwrap().len(), before);
    // A Sender alone is read as the From, which needs the right to send as it.
    let (d, _) = call(&e, &create("Sender: carol@example.test\r\n")).await;
    assert_eq!(codes(&d), vec!["ErrorSendAsDenied"]);
}

#[tokio::test]
async fn ndr_from_mime_content_is_a_report_message() {
    let e = env().await;
    let a = alice(&e).await;
    let raw = "From: Microsoft Outlook <MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@example.test>\r\nTo: alice@example.test\r\nSubject: Undeliverable: test2\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/report; report-type=delivery-status;\r\n\tboundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nDelivery has failed.\r\n\
--b\r\nContent-Type: message/delivery-status\r\n\r\nReporting-MTA: dns;mail.example.test\r\n\r\nFinal-Recipient: rfc822;ghost@example.test\r\nAction: failed\r\nStatus: 5.1.10\r\n\r\n\
--b\r\nContent-Type: text/rfc822-headers\r\n\r\nFrom: alice@example.test\r\nTo: ghost@example.test\r\nSubject: test2\r\n\r\n--b--\r\n";
    let (d, _) = call(&e, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="inbox"/></m:SavedItemFolderId><m:Items><t:Message><t:MimeContent CharacterSet="UTF-8">{}</t:MimeContent></t:Message></m:Items></m:CreateItem>"#, B64.encode(raw))).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    assert_eq!(e.state.store.items(a.id, inbox.id).await.unwrap()[0].item_class, "REPORT.IPM.Note.NDR");
    let (_, text) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:ItemClass"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert!(text.contains("<t:Message>") && text.contains("<t:ItemClass>REPORT.IPM.Note.NDR</t:ItemClass>"), "{text}");
}

#[tokio::test]
async fn create_item_mime_content_draft_then_send_item() {
    let e = env().await;
    let a = alice(&e).await;
    let b = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let raw = "From: alice@example.test\r\nTo: bob@example.test\r\nSubject: From MIME\r\n\r\nraw body\r\n";
    let (d, _) = call(&e, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message><t:MimeContent CharacterSet="UTF-8">{}</t:MimeContent></t:Message></m:Items></m:CreateItem>"#, B64.encode(raw))).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let drafts = e.state.store.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    let items = e.state.store.items(a.id, drafts.id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].flags.contains(Flags::DRAFT));
    // Edit the draft's subject and body.
    let (d, _) = call(&e, &format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>Edited</t:Subject></t:Message></t:SetItemField><t:SetItemField><t:FieldURI FieldURI="item:Body"/><t:Message><t:Body BodyType="HTML">&lt;p&gt;new&lt;/p&gt;</t:Body></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let ck = first(&d, "ItemId").attr("ChangeKey").unwrap().to_owned();
    let items = e.state.store.items(a.id, drafts.id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "Edited");
    assert!(items[0].flags.contains(Flags::DRAFT));
    let raw = String::from_utf8_lossy(&e.state.store.item_content(&items[0]).await.unwrap()).into_owned();
    assert!(raw.contains("<p>new</p>"), "{raw}");
    // Send it, saving to Sent Items.
    // Lab: SendItem is a write operation and needs the ChangeKey (ErrorChangeKeyRequiredForWriteOperations).
    let (d, _) = call(&e, &format!(r#"<m:SendItem SaveItemToFolder="true"><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:SendItem>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorChangeKeyRequiredForWriteOperations"]);
    assert_eq!(first(&d, "MessageText").trimmed(), "ChangeKey is required for this operation.");
    let ck = ck.clone();
    let (d, _) = call(&e, &format!(r#"<m:SendItem SaveItemToFolder="true"><m:ItemIds><t:ItemId Id="{id}" ChangeKey="{ck}"/></m:ItemIds><m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId></m:SendItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(e.state.store.items(a.id, drafts.id).await.unwrap().is_empty());
    let sent = e.state.store.folder_by_role(a.id, FolderRole::SentItems).await.unwrap();
    let s = e.state.store.items(a.id, sent.id).await.unwrap();
    assert_eq!(s.len(), 1);
    assert!(!s[0].flags.contains(Flags::DRAFT));
    let inbox = e.state.store.folder_by_role(b.id, FolderRole::Inbox).await.unwrap();
    assert_eq!(e.state.store.items(b.id, inbox.id).await.unwrap()[0].subject, "Edited");
}

#[tokio::test]
async fn invalid_and_foreign_ids() {
    let e = env().await;
    let get = |id: &str| format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (d, _) = call(&e, &get("not-base64!!")).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidIdMalformed"]);
    assert_eq!(first(&d, "GetItemResponseMessage").attr("ResponseClass"), Some("Error"));
    let (d, _) = call(&e, &get("AAMkAAAA")).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidIdMalformed"]);
    let (d, _) = call(&e, &get("")).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidIdEmpty"]);
    // An id of bob's mailbox used by alice.
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let bf = e.state.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let bi = e.state.store.append_message(bob.id, bf.id, &raw_msg("secret", "x@y.test", "bob@example.test", "b"), Flags(0), &[], None).await.unwrap();
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("bob@example.test"), address: "bob@example.test".into(), smtp_based: false };
    let (d, _) = call(&e, &get(&crate::ids::encode_item(&ids, bi.id))).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    // Same numbers in alice's mailbox do not exist.
    let a_ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false };
    let (d, _) = call(&e, &get(&crate::ids::encode_item(&a_ids, bi.id))).await;
    assert_eq!(codes(&d), vec!["ErrorItemNotFound"]);
}

#[tokio::test]
async fn subscribe_and_get_events() {
    let e = env().await;
    let a = alice(&e).await;
    let (s, _) = call(&e, r#"<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds><t:EventTypes><t:EventType>NewMailEvent</t:EventType><t:EventType>ModifiedEvent</t:EventType><t:EventType>DeletedEvent</t:EventType></t:EventTypes><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#).await;
    assert_eq!(codes(&s), vec!["NoError"]);
    let sub = first(&s, "SubscriptionId").trimmed().to_owned();
    let wm = first(&s, "Watermark").trimmed().to_owned();
    let get = |wm: &str, sub: &str| format!(r#"<m:GetEvents><m:SubscriptionId>{sub}</m:SubscriptionId><m:Watermark>{wm}</m:Watermark></m:GetEvents>"#);
    let (d, _) = call(&e, &get(&wm, &sub)).await;
    assert_eq!(all(&d, "StatusEvent").len(), 1);
    assert_eq!(first(&d, "MoreEvents").trimmed(), "false");
    let item = deliver(&e, "ping").await;
    let (d, _) = call(&e, &get(&wm, &sub)).await;
    let n = first(&d, "NewMailEvent");
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    assert_eq!(n.t("ItemId").unwrap().attr("Id"), Some(crate::ids::item_id(&ids, &item).as_str()));
    assert!(n.t("ParentFolderId").is_some() && n.t("TimeStamp").is_some());
    assert_eq!(first(&d, "PreviousWatermark").trimmed(), wm);
    let wm2 = n.t_text("Watermark").unwrap().to_owned();
    // Past the event: only a status event; then a modification and a deletion.
    let (d, _) = call(&e, &get(&wm2, &sub)).await;
    assert_eq!(all(&d, "StatusEvent").len(), 1);
    assert!(all(&d, "NewMailEvent").is_empty());
    e.state.store.set_flags(a.id, item.id, Flags::SEEN, None).await.unwrap();
    let (d, _) = call(&e, &get(&wm2, &sub)).await;
    assert_eq!(all(&d, "ModifiedEvent").len(), 1);
    // A hard delete; one into Recoverable Items is a move (tests_move_events).
    e.state.store.purge_item(a.id, item.id).await.unwrap();
    let (d, _) = call(&e, &get(&wm2, &sub)).await;
    assert_eq!(all(&d, "DeletedEvent").len(), 1);
    // Bad inputs.
    let (d, _) = call(&e, &get("garbage", &sub)).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidWatermark"]);
    let (d, _) = call(&e, &get(&wm, "nonexistent")).await;
    assert_eq!(codes(&d), vec!["ErrorSubscriptionNotFound"]);
    // Another user cannot use the subscription.
    let (_, _, other) = call_as(&e, "bob@example.test", &get(&wm, &sub)).await;
    assert_eq!(codes(&other), vec!["ErrorInvalidSubscription"]);
    // Unsubscribe.
    let (d, _) = call(&e, &format!(r#"<m:Unsubscribe><m:SubscriptionId>{sub}</m:SubscriptionId></m:Unsubscribe>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, &get(&wm, &sub)).await;
    assert_eq!(codes(&d), vec!["ErrorSubscriptionNotFound"]);
    // Validation.
    let (d, _) = call(&e, r#"<m:Subscribe><m:PullSubscriptionRequest><t:EventTypes><t:EventType>NewMailEvent</t:EventType></t:EventTypes><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidSubscriptionRequest"]);
}

#[tokio::test]
async fn streaming_events_deliver_new_mail() {
    use http_body_util::BodyExt;
    let e = env().await;
    let (s, _) = call(&e, r#"<m:Subscribe><m:StreamingSubscriptionRequest SubscribeToAllFolders="true"><t:EventTypes><t:EventType>NewMailEvent</t:EventType></t:EventTypes></m:StreamingSubscriptionRequest></m:Subscribe>"#).await;
    let sub = first(&s, "SubscriptionId").trimmed().to_owned();
    crate::ops::notify::HEARTBEAT_MS.store(200, std::sync::atomic::Ordering::Relaxed);
    let req = Request::builder()
        .method("POST")
        .uri("/EWS/Exchange.asmx")
        .header("authorization", basic("alice@example.test", PW))
        .header("content-type", "text/xml; charset=utf-8")
        .body(Body::from(envelope(Some("Exchange2013_SP1"), &format!(r#"<m:GetStreamingEvents><m:SubscriptionIds><t:SubscriptionId>{sub}</t:SubscriptionId></m:SubscriptionIds><m:ConnectionTimeout>1</m:ConnectionTimeout></m:GetStreamingEvents>"#))))
        .unwrap();
    let resp = handle(e.state.clone(), req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let mut next = async || -> String {
        let f = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame()).await.expect("timeout").expect("stream ended").unwrap();
        String::from_utf8_lossy(&f.into_data().unwrap()).into_owned()
    };
    let first_chunk = next().await;
    assert!(first_chunk.contains("<m:ConnectionStatus>OK</m:ConnectionStatus>"), "{first_chunk}");
    assert!(first_chunk.contains("MajorBuildNumber=\"2562\""));
    deliver(&e, "streamed").await;
    let mut got = String::new();
    for _ in 0..10 {
        let c = next().await;
        if c.contains("NewMailEvent") {
            got = c;
            break;
        }
    }
    assert!(got.contains("<t:NewMailEvent>") && got.contains("<m:Notifications>"), "{got}");
}

#[tokio::test]
async fn attachments_create_get_delete() {
    let e = env().await;
    let a = alice(&e).await;
    let att = |name: &str, data: &str| format!(r#"<t:FileAttachment><t:Name>{name}</t:Name><t:ContentType>text/plain</t:ContentType><t:Content>{}</t:Content></t:FileAttachment>"#, B64.encode(data));
    let (d, _) = call(&e, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items>{}</m:Items></m:CreateItem>"#, message_xml("With file", "bob@example.test", &format!("<t:Attachments>{}</t:Attachments>", att("a.txt", "AAA"))))).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let get = |id: &str| format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let (d, _) = call(&e, &get(&id)).await;
    let msg = first(&d, "Message");
    assert_eq!(msg.t_text("HasAttachments"), Some("true"));
    let fa = first(msg, "FileAttachment");
    assert_eq!(fa.t_text("Name"), Some("a.txt"));
    assert_eq!(fa.t_text("Size"), Some("3"));
    let att_id = fa.t("AttachmentId").unwrap().attr("Id").unwrap().to_owned();
    let (g, _) = call(&e, &format!(r#"<m:GetAttachment><m:AttachmentIds><t:AttachmentId Id="{att_id}"/></m:AttachmentIds></m:GetAttachment>"#)).await;
    assert_eq!(codes(&g), vec!["NoError"]);
    assert_eq!(B64.decode(first(&g, "Content").trimmed()).unwrap(), b"AAA");
    // Add a second attachment: the response names the (possibly new) root item.
    let (c, _) = call(&e, &format!(r#"<m:CreateAttachment><m:ParentItemId Id="{id}"/><m:Attachments>{}</m:Attachments></m:CreateAttachment>"#, att("b.txt", "BBBB"))).await;
    assert_eq!(codes(&c), vec!["NoError"], "{c:?}");
    let new_att = first(&c, "AttachmentId");
    let root = new_att.attr("RootItemId").unwrap().to_owned();
    let (d, _) = call(&e, &get(&root)).await;
    assert_eq!(all(first(&d, "Message"), "FileAttachment").len(), 2);
    let (g, _) = call(&e, &format!(r#"<m:GetAttachment><m:AttachmentIds><t:AttachmentId Id="{}"/></m:AttachmentIds></m:GetAttachment>"#, new_att.attr("Id").unwrap())).await;
    assert_eq!(B64.decode(first(&g, "Content").trimmed()).unwrap(), b"BBBB");
    // The message keeps its ItemId (and its row) when attachments change.
    assert_eq!(root, id);
    let drafts = e.state.store.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    let before = e.state.store.items(a.id, drafts.id).await.unwrap();
    assert_eq!(before.len(), 1);
    // Delete the first one: the old attachment id still resolves because the item id did not change.
    let (x, _) = call(&e, &format!(r#"<m:DeleteAttachment><m:AttachmentIds><t:AttachmentId Id="{att_id}"/></m:AttachmentIds></m:DeleteAttachment>"#)).await;
    assert_eq!(codes(&x), vec!["NoError"]);
    let new_root = first(&x, "RootItemId").attr("RootItemId").unwrap().to_owned();
    assert_eq!(new_root, id);
    let after = e.state.store.items(a.id, drafts.id).await.unwrap();
    assert_eq!((after.len(), after[0].id, after[0].uid), (1, before[0].id, before[0].uid));
    assert!(after[0].modseq > before[0].modseq);
    let (d, _) = call(&e, &get(&new_root)).await;
    let atts = all(first(&d, "Message"), "FileAttachment");
    assert_eq!(atts.len(), 1);
    assert_eq!(atts[0].t_text("Name"), Some("b.txt"));
}

#[tokio::test]
async fn calendar_contacts_and_availability() {
    let e = env().await;
    let ev = |subj: &str, s: &str, en: &str, status: &str| {
        format!(r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>{subj}</t:Subject><t:Start>{s}</t:Start><t:End>{en}</t:End><t:Location>Room 1</t:Location><t:LegacyFreeBusyStatus>{status}</t:LegacyFreeBusyStatus></t:CalendarItem></m:Items></m:CreateItem>"#)
    };
    let (d, _) = call(&e, &ev("Standup", "2030-05-01T09:00:00Z", "2030-05-01T09:30:00Z", "Busy")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    call(&e, &ev("Lunch", "2030-05-03T12:00:00Z", "2030-05-03T13:00:00Z", "Free")).await;
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    let c = first(&d, "CalendarItem");
    assert_eq!(c.t_text("Subject"), Some("Standup"));
    assert_eq!(c.t_text("Start"), Some("2030-05-01T09:00:00Z"));
    assert_eq!(c.t_text("Location"), Some("Room 1"));
    assert_eq!(c.t_text("CalendarItemType"), Some("Single"));
    // CalendarView.
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:CalendarView StartDate="2030-05-01T00:00:00Z" EndDate="2030-05-02T00:00:00Z"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>"#).await;
    assert_eq!(subjects(&d), vec!["Standup"]);
    // Availability for bob's view of alice.
    let (_, _, d) = call_as(&e, "bob@example.test", r#"<m:GetUserAvailabilityRequest><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>11</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>-60</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>3</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>alice@example.test</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData><t:MailboxData><t:Email><t:Address>nobody@example.test</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-05-01T08:00:00</t:StartTime><t:EndTime>2030-05-01T12:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>30</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>DetailedMerged</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>"#.replace("GetUserAvailabilityRequest", "GetUserAvailability").as_str()).await;
    let resp = all(&d, "FreeBusyResponse");
    assert_eq!(resp.len(), 2);
    // The request zone has daylight time in May (UTC = local - 60 min), so 09:00Z is 10:00 local: slot 4.
    assert_eq!(first(resp[0], "MergedFreeBusy").trimmed(), "00002000");
    assert_eq!(first(resp[0], "BusyType").trimmed(), "Busy");
    // Bob has no entry on alice's calendar: the free/busy fallback gives the simple view, no details.
    assert_eq!(first(resp[0], "FreeBusyViewType").trimmed(), "FreeBusyMerged");
    assert!(all(resp[0], "CalendarEventDetails").is_empty());
    assert_eq!(first(resp[1], "ResponseCode").trimmed(), "ErrorMailRecipientNotFound");
    // Contacts: create, find, resolve.
    let (d, _) = call(&e, r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items><t:Contact><t:GivenName>Zed</t:GivenName><t:Surname>Zebra</t:Surname><t:EmailAddresses><t:Entry Key="EmailAddress1">zed@zoo.test</t:Entry></t:EmailAddresses><t:CompanyName>Zoo</t:CompanyName></t:Contact></m:Items></m:CreateItem>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let cid = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{cid}"/></m:ItemIds></m:GetItem>"#)).await;
    let c = first(&d, "Contact");
    assert_eq!(c.t_text("GivenName"), Some("Zed"));
    assert_eq!(c.t("CompleteName").unwrap().t_text("FullName"), Some("Zed Zebra"));
    assert_eq!(c.t("EmailAddresses").unwrap().t("Entry").unwrap().trimmed(), "zed@zoo.test");
    let (d, _) = call(&e, r#"<m:ResolveNames ReturnFullContactData="false" SearchScope="ActiveDirectoryContacts"><m:UnresolvedEntry>zed</m:UnresolvedEntry></m:ResolveNames>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(first(&d, "EmailAddress").trimmed(), "zed@zoo.test");
    let (d, _) = call(&e, r#"<m:ResolveNames ReturnFullContactData="false" SearchScope="ActiveDirectory"><m:UnresolvedEntry>bob</m:UnresolvedEntry></m:ResolveNames>"#).await;
    assert_eq!(first(&d, "EmailAddress").trimmed(), "bob@example.test");
    let (d, _) = call(&e, r#"<m:ResolveNames ReturnFullContactData="false" SearchScope="ActiveDirectory"><m:UnresolvedEntry>nosuchperson</m:UnresolvedEntry></m:ResolveNames>"#).await;
    assert_eq!(codes(&d), vec!["ErrorNameResolutionNoResults"]);
    // Contact field update through UpdateItem.
    let (d, _) = call(&e, &format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{cid}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="contacts:JobTitle"/><t:Contact><t:JobTitle>Keeper</t:JobTitle></t:Contact></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{cid}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(first(&d, "Contact").t_text("JobTitle"), Some("Keeper"));
}

#[tokio::test]
async fn oof_convert_id_and_misc() {
    let e = env().await;
    // Live capture: the wire elements are GetUserOofSettingsRequest / SetUserOofSettingsRequest, and Duration is
    // present even when the OOF is disabled and unscheduled (the current hour plus 24 hours).
    let (d, _) = call(&e, r#"<m:GetUserOofSettingsRequest><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>"#).await;
    assert_eq!(first(&d, "OofState").trimmed(), "Disabled");
    assert!(first(&d, "StartTime").trimmed().ends_with(":00:00Z") && !first(&d, "EndTime").trimmed().is_empty());
    let (d, _) = call(&e, r#"<m:SetUserOofSettings><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Enabled</t:OofState><t:ExternalAudience>All</t:ExternalAudience><t:InternalReply><t:Message>Away</t:Message></t:InternalReply><t:ExternalReply><t:Message>Away ext</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettings>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, r#"<m:GetUserOofSettings><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox></m:GetUserOofSettings>"#).await;
    assert_eq!(first(&d, "OofState").trimmed(), "Enabled");
    assert_eq!(first(first(&d, "InternalReply"), "Message").trimmed(), "Away");
    // Bob's OOF is separate.
    let (_, _, d) = call_as(&e, "bob@example.test", r#"<m:GetUserOofSettings><t:Mailbox><t:Address>bob@example.test</t:Address></t:Mailbox></m:GetUserOofSettings>"#).await;
    assert_eq!(first(&d, "OofState").trimmed(), "Disabled");
    // ConvertId round trip EwsId -> HexEntryId -> EwsId.
    let id = folder_id(&e, "inbox").await;
    let conv = |fmt: &str, dest: &str, id: &str| format!(r#"<m:ConvertId DestinationFormat="{dest}"><m:SourceIds><t:AlternateId Format="{fmt}" Id="{id}" Mailbox="alice@example.test"/></m:SourceIds></m:ConvertId>"#);
    let (d, _) = call(&e, &conv("EwsId", "HexEntryId", &id)).await;
    let hex = first(&d, "AlternateId").attr("Id").unwrap().to_owned();
    assert_eq!(hex.len(), 92);
    let (d, _) = call(&e, &conv("HexEntryId", "EwsId", &hex)).await;
    assert_eq!(first(&d, "AlternateId").attr("Id"), Some(id.as_str()));
    let (d, _) = call(&e, &conv("EwsId", "EwsLegacyId", &id)).await;
    assert!(first(&d, "AlternateId").attr("Id").unwrap().starts_with("AAA"));
    // `StoreId` (`StoreIdConverter`): base64 of the entry id's length, the entry id and the object type.
    let b64 = base64::engine::general_purpose::STANDARD;
    let entry: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
    let store_id = base64::Engine::encode(&b64, [&[46u8][..], &entry, &[1]].concat());
    let (d, _) = call(&e, &conv("StoreId", "EwsId", &store_id)).await;
    assert_eq!(first(&d, "AlternateId").attr("Id"), Some(id.as_str()));
    let (d, _) = call(&e, &conv("StoreId", "EwsId", &base64::Engine::encode(&b64, [&[47u8][..], &entry, &[1]].concat()))).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidIdMalformed"]);
    // A GetPersona without any id answers in its own response element.
    let (d, _) = call(&e, "<m:GetPersona/>").await;
    assert_eq!(codes(&d), vec!["ErrorInvalidOperation"]);
    assert_eq!(first(&d, "GetPersonaResponseMessage").attr("ResponseClass"), Some("Error"));
    // Unknown operations are faults.
    let (st, _, _) = call_as(&e, "alice@example.test", "<m:NoSuchOperation/>").await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn update_item_content_keeps_item_id_and_uid() {
    let e = env().await;
    let a = alice(&e).await;
    let item = put(&e, FolderRole::Drafts, "draft").await;
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let id = crate::ids::encode_item(&ids, item.id);
    let (d, _) = call(&e, &format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>Rewritten</t:Subject></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{d:?}");
    assert_eq!(crate::ids::decode_item(first(&d, "ItemId").attr("Id").unwrap()).unwrap().id, crate::ids::decode_item(&id).unwrap().id);
    let after = e.state.store.item(a.id, item.id).await.unwrap();
    assert_eq!((after.subject.as_str(), after.uid, after.created_modseq), ("Rewritten", item.uid, item.created_modseq));
    assert!(after.modseq > item.modseq);
    assert_eq!(e.state.store.items(a.id, after.folder_id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn moved_in_items_are_new_to_a_sync_and_moved_to_a_subscription() {
    let e = env().await;
    let a = alice(&e).await;
    let item = put(&e, FolderRole::Drafts, "travels").await;
    let (s, _) = call(&e, r#"<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds><t:EventTypes><t:EventType>CreatedEvent</t:EventType><t:EventType>MovedEvent</t:EventType><t:EventType>ModifiedEvent</t:EventType></t:EventTypes><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#).await;
    let sub = first(&s, "SubscriptionId").trimmed().to_owned();
    let wm = first(&s, "Watermark").trimmed().to_owned();
    let get = |wm: &str| format!(r#"<m:GetEvents><m:SubscriptionId>{sub}</m:SubscriptionId><m:Watermark>{wm}</m:Watermark></m:GetEvents>"#);
    // SyncFolderItems baseline for the inbox.
    let sync = |state: &str| {
        format!(r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="inbox"/></m:SyncFolderId>{}<m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>"#,
            if state.is_empty() { String::new() } else { format!("<m:SyncState>{state}</m:SyncState>") })
    };
    let (d, _) = call(&e, &sync("")).await;
    let state = first(&d, "SyncState").trimmed().to_owned();
    // An existing item moved into the inbox: a moved event, and a Create for SyncFolderItems (lab).
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    e.state.store.move_item(a.id, item.id, inbox.id).await.unwrap();
    let (d, _) = call(&e, &get(&wm)).await;
    assert_eq!(all(&d, "MovedEvent").len(), 1, "{d:?}");
    assert!(all(&d, "ModifiedEvent").is_empty() && all(&d, "CreatedEvent").is_empty());
    let wm2 = first(&d, "MovedEvent").t_text("Watermark").unwrap().to_owned();
    let (d, _) = call(&e, &sync(&state)).await;
    assert_eq!((all(&d, "Create").len(), all(&d, "Update").len()), (1, 0));
    let state = first(&d, "SyncState").trimmed().to_owned();
    // A flag change is a modification.
    e.state.store.set_flags(a.id, item.id, Flags::SEEN, None).await.unwrap();
    let (d, _) = call(&e, &get(&wm2)).await;
    assert_eq!((all(&d, "CreatedEvent").len(), all(&d, "ModifiedEvent").len()), (0, 1));
    let (d, _) = call(&e, &sync(&state)).await;
    assert_eq!((all(&d, "Create").len(), all(&d, "Update").len()), (0, 1));
    // A copy is a new item: created.
    let copy = e.state.store.copy_item(a.id, item.id, inbox.id).await.unwrap();
    let state = first(&d, "SyncState").trimmed().to_owned();
    let (d, _) = call(&e, &sync(&state)).await;
    assert_eq!((all(&d, "Create").len(), all(&d, "Update").len()), (1, 0));
    let _ = copy;
}

#[tokio::test]
async fn folder_counts_and_hidden_folders() {
    let e = env().await;
    let a = alice(&e).await;
    put(&e, FolderRole::Inbox, "one").await;
    let two = put(&e, FolderRole::Inbox, "two").await;
    e.state.store.set_flags(a.id, two.id, Flags::SEEN, None).await.unwrap();
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let sub = e.state.store.create_folder(a.id, inbox.id, "Visible", "IPF.Note").await.unwrap();
    let hid = e.state.store.create_folder(a.id, inbox.id, "Internal", "IPF.Note").await.unwrap();
    e.state.store.append_message(a.id, hid.id, &raw_msg("x", "carol@remote.test", "alice@example.test", "b"), Flags(0), &[], None).await.unwrap();
    let getf = |id: &str| format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="{id}"/></m:FolderIds></m:GetFolder>"#);
    let (d, _) = call(&e, &getf("inbox")).await;
    let f = first(&d, "Folder");
    assert_eq!((f.t_text("TotalCount"), f.t_text("UnreadCount"), f.t_text("ChildFolderCount")), (Some("2"), Some("1"), Some("2")));
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    assert!(!all(&d, "Folder").is_empty());
    let hier = |state: &str| {
        format!(r#"<m:SyncFolderHierarchy><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape>{}</m:SyncFolderHierarchy>"#, if state.is_empty() { String::new() } else { format!("<m:SyncState>{state}</m:SyncState>") })
    };
    let (d, _) = call(&e, &hier("")).await;
    let names = |d: &Node, tag: &str| all(d, tag).iter().map(|f| f.t_text("DisplayName").unwrap_or_default().to_owned()).collect::<Vec<_>>();
    assert!(names(&d, "Folder").contains(&"Internal".to_owned()));
    let state = first(&d, "SyncState").trimmed().to_owned();
    // Hide one folder.
    e.state.store.set_folder_hidden(a.id, hid.id, true).await.unwrap();
    let (d, _) = call(&e, &getf("inbox")).await;
    assert_eq!(first(&d, "Folder").t_text("ChildFolderCount"), Some("1"));
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindFolder>"#).await;
    assert_eq!(names(&d, "Folder"), vec!["Visible"]);
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let hid_id = crate::ids::encode_folder(&ids, hid.id);
    let (d, _) = call(&e, &format!(r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:FolderId Id="{hid_id}"/></m:FolderIds></m:GetFolder>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorFolderNotFound"]);
    // The hierarchy sync reports it as deleted.
    let (d, _) = call(&e, &hier(&state)).await;
    assert_eq!(all(&d, "Delete").len(), 1, "{d:?}");
    let _ = sub;
}

#[tokio::test]
async fn oof_is_the_shared_account_setting() {
    let e = env().await;
    let a = alice(&e).await;
    let (d, _) = call(&e, r#"<m:SetUserOofSettings><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Scheduled</t:OofState><t:ExternalAudience>Known</t:ExternalAudience><t:Duration><t:StartTime>2030-01-01T00:00:00Z</t:StartTime><t:EndTime>2030-01-08T00:00:00Z</t:EndTime></t:Duration><t:InternalReply><t:Message>In</t:Message></t:InternalReply><t:ExternalReply><t:Message>Out</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettings>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let oof = ex_pim::Oof::load(&e.state.store, a.id).await.unwrap();
    assert_eq!((oof.state, oof.external_audience), (ex_pim::OofState::Scheduled, ex_pim::Audience::Known));
    assert_eq!((oof.internal_reply.as_str(), oof.external_reply.as_str()), ("In", "Out"));
    assert_eq!(oof.start.unwrap().to_rfc3339(), "2030-01-01T00:00:00+00:00");
    // A change made elsewhere shows up here.
    let mut other = oof.clone();
    other.state = ex_pim::OofState::Enabled;
    other.internal_reply = "Changed elsewhere".into();
    other.save(&e.state.store, a.id).await.unwrap();
    let (d, _) = call(&e, r#"<m:GetUserOofSettings><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox></m:GetUserOofSettings>"#).await;
    assert_eq!(first(&d, "OofState").trimmed(), "Enabled");
    assert_eq!(first(first(&d, "InternalReply"), "Message").trimmed(), "Changed elsewhere");
    assert_eq!(first(&d, "ExternalAudience").trimmed(), "Known");
    // Bad scheduled duration and bad state.
    let (d, _) = call(&e, r#"<m:SetUserOofSettings><t:UserOofSettings><t:OofState>Scheduled</t:OofState><t:Duration><t:StartTime>2030-01-08T00:00:00Z</t:StartTime><t:EndTime>2030-01-01T00:00:00Z</t:EndTime></t:Duration></t:UserOofSettings></m:SetUserOofSettings>"#).await;
    // Both replies are required first (InvalidUserOofSettings, code 241).
    assert_eq!(codes(&d), vec!["ErrorInvalidUserOofSettings"]);
    assert!(first(&d, "MessageText").trimmed().starts_with("Microsoft.Exchange.InfoWorker.Common.OOF.InvalidUserOofSettings: The Automatic Reply settings aren't valid."));
    assert_eq!(first(first(&d, "MessageXml"), "ExceptionCode").trimmed(), "241");
    // With the replies, the duration is checked: start before end, end in the future, UTC (InvalidScheduledOofDuration, 225).
    let (d, _) = call(&e, r#"<m:SetUserOofSettings><t:UserOofSettings><t:OofState>Scheduled</t:OofState><t:Duration><t:StartTime>2030-01-08T00:00:00Z</t:StartTime><t:EndTime>2030-01-01T00:00:00Z</t:EndTime></t:Duration><t:InternalReply><t:Message>i</t:Message></t:InternalReply><t:ExternalReply><t:Message>o</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettings>"#).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidScheduledOofDuration"]);
    assert_eq!(first(first(&d, "MessageXml"), "ExceptionCode").trimmed(), "225");
    let (d, _) = call(&e, r#"<m:SetUserOofSettings><t:UserOofSettings><t:OofState>Maybe</t:OofState></t:UserOofSettings></m:SetUserOofSettings>"#).await;
    assert_eq!(codes(&d), vec!["ErrorSchemaValidation"]);
}

#[tokio::test]
async fn send_errors_map_to_ews_codes() {
    let e = env().await;
    let send = |from: &str, to: &str| {
        let extra = if from.is_empty() { String::new() } else { format!("<t:From><t:Mailbox><t:EmailAddress>{from}</t:EmailAddress></t:Mailbox></t:From>") };
        let to = if to.is_empty() { String::new() } else { format!("<t:ToRecipients><t:Mailbox><t:EmailAddress>{to}</t:EmailAddress></t:Mailbox></t:ToRecipients>") };
        format!(r#"<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>s</t:Subject><t:Body BodyType="Text">b</t:Body>{to}{extra}</t:Message></m:Items></m:CreateItem>"#)
    };
    let (d, _) = call(&e, &send("bob@example.test", "bob@example.test")).await;
    assert_eq!(codes(&d), vec!["ErrorSendAsDenied"]);
    let (d, _) = call(&e, &send("", "")).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidRecipients"]);
    let (d, _) = call(&e, &send("", "bob@example.test")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
}

/// The To-Do search folder (`todosearch`) lists what `ToDoSearchValidation.GetToDoSearchCriteria` matches: tasks and flagged
/// items from anywhere below the root, none from Deleted Items. Before, FindItem on it listed nothing, so OWA's Tasks module and
/// "To-Do" showed no tasks and no flagged mail.
#[tokio::test]
async fn todo_search_folder_lists_tasks_and_flagged_items() {
    let e = env().await;
    let a = alice(&e).await;
    let inbox = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let deleted = e.state.store.folder_by_role(a.id, FolderRole::DeletedItems).await.unwrap();
    let plain = e.state.store.append_message(a.id, inbox.id, &raw_msg("plain mail", "c@remote.test", "alice@example.test", "x"), Flags(0), &[], None).await.unwrap();
    let flagged = e.state.store.append_message(a.id, inbox.id, &raw_msg("flagged mail", "c@remote.test", "alice@example.test", "x"), Flags::FLAGGED, &[], None).await.unwrap();
    e.state.store.append_message(a.id, deleted.id, &raw_msg("flagged deleted", "c@remote.test", "alice@example.test", "x"), Flags::FLAGGED, &[], None).await.unwrap();
    let (x, _) = call(&e, r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="tasks"/></m:SavedItemFolderId><m:Items><t:Task><t:Subject>a task</t:Subject></t:Task></m:Items></m:CreateItem>"#).await;
    assert_eq!(codes(&x), vec!["NoError"]);
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="todosearch"/></m:ParentFolderIds></m:FindItem>"#).await;
    let mut got = subjects(&d);
    got.sort();
    assert_eq!(got, vec!["a task", "flagged mail"], "{d:?}");
    let _ = (plain, flagged);
}

/// `ExcludeFromRemindersSearchFolder` (read from the DLL): Conflicts, LocalFailures, ServerFailures, SyncIssues, DeletedItems,
/// JunkEmail, Outbox, Drafts, DocumentSyncIssues. Flagged items in any of them stay out of the To-Do list; Sent Items does not.
#[tokio::test]
async fn todo_search_excludes_exactly_the_reminder_exclusion_folders() {
    let e = env().await;
    let a = alice(&e).await;
    let mut folders = Vec::new();
    for r in [FolderRole::DeletedItems, FolderRole::JunkEmail, FolderRole::Outbox, FolderRole::Drafts, FolderRole::SentItems] {
        folders.push((format!("in {r:?}"), e.state.store.folder_by_role(a.id, r).await.unwrap().id));
    }
    // Exchange never creates the Sync Issues tree (`DefaultFoldersCatalog`: FolderNoCreator); Outlook creates it and writes
    // 0x36D8. Make the same four folders and register them, so the exclusion is checked against the default folders.
    let top = e.state.store.folder_by_role(a.id, FolderRole::MsgFolderRoot).await.unwrap();
    let sync = e.state.store.create_folder(a.id, top.id, "Sync Issues", "IPF.Note").await.unwrap();
    let mut registered = vec![("syncissues", sync.id)];
    for (key, name) in [("conflicts", "Conflicts"), ("localfailures", "Local Failures"), ("serverfailures", "Server Failures")] {
        registered.push((key, e.state.store.create_folder(a.id, sync.id, name, "IPF.Note").await.unwrap().id));
    }
    e.state.store.register_sync_issue_folders(a.id, &registered).await.unwrap();
    for (key, id) in registered {
        folders.push((format!("in {key}"), id));
    }
    for (subject, fid) in &folders {
        e.state.store.append_message(a.id, *fid, &raw_msg(subject, "c@remote.test", "alice@example.test", "x"), Flags::FLAGGED, &[], None).await.unwrap();
    }
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="todosearch"/></m:ParentFolderIds></m:FindItem>"#).await;
    assert_eq!(subjects(&d), vec!["in SentItems"], "{d:?}");
}

/// OWA's task list asks FindItem for `ViewFilter` TaskActive on the To-Do search folder (`SearchUtil.GetViewQueryFilter`: no
/// CompleteDate, no FlagCompleteTime); TaskCompleted is the opposite. exmail ignored the filter and listed everything.
#[tokio::test]
async fn find_item_view_filter_splits_active_and_completed_tasks() {
    let e = env().await;
    let task = |subject: &str, extra: &str| format!(r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="tasks"/></m:SavedItemFolderId><m:Items><t:Task><t:Subject>{subject}</t:Subject>{extra}</t:Task></m:Items></m:CreateItem>"#);
    for (s, x) in [("open task", ""), ("done task", "<t:Status>Completed</t:Status>")] {
        let (r, _) = call(&e, &task(s, x)).await;
        assert_eq!(codes(&r), vec!["NoError"]);
    }
    let find = |v: &str| format!(r#"<m:FindItem Traversal="Shallow" ViewFilter="{v}"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="todosearch"/></m:ParentFolderIds></m:FindItem>"#);
    let (d, _) = call(&e, &find("TaskActive")).await;
    assert_eq!(subjects(&d), vec!["open task"]);
    let (d, _) = call(&e, &find("TaskCompleted")).await;
    assert_eq!(subjects(&d), vec!["done task"]);
    let (d, _) = call(&e, &find("All")).await;
    assert_eq!(subjects(&d).len(), 2);
}

fn related_msg(subject: &str, with_file: bool) -> Vec<u8> {
    let mut m = format!(
        "From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\nDate: Sat, 5 Dec 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"mix\"\r\n\r\n--mix\r\nContent-Type: multipart/related; boundary=\"rel\"\r\n\r\n--rel\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
         <html><body><p>look</p><img src=\"cid:pic1\"></body></html>\r\n--rel\r\nContent-Type: image/png; name=\"pic.png\"\r\nContent-Transfer-Encoding: base64\r\nContent-ID: <pic1>\r\n\
         Content-Disposition: inline; filename=\"pic.png\"\r\n\r\nUE5H\r\n--rel--\r\n",
        subject.replace(' ', "")
    );
    if with_file {
        m.push_str("--mix\r\nContent-Type: application/pdf; name=\"doc.pdf\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"doc.pdf\"\r\n\r\nUERG\r\n");
    }
    m.push_str("--mix--\r\n");
    m.into_bytes()
}

/// `HasAttachmentProperty` (XSO `ItemSchema.HasAttachment`): PidTagHasAttachments and not `AllAttachmentsHidden`, where
/// `ItemSchema.IsAttachmentHidden` is `IAttachmentHandle.IsInline`. A message whose only attachment is an inline image has no paperclip
/// (GetItem and the conversation row); one more ordinary attachment brings it back. exmail showed the paperclip for the inline image.
#[tokio::test]
async fn inline_only_attachments_do_not_make_has_attachments() {
    let e = env().await;
    let a = alice(&e).await;
    let f = e.state.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    e.state.store.append_message(a.id, f.id, &related_msg("Only inline", false), Flags(0), &[], None).await.unwrap();
    e.state.store.append_message(a.id, f.id, &related_msg("Inline and file", true), Flags(0), &[], None).await.unwrap();
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    let rows: Vec<(String, String)> = all(&d, "Message").into_iter().map(|m| (m.t_text("Subject").unwrap_or("").to_owned(), m.t_text("HasAttachments").unwrap_or("").to_owned())).collect();
    assert!(rows.contains(&("Only inline".into(), "false".into())), "{rows:?}");
    assert!(rows.contains(&("Inline and file".into(), "true".into())), "{rows:?}");
    let find = r#"<m:FindConversation><m:ConversationShape><t:BaseShape>AllProperties</t:BaseShape></m:ConversationShape><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId></m:FindConversation>"#;
    let (d, _) = call(&e, find).await;
    let rows: Vec<(String, String)> = all(&d, "Conversation").into_iter().map(|c| (c.t_text("ConversationTopic").unwrap_or("").to_owned(), c.t_text("HasAttachments").unwrap_or("").to_owned())).collect();
    assert!(rows.contains(&("Only inline".into(), "false".into())), "{rows:?}");
    assert!(rows.contains(&("Inline and file".into(), "true".into())), "{rows:?}");
}

// Lab differential (tests/live/ews_compare.py, analysis/live/ews-diff.txt).

#[tokio::test]
async fn non_xml_content_type_is_a_bare_415_and_faults_are_private() {
    let e = env().await;
    let req = Request::builder()
        .method("POST")
        .uri("/EWS/Exchange.asmx")
        .header("authorization", basic("alice@example.test", PW))
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let resp = handle(e.state.clone(), req).await;
    assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    // A SOAP fault is a 500 with Cache-Control: private.
    let (st, h, _) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), envelope(Some("Exchange2013_SP1"), r#"<m:NoSuchOperation/>"#)).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(h.get("cache-control").and_then(|v| v.to_str().ok()), Some("private"));
}

#[tokio::test]
async fn get_user_availability_request_element_is_dispatched() {
    let e = env().await;
    let body = r#"<m:GetUserAvailabilityRequest><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>10</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>-60</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>4</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>alice@example.test</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-01-01T00:00:00</t:StartTime><t:EndTime>2030-01-02T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>30</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>FreeBusy</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>"#;
    let (_, text) = call(&e, body).await;
    assert!(text.contains("GetUserAvailabilityResponse"), "{text}");
}

#[tokio::test]
async fn update_item_without_change_key_needs_always_overwrite() {
    let e = env().await;
    let (d, _) = call(&e, r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>u1</t:Subject></t:Message></m:Items></m:CreateItem>"#).await;
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let upd = |res: &str| format!(r#"<m:UpdateItem ConflictResolution="{res}" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>u2</t:Subject></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#);
    let (d, _) = call(&e, &upd("AutoResolve")).await;
    assert_eq!(codes(&d), vec!["ErrorChangeKeyRequiredForWriteOperations"]);
    let (d, _) = call(&e, &upd("AlwaysOverwrite")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
}

#[tokio::test]
async fn find_item_paging_validation_and_sync_state_errors() {
    let e = env().await;
    let find = |view: &str| format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape>{view}<m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#);
    let (d, _) = call(&e, &find(r#"<m:IndexedPageItemView MaxEntriesReturned="0" Offset="0" BasePoint="Beginning"/>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidPagingMaxRows"]);
    let (d, _) = call(&e, &find(r#"<m:IndexedPageItemView MaxEntriesReturned="5" Offset="-1" BasePoint="Beginning"/>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidIndexedPagingParameters"]);
    // A corrupt SyncState keeps the empty state and "last in range" in the error message.
    let (d, text) = call(&e, r#"<m:SyncFolderHierarchy><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:SyncState>garbage</m:SyncState></m:SyncFolderHierarchy>"#).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidSyncStateData"]);
    assert!(text.contains("<m:IncludesLastFolderInRange>true</m:IncludesLastFolderInRange>"), "{text}");
    assert!(text.contains("Synchronization state data is corrupt or otherwise invalid."), "{text}");
}

#[tokio::test]
async fn find_folder_restriction_and_error_keeps_empty_folders() {
    let e = env().await;
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="folder:DisplayName"/><t:FieldURIOrConstant><t:Constant Value="Inbox"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>"#).await;
    assert_eq!(all(&d, "Folder").len(), 1);
    let (d, text) = call(&e, r#"<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="adminauditlogs"/></m:FolderIds></m:GetFolder>"#).await;
    assert_eq!(codes(&d), vec!["ErrorAccessDenied"]);
    assert!(text.contains("<m:Folders"), "{text}");
}

#[tokio::test]
async fn live_response_objects_bag_shapes_and_paging_from_end() {
    // Lab: FindItem (property bag) never
    // returns Body/Attachments/ResponseObjects, ParentFolderId carries ChangeKey AQAAAA==.
    let e = env().await;
    let a = alice(&e).await;
    for s in ["one", "two", "three"] {
        put(&e, FolderRole::Inbox, s).await;
    }
    let (d, _) = call(&e, r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>d</t:Subject></t:Message></m:Items></m:CreateItem>"#).await;
    let did = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let drafts = e.state.store.folder_by_role(a.id, FolderRole::Drafts).await.unwrap();
    let it = &e.state.store.items(a.id, drafts.id).await.unwrap()[0];
    // SaveOnly: a draft that is also read, with no default From.
    assert!(it.flags.contains(Flags::DRAFT) && it.flags.contains(Flags::SEEN));
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{did}"/></m:ItemIds></m:GetItem>"#)).await;
    let ro = first(&d, "ResponseObjects");
    let kinds: Vec<&str> = ro.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(kinds, ["ForwardItem"]);
    assert_eq!(first(&d, "ParentFolderId").attr("ChangeKey"), Some("AQAAAA=="));
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    let m = first(&d, "Message");
    for gone in ["Body", "Attachments", "ResponseObjects", "ToRecipients"] {
        assert!(m.t(gone).is_none(), "{gone} in a FindItem row");
    }
    // BasePoint End counts from the last item; the page keeps the view order (newest first).
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="2" Offset="0" BasePoint="End"/><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    let subjects: Vec<&str> = all(&d, "Message").iter().map(|m| m.t_text("Subject").unwrap()).collect();
    assert_eq!(subjects, ["two", "one"]);
    // An unknown Traversal is a deserialisation fault.
    let (st, text, _) = call_as(&e, "alice@example.test", r#"<m:FindItem Traversal="Sideways"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(text.contains("ErrorInvalidRequest"), "{text}");
    // A plain Folder created without FolderClass has none.
    let (d, _) = call(&e, r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>Plain</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, r#"<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>AllProperties</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindFolder>"#).await;
    let f = first(&d, "Folder");
    assert_eq!(f.t_text("DisplayName"), Some("Plain"));
    assert!(f.t("FolderClass").is_none());
}

#[tokio::test]
async fn live_property_update_checks_error_texts_and_move_to_same_folder() {
    let e = env().await;
    let item = put(&e, FolderRole::Inbox, "upd").await;
    let id = crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false }, item.id);
    let upd = |op: &str, uri: &str, body: &str| {
        format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:{op}><t:FieldURI FieldURI="{uri}"/>{body}</t:{op}></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)
    };
    for (req, code, text) in [
        (upd("DeleteItemField", "item:Importance", ""), "ErrorInvalidPropertyDelete", "The delete action is not supported for this property."),
        (upd("SetItemField", "item:DateTimeSent", "<t:Message><t:DateTimeSent>2030-01-01T00:00:00Z</t:DateTimeSent></t:Message>"), "ErrorInvalidPropertySet", "Set action is invalid for property."),
        (upd("SetItemField", "calendar:Location", "<t:Message><t:Location>x</t:Location></t:Message>"), "ErrorInvalidPropertyRequest", "Property is not valid for this object type."),
    ] {
        let (d, _) = call(&e, &req).await;
        assert_eq!(codes(&d), vec![code]);
        assert_eq!(first(&d, "MessageText").trimmed(), text);
        assert!(first(first(&d, "MessageXml"), "FieldURI").attr("FieldURI").is_some());
    }
    // A folder: TotalCount is read-only, a distinguished folder cannot be renamed, an empty name is a property error.
    let inbox = folder_id(&e, "inbox").await;
    let (d, _) = call(&e, &format!(r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{inbox}"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:TotalCount"/><t:Folder><t:TotalCount>3</t:TotalCount></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidPropertySet"]);
    let (d, _) = call(&e, &format!(r#"<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{inbox}"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:DisplayName"/><t:Folder><t:DisplayName>Other</t:DisplayName></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorFolderSavePropertyError"]);
    assert_eq!(first(&d, "MessageText").trimmed(), "The folder save operation failed due to invalid property values.");
    let (d, _) = call(&e, r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName></t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#).await;
    assert_eq!(codes(&d), vec!["ErrorFolderSavePropertyError"]);
    let mk = r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>Twice</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#;
    call(&e, mk).await;
    let (d, _) = call(&e, mk).await;
    assert_eq!(first(&d, "MessageText").trimmed(), "A folder with the specified name already exists., Could not create folder Twice.");
    // Lab: MoveItem into the folder the item is in answers without items.
    let (d, _) = call(&e, &format!(r#"<m:MoveItem><m:ToFolderId><t:DistinguishedFolderId Id="inbox"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:MoveItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert!(all(&d, "Message").is_empty());
    // Lab: a MessageDisposition outside the enumeration sends like SendOnly: no recipients is ErrorInvalidRecipients.
    let (d, _) = call(&e, r#"<m:CreateItem MessageDisposition="Nope"><m:Items><t:Message><t:Subject>x</t:Subject></t:Message></m:Items></m:CreateItem>"#).await;
    assert_eq!(codes(&d), vec!["ErrorInvalidRecipients"]);
    assert_eq!(first(&d, "MessageText").trimmed(), "At least one recipient isn't valid., A message can't be sent because it contains no recipients.");
    // Lab: a SyncFolderItems Ignore entry needs its ChangeKey.
    let (d, _) = call(&e, &format!(r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="inbox"/></m:SyncFolderId><m:Ignore><t:ItemId Id="{id}"/></m:Ignore><m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>"#)).await;
    assert_eq!(codes(&d), vec!["ErrorChangeKeyRequiredForWriteOperations"]);
}

#[tokio::test]
async fn live_misc_operations_password_expiry_time_zones_mail_tips_availability() {
    let e = env().await;
    // GetPasswordExpirationDate: a local account's password never expires (DateTime.MaxValue); an unknown address has no mailbox.
    let (d, _) = call(&e, "<m:GetPasswordExpirationDate/>").await;
    assert_eq!(first(&d, "GetPasswordExpirationDateResponse").attr("ResponseClass"), Some("Success"));
    assert_eq!(first(&d, "PasswordExpirationDate").trimmed(), "9999-12-31T23:59:59.9999999Z");
    let (d, _) = call(&e, "<m:GetPasswordExpirationDate><m:MailboxSmtpAddress>nobody@nowhere.example</m:MailboxSmtpAddress></m:GetPasswordExpirationDate>").await;
    assert_eq!(codes(&d), vec!["ErrorNonExistentMailbox"]);
    assert_eq!(first(&d, "PasswordExpirationDate").trimmed(), "0001-01-01T00:00:00");
    // GetServerTimeZones: empty Periods without the full data, registry period ids with it.
    let (d, _) = call(&e, r#"<m:GetServerTimeZones ReturnFullTimeZoneData="false"><m:Ids><t:Id>W. Europe Standard Time</t:Id></m:Ids></m:GetServerTimeZones>"#).await;
    assert!(first(&d, "Periods").children.is_empty() && first(&d, "TransitionsGroups").children.is_empty());
    let (d, _) = call(&e, r#"<m:GetServerTimeZones ReturnFullTimeZoneData="true"><m:Ids><t:Id>W. Europe Standard Time</t:Id></m:Ids></m:GetServerTimeZones>"#).await;
    let ids: Vec<&str> = all(&d, "Period").iter().filter_map(|p| p.attr("Id")).collect();
    assert_eq!(ids, ["trule:Microsoft/Registry/W. Europe Standard Time/1-Standard", "trule:Microsoft/Registry/W. Europe Standard Time/1-Daylight"]);
    // GetMailTips: MessageText is the OuterXml of the MailTips element.
    let (d, _) = call(&e, r#"<m:GetMailTips><m:SendingAs><t:EmailAddress>alice@example.test</t:EmailAddress></m:SendingAs><m:Recipients><t:Mailbox><t:EmailAddress>bob@example.test</t:EmailAddress></t:Mailbox></m:Recipients><m:MailTipsRequested>MailboxFullStatus</m:MailTipsRequested></m:GetMailTips>"#).await;
    let text = first(&d, "MessageText").trimmed().to_owned();
    assert!(text.starts_with("<m:MailTips xmlns:m=") && text.contains("<t:Name />") && text.contains("<t:PendingMailTips xmlns:t="), "{text}");
    // GetUserAvailability: an unknown address is the exception text of the original with a FreeBusyView of type None.
    let (d, _) = call(&e, r#"<m:GetUserAvailabilityRequest><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>0</t:DayOrder><t:Month>0</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>nobody@nowhere.example</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2030-01-01T00:00:00</t:StartTime><t:EndTime>2030-01-02T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>60</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>DetailedMerged</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>"#).await;
    let text = first(&d, "MessageText").trimmed().to_owned();
    assert!(text.starts_with("Microsoft.Exchange.InfoWorker.Common.Availability.MailRecipientNotFoundException: Unable to resolve e-mail address nobody@nowhere.example to an Active Directory object.\r\n. Name of the server where exception originated: "), "{text:?}");
    assert!(text.ends_with(". LID: 43324"), "{text:?}");
    assert_eq!(first(&d, "ExceptionMessage").trimmed(), "Unable to resolve e-mail address nobody@nowhere.example to an Active Directory object. LID: 43324");
    assert_eq!(first(first(&d, "FreeBusyView"), "FreeBusyViewType").trimmed(), "None");
    // The watermark of a subscription is the 29 bytes of EventWatermark (version, MDB guid, counter, processed flag).
    let (d, _) = call(&e, r#"<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds><t:EventTypes><t:EventType>NewMailEvent</t:EventType></t:EventTypes><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#).await;
    assert_eq!(B64.decode(first(&d, "Watermark").trimmed()).unwrap().len(), 29);
    // A subscription without EventTypes is an internal error fault.
    let (st, text, _) = call_as(&e, "alice@example.test", r#"<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(text.contains("ErrorInternalServerError"), "{text}");
}

/// An environment over an existing store (the benches' large fixture); `dir` is its data directory.
#[allow(dead_code)]
pub(crate) fn env_over(store: Store, dir: &std::path::Path) -> Env {
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir)).unwrap();
    Env { state: AppState { config: Arc::new(config), store, tls: None }, _dir: None }
}

// ---------------------------------------------------------------- lab differences: grouping, MimeContent, mail tips, names

/// Creates a mail folder below the Inbox and returns its id.
async fn child_folder(e: &Env, name: &str) -> String {
    let (c, _) = call(
        e,
        &format!(r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>{name}</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#),
    )
    .await;
    assert_eq!(codes(&c), vec!["NoError"]);
    first(&c, "FolderId").attr("Id").unwrap().to_owned()
}

#[tokio::test]
async fn find_item_grouped_orders_the_groups_by_the_aggregate() {
    // Lab: FindItem GroupBy item:Importance, AggregateOn Maximum item:Subject. The MAPI grouped view has one
    // header row per group, so IndexedPagingOffset counts headers as well (3 groups + 3 items = 6).
    let e = env().await;
    let fid = child_folder(&e, "ZZGrouped").await;
    for (subject, importance) in [("ZZ alpha", "Normal"), ("ZZ beta", "High"), ("ZZ gamma", "Low")] {
        let (c, _) = call(
            &e,
            &format!(
                r#"<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:FolderId Id="{fid}"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">x</t:Body><t:Importance>{importance}</t:Importance></t:Message></m:Items></m:CreateItem>"#
            ),
        )
        .await;
        assert_eq!(codes(&c), vec!["NoError"]);
    }
    let (d, _) = call(
        &e,
        &format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="item:Importance"/></t:AdditionalProperties></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/><m:GroupBy Order="Ascending"><t:FieldURI FieldURI="item:Importance"/><t:AggregateOn Aggregate="Maximum"><t:FieldURI FieldURI="item:Subject"/></t:AggregateOn></m:GroupBy><m:ParentFolderIds><t:FolderId Id="{fid}"/></m:ParentFolderIds></m:FindItem>"#
        ),
    )
    .await;
    let root = first(&d, "RootFolder");
    assert_eq!(root.attr("IndexedPagingOffset"), Some("6"));
    assert_eq!(root.attr("TotalItemsInView"), Some("3"));
    assert_eq!(root.attr("IncludesLastItemInRange"), Some("true"));
    let groups = all(&d, "GroupedItems");
    let got: Vec<(String, String, String)> = groups
        .iter()
        .map(|g| (first(g, "GroupIndex").trimmed().to_owned(), first(g, "Subject").trimmed().to_owned(), first(g, "Importance").trimmed().to_owned()))
        .collect();
    // Groups are ordered by Maximum(Subject) ascending; the items are inside `t:Items`.
    assert_eq!(got, [("0".into(), "ZZ alpha".into(), "Normal".into()), ("1".into(), "ZZ beta".into(), "High".into()), ("2".into(), "ZZ gamma".into(), "Low".into())]);
    assert_eq!(all(&d, "Items").len(), 3);
}

#[tokio::test]
async fn find_item_softdeleted_answers_the_bookmarked_paging_error_after_a_query() {
    // A single-folder IndexedPageView Beginning query caches its end row as a bookmark for the find key
    // (`CachedPagingData`). The SoftDeleted traversal queries the dumpster, whose table cannot seek that bookmark
    // (`MapiCannotSeekRowBookmark`, "Can't synchronize to custom bookmark."); without a bookmark the row fetch
    // itself fails ("Cannot query rows in a table.").
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("bookmark@example.test", "Bookmark", Some(&hash)).await.unwrap();
    let (_, _, c) = call_as(
        &e,
        "bookmark@example.test",
        r#"<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>ZZBookmark</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>"#,
    )
    .await;
    let fid = first(&c, "FolderId").attr("Id").unwrap().to_owned();
    let find = |trav: &str| {
        format!(
            r#"<m:FindItem Traversal="{trav}"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/><m:ParentFolderIds><t:FolderId Id="{fid}"/></m:ParentFolderIds></m:FindItem>"#
        )
    };
    let (_, _, d) = call_as(&e, "bookmark@example.test", &find("SoftDeleted")).await;
    assert_eq!(codes(&d), vec!["ErrorInternalServerError"]);
    assert!(first(&d, "MessageText").trimmed().ends_with("Cannot query rows in a table."));
    // The associated query succeeds (no hidden items) and exports the bookmark at offset 0.
    let (_, _, d) = call_as(&e, "bookmark@example.test", &find("Associated")).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (_, _, d) = call_as(&e, "bookmark@example.test", &find("SoftDeleted")).await;
    assert_eq!(codes(&d), vec!["ErrorInternalServerError"]);
    assert!(first(&d, "MessageText").trimmed().ends_with("Can't synchronize to custom bookmark."));
}

#[tokio::test]
async fn mime_content_of_a_contact_and_a_calendar_item() {
    let e = env().await;
    let (c, _) = call(
        &e,
        r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items><t:Contact><t:FileAs>ZZ Contact</t:FileAs><t:GivenName>Zed</t:GivenName><t:Surname>Zeta</t:Surname><t:EmailAddresses><t:Entry Key="EmailAddress1">zed@zz.example.org</t:Entry></t:EmailAddresses></t:Contact></m:Items></m:CreateItem>"#,
    )
    .await;
    let cid = first(&c, "ItemId").attr("Id").unwrap().to_owned();
    let (d, _) = call(
        &e,
        &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape><m:ItemIds><t:ItemId Id="{cid}"/></m:ItemIds></m:GetItem>"#),
    )
    .await;
    let mc = first(&d, "MimeContent");
    assert_eq!(mc.attr("CharacterSet"), Some("UTF-8"));
    let vcard = String::from_utf8(B64.decode(mc.trimmed()).unwrap()).unwrap();
    assert!(vcard.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"), "{vcard}");
    assert!(vcard.contains("EMAIL;TYPE=INTERNET:zed@zz.example.org\r\n"), "{vcard}");
    assert!(vcard.ends_with("END:VCARD\r\n"), "{vcard}");
    // A calendar item.
    let (c, _) = call(
        &e,
        r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>ZZ meeting</t:Subject><t:Start>2031-03-04T10:00:00Z</t:Start><t:End>2031-03-04T11:00:00Z</t:End></t:CalendarItem></m:Items></m:CreateItem>"#,
    )
    .await;
    let eid = first(&c, "ItemId").attr("Id").unwrap().to_owned();
    let (d, _) = call(
        &e,
        &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape><m:ItemIds><t:ItemId Id="{eid}"/></m:ItemIds></m:GetItem>"#),
    )
    .await;
    let ical = String::from_utf8(B64.decode(first(&d, "MimeContent").trimmed()).unwrap()).unwrap();
    assert!(ical.starts_with("BEGIN:VCALENDAR\r\n"), "{ical}");
    assert!(ical.contains("BEGIN:VEVENT\r\n") && ical.contains("SUMMARY:ZZ meeting\r\n"), "{ical}");
    assert!(ical.trim_end().ends_with("END:VCALENDAR"), "{ical}");
}

#[tokio::test]
async fn mail_tips_reply_body_is_html_and_the_mailbox_size_is_reported() {
    // Lab: the OOF reply is made safe as an HTML fragment ("in" -> "<div>in</div>"), and a mailbox's own
    // MaxReceiveSize (10 MiB) is reported rather than the organization value.
    let e = env().await;
    let now = chrono::Utc::now();
    let (d, _) = call(
        &e,
        &format!(
            r#"<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Scheduled</t:OofState><t:ExternalAudience>All</t:ExternalAudience><t:Duration><t:StartTime>{}</t:StartTime><t:EndTime>{}</t:EndTime></t:Duration><t:InternalReply><t:Message>in</t:Message></t:InternalReply><t:ExternalReply><t:Message>out</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettingsRequest>"#,
            (now - chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            (now + chrono::Duration::hours(2)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        ),
    )
    .await;
    assert!(!codes(&d).is_empty() && codes(&d)[0] == "NoError", "{d:?}");
    let (d, _) = call(
        &e,
        r#"<m:GetMailTips><m:SendingAs><t:EmailAddress>alice@example.test</t:EmailAddress></m:SendingAs><m:Recipients><t:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></t:Mailbox></m:Recipients><m:MailTipsRequested>All</m:MailTipsRequested></m:GetMailTips>"#,
    )
    .await;
    assert_eq!(first(&d, "ReplyBody").t_text("Message"), Some("<div>in</div>"));
    assert_eq!(first(&d, "MaxMessageSize").trimmed(), "10485760");
}

#[tokio::test]
async fn get_mail_tips_accepts_every_exchange_version_type_member() {
    // Outlook 16.0.20527 asks with V2016_11_07, a member of ExchangeVersionType without [PublicEWSVersion].
    // Lab: every member is accepted; ServerVersionInfo names V2017_08_18 (Latest) for an internal member and
    // V2017_07_11 (MaxPublicVersion) for a public one; PreferAccessibleContent comes from V2016_11_07 on
    // (GetMailTips.PopulateMailTipsElement, `Supports(ExchangeVersion.V2016_11_07)`).
    let e = env().await;
    let body = r#"<m:GetMailTips><m:SendingAs><t:EmailAddress>alice@example.test</t:EmailAddress></m:SendingAs><m:Recipients><t:Mailbox><t:EmailAddress>alice@example.test</t:EmailAddress></t:Mailbox></m:Recipients><m:MailTipsRequested>All</m:MailTipsRequested></m:GetMailTips>"#;
    for (v, svi, accessible) in [
        ("V2016_11_07", "V2017_08_18", true),
        ("V2016_10_10", "V2017_07_11", false),
        ("V2016_11_03", "V2017_08_18", false),
        ("V2_6", "V2017_08_18", false),
        ("Exchange2009", "V2017_07_11", false),
        ("Exchange2015", "V2017_07_11", false),
        ("V2017_07_11", "V2017_07_11", true),
        ("V2017_08_18", "V2017_08_18", true),
    ] {
        let (st, _, text) = send(&e, "POST", "/EWS/Exchange.asmx", Some(basic("alice@example.test", PW)), envelope(Some(v), body)).await;
        assert_eq!(st, StatusCode::OK, "{v}: {text}");
        let d = xml::parse(text.as_bytes()).unwrap();
        assert_eq!(codes(&d), vec!["NoError", "NoError"], "{v}: {text}");
        assert!(text.contains(&format!(r#"MinorBuildNumber="57" Version="{svi}""#)), "{v}: {text}");
        assert_eq!(text.contains("PreferAccessibleContent"), accessible, "{v}: {text}");
    }
}

#[tokio::test]
async fn resolve_names_answers_the_directory_name_and_the_contact_participant() {
    // A directory resolution's Mailbox/Name is ADObject.Name (the alias), the Contact carries the
    // person data and Culture; a contacts-folder resolution answers the e-mail slot's participant, whose display
    // name is the address when the contact stored none.
    let e = env().await;
    let a = alice(&e).await;
    e.state.store.set_attr(a.id, "name", "alice", ex_store::Source::Local).await.unwrap();
    e.state.store.set_attr(a.id, "first_name", "Al", ex_store::Source::Local).await.unwrap();
    e.state.store.set_attr(a.id, "last_name", "Ice", ex_store::Source::Local).await.unwrap();
    let (d, _) = call(&e, r#"<m:ResolveNames ReturnFullContactData="true" SearchScope="ActiveDirectory"><m:UnresolvedEntry>alice</m:UnresolvedEntry></m:ResolveNames>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(first(&d, "Mailbox").t_text("Name"), Some("alice"));
    let contact = first(&d, "Contact");
    assert_eq!(contact.t_text("Culture"), Some("en-US"));
    assert_eq!(contact.t_text("GivenName"), Some("Al"));
    assert_eq!(contact.t_text("Surname"), Some("Ice"));
    // A contact of the mailbox's Contacts folder.
    let (c, _) = call(
        &e,
        r#"<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items><t:Contact><t:FileAs>ZZ Contact</t:FileAs><t:GivenName>Zed</t:GivenName><t:Surname>Zeta</t:Surname><t:EmailAddresses><t:Entry Key="EmailAddress1">zed@zz.example.org</t:Entry></t:EmailAddresses></t:Contact></m:Items></m:CreateItem>"#,
    )
    .await;
    assert_eq!(codes(&c), vec!["NoError"]);
    let (d, _) = call(&e, r#"<m:ResolveNames ReturnFullContactData="true" SearchScope="Contacts"><m:UnresolvedEntry>Zed</m:UnresolvedEntry></m:ResolveNames>"#).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let mb = first(&d, "Mailbox");
    assert_eq!((mb.t_text("Name"), mb.t_text("EmailAddress")), (Some("zed@zz.example.org"), Some("zed@zz.example.org")));
}

/// The same item has one id string whichever way it is asked for (the store entry id): FindItem, GetItem,
/// SyncFolderItems, a notification, CreateAttachment's root id and `EwsIds::item_of`. After a move the id changes.
#[tokio::test]
async fn one_item_has_one_id_string_in_every_response() {
    let e = env().await;
    let a = alice(&e).await;
    let (s, _) = call(&e, r#"<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds><t:EventTypes><t:EventType>NewMailEvent</t:EventType></t:EventTypes><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>"#).await;
    let sub = first(&s, "SubscriptionId").trimmed().to_owned();
    let wm = first(&s, "Watermark").trimmed().to_owned();
    let _other = put(&e, FolderRole::Inbox, "other").await;
    let item = deliver(&e, "one id").await;
    let (d, _) = call(&e, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    let ids = crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid(&a.primary_address), address: a.primary_address.clone(), smtp_based: false };
    let want = crate::ids::item_id(&ids, &item);
    assert!(all(&d, "ItemId").iter().any(|n| n.attr("Id") == Some(want.as_str())), "FindItem");
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{want}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(first(&d, "ItemId").attr("Id"), Some(want.as_str()), "GetItem");
    let (d, _) = call(&e, r#"<m:SyncFolderItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:SyncFolderId><t:DistinguishedFolderId Id="inbox"/></m:SyncFolderId><m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>"#).await;
    assert!(all(&d, "ItemId").iter().any(|n| n.attr("Id") == Some(want.as_str())), "SyncFolderItems");
    e.state.store.set_flags(a.id, item.id, Flags::SEEN, None).await.unwrap();
    let (d, _) = call(&e, &format!(r#"<m:GetEvents><m:SubscriptionId>{sub}</m:SubscriptionId><m:Watermark>{wm}</m:Watermark></m:GetEvents>"#)).await;
    assert!(all(&d, "NewMailEvent").iter().any(|n| n.t("ItemId").and_then(|i| i.attr("Id")) == Some(want.as_str())), "notification");
    assert_eq!(crate::EwsIds::new(&a).item_of(&item), want, "EwsIds::item_of");
    let att = format!(r#"<t:FileAttachment><t:Name>a.txt</t:Name><t:ContentType>text/plain</t:ContentType><t:Content>{}</t:Content></t:FileAttachment>"#, B64.encode("AAA"));
    let (c, _) = call(&e, &format!(r#"<m:CreateAttachment><m:ParentItemId Id="{want}"/><m:Attachments>{att}</m:Attachments></m:CreateAttachment>"#)).await;
    assert_eq!(codes(&c), vec!["NoError"], "{c:?}");
    assert_eq!(first(&c, "AttachmentId").attr("RootItemId"), Some(want.as_str()), "CreateAttachment root");
    let drafts = folder_id(&e, "drafts").await;
    let (d, _) = call(&e, &format!(r#"<m:MoveItem><m:ToFolderId><t:FolderId Id="{drafts}"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{want}"/></m:ItemIds></m:MoveItem>"#)).await;
    let moved = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    assert_ne!(moved, want);
    let (d, _) = call(&e, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{moved}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(first(&d, "ItemId").attr("Id"), Some(moved.as_str()));
}

#[tokio::test]
async fn external_oof_options_clamp_the_audience_and_report_allow_external_oof() {
    let e = env().await;
    let a = alice(&e).await;
    let set = r#"<m:SetUserOofSettings><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Enabled</t:OofState><t:ExternalAudience>All</t:ExternalAudience><t:InternalReply><t:Message>In</t:Message></t:InternalReply><t:ExternalReply><t:Message>Out</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettings>"#;
    let get = r#"<m:GetUserOofSettings><t:Mailbox><t:Address>alice@example.test</t:Address></t:Mailbox></m:GetUserOofSettings>"#;
    let (d, _) = call(&e, set).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    let (d, _) = call(&e, get).await;
    assert_eq!((first(&d, "ExternalAudience").trimmed(), first(&d, "AllowExternalOof").trimmed()), ("All", "All"));
    let env = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: std::env::temp_dir(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = ["Set-Mailbox", "alice@example.test", "-ExternalOofOptions", "InternalOnly"].iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap();
    assert!(err.is_empty());
    let (d, _) = call(&e, get).await;
    assert_eq!(first(&d, "AllowExternalOof").trimmed(), "None");
    let (d, _) = call(&e, set).await;
    assert_eq!(codes(&d), vec!["NoError"]);
    assert_eq!(ex_pim::Oof::load(&e.state.store, a.id).await.unwrap().external_audience, ex_pim::Audience::None);
    let (d, _) = call(&e, get).await;
    assert_eq!(first(&d, "ExternalAudience").trimmed(), "None");
}

#[path = "tests_disconnected.rs"]
mod disconnected;
