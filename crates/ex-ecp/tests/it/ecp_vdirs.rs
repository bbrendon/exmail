//! The virtual directory details pane, Edit and bulk-edit dialogs: the DDI workflows. The lab's answers of 2026-12-24 are
//! operator files under `analysis/raw`; the tests are skipped without the operator files.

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
const SCHEMAS: [(&str, &str); 6] = [
    ("OWA", "OWAVirtualDirectory"),
    ("ECP", "ECPVirtualDirectory"),
    ("EWS", "EWSVirtualDirectory"),
    ("OAB", "OABVirtualDirectory"),
    ("Mapi", "MapiVirtualDirectory"),
    ("EAS", "EASVirtualDirectory"),
];

struct Vdirs {
    e: Env,
    list: serde_json::Value,
}

impl Vdirs {
    fn id(&self, kind: &str) -> String {
        self.list["d"]["Output"].as_array().unwrap().iter().find(|r| r["VDirType"] == kind).unwrap_or_else(|| panic!("{kind} not listed"))["Identity"].to_string()
    }
    async fn get(&self, kind: &str, schema: &str, workflow: &str) -> serde_json::Value {
        let q = if workflow.is_empty() { format!("schema={schema}") } else { format!("schema={schema}&workflow={workflow}") };
        let r = ddi(&self.e, &self.e.admin, "GetObject", &q, &format!("{{\"identity\":{}}}", self.id(kind))).await;
        assert_eq!(r.status.as_u16(), 200, "{q}: {}", r.body());
        let v: serde_json::Value = serde_json::from_str(&r.body()).unwrap();
        assert_eq!(v["d"]["ErrorRecords"], serde_json::json!([]), "{q}: {v}");
        v["d"]["Output"][0].clone()
    }
    async fn save(&self, kind: &str, schema: &str, properties: &str) -> serde_json::Value {
        let body = format!("{{\"identity\":{},\"properties\":{{\"Parameters\":{properties}}}}}", self.id(kind));
        let r = ddi(&self.e, &self.e.admin, "SetObject", &format!("schema={schema}"), &body).await;
        assert_eq!(r.status.as_u16(), 200, "{schema}: {}", r.body());
        serde_json::from_str::<serde_json::Value>(&r.body()).unwrap()["d"].clone()
    }
}

/// The panes and dialogs of every directory open, and what the dialogs save changes what the server hands out.
#[tokio::test]
async fn panes_and_dialogs_get_and_save() {
    let Some(e) = env().await else { return };
    let list = ddi(&e, &e.admin, "GetList", "schema=VirtualDirectory", r#"{"filter":{"Parameters":{"SelectedVDirType":"All","SelectedView":""}},"sort":null}"#).await.body();
    let v = Vdirs { list: serde_json::from_str(&list).unwrap(), e };
    for (kind, schema) in SCHEMAS {
        let pane = v.get(kind, schema, "GetForSDO").await;
        assert!(pane["Name"].as_str().is_some_and(|n| n.ends_with("(Default Web Site)")), "{pane}");
        let w = if kind == "OAB" { "" } else { "General" };
        let general = v.get(kind, schema, w).await;
        assert!(general["InternalUrl"].as_str().is_some_and(|u| u.starts_with("https://mail.example.test/")), "{kind}: {general}");

        let out = v.save(kind, schema, r#"{"ExternalUrl":"https://localhost/x"}"#).await;
        assert_eq!(out["ErrorRecords"], serde_json::json!([]), "{kind}: {out}");
        let want = if kind == "Mapi" { "https://localhost/mapi" } else { "https://localhost/x" };
        assert_eq!(v.get(kind, schema, w).await["ExternalUrl"], want, "{kind}");
        // an emptied box is `$null`
        let out = v.save(kind, schema, r#"{"ExternalUrl":""}"#).await;
        assert_eq!(out["ErrorRecords"], serde_json::json!([]), "{kind}: {out}");
        assert_eq!(v.get(kind, schema, w).await["ExternalUrl"], serde_json::Value::Null, "{kind}");
        let bad = v.save(kind, schema, r#"{"InternalUrl":"relative/path"}"#).await;
        assert!(bad["ErrorRecords"][0]["Message"].as_str().is_some_and(|m| m.contains("is invalid")), "{kind}: {bad}");
    }
    // the unresolvable host of the web services directory asks first; the retry adds `-Force`
    let asked = v.save("EWS", "EWSVirtualDirectory", r#"{"ExternalUrl":"https://nohost.invalid/EWS/Exchange.asmx"}"#).await;
    let record = &asked["ErrorRecords"][0];
    assert_eq!(record["Message"], "The host specified for the \"ExternalUrl\" parameter can't be resolved. Are you sure you want to continue?", "{asked}");
    let context = record["Context"].clone();
    assert_eq!(context["CmdletsPrompted"], serde_json::json!(["Set-WebServicesVirtualDirectory"]), "{asked}");
    let confirmed = v.save("EWS", "EWSVirtualDirectory", &format!(r#"{{"ExternalUrl":"https://nohost.invalid/EWS/Exchange.asmx","ShouldContinue":true,"LastErrorContext":{context}}}"#)).await;
    assert_eq!(confirmed["ErrorRecords"], serde_json::json!([]), "{confirmed}");

    // the MAPI check boxes become `IISAuthenticationMethods`
    let flags = r#"{"WindowsAuthenticationNtlm":true,"WindowsAuthenticationKerberos":false,"WindowsAuthenticationNegotiate":false,"BasicAuthentication":true,"OAuthAuthentication":false}"#;
    let out = v.save("Mapi", "MapiVirtualDirectory", flags).await;
    assert_eq!(out["ErrorRecords"], serde_json::json!([]), "{out}");
    assert_eq!(v.e.state.store.mapi_iis_methods().await.unwrap(), Some(vec!["Ntlm".to_owned(), "Basic".to_owned()]));
    let all = v.get("Mapi", "MapiVirtualDirectory", "GetAllVDirProperties").await;
    assert_eq!((&all["BasicAuthentication"], &all["OAuthAuthentication"]), (&serde_json::json!(true), &serde_json::json!(false)), "{all}");

    // a setting the server does not apply is refused, not stored
    let out = v.save("EWS", "EWSVirtualDirectory", r#"{"MRSProxyEnabled":true}"#).await;
    assert!(out["ErrorRecords"][0]["Message"].as_str().is_some_and(|m| m.contains("MRSProxyEnabled")), "{out}");
}

/// The database dialog's schedule boxes: the server has no such setting, and the save is refused as a cmdlet error.
#[tokio::test]
async fn a_database_schedule_save_is_refused() {
    let Some(e) = env().await else { return };
    let list = ddi(&e, &e.admin, "GetList", "schema=Databases", r#"{"filter":{"Parameters":{}},"sort":null}"#).await.body();
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let id = &list["d"]["Output"][0]["Identity"];
    let body = format!(r#"{{"identity":{id},"properties":{{"Parameters":{{"MaintenanceSchedule":[true,false]}}}}}}"#);
    let r = ddi(&e, &e.admin, "SetObject", "schema=Databases", &body).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let v: serde_json::Value = serde_json::from_str(&r.body()).unwrap();
    assert_eq!(v["d"]["ErrorRecords"][0]["Message"], "A parameter cannot be found that matches parameter name 'MaintenanceSchedule'.", "{v}");
}

/// A details pane or dialog carries the `GetObject` answer; without it the
/// client's script fails in the database details pane ("critical error"). The golden page tests render without data,
/// so only a served page shows it.
#[tokio::test]
async fn property_pages_carry_the_preloaded_object() {
    let Some(e) = env().await else { return };
    let list = ddi(&e, &e.admin, "GetList", "schema=Databases", r#"{"filter":{"Parameters":{}},"sort":null}"#).await.body();
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let id = list["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    for page in ["ViewDatabaseDetails.aspx?isNarrow=t&", "EditDatabase.aspx?"] {
        let path = format!("/ecp/DBMgmt/{page}id={id}");
        let r = run(ex_ecp::handle(e.state.clone(), request("GET", &path, &[("cookie", &e.admin)], Vec::new()))).await;
        let body = r.body();
        assert_eq!(r.status.as_u16(), 200, "{path}");
        let preload = body.split_once("vm-PreLoadResults=\"json:").unwrap_or_else(|| panic!("{path}: no preloaded answer")).1;
        let preload = &preload[..preload.find('"').unwrap()];
        assert!(preload.contains("&quot;ErrorRecords&quot;:[]") && preload.contains(&id), "{path}: {preload}");
    }
}

/// "Configure external access domain": the picker lists the server, and the wizard sets the external URL of every
/// directory on it (`SetCASDomain`: each `Get-` piped into its `Set-`).
#[tokio::test]
async fn the_external_access_domain_is_set_on_every_directory() {
    let Some(e) = env().await else { return };
    let picker = ddi(&e, &e.admin, "GetList", "schema=ServerProperties&workflow=GetCasAndMbxServers", r#"{"filter":{"Parameters":{}},"sort":null}"#).await.body();
    let picker: serde_json::Value = serde_json::from_str(&picker).unwrap();
    let server = picker["d"]["Output"][0]["Identity"].clone();
    assert!(server.is_object(), "{picker}");
    let body = format!("{{\"properties\":{{\"Parameters\":{{\"ServerList\":[{server}],\"CASDomain\":\"localhost\"}}}}}}");
    let started = ddi(&e, &e.admin, "NewObject", "schema=VirtualDirectory&workflow=SetCASDomain", &body).await.body();
    let started: serde_json::Value = serde_json::from_str(&started).unwrap();
    let id = started["d"]["ProgressId"].as_str().unwrap_or_else(|| panic!("{started}")).to_owned();
    let mut done = serde_json::Value::Null;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let r = ddi(&e, &e.admin, "GetProgress", "schema=VirtualDirectory", &format!("{{\"progressId\":\"{id}\"}}")).await.body();
        done = serde_json::from_str::<serde_json::Value>(&r).unwrap()["d"].clone();
        if done["ProgressRecord"]["HasCompleted"] == true {
            break;
        }
    }
    assert_eq!(done["ErrorRecords"], serde_json::json!([]), "{done}");
    let urls = e.state.store.vdir_urls().await.unwrap();
    for (key, path) in [("activesync", "Microsoft-Server-ActiveSync"), ("ews", "ews/exchange.asmx"), ("mapi", "mapi"), ("owa", "owa"), ("oab", "OAB"), ("ecp", "ecp")] {
        let url = urls.url(key, ex_store::VdirSide::External, &e.state.config.hostname);
        assert_eq!(url.as_deref(), Some(format!("https://localhost/{path}").as_str()), "{key}");
    }
}
