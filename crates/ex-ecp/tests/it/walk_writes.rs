//! The write calls the ECP pages make (New, Set, Remove, Enable/Disable), run through the real handler against a temp store and read
//! back with the cmdlets (`analysis/115-ecp-write-calls-trace.md`, slice ecpwalkG).

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
};
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use std::sync::Arc;

const HOST: &str = "mail.example.test";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json; charset=utf-8";
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

pub(crate) struct Env {
    pub(crate) state: AppState,
    _dir: tempfile::TempDir,
    admin: String,
    #[allow(dead_code)]
    user: String,
}

pub(crate) struct Resp {
    pub(crate) status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    pub(crate) fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn set_cookies(&self) -> Vec<String> {
        self.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).map(str::to_owned).collect()
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request {
    let mut b = Request::builder().method(method).uri(path).header("host", HOST);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

async fn run(h: impl std::future::Future<Output = axum::response::Response>) -> Resp {
    let (parts, body) = h.await.into_parts();
    Resp { status: parts.status, headers: parts.headers, bytes: axum::body::to_bytes(body, 64 << 20).await.unwrap().to_vec() }
}

async fn login(state: &AppState, who: &str) -> String {
    let body = format!("destination=%2Fecp%2F&flags=4&username={}&password=secret&forcedownlevel=0", who.replace('@', "%40"));
    let r = run(ex_owa::handle(state.clone(), request("POST", "/owa/auth.owa", &[("content-type", FORM)], body.into_bytes()))).await;
    assert_eq!(r.status, StatusCode::FOUND);
    r.set_cookies().iter().filter_map(|c| c.split(';').next()).filter(|c| !c.ends_with('=')).collect::<Vec<_>>().join("; ")
}

fn shell_env(e: &Env) -> ex_directory::shell::Env {
    ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}

/// The output of one cmdlet line; a failure is its text after `ERROR: `.
async fn shell(e: &Env, line: &[&str]) -> String {
    let env = shell_env(e);
    let args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let r = ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await;
    let mut s = String::from_utf8_lossy(&out).into_owned() + &String::from_utf8_lossy(&err);
    if let Err(x) = r {
        s.push_str(&format!("ERROR: {x}"));
    }
    s
}

pub(crate) async fn env() -> Option<Env> {
    let operator = std::path::Path::new(OPERATOR);
    if !operator.join("DDI/MailboxService.xaml").exists() {
        return None;
    }
    // The operator's install itself is the client directory (read only): its pages, schema files and `../../Bin` libraries.
    let dir = tempfile::tempdir().unwrap();
    let ecp = operator.to_path_buf();
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut e = Env { state, _dir: dir, admin: String::new(), user: String::new() };
    shell(&e, &["Add-RoleGroupMember", "Organization Management", "-Member", "alice@example.test"]).await;
    e.admin = login(&e.state, "alice@example.test").await;
    e.user = login(&e.state, "bob@example.test").await;
    Some(e)
}
async fn canary(e: &Env, cookies: &str) -> String {
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", "/ecp/error.aspx?cause=unexpected", &[("cookie", cookies)], Vec::new()))).await;
    let c = r.set_cookies().into_iter().find(|c| c.starts_with("msExchEcpCanary=")).expect("canary");
    c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned()
}

/// Posts to the DDI service as the account of `cookies`, with its canary (the cookie is sent too).
async fn ddi(e: &Env, cookies: &str, method: &str, query: &str, body: &str) -> Resp {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/DDI/DDIService.svc/{method}?{query}&msExchEcpCanary={c}");
    run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await
}


pub(crate) async fn get(e: &Env, path: &str) -> Resp {
    run(ex_ecp::handle(e.state.clone(), request("GET", path, &[("cookie", &e.admin)], Vec::new()))).await
}


/// Exploration: runs the lines of the file named by `PROBE` (`cmd<TAB>Cmdlet<TAB>args...` or `METHOD<TAB>query<TAB>body`; `svc<TAB>path<TAB>body`).
#[tokio::test]
#[ignore = "exploration"]
async fn probe() {
    let Some(e) = env().await else { return };
    let text = std::fs::read_to_string(std::env::var("PROBE").expect("PROBE")).unwrap();
    // `id<TAB>var<TAB>schema<TAB>display name`: `${var}` in later lines becomes the RawIdentity of that list row.
    let mut ids: Vec<(String, String)> = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let mut line = line.to_owned();
        for (k, v) in &ids {
            line = line.replace(&format!("${{{k}}}"), v);
        }
        let line = line.as_str();
        let f: Vec<&str> = line.split('\t').collect();
        if f[0] == "id" {
            let r = ddi(&e, &e.admin, "GetList", &format!("schema={}", f[2]), r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
            let body: serde_json::Value = serde_json::from_str(&r.body()).unwrap_or_default();
            let raw = body["d"]["Output"].as_array().into_iter().flatten().find(|o| o["DisplayName"] == f[3] || o["Name"] == f[3]).and_then(|o| o["Identity"]["RawIdentity"].as_str()).unwrap_or("").to_owned();
            println!("> id {} = {raw:?}", f[1]);
            ids.push((f[1].to_owned(), raw));
            continue;
        }
        if f[0] == "cmd" {
            println!("> {}\n{}", f[1..].join(" "), shell(&e, &f[1..]).await);
        } else if f[0] == "page" {
            let r = get(&e, f[1]).await;
            println!("> {}\n{} ", f[1], r.status.as_u16());
        } else if f[0] == "svc" {
            let c = canary(&e, &e.admin).await;
            let all = format!("{}; msExchEcpCanary={c}", e.admin);
            let path = format!("{}?msExchEcpCanary={c}", f[1]);
            let r = run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], f[2].as_bytes().to_vec()))).await;
            println!("> {line}\n{} {}", r.status.as_u16(), r.body());
        } else {
            let r = ddi(&e, &e.admin, f[0], f[1], f.get(2).copied().unwrap_or("{}")).await;
            println!("> {line}\n{} {}", r.status.as_u16(), r.body());
            if let Some(id) = r.body().split("\"ProgressId\":\"").nth(1).and_then(|s| s.split('"').next()) {
                // The client drops `workflow` from the address it polls (common.js).
                let q: Vec<&str> = f[1].split('&').filter(|p| !p.starts_with("workflow=")).collect();
                let p = ddi(&e, &e.admin, "GetProgress", &q.join("&"), &format!("{{\"progressId\":\"{id}\"}}")).await;
                println!("PROGRESS {}", p.body());
            }
        }
    }
}

pub(crate) fn param(props: serde_json::Value) -> String {
    let mut p = serde_json::json!({"__type": "JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel"});
    p.as_object_mut().unwrap().extend(props.as_object().unwrap().clone());
    serde_json::json!({ "Parameters": p }).to_string()
}

pub(crate) fn ident(raw: &str) -> serde_json::Value {
    serde_json::json!({"__type": "Identity:ECP", "DisplayName": raw, "RawIdentity": raw})
}

pub(crate) async fn answer(e: &Env, method: &str, query: &str, body: &str) -> serde_json::Value {
    let r = ddi(e, &e.admin, method, query, body).await;
    assert_eq!(r.status.as_u16(), 200, "{method} {query}: {}", r.body());
    serde_json::from_str::<serde_json::Value>(&r.body()).unwrap()["d"].clone()
}

async fn new_object(e: &Env, schema: &str, props: serde_json::Value) -> serde_json::Value {
    answer(e, "NewObject", &format!("schema={schema}"), &format!("{{\"properties\":{}}}", param(props))).await
}

async fn set_object(e: &Env, schema: &str, id: &str, props: serde_json::Value) -> serde_json::Value {
    answer(e, "SetObject", &format!("schema={schema}"), &format!("{{\"identity\":{},\"properties\":{}}}", ident(id), param(props))).await
}

/// `SetObject` on a public folder and the poll the client makes for its outcome.
async fn save_folder(e: &Env, id: &str, props: serde_json::Value) -> serde_json::Value {
    let started = set_object(e, "PublicFoldersService", id, props).await;
    let progress = started["ProgressId"].as_str().expect("an async answer");
    answer(e, "GetProgress", "schema=PublicFoldersService", &format!("{{\"progressId\":\"{progress}\"}}")).await
}

/// `MultiObjectExecute` of a bulk workflow, then the poll the client makes: the workflow's answer with its `ProgressRecord`.
async fn bulk(e: &Env, schema: &str, workflow: &str, ids: &[&str], props: Option<serde_json::Value>) -> serde_json::Value {
    let ids = serde_json::Value::Array(ids.iter().map(|i| ident(i)).collect());
    let params = props.map_or("null".to_owned(), param);
    let started = answer(e, "MultiObjectExecute", &format!("schema={schema}&workflow={workflow}"), &format!("{{\"identities\":{ids},\"parameters\":{params}}}")).await;
    let id = started["ProgressId"].as_str().expect("an async answer").to_owned();
    assert_eq!(started["ErrorRecords"], serde_json::json!([]));
    assert!(started.get("ProgressRecord").is_none());
    let poll = format!("{{\"progressId\":\"{id}\"}}");
    let done = answer(e, "GetProgress", &format!("schema={schema}"), &poll).await;
    // The item is gone once read.
    let again = answer(e, "GetProgress", &format!("schema={schema}"), &poll).await;
    assert!(again.get("ProgressRecord").is_none(), "{again}");
    done
}

pub(crate) async fn cmdlet_ok(e: &Env, args: &[&str]) -> String {
    let out = shell(e, args).await;
    assert!(!out.starts_with("ERROR: "), "{args:?}: {out}");
    out
}

/// `BulkEditWorkflow` as the lab answers it: the cmdlets write no progress, so nothing is counted and a failing identity
/// is in `ErrorRecords`; the others are done.
#[tokio::test]
async fn bulk_edits_answer_with_progress_and_change_the_objects() {
    let Some(e) = env().await else { return };
    let done = bulk(&e, "BulkEditMailbox", "BulkEditUserWorkFlow", &["alice@example.test", "zz-nobody", "bob@example.test"], Some(serde_json::json!({"Title": "ZZ title"}))).await;
    let p = &done["ProgressRecord"];
    assert_eq!((p["MaxCount"].as_u64(), p["SucceededCount"].as_u64(), p["FailedCount"].as_u64(), p["Percent"].as_u64()), (Some(3), Some(0), Some(0), Some(0)), "{done}");
    assert_eq!(p["HasCompleted"], true);
    assert_eq!(p["IsCancelled"], false);
    assert!(p["Errors"].is_null(), "{done}");
    assert!(done["ErrorRecords"][0]["Message"].as_str().unwrap().contains("'zz-nobody' couldn't be found"), "{done}");
    assert_eq!(done["Output"].as_array().map(Vec::len), Some(0), "{done}");
    assert!(cmdlet_ok(&e, &["Get-User", "-Filter", "Title -eq 'ZZ title'"]).await.contains("Bob"));

    // Message size restrictions: the dialog's value reaches `Set-Mailbox`.
    let done = bulk(&e, "BulkEditMailbox", "BulkEditMsgSizeRestrictionWorkFlow", &["bob@example.test"], Some(serde_json::json!({"MaxSendSize": "1000"}))).await;
    assert_eq!(done["ErrorRecords"], serde_json::json!([]), "{done}");
    let fl = cmdlet_ok(&e, &["Get-Mailbox", "bob@example.test", "--fl"]).await;
    assert!(fl.lines().any(|l| l.starts_with("MaxSendSize") && l.contains("1,024,000 bytes")), "{fl}");
    let done = bulk(&e, "BulkEditMailbox", "BulkEnableArchiveWorkFlow", &["bob@example.test"], Some(serde_json::json!({"RemoteArchive": false}))).await;
    assert_eq!(done["ErrorRecords"], serde_json::json!([]), "{done}");
    // A second enable of the same mailbox is refused and counted.
    let done = bulk(&e, "BulkEditMailbox", "BulkEnableArchiveWorkFlow", &["bob@example.test"], Some(serde_json::json!({"RemoteArchive": false}))).await;
    assert_ne!(done["ErrorRecords"], serde_json::json!([]), "{done}");
    let done = bulk(&e, "BulkEditMailbox", "BulkDisableArchiveWorkFlow", &["bob@example.test"], None).await;
    assert_eq!(done["ErrorRecords"], serde_json::json!([]), "{done}");

    cmdlet_ok(&e, &["New-MailContact", "-Name", "ZZ C", "-ExternalEmailAddress", "c@zz.test"]).await;
    let done = bulk(&e, "BulkEditContact", "BulkEditWorkFlow", &["ZZ C"], Some(serde_json::json!({"City": "ZZ city"}))).await;
    assert_eq!(done["ErrorRecords"], serde_json::json!([]), "{done}");
    assert!(cmdlet_ok(&e, &["Get-Contact", "-Filter", "City -eq 'ZZ city'"]).await.contains("ZZ C"));

    // The protocol switches of the features page (`Set-CASMailbox`).
    for (name, property) in [("OWA", "OWAEnabled"), ("EAS", "ActiveSyncEnabled"), ("MAPI", "MAPIEnabled")] {
        for (verb, value) in [("Disable", "False"), ("Enable", "True")] {
            let done = bulk(&e, "BulkEditMailbox", &format!("Bulk{verb}{name}WorkFlow"), &["bob@example.test"], None).await;
            assert_eq!(done["ErrorRecords"], serde_json::json!([]), "{verb} {name}: {done}");
            let cas = cmdlet_ok(&e, &["Get-CASMailbox", "bob@example.test", "--fl"]).await;
            assert!(cas.lines().any(|l| l.split_once(':').is_some_and(|(k, v)| k.trim() == property && v.trim() == value)), "{verb} {name}: {cas}");
        }
    }

    assert_eq!(done["ProgressRecord"]["MaxCount"], 0, "one identity: {done}");
    // Above the limit the request is refused before anything runs.
    let ids = (0..501).map(|i| ident(&format!("x{i}")).to_string()).collect::<Vec<_>>().join(",");
    let r = ddi(&e, &e.admin, "MultiObjectExecute", "schema=BulkEditMailbox&workflow=BulkEditUserWorkFlow", &format!("{{\"identities\":[{ids}],\"parameters\":null}}")).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
}

/// `BulkAddDelegationWorkflow` / `BulkRemoveDelegationWorkflow` (`DDIHelper.ConvertToAddHashTable`).
#[tokio::test]
async fn bulk_delegation_adds_and_removes_permissions() {
    let Some(e) = env().await else { return };
    let list = answer(&e, "GetList", "schema=MailboxService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = |name: &str| list["Output"].as_array().unwrap().iter().find(|o| o["DisplayName"] == name).unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let (alice, bob) = (id("Alice"), id("Bob"));
    let who = serde_json::json!([ident(&bob)]);
    let done = bulk(&e, "BulkEditMailbox", "BulkAddDelegationWorkflow", &[&alice], Some(serde_json::json!({"FullAccessPermissionsAdded": who, "SendAsPermissionsAdded": who, "GrantSendOnBehalfToAdded": who}))).await;
    assert_eq!(done["ProgressRecord"]["MaxCount"], 6, "{done}");
    // `Add-/Remove-MailboxPermission` write a progress record each (lab: 4 of 8 events for two mailboxes).
    assert_eq!(done["ProgressRecord"]["Percent"], 33, "{done}");
    assert_eq!(done["ProgressRecord"]["FailedCount"], 0, "{done}");
    assert!(cmdlet_ok(&e, &["Get-MailboxPermission", "-Identity", "alice@example.test", "-User", "bob@example.test"]).await.contains("FullAccess"));
    assert!(cmdlet_ok(&e, &["Get-ADPermission", "-Identity", "Alice", "-User", "bob@example.test"]).await.contains("bob"));
    let done = bulk(&e, "BulkEditMailbox", "BulkRemoveDelegationWorkflow", &[&alice], Some(serde_json::json!({"SendAsPermissionsRemoved": who, "GrantSendOnBehalfToRemoved": who}))).await;
    assert_eq!(done["ProgressRecord"]["FailedCount"], 0, "{done}");
    assert!(!cmdlet_ok(&e, &["Get-ADPermission", "-Identity", "Alice", "-User", "bob@example.test"]).await.contains("bob"));
}

/// A group's accept and reject lists keep mail contacts (the lab saves them).
#[tokio::test]
async fn a_group_accepts_mail_from_a_listed_contact() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-MailContact", "-Name", "ZZ C", "-ExternalEmailAddress", "c@zz.test"]).await;
    cmdlet_ok(&e, &["New-DistributionGroup", "-Name", "zzlist"]).await;
    let saved = set_object(&e, "UniversalGroups", "zzlist", serde_json::json!({"RequireSenderAuthenticationEnabled": false, "AcceptMessagesOnlyFromSendersOrMembers": [ident("ZZ C")]})).await;
    assert_eq!(saved["ErrorRecords"], serde_json::json!([]), "{saved}");
    let shown = answer(&e, "GetObject", "schema=UniversalGroups", &format!("{{\"identity\":{}}}", ident("zzlist"))).await;
    assert!(shown["Output"].to_string().contains("ZZ C"), "{shown}");
}

/// A text that is no Boolean ends the save before any cmdlet runs, as the `DataColumn` does.
#[tokio::test]
async fn a_bad_boolean_changes_nothing() {
    let Some(e) = env().await else { return };
    let body = format!("{{\"identity\":{},\"properties\":{}}}", ident("alice@example.test"), param(serde_json::json!({"DisplayName": "ZZ new", "HiddenFromAddressListsEnabled": "maybe"})));
    let r = ddi(&e, &e.admin, "SetObject", "schema=MailboxService", &body).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
    assert!(r.body().contains("Couldn't store <maybe> in HiddenFromAddressListsEnabled Column"), "{}", r.body());
    assert!(!cmdlet_ok(&e, &["Get-User", "-Identity", "alice@example.test"]).await.contains("ZZ new"));
}

/// `New-RoleAssignmentPolicy` without `-Roles` warns about nothing; an existing name is refused with the full DN (both lab).
#[tokio::test]
async fn a_new_role_assignment_policy_answers_like_the_lab() {
    let Some(e) = env().await else { return };
    let first = cmdlet_ok(&e, &["New-RoleAssignmentPolicy", "-Name", "ZZ rap"]).await;
    assert!(!first.contains("MyBaseOptions"), "{first}");
    let again = shell(&e, &["New-RoleAssignmentPolicy", "-Name", "ZZ rap"]).await;
    assert!(again.contains("'CN=ZZ rap,CN=Policies,CN=RBAC,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,DC=example,DC=test' already exists."), "{again}");
}

async fn archive_name(e: &Env, mailbox: &str) -> serde_json::Value {
    let r = answer(e, "GetObject", "schema=EditArchiveMailbox", &format!("{{\"identity\":{}}}", ident(mailbox))).await;
    r["Output"][0]["ArchiveName"].clone()
}

/// The Message delivery restrictions dialog (`EditMsgDeliveryRestriction.aspx`) saves through `Set-Mailbox`.
#[tokio::test]
async fn delivery_restrictions_dialog_saves_the_lists() {
    let Some(e) = env().await else { return };
    let list = answer(&e, "GetList", "schema=MailboxService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = |name: &str| list["Output"].as_array().unwrap().iter().find(|o| o["DisplayName"] == name).unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let (alice, bob) = (id("Alice"), id("Bob"));
    let r = set_object(&e, "MailboxService", &alice, serde_json::json!({"AcceptMessagesOnlyFromSendersOrMembers": [ident(&bob)], "RequireSenderAuthenticationEnabled": true})).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    let shown = cmdlet_ok(&e, &["Get-Mailbox", "alice@example.test", "--fl", "RequireSenderAuthenticationEnabled,AcceptMessagesOnlyFrom"]).await;
    assert!(shown.contains("True") && shown.contains("Bob"), "{shown}");
    let got = answer(&e, "GetObject", "schema=MailboxService&workflow=MailboxFeatures", &format!("{{\"identity\":{}}}", ident(&alice))).await;
    assert_eq!(got["Output"][0]["AcceptMessagesOnlyFromSendersOrMembers"].as_array().map(Vec::len), Some(1), "{got}");
    let r = set_object(&e, "MailboxService", &alice, serde_json::json!({"AcceptMessagesOnlyFromSendersOrMembers": null, "RequireSenderAuthenticationEnabled": false})).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    let shown = cmdlet_ok(&e, &["Get-Mailbox", "alice@example.test", "--fl", "RequireSenderAuthenticationEnabled,AcceptMessagesOnlyFrom"]).await;
    assert!(shown.contains("False") && !shown.contains("Bob"), "{shown}");
}

/// The New mailbox dialog with an archive and a database (`New-Mailbox -Archive`, `-Database`), the archive dialog's name
/// (`MailboxPropertiesHelper.ArrayToMvp`), and the public folder mailbox's Remove (`Remove-Mailbox -PublicFolder`).
#[tokio::test]
async fn mailbox_dialogs_save_their_objects() {
    let Some(e) = env().await else { return };
    let new = |name: &str, extra: serde_json::Value| {
        let mut p = serde_json::json!({"IsNewMailbox": true, "Name": name, "Alias": name.replace(' ', ""), "UserPrincipalName": format!("{}@example.test", name.replace(' ', "")), "Password": "Pa55w0rd!x", "PlainPassword": "Pa55w0rd!x"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        p
    };
    let r = new_object(&e, "MailboxService", new("ZZ Arch", serde_json::json!({"EnableArchive": true}))).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    assert_eq!(archive_name(&e, "ZZArch").await, serde_json::json!(["In-Place Archive -ZZ Arch"]));
    let r = new_object(&e, "MailboxService", new("ZZ Nodb", serde_json::json!({"Database": "zz-nodb"}))).await;
    assert_eq!(r["ErrorRecords"][0]["Message"], "Couldn't find database \"zz-nodb\". Make sure you have typed it correctly.", "{r}");
    assert!(shell(&e, &["Get-Mailbox", "ZZ Nodb"]).await.starts_with("ERROR: "));

    let r = set_object(&e, "EditArchiveMailbox", "ZZArch", serde_json::json!({"ArchiveName": ["ZZ renamed"], "RemoteArchive": false})).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    assert_eq!(archive_name(&e, "ZZArch").await, serde_json::json!(["ZZ renamed"]));

    cmdlet_ok(&e, &["New-Mailbox", "-Name", "ZZpfm", "-PublicFolder"]).await;
    cmdlet_ok(&e, &["New-PublicFolder", "-Name", "zzf"]).await;
    let remove = |name: &str| format!("{{\"identities\":[{}],\"parameters\":null}}", ident(name));
    let r = answer(&e, "RemoveObjects", "schema=PublicFolderMailboxService", &remove("ZZpfm")).await;
    assert!(r["ErrorRecords"][0]["Message"].as_str().unwrap().starts_with("The public folder mailbox contains folders."), "{r}");
    // `-Force` would destroy the folders, which Exchange keeps with the removed mailbox: not offered.
    let forced = shell(&e, &["Remove-Mailbox", "ZZpfm", "-PublicFolder", "-Force"]).await;
    assert!(forced.contains("parameter name 'Force'"), "{forced}");
    assert!(cmdlet_ok(&e, &["Get-PublicFolder", "-Identity", "\\zzf"]).await.contains("zzf"));
    cmdlet_ok(&e, &["Remove-PublicFolder", "-Identity", "\\zzf", "-Confirm:$false"]).await;
    let r = answer(&e, "RemoveObjects", "schema=PublicFolderMailboxService", &remove("ZZpfm")).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    assert!(!cmdlet_ok(&e, &["Get-Mailbox", "-PublicFolder"]).await.contains("ZZpfm"));

    cmdlet_ok(&e, &["New-RemoteDomain", "-Name", "zzr", "-DomainName", "zz.test"]).await;
    let r = set_object(&e, "RemoteDomains", "zzr", serde_json::json!({"TNEFEnabled": "true"})).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    assert!(cmdlet_ok(&e, &["Get-RemoteDomain", "-Identity", "zzr"]).await.contains("zz.test"));
}

/// The public folder permissions dialog (`PublicFolderPermissionService`): the entries of recipients as
/// `PublicFolderPermissionInfo` (no `Default` or `Anonymous`), and saving them.
#[tokio::test]
async fn public_folder_permissions_are_listed_and_saved() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-Mailbox", "-Name", "ZZpfm", "-PublicFolder"]).await;
    cmdlet_ok(&e, &["New-PublicFolder", "-Name", "zzf"]).await;
    cmdlet_ok(&e, &["Add-PublicFolderClientPermission", "\\zzf", "-User", "alice@example.test", "-AccessRights", "Editor"]).await;
    let folder = answer(&e, "GetList", "schema=PublicFoldersService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await["Output"][0]["Identity"].clone();
    let get = format!("{{\"identity\":{folder}}}");
    let got = answer(&e, "GetObject", "schema=PublicFolderPermissionService", &get).await;
    let entries = got["Output"][0]["FolderPermissions"].as_array().unwrap_or_else(|| panic!("{got}")).clone();
    assert_eq!(entries.len(), 1, "{got}");
    assert_eq!(entries[0]["__type"], "PublicFolderPermissionInfo:ECP");
    assert_eq!(entries[0]["AccessRights"], serde_json::json!(["0", "1", "2", "8", "16", "32", "64", "1024"]));
    assert!(entries[0]["Sid"].as_str().is_some_and(|s| s.starts_with("S-1-5-21-")), "{got}");
    // saved as listed: the same right; then another right for the same user
    for (rights, shown) in [(entries[0]["AccessRights"].clone(), "Editor"), (serde_json::json!(["1025"]), "Reviewer")] {
        let mut entry = entries[0].clone();
        entry["AccessRights"] = rights;
        let r = set_object(&e, "PublicFolderPermissionService", folder["RawIdentity"].as_str().unwrap(), serde_json::json!({"FolderPermissions": [entry]})).await;
        assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if cmdlet_ok(&e, &["Get-PublicFolderClientPermission", "\\zzf"]).await.contains(shown) {
                break;
            }
        }
        let now = cmdlet_ok(&e, &["Get-PublicFolderClientPermission", "\\zzf"]).await;
        assert!(now.contains(shown), "{now}");
    }
}

/// The public folder properties dialog: limits by their days and sizes, applied to the subfolders, and a mail-enabled
/// folder's addresses saved (`Set-MailPublicFolder -EmailAddresses`).
#[tokio::test]
async fn public_folder_properties_are_saved_and_applied_to_the_subfolders() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-Mailbox", "-Name", "ZZpfm", "-PublicFolder"]).await;
    cmdlet_ok(&e, &["New-PublicFolder", "-Name", "zzf"]).await;
    cmdlet_ok(&e, &["New-PublicFolder", "-Name", "zzs", "-Path", "\\zzf"]).await;
    cmdlet_ok(&e, &["Enable-MailPublicFolder", "\\zzf"]).await;
    let folder = answer(&e, "GetList", "schema=PublicFoldersService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await["Output"][0]["Identity"].clone();
    let id = folder["RawIdentity"].as_str().unwrap();
    let props = serde_json::json!({"IsStorageQuotasSet": "false", "ProhibitPostQuota": "1048576", "IssueWarningQuota": "unlimited", "MaxItemSize": "unlimited",
        "IsAgeLimitSet": "false", "AgeLimit": "7", "ApplyAgeLimitToAll": "true"});
    let r = set_object(&e, "PublicFoldersService", id, props).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if cmdlet_ok(&e, &["Get-PublicFolder", "\\zzf\\zzs", "--fl", "AgeLimit"]).await.contains("7.00:00:00") {
            break;
        }
    }
    let top = cmdlet_ok(&e, &["Get-PublicFolder", "\\zzf", "--fl", "AgeLimit,ProhibitPostQuota"]).await;
    assert!(top.contains("7.00:00:00") && top.contains("1 MB (1,048,576 bytes)"), "{top}");
    let sub = cmdlet_ok(&e, &["Get-PublicFolder", "\\zzf\\zzs", "--fl", "AgeLimit,ProhibitPostQuota"]).await;
    assert!(sub.contains("7.00:00:00") && !sub.contains("1 MB"), "{sub}");

    // The e-mail address tab: the list is saved, the marked address is the primary one, a taken address is refused.
    let mail = |list: serde_json::Value| serde_json::json!({"EmailAddresses": list});
    // The save runs in the background (`AsyncRunning`): its outcome is the progress answer.
    let r = save_folder(&e, id, mail(serde_json::json!(["smtp:zzf@example.test", "SMTP:zz.board@example.test"]))).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    let shown = cmdlet_ok(&e, &["Get-MailPublicFolder", "\\zzf", "--fl", "PrimarySmtpAddress,EmailAddresses"]).await;
    assert!(shown.contains("zz.board@example.test") && shown.contains("smtp:zzf@example.test"), "{shown}");
    let r = save_folder(&e, id, mail(serde_json::json!(["SMTP:alice@example.test"]))).await;
    assert!(r["ErrorRecords"].to_string().contains("is already being used"), "{r}");
    let shown = cmdlet_ok(&e, &["Get-MailPublicFolder", "\\zzf", "--fl", "PrimarySmtpAddress"]).await;
    assert!(shown.contains("zz.board@example.test"), "{shown}");
}

/// The details pane of a mail flow rule reads as the lab's for the same rule: conditions, actions, exceptions, comments, mode,
/// the additional properties and the version (the capture is git-ignored: it holds Microsoft's texts).
#[tokio::test]
async fn the_details_of_a_mail_flow_rule_read_as_the_lab_writes_them() {
    let Some(e) = env().await else { return };
    let capture = concat!(env!("CARGO_MANIFEST_DIR"), "/../../analysis/raw/ecp-captures/ec-ViewTransportRuleDetails.body");
    let Ok(lab) = std::fs::read_to_string(capture) else { return };
    let mut args = vec!["New-TransportRule", "-Name", "ZZ-ecpcontrols-rule", "-Enabled", "$false", "-Comments", "a <b> note", "-FromScope", "NotInOrganization"];
    args.extend(["-SubjectContainsWords", "zza,zzb", "-From", "alice@example.test", "-HeaderContainsMessageHeader", "X-Zz", "-HeaderContainsWords", "v"]);
    args.extend(["-WithImportance", "High", "-ExceptIfSentToScope", "NotInOrganization", "-ExceptIfMessageSizeOver", "2MB", "-PrependSubject", "[x] ", "-SetSCL", "5"]);
    args.extend(["-CopyTo", "alice@example.test", "-ApplyHtmlDisclaimerText", "zzd", "-ApplyHtmlDisclaimerLocation", "Prepend", "-StopRuleProcessing", "$true"]);
    args.extend(["-ActivationDate", "1/5/2027 3:00 PM"]);
    cmdlet_ok(&e, &args).await;
    let c = canary(&e, &e.admin).await;
    let cookies = format!("{}; msExchEcpCanary={c}", e.admin);
    let url = format!("/ecp/RulesEditor/TransportRules.svc/GetList?msExchEcpCanary={c}");
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &url, &[("content-type", JSON), ("cookie", &cookies)], br#"{"filter":null,"sort":null}"#.to_vec()))).await;
    let list = serde_json::from_str::<serde_json::Value>(&r.body()).unwrap()["d"].clone();
    let id = list["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let page = get(&e, &format!("/ecp/RulesEditor/ViewTransportRuleDetails.aspx?isNarrow=t&id={id}")).await;
    assert_eq!(page.status.as_u16(), 200);
    let panel = |body: &str| {
        let from = body.find("<div id=\"ResultPanePlaceHolder_detailPaneContent\"").expect("panel");
        body[from..from + body[from..].find("id=\"screenReaderHelperDiv\"").unwrap()].split_whitespace().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(panel(&page.body()), panel(&lab).replace("Administrator@contoso.com", "alice@example.test"));
}

/// The options home page renders (its quick links slab names a style sheet of its own), and a link whose text is a `Literal`
/// control has no white space around it, as the lab writes it.
#[tokio::test]
async fn the_options_home_page_renders_with_its_style_sheet() {
    let Some(e) = env().await else { return };
    let page = get(&e, "/ecp/PersonalSettings/HomePage.aspx?showhelp=false").await;
    assert_eq!(page.status.as_u16(), 200);
    let body = page.body();
    assert!(body.contains("/themes/options/main_default.css\" type=\"text/css\" rel=\"stylesheet\" /><link href=\"/ecp/15.2.2562.57/themes/options/homepagesprite.css\""), "{body}");
    assert!(body.contains("class=\"QuickLink\""));
}

#[tokio::test]
async fn the_archive_and_size_limit_dialogs_load_the_scripts_the_lab_loads() {
    let Some(e) = env().await else { return };
    for page in ["EnableArchiveMailbox", "EditArchiveMailbox", "EditMailboxMsgSizeRestriction"] {
        let got = get(&e, &format!("/ecp/UsersGroups/{page}.aspx?pwmcid=2&ReturnObjectType=1&dtm=2")).await;
        assert_eq!(got.status.as_u16(), 200, "{page}");
        let body = got.body();
        let scripts: Vec<&str> = body.split("<script src=\"/ecp/15.2.2562.57/scripts/").skip(1).filter_map(|s| s.split('"').next()).filter(|s| !s.starts_with("js.axd")).collect();
        let lab = ["microsoftajax.js", "flurry.js", "ajaxcontroltoolkit.js", "jquery.js", "common.js", "list.js", "wizardproperties.js", "wizard.js", "mailbox.js"];
        assert_eq!(scripts, lab, "{page}");
    }
}

#[tokio::test]
async fn a_litigation_hold_without_a_duration_is_set() {
    let Some(e) = env().await else { return };
    let refused = shell(&e, &["Set-Mailbox", "alice@example.test", "-LitigationHoldEnabled", "$true", "-LitigationHoldDuration", "30"]).await;
    assert!(refused.contains("can only be Unlimited"), "{refused}");
    cmdlet_ok(&e, &["Set-Mailbox", "alice@example.test", "-LitigationHoldEnabled", "$true", "-LitigationHoldDuration", "Unlimited"]).await;
    let got = cmdlet_ok(&e, &["Get-Mailbox", "alice@example.test", "--fl", "LitigationHoldEnabled,LitigationHoldDuration"]).await;
    assert!(got.contains("True") && got.contains("Unlimited"), "{got}");
}

#[tokio::test]
async fn the_litigation_hold_comment_and_url_are_kept() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["Set-Mailbox", "alice@example.test", "-RetentionComment", "Held for case 7", "-RetentionUrl", "https://legal.example.test/holds"]).await;
    let got = cmdlet_ok(&e, &["Get-Mailbox", "alice@example.test", "--fl", "RetentionComment,RetentionUrl"]).await;
    assert!(got.contains("Held for case 7") && got.contains("https://legal.example.test/holds"), "{got}");
    let long = shell(&e, &["Set-Mailbox", "alice@example.test", "-RetentionComment", &"x".repeat(1025)]).await;
    assert!(long.contains("maximum length is 1024"), "{long}");
    cmdlet_ok(&e, &["Set-Mailbox", "alice@example.test", "-RetentionComment", "$null"]).await;
    let got = cmdlet_ok(&e, &["Get-Mailbox", "alice@example.test", "--fl", "RetentionComment,RetentionUrl"]).await;
    assert!(!got.contains("Held for case 7") && got.contains("legal.example.test"), "{got}");
}

#[tokio::test]
async fn the_litigation_hold_dialog_saves_its_comment_and_url() {
    let Some(e) = env().await else { return };
    let r = set_object(&e, "MailboxService", "alice@example.test", serde_json::json!({"RetentionComment": "From the dialog", "RetentionUrl": "https://legal.example.test/x"})).await;
    let got = cmdlet_ok(&e, &["Get-Mailbox", "alice@example.test", "--fl", "RetentionComment,RetentionUrl"]).await;
    assert!(got.contains("From the dialog") && got.contains("https://legal.example.test/x"), "{got}\n{r}");
}

/// The details pane's "View details" of Litigation Hold shows the date and who put the mailbox on hold, which the client
/// takes from `MailboxFeatures`; an empty value is its "Litigation hold isn't enabled" / "None".
#[tokio::test]
async fn the_litigation_hold_date_and_owner_are_shown_and_cleared() {
    let Some(e) = env().await else { return };
    async fn shown(e: &Env) -> (String, String) {
        let got = answer(e, "GetObject", "schema=MailboxService&workflow=MailboxFeatures", &format!("{{\"identity\":{}}}", ident("alice@example.test"))).await;
        let o = &got["Output"][0];
        let text = |n: &str| o[n].as_str().unwrap_or_default().to_owned();
        (text("LitigationHoldDate"), text("LitigationHoldOwner"))
    }
    assert_eq!(shown(&e).await, (String::new(), String::new()));
    set_object(&e, "MailboxService", "alice@example.test", serde_json::json!({"LitigationHoldEnabled": true, "RetentionComment": "case 7"})).await;
    let (date, owner) = shown(&e).await;
    let stamped = chrono::NaiveDateTime::parse_from_str(&date, "%m/%d/%Y %I:%M:%S %p").unwrap_or_else(|err| panic!("{date}: {err}"));
    assert!((chrono::Local::now().naive_local() - stamped).num_minutes().abs() < 10, "{date}");
    assert!(owner.contains('@'), "the administrator who saved: {owner:?}");
    // Already on: the date is stamped again, the owner stays.
    cmdlet_ok(&e, &["Set-Mailbox", "alice@example.test", "-LitigationHoldOwner", "legal"]).await;
    cmdlet_ok(&e, &["Set-Mailbox", "alice@example.test", "-LitigationHoldDate", "2020-01-02 03:04:05"]).await;
    assert_eq!(shown(&e).await, ("1/2/2020 3:04:05 AM".to_owned(), "legal".to_owned()));
    cmdlet_ok(&e, &["Set-Mailbox", "alice@example.test", "-LitigationHoldEnabled", "$true"]).await;
    let (again, kept) = shown(&e).await;
    assert!(again != "1/2/2020 3:04:05 AM" && kept == "legal", "{again} {kept}");
    // Off: date, owner and note go.
    set_object(&e, "MailboxService", "alice@example.test", serde_json::json!({"LitigationHoldEnabled": false})).await;
    assert_eq!(shown(&e).await, (String::new(), String::new()));
    let got = cmdlet_ok(&e, &["Get-Mailbox", "alice@example.test", "--fl", "RetentionComment,LitigationHoldDate,LitigationHoldOwner"]).await;
    assert!(!got.contains("case 7") && !got.contains("legal"), "{got}");
    // The command line has no user of its own: no owner. A date given with the switch wins.
    cmdlet_ok(&e, &["Set-Mailbox", "alice@example.test", "-LitigationHoldEnabled", "$true", "-LitigationHoldDate", "2019-05-06"]).await;
    assert_eq!(shown(&e).await, ("5/6/2019 12:00:00 AM".to_owned(), String::new()));
    let bad = shell(&e, &["Set-Mailbox", "alice@example.test", "-LitigationHoldDate", "soon"]).await;
    assert!(bad.contains("Cannot convert value"), "{bad}");
}

/// The preloaded object of a property page: `vm-PreLoadResults`, decoded.
fn preloaded(page: &str) -> serde_json::Value {
    let raw = page.split_once("vm-PreLoadResults=\"json:").and_then(|(_, r)| r.split_once('"')).map(|(v, _)| v).unwrap_or_else(|| panic!("no preloaded object: {page}"));
    let raw = raw.replace("&quot;", "\"").replace("&#32;", " ").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    serde_json::from_str(&raw).unwrap()
}

/// The details pane's "View details" of In-Place Archive (`EditArchiveMailbox.aspx?...&dtm=2&sn=EditArchiveMailbox&id=`):
/// the page names no `ServiceUrl`, `PropertyPageSheet.ResolveServiceUrl` takes the schema from `sn`.
#[tokio::test]
async fn the_archive_dialog_of_the_details_pane_is_filled_and_saves() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["Enable-Mailbox", "bob@example.test", "-Archive"]).await;
    let list = answer(&e, "GetList", "schema=MailboxService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = list["Output"].as_array().unwrap().iter().find(|o| o["DisplayName"] == "Bob").unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let url = format!("/ecp/UsersGroups/EditArchiveMailbox.aspx?pwmcid=1&ReturnObjectType=1&dtm=2&sn=EditArchiveMailbox&id={id}");
    let open = || async {
        let got = get(&e, &url).await;
        assert_eq!(got.status.as_u16(), 200);
        let page = got.body().to_string();
        assert!(page.contains("vm-ServiceUrl=\"/ecp/DDI/DDIService.svc?schema=EditArchiveMailbox\""), "{page}");
        preloaded(&page)["Output"][0].clone()
    };
    let o = open().await;
    assert_eq!(o["ArchiveName"], serde_json::json!(["In-Place Archive -Bob"]), "{o}");
    assert!(o["ArchiveQuota"].as_str().is_some() && o["ArchiveWarningQuota"].as_str().is_some() && o["ArchiveState"]["Value"] == "Local", "{o}");

    let r = set_object(&e, "EditArchiveMailbox", &id, serde_json::json!({"ArchiveName": ["ZZ archive"], "ArchiveWarningQuota": "53687091200", "RemoteArchive": false})).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    let o = open().await;
    assert_eq!((&o["ArchiveName"], &o["ArchiveWarningQuota"]), (&serde_json::json!(["ZZ archive"]), &serde_json::json!("53687091200")), "{o}");

    // `DDIHelper.CheckSchemaName`
    let bad = get(&e, &format!("/ecp/UsersGroups/EditArchiveMailbox.aspx?sn=../x&id={id}")).await;
    assert_eq!(bad.status.as_u16(), 400);
}

/// Every command of a details pane that opens with `DataTransferMode.Isolation`, for a feature exmail has: the dialog's page
/// carries its object and the service to save it with. `EditMobileMailbox` is in `tests_walk`; `ViewMailboxHoldDetails`
/// (`ShowHoldCommand`) needs `Get-MailboxSearch` (`UsersGroups/Web.config`), which exmail has no role for.
#[tokio::test]
async fn the_dialogs_opened_in_isolation_carry_their_object() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["Enable-Mailbox", "bob@example.test", "-Archive"]).await;
    let list = answer(&e, "GetList", "schema=MailboxService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = list["Output"].as_array().unwrap().iter().find(|o| o["DisplayName"] == "Bob").unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    for page in ["UsersGroups/EditArchiveMailbox.aspx?sn=EditArchiveMailbox&", "UsersGroups/EnableArchiveMailbox.aspx?", "UsersGroups/EditOwaMailboxFeature.aspx?"] {
        let got = get(&e, &format!("/ecp/{page}pwmcid=1&dtm=2&id={id}")).await;
        assert_eq!(got.status.as_u16(), 200, "{page}: {}", got.body());
        let body = got.body().to_string();
        let ready = body.contains("vm-PreLoadResults=\"json:") && body.contains("vm-ServiceUrl=\"");
        assert!(ready, "{page}: {body}");
        assert!(preloaded(&body)["ErrorRecords"].as_array().is_none_or(Vec::is_empty), "{page}");
    }
}

#[tokio::test]
async fn the_copy_page_of_a_mail_flow_rule_reads_the_rule_and_names_it_a_copy() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-TransportRule", "-Name", "tag external", "-FromScope", "NotInOrganization", "-PrependSubject", "[ext] "]).await;
    let c = canary(&e, &e.admin).await;
    let all = format!("{}; msExchEcpCanary={c}", e.admin);
    let list = run(ex_ecp::handle(e.state.clone(), request("POST", &format!("/ecp/RulesEditor/TransportRules.svc/GetList?msExchEcpCanary={c}"), &[("content-type", JSON), ("cookie", &all)], br#"{"filter":null,"sort":null}"#.to_vec()))).await;
    let v: serde_json::Value = serde_json::from_str(&list.body()).unwrap();
    let id = v["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let page = get(&e, &format!("/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=3&ReturnObjectType=1&id={id}&mode=copy")).await;
    assert_eq!(page.status.as_u16(), 200);
    assert!(page.body().contains("Copy of tag external"));
    // The web route does not have the method (`ITransportRules`), as on the lab.
    let web = run(ex_ecp::handle(e.state.clone(), request("POST", &format!("/ecp/RulesEditor/TransportRules.svc/GetObjectForNew?msExchEcpCanary={c}"), &[("content-type", JSON), ("cookie", &all)], br#"{"identity":null}"#.to_vec()))).await;
    assert_eq!(web.status.as_u16(), 404);
}

#[tokio::test]
async fn the_details_of_a_management_role_show_its_scopes() {
    let Some(e) = env().await else { return };
    let body = r#"{"identity":{"DisplayName":"Mail Recipients","RawIdentity":"Mail Recipients"}}"#;
    let c = canary(&e, &e.admin).await;
    let all = format!("{}; msExchEcpCanary={c}", e.admin);
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &format!("/ecp/UsersGroups/ManagementRoles.svc/GetObject?msExchEcpCanary={c}"), &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await;
    let v: serde_json::Value = serde_json::from_str(&r.body()).unwrap();
    let role = &v["d"]["Output"][0];
    assert_eq!(role["ImplicitRecipientWriteScopeName"], "Organization");
    assert_eq!(role["ImplicitConfigWriteScopeName"], "OrganizationConfig");
    let page = get(&e, "/ecp/Pickers/ViewManagementRoles.aspx?isNarrow=t&id=Mail%20Recipients").await;
    assert_eq!(page.status.as_u16(), 200);
    assert!(page.body().contains("OrganizationConfig"));
}

#[tokio::test]
async fn the_unit_and_database_pickers_list_what_the_lab_lists() {
    let Some(e) = env().await else { return };
    let query = r#"{"filter":{"Parameters":{}},"sort":null}"#;
    let units = answer(&e, "GetList", "schema=OrganizationalUnitPicker", query).await;
    let root = &units["Output"][0];
    assert_eq!(root["Name"], "root");
    assert_eq!(root["Children"][0]["Name"], "example.test");
    assert_eq!(root["Children"][0]["Children"][0]["Name"], "Users");
    let users = root["Children"][0]["Children"][0]["ID"].as_str().unwrap().to_owned();
    cmdlet_ok(&e, &["New-Mailbox", "-PublicFolder", "-Name", "pfbox", "-OrganizationalUnit", &users]).await;
    let dbs = answer(&e, "GetList", "schema=MailboxDatabasePicker", query).await;
    assert_eq!(dbs["Output"].as_array().map(Vec::len), Some(1), "{dbs}");
    let none = answer(&e, "GetList", "schema=MailboxDatabasePicker", r#"{"filter":{"Parameters":{"Version":"14"}},"sort":null}"#).await;
    assert_eq!(none["Output"].as_array().map(Vec::len), Some(0), "{none}");
}

#[tokio::test]
async fn a_public_folder_mailbox_in_the_list_can_be_opened_and_saved() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-Mailbox", "-PublicFolder", "-Name", "pfbox"]).await;
    let list = answer(&e, "GetList", "schema=PublicFolderMailboxService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = list["Output"][0]["Identity"]["RawIdentity"].as_str().expect("an identity").to_owned();
    let page = get(&e, &format!("/ecp/PublicFolders/EditPublicFolderMailbox.aspx?pwmcid=1&id={id}")).await;
    assert_eq!(page.status.as_u16(), 200);
    let saved = set_object(&e, "PublicFolderMailboxService", &id, serde_json::json!({"Name": "pfbox2"})).await;
    assert_eq!(saved["Output"][0]["Name"], "pfbox2", "{saved}");
}

#[tokio::test]
async fn the_photo_download_answers_an_empty_picture_and_wants_the_canary() {
    let Some(e) = env().await else { return };
    let c = canary(&e, &e.admin).await;
    let all = format!("{}; msExchEcpCanary={c}", e.admin);
    let url = "/ecp/PersonalSettings/~/Download.aspx?Identity=alice@example.test&handlerClass=UserPhotoDownloadHandler&preview=false";
    let ok = run(ex_ecp::handle(e.state.clone(), request("GET", &format!("{url}&msExchEcpCanary={c}"), &[("cookie", &all)], Vec::new()))).await;
    assert_eq!(ok.status.as_u16(), 200);
    assert!(ok.body().is_empty());
    let refused = get(&e, url).await;
    assert_eq!(refused.status.as_u16(), 400);
}

#[tokio::test]
async fn a_database_copy_of_the_details_pane_can_be_opened() {
    let Some(e) = env().await else { return };
    let list = answer(&e, "GetList", "schema=Databases", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let db = list["Output"][0]["Identity"]["RawIdentity"].as_str().expect("a database").to_owned();
    let pane = answer(&e, "GetObject", "schema=Databases&workflow=GetForSDO", &format!("{{\"identity\":{}}}", ident(&db))).await;
    let copy = pane["Output"][0]["DatabaseCopies"][0]["RawIdentity"].as_str().unwrap_or_else(|| panic!("{pane}")).to_owned();
    let page = get(&e, &format!("/ecp/DBMgmt/EditDataBaseCopy.aspx?pwmcid=1&id={copy}")).await;
    assert_eq!(page.status.as_u16(), 200);
    let object = preloaded(&page.body());
    assert_eq!(object["ErrorRecords"], serde_json::json!([]), "{object}");
    let o = &object["Output"][0];
    assert_eq!((&o["ActivationPreference"], &o["ReplayLagTime"], &o["DatabaseCopiesLength"]), (&serde_json::json!(1), &serde_json::json!("0"), &serde_json::json!(1)), "{object}");
    // the fields of the lab's answer
    let lab = concat!(env!("CARGO_MANIFEST_DIR"), "/../../analysis/live/ecp/bodies/dbcopy-get.json");
    let Ok(lab) = std::fs::read(lab) else { return };
    let lab: serde_json::Value = serde_json::from_slice(&lab).unwrap();
    let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys(o), keys(&lab["d"]["Output"][0]), "{object}");
}

/// `ViewMailboxHoldDetails.aspx` (`UsersGroups/Web.config`: `Get-MailboxSearch`) and the pane's link to it (`CanShowHoldRoles`),
/// for an administrator without that role, as the lab answers: 403, and the section is hidden.
#[tokio::test]
async fn the_hold_details_need_the_mailbox_search_role() {
    let Some(e) = env().await else { return };
    let list = answer(&e, "GetList", "schema=MailboxService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = list["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let page = get(&e, &format!("/ecp/UsersGroups/ViewMailboxHoldDetails.aspx?pwmcid=1&dtm=2&id={id}")).await;
    assert_eq!(page.status.as_u16(), 403);
    let pane = get(&e, &format!("/ecp/UsersGroups/ViewUserMailboxDetails.aspx?showhelp=false&id={id}")).await;
    assert_eq!(pane.status.as_u16(), 200);
    assert!(pane.body().contains("\"CanShowHoldRoles\":false"), "{}", pane.body());
}

/// `UsersGroups/myorg.aspx` and `PersonalSettings/myself.aspx` (the sitemap's top nodes) are empty pages behind URL
/// authorization; the lab gives a user `myself` and refuses `myorg`.
#[tokio::test]
async fn the_empty_pages_of_the_navigation_follow_url_authorization() {
    let Some(e) = env().await else { return };
    for (who, path, status) in [(&e.admin, "UsersGroups/myorg.aspx", 200), (&e.admin, "PersonalSettings/myself.aspx", 200), (&e.user, "PersonalSettings/myself.aspx", 200), (&e.user, "UsersGroups/myorg.aspx", 403)] {
        let got = run(ex_ecp::handle(e.state.clone(), request("GET", &format!("/ecp/{path}"), &[("cookie", who)], Vec::new()))).await;
        assert_eq!(got.status.as_u16(), status, "{path}: {}", got.body());
        if status == 200 {
            assert_eq!(got.body().to_string(), "\r\n<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd\">\r\n<html xmlns=\"http://www.w3.org/1999/xhtml\">\r\n<head id=\"Head1\"><title>\r\n\r\n</title></head>\r\n<body />\r\n</html>\r\n", "{path}");
        }
    }
}

/// ASP.NET's `ScriptManager` emits a script once however many times it is referenced. A second `common.js` redefines the client's
/// classes under the running page: the public folder dialog stayed empty.
#[tokio::test]
async fn a_page_loads_each_script_once() {
    let Some(e) = env().await else { return };
    // the page's `ScriptManagerProxy` references `Client.Common.js`, a script of the framework set
    let body = get(&e, "/ecp/PublicFolders/EditPublicFolders.aspx?pwmcid=2&ReturnObjectType=1&id=00000000").await.body().to_string();
    let scripts: Vec<&str> = body.split("<script src=\"").skip(1).filter_map(|s| s.split('"').next()).collect();
    assert!(scripts.iter().any(|s| s.ends_with("/common.js")), "{scripts:?}");
    for (i, s) in scripts.iter().enumerate() {
        assert!(!scripts[..i].contains(s), "{s} twice in {scripts:?}");
    }
}

/// The general and mail tabs of a mail-enabled public folder's dialog read their values from `GetObject`.
#[tokio::test]
async fn a_mail_enabled_public_folder_has_a_display_name() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-Mailbox", "-PublicFolder", "-Name", "pfbox"]).await;
    cmdlet_ok(&e, &["New-PublicFolder", "-Name", "ZZmail"]).await;
    cmdlet_ok(&e, &["Enable-MailPublicFolder", "-Identity", "\\ZZmail"]).await;
    let list = answer(&e, "GetList", "schema=PublicFoldersService", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = list["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let got = answer(&e, "GetObject", "schema=PublicFoldersService&workflow=General", &format!("{{\"identity\":{}}}", ident(&id))).await;
    let row = &got["Output"][0];
    assert_eq!((row["Alias"].as_str(), row["DisplayName"].as_str()), (Some("ZZmail"), Some("ZZmail")), "{got}");
    // The public folder mailbox, and the time of a folder that holds nothing (`12/24/2026 3:19 AM` in the lab).
    assert_eq!(row["ContentMailboxName"], "pfbox", "{got}");
    let modified = row["LastModificationTime"].as_str().unwrap_or_default();
    assert!(modified.matches('/').count() == 2 && modified.ends_with('M') && modified.matches(':').count() == 1, "{got}");

    // The Delegation tab's workflow asks for the folder's permissions.
    let delegation = answer(&e, "GetObject", "schema=PublicFoldersService&workflow=Delegation", &format!("{{\"identity\":{}}}", ident(&id))).await;
    assert_eq!(delegation["ErrorRecords"].as_array().map(Vec::len), Some(0), "{delegation}");

    // The dialog's Save, then `Set-MailPublicFolder -DisplayName`'s constraints.
    let saved = save_folder(&e, &id, serde_json::json!({"DisplayName": "Renamed folder"})).await;
    assert_eq!(saved["ErrorRecords"].as_array().map(Vec::len), Some(0), "{saved}");
    for (bad, why) in [(" x", "leading or trailing whitespace"), (&"x".repeat(257) as &str, "The maximum length is 256")] {
        let refused = save_folder(&e, &id, serde_json::json!({"DisplayName": bad})).await;
        assert!(refused.to_string().contains(why), "{refused}");
    }
    let got = answer(&e, "GetObject", "schema=PublicFoldersService&workflow=General", &format!("{{\"identity\":{}}}", ident(&id))).await;
    let row = &got["Output"][0];
    assert_eq!((row["DisplayName"].as_str(), row["Name"].as_str()), (Some("Renamed folder"), Some("ZZmail")), "{got}");
}

/// Removing and disabling a mailbox on litigation hold from the admin center shows Exchange's refusal.
#[tokio::test]
async fn a_held_mailbox_is_not_removed_or_disabled() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["Set-Mailbox", "bob@example.test", "-LitigationHoldEnabled", "$true"]).await;
    let one = format!("{{\"identities\":[{}],\"parameters\":null}}", ident("bob@example.test"));
    let r = answer(&e, "RemoveObjects", "schema=MailboxService", &one).await;
    let m = r["ErrorRecords"][0]["Message"].as_str().unwrap_or_default();
    assert!(m.starts_with("Exchange can't remove the mailbox \"") && m.ends_with("because it is on litigation hold."), "{r}");
    for (schema, workflow) in [("MailboxService", "DisableMailbox"), ("ViewUserMailboxDetails", "DisableArchive")] {
        let body = format!("{{\"identity\":{},\"properties\":{}}}", ident("bob@example.test"), param(serde_json::json!({})));
        let r = answer(&e, "SetObject", &format!("schema={schema}&workflow={workflow}"), &body).await;
        let m = r["ErrorRecords"][0]["Message"].as_str().unwrap_or_default();
        assert!(m.starts_with("Exchange can't disable the mailbox \""), "{workflow}: {r}");
    }
    assert!(cmdlet_ok(&e, &["Get-Mailbox", "bob@example.test"]).await.to_ascii_lowercase().contains("bob"));
}

/// The New wizard of send connectors names a source server: this one is what a connector has anyway, another is refused.
#[tokio::test]
async fn a_send_connector_of_the_wizard_is_created_with_this_server() {
    let Some(e) = env().await else { return };
    let body = |server: &str| {
        param(serde_json::json!({"Name": "ZZwizard", "SendConnectorType": "Custom", "DNSRoutingEnabled": true, "AddressSpaces": ["SMTP:zzwizard.example;1"],
            "SourceTransportServers": [ident(server)], "IsScopedConnector": false, "UseExternalDNSServersEnabled": false}))
    };
    let r = ddi(&e, &e.admin, "NewObject", "schema=SendConnectors", &format!("{{\"properties\":{}}}", body("elsewhere"))).await;
    assert!(r.body().contains("CmdletAccessDeniedException"), "{}", r.body());
    let host = e.state.config.hostname.split('.').next().unwrap().to_ascii_uppercase();
    answer(&e, "NewObject", "schema=SendConnectors", &format!("{{\"properties\":{}}}", body(&host))).await;
    let listed = cmdlet_ok(&e, &["Get-SendConnector", "ZZwizard", "--fl", "AddressSpaces,SourceTransportServers"]).await;
    assert!(listed.contains("zzwizard.example") && listed.contains(&host), "{listed}");

    // The edit dialog sends the source servers back on every save.
    let guid = cmdlet_ok(&e, &["Get-SendConnector", "ZZwizard", "--fl", "Identity"]).await;
    assert!(guid.contains("ZZwizard"), "{guid}");
    let list = answer(&e, "GetList", "schema=SendConnectors", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let id = list["Output"].as_array().unwrap().iter().find(|o| o["Name"] == "ZZwizard").unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let saved = set_object(&e, "SendConnectors", &id, serde_json::json!({"Comment": "ZZ kept", "SourceTransportServers": [ident(&host)], "DNSRoutingEnabled": true})).await;
    assert_eq!(saved["ErrorRecords"].as_array().map(Vec::len), Some(0), "{saved}");
    let listed = cmdlet_ok(&e, &["Get-SendConnector", "ZZwizard", "--fl", "Comment"]).await;
    assert!(listed.contains("ZZ kept"), "{listed}");
}

/// The edit dialog of a mail flow rule sends `Priority` as a string.
#[tokio::test]
async fn a_rules_priority_may_be_sent_as_text() {
    let Some(e) = env().await else { return };
    cmdlet_ok(&e, &["New-TransportRule", "-Name", "ZZprio", "-PrependSubject", "[x] "]).await;
    let c = canary(&e, &e.admin).await;
    let all = format!("{}; msExchEcpCanary={c}", e.admin);
    let listed = cmdlet_ok(&e, &["Get-TransportRule", "ZZprio", "--fl", "Guid"]).await;
    let guid = listed.split(':').nth(1).unwrap().trim();
    let body = serde_json::json!({"identity": ident(guid), "properties": {"Comments": "ZZ text", "Priority": "0"}}).to_string();
    let path = format!("/ecp/RulesEditor/TransportRules.svc/SetObject?msExchEcpCanary={c}");
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.into_bytes()))).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let listed = cmdlet_ok(&e, &["Get-TransportRule", "ZZprio", "--fl", "Comments"]).await;
    assert!(listed.contains("ZZ text"), "{listed}");
}
