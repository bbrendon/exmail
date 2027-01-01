//! Slice 8b: the save workflows of the group, contact, mail user, resource and shared mailbox dialogs (UniversalGroups, MailContact,
//! MailUserService, ResourceMailboxService, SharedMailboxService) through the real handler, against lab captures
//! (`analysis/live/ecp/bodies/g8b-*.json`). Tests skip when the operator files are absent.
//! (`analysis/live/ecp/bodies/g8-*.json`). Tests skip when the operator's files are absent.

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

/// A synthetic schema around the remote domain cmdlets (the data type name is the cmdlet noun).
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

struct Env {
    state: AppState,
    _dir: tempfile::TempDir,
    admin: String,
    user: String,
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn set_cookies(&self) -> Vec<String> {
        self.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).map(str::to_owned).collect()
    }
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|e| panic!("{e}: {}", self.body()))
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

async fn cmdlet(e: &Env, line: &[&str]) {
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("DDI")).unwrap();
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").unwrap();
    // The operator's own schema files, when this machine has them (never committed).
    let operator = std::path::Path::new(OPERATOR);
    if operator.join("DDI/DistributionGroups.xaml").exists() {
        for f in std::fs::read_dir(operator.join("DDI")).unwrap().flatten() {
            let n = f.file_name();
            if n.to_string_lossy().ends_with(".xaml") {
                std::fs::copy(f.path(), ecp.join("DDI").join(&n)).unwrap();
            }
        }
        if operator.join("bin").is_dir() {
            std::os::unix::fs::symlink(operator.join("bin"), ecp.join("bin")).unwrap();
        }
    }
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut e = Env { state, _dir: dir, admin: String::new(), user: String::new() };
    cmdlet(&e, &["Add-RoleGroupMember", "Organization Management", "-Member", "alice@example.test"]).await;
    e.admin = login(&e.state, "alice@example.test").await;
    e.user = login(&e.state, "bob@example.test").await;
    e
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



fn have_operator() -> bool {
    std::path::Path::new(OPERATOR).join("DDI/DistributionGroups.xaml").exists()
}

fn lab(name: &str) -> serde_json::Value {
    let p = format!("{}/../../analysis/live/ecp/bodies/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap()
}

fn keys(v: &serde_json::Value) -> Vec<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

const LIST: &str = r#"{"filter":{"Parameters":{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel"}},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#;

async fn make(e: &Env) {
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ9dg", "-Type", "Distribution"]).await;
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ9sg", "-Type", "Security"]).await;
    cmdlet(e, &["New-MailContact", "-Name", "ZZ9contact", "-ExternalEmailAddress", "zz9contact@example.org"]).await;
    cmdlet(e, &["New-MailUser", "-Password", "P@ssw0rd-1x", "-Name", "ZZ9mu", "-ExternalEmailAddress", "zz9mu@example.org", "-Alias", "ZZ9mu", "-UserPrincipalName", "zz9mu@example.test"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ9room", "-Room"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ9equip", "-Equipment"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ9shared", "-Shared"]).await;
}

/// The identity (JSON) of a recipient: the list of `list_schema` answers it.
async fn ident(e: &Env, name: &str) -> String {
    for s in ["DistributionGroups", "MailUserService", "ResourceMailboxService", "SharedMailboxService"] {
        let l = ddi(e, &e.admin, "GetList", &format!("schema={s}"), LIST).await.json();
        if let Some(r) = l["d"]["Output"].as_array().and_then(|a| a.iter().find(|r| r["Identity"]["DisplayName"] == name)) {
            return r["Identity"].to_string();
        }
    }
    panic!("no {name}");
}

async fn get(e: &Env, schema: &str, name: &str) -> Resp {
    let id = ident(e, name).await;
    ddi(e, &e.admin, "GetObject", &format!("schema={schema}"), &format!("{{\"identity\":{id}}}")).await
}

/// The paths at which two JSON values differ (at most a few), for a readable failure.
fn diff(a: &serde_json::Value, b: &serde_json::Value, path: &str, out: &mut Vec<String>) {
    if out.len() > 12 {
        return;
    }
    match (a, b) {
        (serde_json::Value::Object(x), serde_json::Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(p, q, &format!("{path}/{k}"), out),
                    (Some(_), None) => out.push(format!("{path}/{k}: only in exmail")),
                    _ => out.push(format!("{path}/{k}: only in the lab")),
                }
            }
        }
        (serde_json::Value::Array(x), serde_json::Value::Array(y)) if x.len() == y.len() => x.iter().zip(y).enumerate().for_each(|(i, (p, q))| diff(p, q, &format!("{path}/{i}"), out)),
        _ if a != b => out.push(format!("{path}: {a} <> {b}")),
        _ => {}
    }
}

/// A GetObject answer equals the lab's: cmdlets, errors, read-only and no-access lists, validators, the keys of the row in order and every
/// value except what differs by construction (`skip`: identities are other GUIDs, the lab's creator owns what it creates).
async fn same_get(e: &Env, schema: &str, name: &str, capture: &str, skip: &[&str]) {
    let r = get(e, schema, name).await;
    assert_eq!(r.status.as_u16(), 200, "{schema} {name}: {}", r.body());
    let (ex, lab) = (r.json(), lab(capture));
    let norm = |v: &serde_json::Value| -> serde_json::Value { serde_json::from_str(&v.to_string().replace("@example.test", "@contoso.com").replace("example.test/", "contoso.com/")).unwrap() };
    for k in ["Cmdlets", "ErrorRecords", "Informations", "Warnings", "IsDDIEnabled", "NoAccessProperties", "ReadOnlyProperties", "Validators"] {
        let mut d = Vec::new();
        diff(&norm(&ex["d"][k]), &lab["d"][k], k, &mut d);
        assert!(d.is_empty(), "{schema} {name}: {d:#?}");
    }
    let (a, b) = (norm(&ex["d"]["Output"][0]), &lab["d"]["Output"][0]);
    assert_eq!(keys(&a), keys(b), "{schema} {name}: keys");
    let mut d = Vec::new();
    for k in keys(b) {
        if skip.contains(&k.as_str()) {
            continue;
        }
        // exmail's addresses are lower case, the lab keeps the case of the name
        let lower = |v: &serde_json::Value| -> serde_json::Value { serde_json::from_str(&v.to_string().to_lowercase()).unwrap() };
        diff(&lower(&a[&k]), &lower(&b[&k]), &k, &mut d);
    }
    assert!(d.is_empty(), "{schema} {name}: {d:#?}");
}

#[tokio::test]
async fn group_get_object_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    same_get(&e, "UniversalGroups", "ZZ9dg", "g8b-get-dg.json", &["Identity", "ManagedBy"]).await;
    same_get(&e, "UniversalGroups", "ZZ9sg", "g8b-get-sg.json", &["Identity", "ManagedBy"]).await;
}

/// A cmdlet's answer as `Format-List` text (the directory seen by the shell, not by the DDI service).
async fn shell_fl(e: &Env, line: &[&str], props: &str) -> String {
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let mut args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
    args.extend(["--fl".to_owned(), props.to_owned()]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
    String::from_utf8_lossy(&out).into_owned()
}

fn id_json(v: &serde_json::Value) -> String {
    v.to_string()
}

async fn set(e: &Env, schema: &str, name: &str, params: &str) -> Resp {
    let id = ident(e, name).await;
    let body = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"__type\":\"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel\",{params}}}}}}}");
    ddi(e, &e.admin, "SetObject", &format!("schema={schema}"), &body).await
}

/// The envelope of a Set/New answer equals the lab's (cmdlets in order, no errors, the output columns); `norm` changes both sides.
fn same_save(r: &Resp, capture: &str, skip: &[&str]) {
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let (ex, lab) = (r.json(), lab(capture));
    for k in ["Cmdlets", "ErrorRecords", "Informations", "Warnings", "NoAccessProperties", "ReadOnlyProperties"] {
        assert_eq!(ex["d"][k], lab["d"][k], "{k}: {}", r.body());
    }
    let (a, b) = (&ex["d"]["Output"][0], &lab["d"]["Output"][0]);
    assert_eq!(keys(a), keys(b), "output keys: {}", r.body());
    for k in keys(b) {
        if skip.contains(&k.as_str()) {
            continue;
        }
        assert_eq!(a[&k].to_string().to_lowercase().replace("@example.test", "@contoso.com").replace("example.test/", "contoso.com/"), b[&k].to_string().to_lowercase(), "{k}");
    }
}

#[tokio::test]
async fn group_set_object_equals_the_lab_and_changes_the_directory() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    let r = set(&e, "UniversalGroups", "ZZ9dg", r#""Notes":"zz9 notes","DisplayName":"ZZ9dg disp""#).await;
    same_save(&r, "g8b-set-dg-notes.json", &["Identity"]);
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ9dg"], "DisplayName,Notes").await;
    assert!(fl.contains("ZZ9dg disp"), "{fl}");
    let fl = shell_fl(&e, &["Get-Group", "ZZ9dg"], "Notes").await;
    assert!(fl.contains("zz9 notes"), "{fl}");

    let c = ident(&e, "ZZ9contact").await;
    let m = ident(&e, "ZZ9mu").await;
    // exmail's owners and moderators are mailboxes or groups (a mail user has no account to hold the right): bob stands in for the lab's mail user
    let bob = r#"{"__type":"Identity:ECP","DisplayName":"Bob","RawIdentity":"bob@example.test"}"#;
    let r = set(&e, "UniversalGroups", "ZZ9dg", &format!("\"Members\":[{c},{m}],\"ManagedBy\":[{bob}],\"ModerationEnabled\":true,\"ModeratedBy\":[{bob}],\"MemberJoinRestriction\":\"ApprovalRequired\"")).await;
    same_save(&r, "g8b-set-dg-members.json", &["Identity"]);
    let fl = shell_fl(&e, &["Get-DistributionGroupMember", "ZZ9dg"], "Name").await;
    assert!(fl.contains("ZZ9contact") && fl.contains("ZZ9mu"), "{fl}");
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ9dg"], "ManagedBy,ModerationEnabled,ModeratedBy,MemberJoinRestriction").await;
    assert!(fl.contains("Bob") && fl.contains("True") && fl.contains("ApprovalRequired"), "{fl}");
    // the member list is replaced: an empty list removes the members
    let r = set(&e, "UniversalGroups", "ZZ9dg", r#""Members":[]"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let fl = shell_fl(&e, &["Get-DistributionGroupMember", "ZZ9dg"], "Name").await;
    assert!(!fl.contains("ZZ9mu"), "{fl}");
    let _ = id_json;
}

const BOB: &str = r#"{"__type":"Identity:ECP","DisplayName":"Bob","RawIdentity":"bob@example.test"}"#;

async fn new_object(e: &Env, schema: &str, params: &str) -> Resp {
    let body = format!(r#"{{"properties":{{"Parameters":{{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel",{params}}}}}}}"#);
    ddi(e, &e.admin, "NewObject", &format!("schema={schema}"), &body).await
}

#[tokio::test]
async fn group_new_object_equals_the_lab_and_creates_the_group() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    // GetObjectForNew: the validators equal the lab's; the caller has a mailbox, so she is the default owner (`GetObjectForNewPostAction`:
    // the lab's caller has none and its output is empty)
    let r = ddi(&e, &e.admin, "GetObjectForNew", "schema=UniversalGroups", r#"{"identity":null}"#).await;
    let (ex, lab) = (r.json(), lab("g8b-getnew-dg.json"));
    assert_eq!(ex["d"]["Validators"], lab["d"]["Validators"], "{}", r.body());
    assert_eq!(ex["d"]["Cmdlets"], lab["d"]["Cmdlets"]);
    assert_eq!(ex["d"]["Output"][0]["ManagedBy"][0]["DisplayName"], "Alice", "{}", r.body());

    let c = ident(&e, "ZZ9contact").await;
    let r = new_object(&e, "UniversalGroups", &format!(r#""Name":"ZZ9newdg","Alias":"ZZ9newdg","ManagedBy":[{BOB}],"Members":[{c}],"MemberJoinRestriction":"Open","MemberDepartRestriction":"Closed","Notes":"new notes","RequireSenderAuthenticationEnabled":false,"CopyOwnerToMember":true"#)).await;
    same_save(&r, "g8b-new-dg.json", &[]);
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ9newdg"], "GroupType,ManagedBy,MemberJoinRestriction,MemberDepartRestriction,RequireSenderAuthenticationEnabled").await;
    assert!(fl.contains("Bob") && fl.contains("Open") && fl.contains("Closed") && fl.contains("False"), "{fl}");
    let fl = shell_fl(&e, &["Get-DistributionGroupMember", "ZZ9newdg"], "Name").await;
    assert!(fl.contains("ZZ9contact") && fl.contains("Bob"), "{fl}");
    let fl = shell_fl(&e, &["Get-Group", "ZZ9newdg"], "Notes").await;
    assert!(fl.contains("new notes"), "{fl}");

    let r = new_object(&e, "UniversalGroups", &format!(r#""Name":"ZZ9newsg","Alias":"ZZ9newsg","ManagedBy":[{BOB}],"IsSecurityGroupType":true"#)).await;
    same_save(&r, "g8b-new-sg.json", &[]);
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ9newsg"], "GroupType").await;
    assert!(fl.contains("SecurityEnabled"), "{fl}");
    // a second group of the name is refused with the cmdlet's error
    let r = new_object(&e, "UniversalGroups", &format!(r#""Name":"ZZ9newsg","Alias":"ZZ9newsg2","ManagedBy":[{BOB}]"#)).await;
    assert!(r.json()["d"]["ErrorRecords"][0]["Message"].as_str().is_some_and(|m| !m.is_empty()), "{}", r.body());
}

#[tokio::test]
async fn group_remove_objects_equals_the_lab_and_removes_the_group() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    let id = ident(&e, "ZZ9sg").await;
    let r = ddi(&e, &e.admin, "RemoveObjects", "schema=DistributionGroups&workflow=RemoveDistributionGroup", &format!("{{\"identities\":[{id}],\"parameters\":null}}")).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    assert_eq!(r.json(), lab("g8b-remove-dg.json"), "{}", r.body());
    let l = ddi(&e, &e.admin, "GetList", "schema=DistributionGroups", LIST).await.json();
    let names: Vec<String> = l["d"]["Output"].as_array().unwrap().iter().map(|r| r["Identity"]["DisplayName"].as_str().unwrap_or_default().to_owned()).collect();
    assert!(!names.contains(&"ZZ9sg".to_owned()) && names.contains(&"ZZ9dg".to_owned()), "{names:?}");
}

#[tokio::test]
async fn mail_user_get_object_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    // The lab's address policy gives a mail user a primary address in the default domain (`EmailAddressPolicyEnabled`, a second
    // `EmailAddresses` item); exmail's mail user has only its external address.
    same_get(&e, "MailUserService", "ZZ9mu", "g8b-get-mu.json", &["Identity", "EmailAddressPolicyEnabled", "EmailAddresses"]).await;
}

#[tokio::test]
async fn mail_user_set_object_equals_the_lab_and_changes_the_directory() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    let r = set(&e, "MailUserService", "ZZ9mu", r#""DisplayName":"ZZ9mu disp","City":"Paris","Notes":"mu notes","CustomAttribute1":"ca1""#).await;
    println!("{}", r.body());
    // `WhenChanged` and the address policy's secondary address differ by construction
    same_save(&r, "g8b-set-mu.json", &["Identity", "WhenChanged", "EmailAddressesTxt", "EmailAddressPolicyEnabled"]);
    let fl = shell_fl(&e, &["Get-User", "ZZ9mu"], "City,Notes").await;
    assert!(fl.contains("Paris") && fl.contains("mu notes"), "{fl}");
    let fl = shell_fl(&e, &["Get-MailUser", "ZZ9mu"], "DisplayName,CustomAttribute1").await;
    assert!(fl.contains("ZZ9mu disp") && fl.contains("ca1"), "{fl}");
}

#[tokio::test]
async fn contact_get_object_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    // The lab's address policy adds a primary address in the default domain to a contact (`EmailAddresses`, `FilteredEmailAddresses`).
    same_get(&e, "MailContact", "ZZ9contact", "g8b-get-contact.json", &["Identity", "EmailAddresses", "FilteredEmailAddresses"]).await;
}

#[tokio::test]
async fn resource_get_object_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make(&e).await;
    // Skipped: `Database` (the lab's database name), `FullAccessPermissions` (the lab's system ACEs) and `EmailAddressPolicyEnabled`
    // (exmail stamps no policy flag on mailboxes).
    let skip = ["Identity", "Database", "FullAccessPermissions", "EmailAddressPolicyEnabled"];
    same_get(&e, "ResourceMailboxService", "ZZ9room", "g8b-get-room.json", &skip).await;
    same_get(&e, "ResourceMailboxService", "ZZ9equip", "g8b-get-equip.json", &skip).await;
}
