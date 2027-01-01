//! The `Servers` and `Databases` lists, panes and dialogs against the lab's answers of 2026-12-24 (one server, one database,
//! no availability group). The captures are operator files under `analysis/raw`; the tests are skipped without them.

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
async fn env() -> Option<Env> {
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
    cmdlet(&e, &["Add-RoleGroupMember", "Organization Management", "-Member", "alice@example.test"]).await;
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
fn capture(name: &str) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(format!("/srv/exchange/analysis/raw/ecp-captures/{name}")).ok()?).ok()
}

/// What legitimately differs between the lab server and this one, replaced in the lab's answer: names, GUIDs, version revision.
fn normalise(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            *s = s.replace("Mailbox Database 1009832133", "Mailbox Database").replace("texch.contoso.com", HOST).replace("TEXCH", "MAIL").replace("2562.17", "2562.57");
            if s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
                *s = "guid".into();
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(normalise),
        serde_json::Value::Object(o) => o.values_mut().for_each(normalise),
        _ => {}
    }
}

fn normalised(mut v: serde_json::Value, drop: &[&str]) -> serde_json::Value {
    normalise(&mut v);
    if let Some(rows) = v["d"]["Output"].as_array_mut() {
        for row in rows {
            drop.iter().for_each(|k| {
                row.as_object_mut().map(|o| o.remove(*k));
            });
        }
    }
    v["d"].clone()
}

async fn answer(e: &Env, method: &str, query: &str, body: &str) -> serde_json::Value {
    let r = ddi(e, &e.admin, method, query, body).await;
    assert_eq!(r.status.as_u16(), 200, "{query}: {}", r.body());
    serde_json::from_str(&r.body()).unwrap()
}

#[tokio::test]
async fn servers_and_databases_equal_the_lab() {
    let Some(e) = env().await else { return };
    let lab = |n: &str| capture(&format!("sv-{n}.json"));
    let list = r#"{"filter":{"Parameters":{}},"sort":null}"#;
    // (query, body, capture, the columns that differ)
    let servers = answer(&e, "GetList", "schema=Servers", list).await;
    let databases = answer(&e, "GetList", "schema=Databases", list).await;
    let server = format!("{{\"identity\":{}}}", servers["d"]["Output"][0]["Identity"]);
    let database = format!("{{\"identity\":{}}}", databases["d"]["Output"][0]["Identity"]);
    let status = format!("{{\"filter\":{{\"Parameters\":{{\"DeferLoadIdentities\":[{}],\"DeferLoadNames\":[{}]}}}},\"sort\":null}}", databases["d"]["Output"][0]["Identity"], databases["d"]["Output"][0]["Name"]);
    let mut failures = Vec::new();
    let mut check = |name: &str, mine: serde_json::Value, drop: &[&str]| {
        let Some(lab) = lab(name) else { return };
        let (mine, lab) = (normalised(mine, drop), normalised(lab, drop));
        // exmail has no `Set-ExchangeServer` and no `Get-UMService`: the pages see what a role without them would.
        let server = name.starts_with("srv-");
        for key in ["Output", "Cmdlets", "ErrorRecords", "Warnings", "ReadOnlyProperties", "NoAccessProperties", "Validators"] {
            if server && matches!(key, "ReadOnlyProperties" | "NoAccessProperties") {
                continue;
            }
            if mine[key] != lab[key] {
                failures.push(format!("{name} {key}:\n mine {}\n lab  {}", mine[key], lab[key]));
            }
        }
    };
    // exmail has no trial period, no product key edition and keeps no database change time; its files are not the lab's.
    check("servers-list", servers, &["TrialDays"]);
    check("db-list", databases, &[]);
    check("db-status", answer(&e, "GetList", "schema=Databases&workflow=GetDatabaseStatus", &status).await, &[]);
    for wf in ["General", "HA", "Pop3", "Imap4"] {
        let mine = answer(&e, "GetObject", &format!("schema=Servers&workflow={wf}"), &server).await;
        check(&format!("srv-{wf}"), mine, &["ServerEditionDescription"]);
    }
    check("srv-GetForSDO", answer(&e, "GetObject", "schema=Servers&workflow=GetForSDO", &server).await, &["ServerEditionDescription"]);
    check("db-Get", answer(&e, "GetObject", "schema=Databases", &database).await, &["EdbFilePath", "LogFolderPath", "WhenChanged"]);
    check("db-SDO", answer(&e, "GetObject", "schema=Databases&workflow=GetForSDO", &database).await, &[]);
    let all = r#"{"filter":{"Parameters":{"SelectedVDirType":"All","SelectedView":""}},"sort":null}"#;
    let mut vdirs = answer(&e, "GetList", "schema=VirtualDirectory", all).await;
    // exmail has no `/PowerShell` directory, so the lab's last row has no counterpart.
    if let Some(mut lab) = lab("vdir-list") {
        if let Some(rows) = lab["d"]["Output"].as_array_mut() {
            rows.retain(|r| r["VDirType"] != "PowerShell");
        }
        let (mine, lab) = (normalised(vdirs.take(), &["WhenChanged"]), normalised(lab, &["WhenChanged"]));
        for key in ["Output", "Cmdlets", "ErrorRecords", "Warnings"] {
            if mine[key] != lab[key] {
                failures.push(format!("vdir-list {key}:\n mine {}\n lab  {}", mine[key], lab[key]));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
