//! The journal rules pages (`JournalRules.svc`, `JournalReportNdrTo.svc`) through the real handler (slice 10b). Answers have the shape of the lab's
//! (`analysis/live/ecp/bodies/*.json`, 2026-12-22).

#![allow(dead_code)]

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



/// The operator's own page files (never committed): the pages need them.
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

fn operator_present() -> bool {
    std::path::Path::new(OPERATOR).join("default.aspx").is_file()
}

#[allow(dead_code)]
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
    fn h(&self, n: &str) -> &str {
        self.headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("")
    }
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


struct Users {
    admin: String,
    manager: String,
    nobody: String,
}

async fn env() -> (Env, Users) {
    let dir = tempfile::tempdir().unwrap();
    let ecp = std::path::PathBuf::from(OPERATOR);
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    for (a, n) in [("alice@example.test", "Alice"), ("bob@example.test", "Bob"), ("carol@example.test", "Carol")] {
        store.create_account(a, n, Some(&hash)).await.unwrap();
    }
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut e = Env { state, _dir: dir, admin: String::new(), user: String::new() };
    cmdlet(&e, &["Add-RoleGroupMember", "Organization Management", "-Member", "alice@example.test"]).await;
    // bob holds the Role Management role through a custom group (he is not in Organization Management)
    cmdlet(&e, &["New-RoleGroup", "ZZ-rm", "-Roles", "Role Management", "-Members", "bob@example.test"]).await;
    let u = Users { admin: login(&e.state, "alice@example.test").await, manager: login(&e.state, "bob@example.test").await, nobody: login(&e.state, "carol@example.test").await };
    e.admin = u.admin.clone();
    (e, u)
}

async fn canary(e: &Env, cookies: &str) -> String {
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", "/ecp/error.aspx?cause=unexpected", &[("cookie", cookies)], Vec::new()))).await;
    let c = r.set_cookies().into_iter().find(|c| c.starts_with("msExchEcpCanary=")).expect("canary");
    c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned()
}

async fn svc(e: &Env, cookies: &str, service: &str, method: &str, body: &str) -> Resp {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/UsersGroups/{service}.svc/{method}?msExchEcpCanary={c}");
    run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await
}

/// The role groups as the shell shows them: `name -> members text`.
async fn shell(e: &Env, line: &[&str]) -> String {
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
    String::from_utf8(out).unwrap()
}

fn id(raw: &str) -> String {
    format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"x\",\"RawIdentity\":\"{raw}\"}}")
}

fn errors(r: &Resp) -> Vec<String> {
    r.json()["d"]["ErrorRecords"].as_array().map(|a| a.iter().map(|e| e["Message"].as_str().unwrap().to_owned()).collect()).unwrap_or_default()
}

/// The `RawIdentity` of the group `name` in a list answer.
fn group_id(list: &Resp, name: &str) -> String {
    list.json()["d"]["Output"].as_array().unwrap().iter().find(|r| r["Name"] == name).unwrap_or_else(|| panic!("{name} in {}", list.body()))["Identity"]["RawIdentity"].as_str().unwrap().to_owned()
}


async fn page(e: &Env, cookies: &str, path: &str) -> Resp {
    run(ex_ecp::handle(e.state.clone(), request("GET", path, &[("cookie", cookies)], Vec::new()))).await
}


/// One call of a `RulesEditor` service as the user with `cookies`; the JSON of the answer (`d` unwrapped).
async fn rsvc(e: &Env, cookies: &str, service: &str, method: &str, body: &str) -> (u16, serde_json::Value) {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/RulesEditor/{service}.svc/{method}?msExchEcpCanary={c}");
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await;
    let j: serde_json::Value = serde_json::from_slice(&r.bytes).unwrap_or(serde_json::Value::Null);
    (r.status.as_u16(), j.get("d").cloned().unwrap_or(j))
}

fn names(d: &serde_json::Value) -> Vec<String> {
    d["Output"].as_array().map(|a| a.iter().map(|o| o["Name"].as_str().unwrap_or("").to_owned()).collect()).unwrap_or_default()
}

#[tokio::test]
async fn journal_rules_are_created_listed_changed_and_removed_like_the_lab() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let a = &u.admin;
    let (st, d) = rsvc(&e, a, "JournalRules", "NewObject", r#"{"properties":{"Name":"ZZ-j","JournalEmailAddress":"carol@example.test","Global":true}}"#).await;
    assert_eq!(st, 200, "{d}");
    assert_eq!(d["__type"], "JournalRuleRowResults:ECP");
    assert_eq!(d["Cmdlets"], serde_json::json!(["New-JournalRule"]));
    assert!(d["Output"].is_null(), "{d}");
    assert_eq!(d["ErrorRecords"], serde_json::json!([]));
    // a second rule of the same name gets ` 2`, then ` 2 2` for the name that has it (`GetUniqueRuleName` on the unique name of the first)
    let (_, d) = rsvc(&e, a, "JournalRules", "NewObject", r#"{"properties":{"Name":"ZZ-j","JournalEmailAddress":"carol@example.test","Recipient":[{"__type":"PeopleIdentity:ECP","SMTPAddress":"bob@example.test"}],"Internal":true}}"#).await;
    assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{d}");
    let (_, d) = rsvc(&e, a, "JournalRules", "GetList", r#"{"filter":null,"sort":null}"#).await;
    assert_eq!(d["__type"], "JournalRuleRowResults:ECP");
    assert_eq!(d["Cmdlets"], serde_json::json!(["Get-JournalRule"]));
    assert_eq!(names(&d), ["ZZ-j", "ZZ-j 2"]);
    let first = &d["Output"][0];
    assert_eq!(first["__type"], "JournalRuleRow:ECP");
    assert_eq!(first["Enabled"], true);
    assert_eq!(first["Global"], true);
    assert!(first.get("Internal").is_none() && first.get("External").is_none(), "{first}");
    assert_eq!(first["Scope"], "Global");
    assert_eq!(first["JournalEmailAddress"], "carol@example.test");
    assert_eq!(first["RecipientString"], "");
    assert_eq!(first["Supported"], true);
    assert_eq!(first["Priority"], 0);
    assert_eq!(first["Identity"]["DisplayName"], "ZZ-j");
    let id1 = first["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    // GetObject: `JournalRule`, with the recipient as a `PeopleIdentity`
    let (_, d) = rsvc(&e, a, "JournalRules", "GetObject", &format!(r#"{{"identity":{{"__type":"Identity:ECP","RawIdentity":"{id1}"}}}}"#)).await;
    assert_eq!(d["__type"], "JournalRuleResults:ECP");
    assert_eq!(d["Output"][0]["__type"], "JournalRule:ECP");
    assert!(d["Output"][0].get("Recipient").is_none());
    let id2 = {
        let (_, l) = rsvc(&e, a, "JournalRules", "GetList", r#"{"filter":null,"sort":null}"#).await;
        l["Output"][1]["Identity"]["RawIdentity"].as_str().unwrap().to_owned()
    };
    let (_, d) = rsvc(&e, a, "JournalRules", "GetObject", &format!(r#"{{"identity":{{"__type":"Identity:ECP","RawIdentity":"{id2}"}}}}"#)).await;
    assert_eq!(d["Output"][0]["Recipient"][0]["SMTPAddress"], "bob@example.test");
    assert_eq!(d["Output"][0]["Recipient"][0]["RoutingType"], "SMTP");
    // DisableRule / EnableRule answer the row after the change
    let ids = format!(r#"{{"identities":[{{"__type":"Identity:ECP","RawIdentity":"{id1}"}}],"parameters":null}}"#);
    let (_, d) = rsvc(&e, a, "JournalRules", "DisableRule", &ids).await;
    assert_eq!(d["Cmdlets"], serde_json::json!(["Disable-JournalRule", "Get-JournalRule"]));
    assert_eq!(d["Output"][0]["Enabled"], false);
    let (_, d) = rsvc(&e, a, "JournalRules", "EnableRule", &ids).await;
    assert_eq!(d["Output"][0]["Enabled"], true);
    // SetObject: the name is made unique too (`ZZ-j 2` is taken, so the rule becomes `ZZ-j 2 2`... the lab's `ZZ-jr10b 2`)
    let (_, d) = rsvc(&e, a, "JournalRules", "SetObject", &format!(r#"{{"identity":{{"__type":"Identity:ECP","RawIdentity":"{id1}"}},"properties":{{"Name":"ZZ-j","External":true}}}}"#)).await;
    assert_eq!(d["Cmdlets"], serde_json::json!(["Get-JournalRule", "Set-JournalRule", "Get-JournalRule"].iter().skip(1).collect::<Vec<_>>()), "{d}");
    assert_eq!(d["Output"][0]["__type"], "JournalRule:ECP");
    assert_eq!(d["Output"][0]["External"], true);
    assert_eq!(d["Output"][0]["Name"], "ZZ-j 3", "{d}");
    // RemoveObjects: a plain `PowerShellResults` without `Output`; a missing rule is the not found error with its help URL
    let (_, d) = rsvc(&e, a, "JournalRules", "RemoveObjects", &ids).await;
    assert_eq!(d["__type"], "PowerShellResults:ECP");
    assert!(d.get("Output").is_none(), "{d}");
    let (_, d) = rsvc(&e, a, "JournalRules", "RemoveObjects", r#"{"identities":[{"__type":"Identity:ECP","RawIdentity":"nosuch"}],"parameters":null}"#).await;
    assert!(d["ErrorRecords"][0]["Message"].as_str().unwrap().contains("'nosuch' couldn't be found"), "{d}");
    assert!(d["ErrorRecords"][0]["HelpUrl"].as_str().unwrap().contains("Ex6F9304"), "{d}");
    let (_, d) = rsvc(&e, a, "JournalRules", "GetList", r#"{"filter":null,"sort":null}"#).await;
    assert_eq!(names(&d), ["ZZ-j 2"]);
}

#[tokio::test]
async fn the_journal_report_ndr_address_is_read_and_written() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let a = &u.admin;
    let (_, d) = rsvc(&e, a, "JournalReportNdrTo", "GetObject", r#"{"identity":null}"#).await;
    assert_eq!(d["__type"], "JournalReportNdrToResults:ECP");
    assert_eq!(d["Output"][0], serde_json::json!({"__type":"JournalReportNdrTo:ECP","JournalingReportNdrTo":"","JournalingReportNdrToOrSelectString":"Select address"}));
    let (_, d) = rsvc(&e, a, "JournalReportNdrTo", "SetObject", r#"{"identity":null,"properties":{"JournalingReportNdrTo":"carol@example.test"}}"#).await;
    assert_eq!(d["Cmdlets"], serde_json::json!(["Set-TransportConfig", "Get-TransportConfig"]));
    assert_eq!(d["Output"][0]["JournalingReportNdrToOrSelectString"], "carol@example.test");
    let (_, d) = rsvc(&e, a, "JournalReportNdrTo", "SetObject", r#"{"identity":null,"properties":{"JournalingReportNdrTo":""}}"#).await;
    assert_eq!(d["Output"][0]["JournalingReportNdrTo"], "");
}

/// A user without the journaling roles gets the access denied fault and changes nothing (`PrincipalPermission`).
#[tokio::test]
async fn a_user_without_the_roles_cannot_use_the_journal_services() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    for (svc, m, body) in [
        ("JournalRules", "GetList", r#"{"filter":null,"sort":null}"#),
        ("JournalRules", "NewObject", r#"{"properties":{"Name":"ZZ-x","JournalEmailAddress":"carol@example.test","Global":true}}"#),
        ("JournalReportNdrTo", "GetObject", r#"{"identity":null}"#),
        ("JournalReportNdrTo", "SetObject", r#"{"identity":null,"properties":{"JournalingReportNdrTo":"carol@example.test"}}"#),
    ] {
        let (st, d) = rsvc(&e, &u.nobody, svc, m, body).await;
        assert!(st == 403 || st == 500 || d.get("Output").is_none(), "{svc}/{m}: {st} {d}");
        assert!(d.get("Output").is_none_or(|o| o.as_array().is_none_or(Vec::is_empty)), "{svc}/{m}: {d}");
    }
    let (_, d) = rsvc(&e, &u.admin, "JournalRules", "GetList", r#"{"filter":null,"sort":null}"#).await;
    assert!(names(&d).is_empty(), "{d}");
}

/// The pages through the handler: the administrator gets the slab and the dialogs (page level authorization through the real roles), a user
/// without roles gets the access denied page.
#[tokio::test]
async fn the_journal_pages_are_served_to_the_administrator_only() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    for p in ["/ecp/RulesEditor/JournalRules.slab", "/ecp/RulesEditor/NewJournalRule.aspx?pwmcid=1&exsvurl=1"] {
        let r = page(&e, &u.admin, p).await;
        assert_eq!(r.status.as_u16(), 200, "{p}: {}", r.body());
        let b = r.body();
        assert!(!b.contains("Unsupported") && (b.contains("JournalRulesResultPane") || b.contains("JournalRuleEditor")), "{p}");
        let r = page(&e, &u.nobody, p).await;
        assert_eq!(r.status.as_u16(), 403, "{p}");
    }
}
