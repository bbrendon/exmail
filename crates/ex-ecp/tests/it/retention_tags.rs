//! The services of `Organize/RetentionPolicyTags.ascx` (personal retention tags of the signed-in user) through the real
//! handler.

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


/// The operator's control panel files, where this machine has them.
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

async fn env() -> Env {
    env_with(None).await
}

async fn env_with(client_dir: Option<&str>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("DDI")).unwrap();
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").unwrap();
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), client_dir.map_or(ecp, Into::into))).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut e = Env { state, _dir: dir, admin: String::new(), user: String::new() };
    for who in ["alice@example.test", "bob@example.test"] {
        cmdlet(&e, &["Set-Mailbox", who, "-RetentionPolicy", "Default MRM Policy"]).await;
    }
    cmdlet(&e, &["New-RetentionPolicyTag", "ninety", "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "90", "-RetentionAction", "DeleteAndAllowRecovery"]).await;
    e.admin = login(&e.state, "alice@example.test").await;
    e.user = login(&e.state, "bob@example.test").await;
    e
}

async fn canary(e: &Env, cookies: &str) -> String {
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", "/ecp/error.aspx?cause=unexpected", &[("cookie", cookies)], Vec::new()))).await;
    let c = r.set_cookies().into_iter().find(|c| c.starts_with("msExchEcpCanary=")).expect("canary");
    c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned()
}

async fn call(e: &Env, cookies: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &format!("/ecp/{path}?msExchEcpCanary={c}"), &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await;
    (r.status.as_u16(), serde_json::from_slice(&r.bytes).unwrap_or(serde_json::Value::Null))
}

fn names(v: &serde_json::Value) -> Vec<String> {
    v["d"]["Output"].as_array().map_or_else(Vec::new, |a| a.iter().map(|r| r["DisplayName"].as_str().unwrap_or_default().to_owned()).collect())
}

const LIST: &str = "Organize/RetentionPolicyTags.svc";
const PICK: &str = "Pickers/OptionalRPTsPicker.svc";
const ALL: &str = r#"{"filter":{},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#;

#[tokio::test]
async fn a_user_adds_and_removes_a_personal_tag_of_his_own_mailbox() {
    let e = env().await;
    // the default role assignment policy has no `MyRetentionPolicies`
    let (status, _) = call(&e, &e.user, &format!("{LIST}/GetList"), ALL).await;
    assert_ne!(status, 200, "no role, no page");
    cmdlet(&e, &["New-ManagementRoleAssignment", "-Role", "MyRetentionPolicies", "-Policy", "Default Role Assignment Policy"]).await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap().id;

    let (_, l) = call(&e, &e.user, &format!("{LIST}/GetList"), ALL).await;
    let before = names(&l);
    assert!(before.iter().any(|n| n == "1 Week Delete") && !before.iter().any(|n| n == "ninety"), "{l}");
    let (_, p) = call(&e, &e.user, &format!("{PICK}/GetList"), ALL).await;
    assert_eq!(names(&p), ["ninety"], "{p}");
    let pick = p["d"]["Output"][0]["Identity"].clone();

    let body = serde_json::json!({"properties": {"OptionalInMailbox": [pick]}}).to_string();
    let (status, n) = call(&e, &e.user, &format!("{LIST}/NewObject"), &body).await;
    assert_eq!((status, n["d"]["ErrorRecords"].as_array().map(Vec::len)), (200, Some(0)), "{n}");
    let (_, l) = call(&e, &e.user, &format!("{LIST}/GetList"), ALL).await;
    let row = l["d"]["Output"].as_array().unwrap().iter().find(|r| r["DisplayName"] == "ninety").cloned().expect("opted in");
    assert_eq!((row["OptionalTag"].as_bool(), row["RetentionDays"].as_i64()), (Some(true), Some(90)));
    let opted = ex_directory::mrm::opted_in(&e.state.store, bob).await.unwrap();
    assert_eq!(opted.len(), 1);
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    assert!(ex_directory::mrm::opted_in(&e.state.store, alice).await.unwrap().is_empty());

    let body = serde_json::json!({"identity": row["Identity"]}).to_string();
    let (_, g) = call(&e, &e.user, &format!("{LIST}/GetObject"), &body).await;
    assert_eq!(g["d"]["Output"][0]["AppliesTo"], "All Mailbox Content", "{g}");

    let body = serde_json::json!({"identities": [row["Identity"]], "parameters": null}).to_string();
    let (status, r) = call(&e, &e.user, &format!("{LIST}/RemoveObjects"), &body).await;
    assert_eq!((status, r["d"]["ErrorRecords"].as_array().map(Vec::len)), (200, Some(0)), "{r}");
    let (_, l) = call(&e, &e.user, &format!("{LIST}/GetList"), ALL).await;
    assert_eq!(names(&l), before);
}

/// The slab wants the `RetentionPolicy` word: Exchange `SharedConfiguration.ExecutingUserHasRetentionPolicy`.
#[tokio::test]
async fn the_page_is_for_a_mailbox_with_a_retention_policy() {
    if !std::path::Path::new(OPERATOR).join("Organize/RetentionPolicyTags.ascx").exists() {
        eprintln!("skipped: no operator files");
        return;
    }
    let e = env_with(Some(OPERATOR)).await;
    cmdlet(&e, &["New-ManagementRoleAssignment", "-Role", "MyRetentionPolicies", "-Policy", "Default Role Assignment Policy"]).await;
    let page = async |e: &Env| {
        let r = run(ex_ecp::handle(e.state.clone(), request("GET", "/ecp/Organize/RetentionPolicyTags.slab?showhelp=false", &[("cookie", &e.user)], Vec::new()))).await;
        r.status == StatusCode::OK && r.body().contains("RetentionPolicyTags.svc")
    };
    assert!(page(&e).await);
    cmdlet(&e, &["Set-Mailbox", "bob@example.test", "-RetentionPolicy", "$null"]).await;
    assert!(!page(&e).await);
}
