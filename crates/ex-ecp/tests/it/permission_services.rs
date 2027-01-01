//! The permission services against the lab's answers (`analysis/raw/ecp-captures/j9-*.json`, never committed) (`AdminRoleGroups.svc`, `RoleAssignmentPolicies.svc`, ...) through the real handler, as users with different
//! roles: nothing a role group's owner or the delegating assignments do not allow may change.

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


#[allow(dead_code)]
async fn page(e: &Env, cookies: &str, path: &str) -> Resp {
    run(ex_ecp::handle(e.state.clone(), request("GET", path, &[("cookie", cookies)], Vec::new()))).await
}


const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";

/// The lab's body, when this machine has the captures.
fn lab(file: &str) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(std::path::Path::new(CAPS).join(file)).ok()?).ok()
}

/// What differs between two labs by design: GUIDs (every object has its own), the directory path of a role group, the host name of an error.
fn norm(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            let g = s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() });
            if g {
                *s = "<guid>".into();
            }
            // the directory path of a role group's owner: the lab's domain against the test's
            if let Some(rest) = s.strip_prefix("contoso.com/").or_else(|| s.strip_prefix("example.test/")) {
                *s = format!("<domain>/{rest}");
            }
            if s.contains("DC1.contoso.com") {
                *s = s.replace("DC1.contoso.com", "<host>");
            }
            if s.contains("couldn't be found on '") {
                let (a, _) = s.split_once("couldn't be found on '").unwrap();
                *s = format!("{a}couldn't be found on '<host>'.");
            }
            // `ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&l=0` is the same on both
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(norm),
        serde_json::Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if k == "RoleGroupObjectIdentity" {
                    *x = "<dn>".into();
                } else {
                    norm(x);
                }
            }
        }
        _ => {}
    }
}

/// The places where two JSON values differ (path, lab, ours), at most 12.
fn diffs(want: &serde_json::Value, got: &serde_json::Value, path: &str, out: &mut Vec<String>) {
    if out.len() >= 12 {
        return;
    }
    use serde_json::Value as V;
    match (want, got) {
        (V::Object(w), V::Object(g)) => {
            for (k, x) in w {
                match g.get(k) {
                    Some(y) => diffs(x, y, &format!("{path}.{k}"), out),
                    None => out.push(format!("{path}.{k}: missing (lab {})", x.to_string().chars().take(80).collect::<String>())),
                }
            }
            for k in g.keys().filter(|k| !w.contains_key(*k)) {
                out.push(format!("{path}.{k}: extra"));
            }
            // the order of the members is part of the answer
            let (wk, gk): (Vec<_>, Vec<_>) = (w.keys().filter(|k| g.contains_key(*k)).collect(), g.keys().filter(|k| w.contains_key(*k)).collect());
            if wk != gk {
                out.push(format!("{path}: member order {wk:?} vs {gk:?}"));
            }
        }
        (V::Array(w), V::Array(g)) => {
            if w.len() != g.len() {
                out.push(format!("{path}: {} items (lab {})", g.len(), w.len()));
            }
            for (i, (x, y)) in w.iter().zip(g).enumerate() {
                diffs(x, y, &format!("{path}[{i}]"), out);
            }
        }
        (w, g) if w != g => out.push(format!("{path}: {} (lab {})", g.to_string().chars().take(100).collect::<String>(), w.to_string().chars().take(100).collect::<String>())),
        _ => {}
    }
}

/// Our answer against the lab's. `known`: differences of data the lab has and this server by design lacks (listed with the reason in the test).
async fn same(e: &Env, who: &str, service: &str, method: &str, body: &str, file: &str, known: &[&str]) {
    let Some(mut want) = lab(file) else {
        eprintln!("skipped: no capture {file}");
        return;
    };
    let r = svc(e, who, service, method, body).await;
    let mut got = r.json();
    // the test's own role group; the lab's order of the end-user roles is the order of its directory (not known), ours the sorted one
    if let Some(o) = got["d"]["Output"].as_array_mut() {
        o.retain(|x| x["Name"] != "ZZ-rm");
        if service == "EndUserRoles" {
            o.sort_by_key(|x| x["Name"].as_str().unwrap_or("").to_owned());
            if let Some(w) = want["d"]["Output"].as_array_mut() {
                w.sort_by_key(|x| x["Name"].as_str().unwrap_or("").to_owned());
            }
        }
    }
    norm(&mut want);
    norm(&mut got);
    let mut d = Vec::new();
    diffs(&want, &got, "", &mut d);
    d.retain(|x| !known.iter().any(|k| x.starts_with(k)));
    assert!(d.is_empty(), "{service}.{method} against {file}:\n{}", d.join("\n"));
}

#[tokio::test]
async fn role_group_answers_equal_the_lab() {
    let (e, u) = env().await;
    let hd = group_id(&svc(&e, &u.admin, "AdminRoleGroups", "GetList", r#"{"filter":{"SearchText":"Help Desk"},"sort":null}"#).await, "Help Desk");
    let ident = format!("{{\"identity\":{}}}", id(&hd));
    same(&e, &u.admin, "AdminRoleGroups", "GetList", r#"{"filter":{"SearchText":"Help Desk"},"sort":null}"#, "j9-rg-list.json", &[]).await;
    same(&e, &u.admin, "AdminRoleGroups", "GetList", r#"{"filter":null,"sort":null}"#, "j9-rg-list-nofilter.json", &[]).await;
    same(&e, &u.admin, "AdminRoleGroups", "GetObject", &ident, "j9-rg-get.json", &[]).await;
    same(&e, &u.admin, "AdminRoleGroups", "GetObjectForList", &ident, "j9-rg-getforlist.json", &[]).await;
    same(&e, &u.admin, "ViewAdminRoleGroups", "GetObject", &ident, "j9-rg-view-get.json", &[]).await;
}

#[tokio::test]
async fn role_group_errors_equal_the_lab() {
    let (e, u) = env().await;
    same(&e, &u.admin, "AdminRoleGroups", "GetObject", r#"{"identity":{"RawIdentity":"x","DisplayName":"x"}}"#, "j9-rg-get-nosuch.json", &[]).await;
    let Some(want) = lab("j9-rg-get-null.json") else { return };
    let r = svc(&e, &u.admin, "AdminRoleGroups", "GetObject", r#"{"identity":null}"#).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
    assert_eq!(r.json()["Message"], want["Message"]);
}

#[tokio::test]
async fn policy_role_and_scope_answers_equal_the_lab() {
    let (e, u) = env().await;
    let pol = group_id(&svc(&e, &u.admin, "RoleAssignmentPolicies", "GetList", r#"{"filter":null,"sort":null}"#).await, "Default Role Assignment Policy");
    let ident = format!("{{\"identity\":{}}}", id(&pol));
    same(&e, &u.admin, "RoleAssignmentPolicies", "GetList", r#"{"filter":null,"sort":null}"#, "j9-pol-list.json", &[]).await;
    same(&e, &u.admin, "RoleAssignmentPolicies", "GetObject", &ident, "j9-pol-get.json", &[]).await;
    same(&e, &u.admin, "RoleAssignmentPolicies", "GetObjectForList", &ident, "j9-pol-getforlist.json", &[]).await;
    same(&e, &u.admin, "ManagementScopes", "GetList", r#"{"filter":null,"sort":null}"#, "j9-scopes-list.json", &[]).await;
    same(&e, &u.admin, "ManagementRoles", "GetList", r#"{"filter":null,"sort":null}"#, "j9-roles-list.json", &[]).await;
    same(&e, &u.admin, "EndUserRoles", "GetList", r#"{"filter":null,"sort":null}"#, "j9-eur-list.json", &[]).await;
    same(&e, &u.admin, "EndUserRoles", "GetList", &format!("{{\"filter\":{{\"Policy\":{}}},\"sort\":null}}", id(&pol)), "j9-eur-list-pol.json", &[]).await;
}
