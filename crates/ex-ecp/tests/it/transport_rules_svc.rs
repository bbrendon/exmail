//! `TransportRules.svc` through the real handler, and the rules it creates enforced by the SMTP transport rule agent on a real socket (slice 10c).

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
async fn rsvc(e: &Env, cookies: &str, method: &str, body: &str) -> (u16, serde_json::Value) {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/RulesEditor/TransportRules.svc/{method}?msExchEcpCanary={c}");
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await;
    let j: serde_json::Value = serde_json::from_slice(&r.bytes).unwrap_or(serde_json::Value::Null);
    (r.status.as_u16(), j.get("d").cloned().unwrap_or(j))
}

fn names(d: &serde_json::Value) -> Vec<String> {
    d["Output"].as_array().map(|a| a.iter().map(|o| o["Name"].as_str().unwrap_or("").to_owned()).collect()).unwrap_or_default()
}

fn raw_id(d: &serde_json::Value) -> String {
    d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap_or_else(|| panic!("identity in {d}")).to_owned()
}

/// The member names, sorted (`serde_json` keeps no order; the order is the unit test `members_are_in_the_order_of_the_contract`).
fn keys(o: &serde_json::Value) -> Vec<String> {
    let mut k: Vec<String> = o.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn sorted(l: &[&str]) -> Vec<String> {
    let mut k: Vec<String> = l.iter().map(|s| (*s).to_owned()).collect();
    k.sort();
    k
}

#[tokio::test]
async fn transport_rules_are_created_read_changed_and_removed() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let a = &u.admin;
    let (st, d) = rsvc(&e, a, "NewObject", r#"{"properties":{"Name":"ZZ-t","SubjectContainsWords":["zzinvoice"],"PrependSubject":"[EXT] ","Comments":"c1"}}"#).await;
    assert_eq!(st, 200, "{d}");
    assert_eq!(d["__type"], "RuleRowResults:ECP");
    assert_eq!(d["Cmdlets"], serde_json::json!(["New-TransportRule"]));
    assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{d}");
    let row = &d["Output"][0];
    assert_eq!(row["__type"], "RuleRow:ECP");
    assert_eq!(keys(row), sorted(&["__type", "Identity", "CaptionText", "DlpPolicy", "Enabled", "Name", "Priority", "RuleMode", "RuleVersion", "Supported"]), "{row}");
    assert_eq!((row["Name"].as_str(), row["Enabled"].as_bool(), row["Priority"].as_i64(), row["Supported"].as_bool()), (Some("ZZ-t"), Some(true), Some(0), Some(true)));
    assert_eq!(row["RuleMode"], "Enforce");
    // `Rule.BaseVersion` (lab: tr10c-new)
    assert_eq!(row["RuleVersion"], serde_json::json!({"__type":"Version:#System","_Build":0,"_Major":14,"_Minor":0,"_Revision":0}));
    let id = raw_id(&d);

    // `GetUniqueRuleName`: the same name gets ` 2`
    let (_, d2) = rsvc(&e, a, "NewObject", r#"{"properties":{"Name":"ZZ-t","SentToScope":"InOrganization","DeleteMessage":true}}"#).await;
    assert_eq!(names(&d2), ["ZZ-t 2"], "{d2}");
    assert_eq!(d2["Output"][0]["Priority"], 1);

    // `GetObject`: the full contract; only the members with a value
    let (_, g) = rsvc(&e, a, "GetObject", &format!(r#"{{"identity":{{"__type":"Identity:ECP","DisplayName":"ZZ-t","RawIdentity":"{id}"}}}}"#)).await;
    assert_eq!(g["__type"], "TransportRuleResults:ECP");
    assert_eq!(g["Cmdlets"], serde_json::json!(["Get-TransportRule"]));
    let o = &g["Output"][0];
    assert_eq!(o["__type"], "TransportRule:ECP");
    assert_eq!(
        keys(o),
        sorted(&["__type", "Identity", "CaptionText", "DlpPolicy", "Enabled", "Name", "Priority", "RuleMode", "RuleVersion", "Supported", "ActivationDate", "Comments", "ExceptIfSenderIpRanges", "ExpiryDate", "Mode", "PrependSubject", "RuleErrorAction", "SenderAddressLocation", "SenderIpRanges", "SubjectContainsWords"]),
        "{o}"
    );
    assert_eq!((o["SubjectContainsWords"].clone(), o["PrependSubject"].as_str(), o["Comments"].as_str()), (serde_json::json!(["zzinvoice"]), Some("[EXT] "), Some("c1")));
    assert_eq!((o["ActivationDate"].is_null(), o["Mode"].as_str(), o["RuleErrorAction"].as_str(), o["SenderAddressLocation"].as_str()), (true, Some("Enforce"), Some("Ignore"), Some("Header")));
    let (_, g2) = rsvc(&e, a, "GetObject", r#"{"identity":{"__type":"Identity:ECP","DisplayName":"ZZ-t 2","RawIdentity":"ZZ-t 2"}}"#).await;
    let o2 = &g2["Output"][0];
    assert_eq!((o2["SentToScope"].as_str(), o2["DeleteMessage"].as_bool()), (Some("InOrganization"), Some(true)), "{o2}");
    assert!(o2.get("StopRuleProcessing").is_none() && o2.get("SubjectContainsWords").is_none(), "{o2}");

    // `GetObjectForList`: the row (`GetObjectForNew` is no operation of `ITransportRules`: 404)
    let (_, l) = rsvc(&e, a, "GetObjectForList", &format!(r#"{{"identity":{{"RawIdentity":"{id}"}}}}"#)).await;
    assert_eq!((l["__type"].as_str(), l["Output"][0]["__type"].as_str()), (Some("RuleRowResults:ECP"), Some("RuleRow:ECP")));
    let (st, _) = rsvc(&e, a, "GetObjectForNew", &format!(r#"{{"identity":{{"RawIdentity":"{id}"}}}}"#)).await;
    assert_eq!(st, 404);

    // the list: priority order, then sorted
    let (_, l) = rsvc(&e, a, "GetList", r#"{"filter":{"SearchText":"","ResultSize":500},"sort":null}"#).await;
    assert_eq!(l["__type"], "RuleRowResults:ECP");
    assert_eq!(names(&l), ["ZZ-t", "ZZ-t 2"]);
    let (_, l) = rsvc(&e, a, "GetList", r#"{"filter":null,"sort":{"Direction":1,"PropertyName":"Name"}}"#).await;
    assert_eq!(names(&l), ["ZZ-t 2", "ZZ-t"]);
    let (_, l) = rsvc(&e, a, "GetList", r#"{"filter":{"DlpPolicy":"x"},"sort":null}"#).await;
    assert!(names(&l).is_empty(), "{l}");

    // `SetObject`: only the sent members change; `Name` is made unique (its own name counts as taken, as in the lab); the answer is the full object
    let (_, s) = rsvc(&e, a, "SetObject", &format!(r#"{{"identity":{{"RawIdentity":"{id}"}},"properties":{{"Comments":"c2","SubjectContainsWords":["zzinvoice","zzbill"],"StopRuleProcessing":true}}}}"#)).await;
    assert_eq!(s["Cmdlets"], serde_json::json!(["Set-TransportRule", "Get-TransportRule"]));
    assert_eq!(s["ErrorRecords"], serde_json::json!([]), "{s}");
    let o = &s["Output"][0];
    assert_eq!((o["__type"].as_str(), o["Comments"].as_str(), o["StopRuleProcessing"].as_bool(), o["PrependSubject"].as_str()), (Some("TransportRule:ECP"), Some("c2"), Some(true), Some("[EXT] ")));
    assert_eq!(o["SubjectContainsWords"], serde_json::json!(["zzinvoice", "zzbill"]));
    let (_, s) = rsvc(&e, a, "SetObject", &format!(r#"{{"identity":{{"RawIdentity":"{id}"}},"properties":{{"Name":"ZZ-t"}}}}"#)).await;
    assert_eq!(s["Output"][0]["Name"], "ZZ-t 3", "{s}");

    // priorities: ZZ-t 3 (0) and ZZ-t 2 (1); `IncreasePriority` moves the second up, at the top it does nothing, `DecreasePriority` at the end is no error
    let second = raw_id(&rsvc(&e, a, "GetObjectForList", r#"{"identity":{"RawIdentity":"ZZ-t 2"}}"#).await.1);
    let (_, p) = rsvc(&e, a, "IncreasePriority", &format!(r#"{{"identities":[{{"RawIdentity":"{second}"}}],"parameters":null}}"#)).await;
    assert_eq!((p["__type"].as_str(), p["Cmdlets"].clone(), p["ErrorRecords"].clone()), (Some("PowerShellResults:ECP"), serde_json::json!(["Set-TransportRule"]), serde_json::json!([])), "{p}");
    assert!(p.get("Output").is_none());
    let (_, l) = rsvc(&e, a, "GetList", r#"{"filter":null,"sort":null}"#).await;
    assert_eq!(names(&l), ["ZZ-t 2", "ZZ-t 3"]);
    let (_, p) = rsvc(&e, a, "IncreasePriority", &format!(r#"{{"identities":[{{"RawIdentity":"{second}"}}],"parameters":null}}"#)).await;
    assert_eq!((p["Cmdlets"].clone(), p["ErrorRecords"].clone()), (serde_json::json!([]), serde_json::json!([])), "{p}");
    let (_, p) = rsvc(&e, a, "DecreasePriority", &format!(r#"{{"identities":[{{"RawIdentity":"{id}"}}],"parameters":null}}"#)).await;
    assert_eq!(p["ErrorRecords"], serde_json::json!([]), "{p}");
    let (_, p) = rsvc(&e, a, "DecreasePriority", &format!(r#"{{"identities":[{{"RawIdentity":"{id}"}}],"parameters":null}}"#)).await;
    assert_eq!(p["ErrorRecords"], serde_json::json!([]), "past the last rule is swallowed: {p}");
    let (st, p) = rsvc(&e, a, "IncreasePriority", &format!(r#"{{"identities":[{{"RawIdentity":"{id}"}},{{"RawIdentity":"{second}"}}],"parameters":null}}"#)).await;
    assert_ne!(st, 200, "{p}");
    let (st, _) = rsvc(&e, a, "IncreasePriority", r#"{"identities":[],"parameters":null}"#).await;
    assert_ne!(st, 200);

    // `DisableRule`/`EnableRule` answer with the row again
    let (_, d) = rsvc(&e, a, "DisableRule", &format!(r#"{{"identities":[{{"RawIdentity":"{id}"}}],"parameters":null}}"#)).await;
    assert_eq!(d["Cmdlets"], serde_json::json!(["Disable-TransportRule", "Get-TransportRule"]));
    assert_eq!((d["Output"][0]["__type"].as_str(), d["Output"][0]["Enabled"].as_bool()), (Some("RuleRow:ECP"), Some(false)), "{d}");
    let (_, d) = rsvc(&e, a, "EnableRule", &format!(r#"{{"identities":[{{"RawIdentity":"{id}"}}],"parameters":null}}"#)).await;
    assert_eq!(d["Output"][0]["Enabled"], true);

    // a rule that is not there: the error record of the shell
    let (_, d) = rsvc(&e, a, "GetObject", r#"{"identity":{"RawIdentity":"ZZ-nosuch"}}"#).await;
    assert!(d["ErrorRecords"][0]["Message"].as_str().unwrap().contains("couldn't be found"), "{d}");
    assert_eq!(d["Output"], serde_json::json!([]));

    // `RemoveObjects`: a plain `PowerShellResults`
    let (_, d) = rsvc(&e, a, "RemoveObjects", &format!(r#"{{"identities":[{{"RawIdentity":"{id}"}},{{"RawIdentity":"{second}"}}],"parameters":null}}"#)).await;
    assert_eq!((d["__type"].as_str(), d["Cmdlets"].clone()), (Some("PowerShellResults:ECP"), serde_json::json!(["Remove-TransportRule"])), "{d}");
    assert!(d.get("Output").is_none());
    let (_, l) = rsvc(&e, a, "GetList", r#"{"filter":null,"sort":null}"#).await;
    assert!(names(&l).is_empty(), "{l}");
}

/// Members of the contract outside the catalogue are refused like a missing role and never stored; input errors are the shell's.
#[tokio::test]
async fn members_outside_the_catalogue_are_refused() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let a = &u.admin;
    for member in [
        r#""DlpPolicy":"x""#,
        r#""HasClassification":{"__type":"Identity:ECP","RawIdentity":"x","DisplayName":"x"}"#,
        r#""ApplyOME":true"#,
        r#""Quarantine":true"#,
        r#""SenderIpRanges":["10.0.0.1"]"#,
        r#""ADComparisonAttribute":"Department""#,
        r#""ExceptIfMessageTypeMatches":"Calendaring""#,
        r#""SetAuditSeverity":"High""#,
        r#""GenerateNotification":"x""#,
    ] {
        let (st, d) = rsvc(&e, a, "NewObject", &format!(r#"{{"properties":{{"Name":"ZZ-x","SubjectContainsWords":["a"],"DeleteMessage":true,{member}}}}}"#)).await;
        assert!(st == 403 || d.get("Output").is_none_or(|o| o.as_array().is_none_or(Vec::is_empty)), "{member}: {st} {d}");
        assert_ne!(st, 200, "{member}: {d}");
    }
    // null and empty values of those members are no values
    let (st, d) = rsvc(&e, a, "NewObject", r#"{"properties":{"Name":"ZZ-ok","SubjectContainsWords":["a"],"DeleteMessage":true,"ApplyOME":null,"SenderIpRanges":[],"DlpPolicy":""}}"#).await;
    assert_eq!((st, d["ErrorRecords"].clone()), (200, serde_json::json!([])), "{d}");
    // the shell's validation: an SCL out of range
    let (_, d) = rsvc(&e, a, "NewObject", r#"{"properties":{"Name":"ZZ-bad","SubjectContainsWords":["a"],"SetSCL":99}}"#).await;
    assert_eq!(d["ErrorRecords"].as_array().unwrap().len(), 1, "{d}");
    let (_, l) = rsvc(&e, a, "GetList", r#"{"filter":null,"sort":null}"#).await;
    assert_eq!(names(&l), ["ZZ-ok"], "{l}");
    // an unknown sort property, a search text (exmail has no rule description to match), no properties
    let (st, _) = rsvc(&e, a, "GetList", r#"{"filter":null,"sort":{"Direction":0,"PropertyName":"Bogus"}}"#).await;
    assert_ne!(st, 200);
    let (st, _) = rsvc(&e, a, "GetList", r#"{"filter":{"SearchText":"abc"},"sort":null}"#).await;
    assert_ne!(st, 200);
    let (st, _) = rsvc(&e, a, "NewObject", r#"{"properties":null}"#).await;
    assert_ne!(st, 200);
}

#[tokio::test]
async fn a_user_without_the_roles_cannot_use_the_transport_rules_service() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    for (m, body) in [
        ("GetList", r#"{"filter":null,"sort":null}"#),
        ("NewObject", r#"{"properties":{"Name":"ZZ-x","SubjectContainsWords":["a"],"DeleteMessage":true}}"#),
        ("DisableRule", r#"{"identities":[{"RawIdentity":"x"}],"parameters":null}"#),
        ("IncreasePriority", r#"{"identities":[{"RawIdentity":"x"}],"parameters":null}"#),
    ] {
        let (st, d) = rsvc(&e, &u.nobody, m, body).await;
        assert_ne!(st, 200, "{m}: {d}");
    }
    let (_, d) = rsvc(&e, &u.admin, "GetList", r#"{"filter":null,"sort":null}"#).await;
    assert!(names(&d).is_empty(), "{d}");
}

// ---------------------------------------------------------------------------------------------- enforcement over SMTP

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// An external sender delivers `subject` to bob on port 25 of a real listener.
async fn deliver(addr: std::net::SocketAddr, subject: &str) {
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (r, mut w) = tcp.into_split();
    let mut r = BufReader::new(r);
    async fn reply(r: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> u16 {
        loop {
            let mut l = String::new();
            assert!(r.read_line(&mut l).await.unwrap() > 0, "closed");
            if l.as_bytes().get(3) == Some(&b' ') {
                return l[..3].parse().unwrap();
            }
        }
    }
    assert_eq!(reply(&mut r).await, 220);
    for (cmd, want) in [("EHLO client.test", 250), ("MAIL FROM:<ext@remote.test>", 250), ("RCPT TO:<bob@example.test>", 250), ("DATA", 354)] {
        w.write_all(format!("{cmd}\r\n").as_bytes()).await.unwrap();
        assert_eq!(reply(&mut r).await, want, "{cmd}");
    }
    w.write_all(format!("From: ext@remote.test\r\nTo: bob@example.test\r\nSubject: {subject}\r\nMessage-ID: <{}@remote.test>\r\n\r\nbody\r\n.\r\n", subject.replace(' ', "")).as_bytes()).await.unwrap();
    assert_eq!(reply(&mut r).await, 250);
    w.write_all(b"QUIT\r\n").await.unwrap();
}

async fn inbox(e: &Env, addr: &str) -> Vec<String> {
    let acct = e.state.store.account_by_address(addr).await.unwrap().unwrap();
    let f = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Inbox).await.unwrap();
    let mut out = vec![];
    for it in e.state.store.items(acct.id, f.id).await.unwrap() {
        out.push(String::from_utf8_lossy(&e.state.store.item_content(&it).await.unwrap()).into_owned());
    }
    out
}

/// A rule created through `TransportRules.svc` is the rule the transport rule agent enforces on a delivery over a real socket: a matching message
/// is changed (prefix) or dropped, a message that does not match is untouched, and a rule disabled through the service no longer applies.
#[tokio::test]
async fn a_rule_made_through_the_service_is_enforced_on_smtp_delivery() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let a = &u.admin;
    let (_, d) = rsvc(&e, a, "NewObject", r#"{"properties":{"Name":"ZZ-tag","SubjectContainsWords":["zzinvoice"],"PrependSubject":"[EXT] "}}"#).await;
    assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{d}");
    let tag = raw_id(&d);
    let (_, d) = rsvc(&e, a, "NewObject", r#"{"properties":{"Name":"ZZ-drop","SubjectContainsWords":["zzjunk"],"DeleteMessage":true}}"#).await;
    assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{d}");
    let drop = raw_id(&d);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let limits = ex_smtp::Limits { tarpit: std::time::Duration::ZERO, default_throttling: false, ..ex_smtp::Limits::default() };
    let server = tokio::spawn(ex_smtp::serve_with(listener, e.state.clone(), ex_smtp::Mode::Relay, limits));

    deliver(addr, "your zzinvoice is due").await;
    deliver(addr, "lunch").await;
    deliver(addr, "zzjunk offer").await;
    let m = inbox(&e, "bob@example.test").await;
    assert_eq!(m.len(), 2, "{m:?}");
    assert!(m.iter().any(|x| x.contains("Subject: [EXT] your zzinvoice is due\r\n")), "{m:?}");
    assert!(m.iter().any(|x| x.contains("Subject: lunch\r\n") && !x.contains("[EXT]")), "{m:?}");
    assert!(!m.iter().any(|x| x.contains("zzjunk")), "the deleted message was delivered: {m:?}");

    // disabled through the service: the rule no longer applies
    let (_, d) = rsvc(&e, a, "DisableRule", &format!(r#"{{"identities":[{{"RawIdentity":"{tag}"}},{{"RawIdentity":"{drop}"}}],"parameters":null}}"#)).await;
    assert_eq!((d["ErrorRecords"].clone(), d["Output"][0]["Enabled"].as_bool(), d["Output"][1]["Enabled"].as_bool()), (serde_json::json!([]), Some(false), Some(false)), "{d}");
    deliver(addr, "second zzinvoice").await;
    deliver(addr, "second zzjunk").await;
    let m = inbox(&e, "bob@example.test").await;
    assert_eq!(m.len(), 4, "{m:?}");
    assert!(m.iter().any(|x| x.contains("Subject: second zzinvoice\r\n")), "{m:?}");
    assert!(m.iter().any(|x| x.contains("Subject: second zzjunk\r\n")), "{m:?}");
    // enabled again
    rsvc(&e, a, "EnableRule", &format!(r#"{{"identities":[{{"RawIdentity":"{tag}"}}],"parameters":null}}"#)).await;
    deliver(addr, "third zzinvoice").await;
    assert!(inbox(&e, "bob@example.test").await.iter().any(|x| x.contains("Subject: [EXT] third zzinvoice\r\n")));
    server.abort();
}

// ------------------------------------------------------------------------------------------------ lab golden (slice 10c, TransportRules.svc)

const BODIES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../analysis/live/ecp/bodies");

/// The lab capture `tr10c-<name>.json` (`analysis/live/ecp/bodies`), the `d` member; `None` without the file.
fn lab(name: &str) -> Option<serde_json::Value> {
    let t = std::fs::read_to_string(format!("{BODIES}/tr10c-{name}.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&t).ok()?;
    Some(v.get("d").cloned().unwrap_or(v))
}

/// The dates of the capture and what the test sends in their place: (activation, expiry).
const CAPTURED: (&str, &str) = ("Date(1798761600000", "Date(1830297600000");
const LATER: (&str, &str) = ("Date(2114380800000", "Date(2145916800000");

/// The values that legitimately differ between the lab and the test server: GUIDs, the recipient the lab resolves (`Administrator`) and the test server
/// has (`alice`), the domain controller in an error text, the UTC offset of a date (the time zone of the machine), the stack trace of a fault.
fn normalise(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        J::Object(o) => {
            let is_person = o.get("__type").and_then(J::as_str) == Some("PeopleIdentity:ECP");
            J::Object(
                o.iter()
                    .filter(|(k, _)| k.as_str() != "StackTrace")
                    .map(|(k, v)| {
                        let nv = if is_person && matches!(k.as_str(), "Address" | "DisplayName" | "SMTPAddress") { J::String("<person>".into()) } else { normalise(v) };
                        (k.clone(), nv)
                    })
                    .collect(),
            )
        }
        J::Array(a) => J::Array(a.iter().map(normalise).collect()),
        J::String(s) => {
            let mut t = s.clone();
            let guid = regex_lite_guid(&t);
            if let Some(g) = guid {
                t = t.replace(&g, "<id>");
            }
            if let Some(i) = t.find(" on '").filter(|_| t.ends_with("'.")) {
                t.truncate(i);
                t.push_str(" on '<dc>'.");
            }
            if let Some(r) = t.strip_prefix("/Date(") {
                let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
                t = format!("/Date({digits}<offset>)/");
            }
            J::String(t)
        }
        other => other.clone(),
    }
}

/// The first GUID in `s`.
fn regex_lite_guid(s: &str) -> Option<String> {
    let b = s.as_bytes();
    (0..b.len().saturating_sub(35)).map(|i| &s[i..i + 36]).find(|c| {
        c.char_indices().all(|(i, ch)| if matches!(i, 8 | 13 | 18 | 23) { ch == '-' } else { ch.is_ascii_hexdigit() })
    }).map(str::to_owned)
}

/// One request of the capture script (`/srv/scratch/claude-agents/ecp10c-svc/cap.sh`) against exmail; the lab answer of the same name must equal it.
#[tokio::test]
async fn transport_rules_service_answers_equal_the_lab_capture() {
    if !operator_present() || lab("new").is_none() {
        return;
    }
    let (e, u) = env().await;
    let a = &u.admin;
    let mut diffs: Vec<String> = Vec::new();
    let mut check = |name: &str, got: &serde_json::Value| {
        let want = lab(name).unwrap_or_else(|| panic!("capture {name}"));
        // The capture's activation and expiry dates (1 January 2027 and 2028) are sent ten years later, so that they
        // stay in the future as they were when the lab answered; the answers are compared with the capture's.
        let got = got.to_string().replace(LATER.0, CAPTURED.0).replace(LATER.1, CAPTURED.1);
        let (w, g) = (normalise(&want), normalise(&serde_json::from_str(&got).expect("JSON")));
        if w != g {
            diffs.push(format!("== {name}\n lab: {w}\n got: {g}"));
        }
    };
    let list = r#"{"filter":{"__type":"TransportRuleFilter:ECP","SearchText":"","ResultSize":500},"sort":null}"#;
    check("getlist-empty", &rsvc(&e, a, "GetList", list).await.1);
    let (_, d) = rsvc(&e, a, "NewObject", r#"{"properties":{"Name":"ZZ-tr10c","SubjectContainsWords":["zzinvoice"],"PrependSubject":"[EXT] ","Comments":"c1","Enabled":false}}"#).await;
    check("new", &d);
    let (_, d) = rsvc(&e, a, "GetList", list).await;
    check("getlist", &d);
    let idj = format!(r#"{{"__type":"Identity:ECP","DisplayName":"ZZ-tr10c","RawIdentity":"{}"}}"#, raw_id(&d));
    check("getobject", &rsvc(&e, a, "GetObject", &format!(r#"{{"identity":{idj}}}"#)).await.1);
    check("getforlist", &rsvc(&e, a, "GetObjectForList", &format!(r#"{{"identity":{idj}}}"#)).await.1);
    let nosuch = r#"{"__type":"Identity:ECP","DisplayName":"ZZ-nosuch","RawIdentity":"ZZ-nosuch"}"#;
    check("getobject-nosuch", &rsvc(&e, a, "GetObject", &format!(r#"{{"identity":{nosuch}}}"#)).await.1);
    let set = format!(
        r#"{{"identity":{idj},"properties":{{"Comments":"c2","From":[{{"__type":"PeopleIdentity:ECP","Address":"alice@example.test","DisplayName":"Alice","RoutingType":"SMTP","SMTPAddress":"alice@example.test"}}],"ActivationDate":"\/Date(2114380800000)\/","ExpiryDate":"\/Date(2145916800000)\/","StopRuleProcessing":true,"SentToScope":"InOrganization"}}}}"#
    );
    check("set-people-dates", &rsvc(&e, a, "SetObject", &set).await.1);
    check("getobject2", &rsvc(&e, a, "GetObject", &format!(r#"{{"identity":{idj}}}"#)).await.1);
    check("set-samename", &rsvc(&e, a, "SetObject", &format!(r#"{{"identity":{idj},"properties":{{"Name":"ZZ-tr10c"}}}}"#)).await.1);
    check("set-clear", &rsvc(&e, a, "SetObject", &format!(r#"{{"identity":{idj},"properties":{{"Comments":null,"From":null}}}}"#)).await.1);
    check("set-reject", &rsvc(&e, a, "SetObject", &format!(r#"{{"identity":{idj},"properties":{{"RejectMessageReasonText":"zz text"}}}}"#)).await.1);
    check("set-badmember", &rsvc(&e, a, "SetObject", &format!(r#"{{"identity":{idj},"properties":{{"SubjectContainsWords":["a"],"BadMember":1}}}}"#)).await.1);
    let ids = format!(r#"{{"identities":[{idj}],"parameters":null}}"#);
    check("enable", &rsvc(&e, a, "EnableRule", &ids).await.1);
    check("disable", &rsvc(&e, a, "DisableRule", &ids).await.1);
    check("increase", &rsvc(&e, a, "IncreasePriority", &ids).await.1);
    check("decrease", &rsvc(&e, a, "DecreasePriority", &ids).await.1);
    let (st, _) = rsvc(&e, a, "IncreasePriority", &format!(r#"{{"identities":[{nosuch}],"parameters":null}}"#)).await;
    assert_eq!(st, 503, "the lab answers 503 for a failed lookup (tr10c-increase-nosuch)");
    let (st, d) = rsvc(&e, a, "IncreasePriority", &format!(r#"{{"identities":[{idj},{idj}],"parameters":null}}"#)).await;
    assert_eq!(st, 500);
    check("increase-two", &d);
    let (st, d) = rsvc(&e, a, "IncreasePriority", r#"{"identities":[],"parameters":null}"#).await;
    assert_eq!(st, 500);
    check("increase-none", &d);
    let (st, _) = rsvc(&e, a, "GetObjectForNew", &format!(r#"{{"identity":{idj}}}"#)).await;
    assert_eq!(st, 404, "not an operation of ITransportRules (lab)");
    check("getlist-sort", &rsvc(&e, a, "GetList", r#"{"filter":null,"sort":{"__type":"SortOptions:ECP","Direction":1,"PropertyName":"Name"}}"#).await.1);
    check("remove", &rsvc(&e, a, "RemoveObjects", &ids).await.1);
    check("remove-nosuch", &rsvc(&e, a, "RemoveObjects", &format!(r#"{{"identities":[{nosuch}],"parameters":null}}"#)).await.1);
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
}
