//! Slice 8: the groups, contacts and resource mailboxes DDI services (`DistributionGroups.xaml`, `MailUserService.xaml`,
//! `ResourceMailboxService.xaml`, `SharedMailboxService.xaml`, ...) through the real handler, against lab captures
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

/// The lab's ZZ objects of the captures (`g8-*`), created through exmail's cmdlets.
async fn make_objects(e: &Env) {
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ8dg", "-Type", "Distribution"]).await;
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ8sg", "-Type", "Security"]).await;
    cmdlet(e, &["New-DynamicDistributionGroup", "-Name", "ZZ8dyn", "-IncludedRecipients", "MailboxUsers"]).await;
    cmdlet(e, &["New-MailContact", "-Name", "ZZ8contact", "-ExternalEmailAddress", "zz8contact@example.org"]).await;
    cmdlet(e, &["New-MailUser", "-Password", "P@ssw0rd-1x", "-Name", "ZZ8mailuser", "-ExternalEmailAddress", "zz8mu@example.org", "-Alias", "ZZ8mailuser"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8room", "-Room"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8equip", "-Equipment"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8shared", "-Shared"]).await;
}

/// Rows by display name, the lab's domain in place of exmail's.
fn rows(v: &serde_json::Value) -> Vec<(String, serde_json::Value)> {
    // exmail's default domain differs, and its addresses are lower case (the lab keeps the case of the name)
    let norm = |s: &str| s.replace("@example.test", "@contoso.com");
    let mut out: Vec<(String, serde_json::Value)> = v["d"]["Output"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let name = r["Identity"]["DisplayName"].as_str().unwrap_or_default().to_owned();
            let mut row: serde_json::Value = serde_json::from_str(&norm(&r.to_string())).unwrap();
            if let Some(a) = row["PrimarySmtpAddress"].as_str() {
                row["PrimarySmtpAddress"] = a.to_lowercase().into();
            }
            (name, row)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// A list answer equals the lab's: cmdlets, error records, the keys of each row in order and every value, except what differs by
/// construction (`skip`: identities are other GUIDs, security principals do not exist).
async fn same_list(e: &Env, schema: &str, capture: &str, skip: &[&str]) {
    let r = ddi(e, &e.admin, "GetList", &format!("schema={schema}"), LIST).await;
    assert_eq!(r.status.as_u16(), 200, "{schema}: {}", r.body());
    let (ex, lab) = (r.json(), lab(capture));
    for k in ["Cmdlets", "ErrorRecords", "Informations", "Warnings", "IsDDIEnabled"] {
        assert_eq!(ex["d"][k], lab["d"][k], "{schema} {k}: {}", r.body());
    }
    let (er, lr) = (rows(&ex), rows(&lab));
    assert_eq!(er.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), lr.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), "{schema}: rows");
    for ((n, a), (_, b)) in er.iter().zip(&lr) {
        assert_eq!(keys(a), keys(b), "{schema} {n}: keys");
        for k in keys(b) {
            if skip.contains(&k.as_str()) {
                continue;
            }
            assert_eq!(a[&k], b[&k], "{schema} {n}: {k}");
        }
    }
}

#[tokio::test]
async fn distribution_groups_list_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make_objects(&e).await;
    same_list(&e, "DistributionGroups", "g8-list-DistributionGroups.json", &["Identity", "ManagedBy"]).await;
}

#[tokio::test]
async fn contacts_list_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make_objects(&e).await;
    same_list(&e, "MailUserService", "g8-list-MailUserService.json", &["Identity"]).await;
}

#[tokio::test]
async fn resource_mailboxes_list_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make_objects(&e).await;
    same_list(&e, "ResourceMailboxService", "g8-list-ResourceMailboxService.json", &["Identity"]).await;
}

#[tokio::test]
async fn shared_mailboxes_list_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make_objects(&e).await;
    same_list(&e, "SharedMailboxService", "g8-list-SharedMailboxService.json", &["Identity"]).await;
}
