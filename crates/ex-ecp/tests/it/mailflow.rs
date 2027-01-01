//! Slice 10 (mail flow): the operator's DDI schemas of the mail flow pages against the real cmdlets of `ex-directory`, compared with the
//! lab captures in `analysis/live/ecp/bodies`. Skipped when the operator's schema files are not on this machine.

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
    env_with(false).await
}

/// `pages`: the client dir is the operator's own (the pages and `Web.config` files), else a temporary one with the DDI schemas.
async fn env_with(pages: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("DDI")).unwrap();
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").unwrap();
    // The operator's own schema files, when this machine has them (never committed).
    let operator = std::path::Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI");
    // The control panel's own string tables (`Strings.<Name>`), read from its assemblies.
    if operator.join("../bin").is_dir() {
        std::os::unix::fs::symlink(operator.join("../bin"), ecp.join("bin")).unwrap();
    }
    for f in std::fs::read_dir(operator).into_iter().flatten().flatten() {
        let n = f.file_name().to_string_lossy().into_owned();
        if n.ends_with(".xaml") {
            let _ = std::fs::copy(f.path(), ecp.join("DDI").join(&n));
        }
    }
    let client = if pages { operator.parent().unwrap().to_path_buf() } else { ecp.clone() };
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), client)).unwrap();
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


const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI";

fn operator_has(schema: &str) -> bool {
    std::path::Path::new(OPERATOR).join(format!("{schema}.xaml")).exists()
}

fn lab(name: &str) -> serde_json::Value {
    let p = format!("{}/../../analysis/live/ecp/bodies/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap()
}

fn keys(v: &serde_json::Value) -> Vec<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

fn id_json(name: &str, raw: &str) -> String {
    format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":{},\"RawIdentity\":{}}}", serde_json::to_string(name).unwrap(), serde_json::to_string(raw).unwrap())
}

// ---- accepted domains -----------------------------------------------------------------------------------------------

#[tokio::test]
async fn accepted_domains_schema_runs_on_the_real_cmdlets_like_the_lab() {
    if !operator_has("AcceptedDomains") {
        return;
    }
    let e = env().await;
    let q = "schema=AcceptedDomains";
    // The wizard's defaults: the lab answer, member for member.
    let r = ddi(&e, &e.admin, "GetObjectForNew", q, r#"{"identity":null}"#).await;
    assert_eq!(r.json(), lab("n-getnew.json"), "{}", r.body());
    // New: the GetList columns of the object, the cmdlet that ran.
    let r = ddi(&e, &e.admin, "NewObject", q, r#"{"properties":{"Parameters":{"Name":"ZZ ecp10","DomainName":"zz-ecp10.test","DomainType":"InternalRelay"}}}"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let (v, lv) = (r.json(), lab("n-new.json"));
    assert_eq!(v["d"]["Cmdlets"], lv["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(keys(&v["d"]["Output"][0]), keys(&lv["d"]["Output"][0]));
    assert_eq!(v["d"]["Output"][0]["DisplayName"], "ZZ ecp10");
    assert_eq!(v["d"]["Output"][0]["DisplayDomainType"], "Internal relay");
    let raw = v["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let id = id_json("ZZ ecp10", &raw);
    // The properties dialog's read: columns, read-only list and validators as the lab sent them.
    let r = ddi(&e, &e.admin, "GetObject", q, &format!("{{\"identity\":{id}}}")).await;
    let (v, lv) = (r.json(), lab("n-get.json"));
    assert_eq!(v["d"]["Cmdlets"], lv["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(keys(&v["d"]["Output"][0]), keys(&lv["d"]["Output"][0]));
    assert_eq!((&v["d"]["ReadOnlyProperties"], &v["d"]["Validators"]), (&lv["d"]["ReadOnlyProperties"], &lv["d"]["Validators"]));
    assert_eq!(v["d"]["Output"][0]["DomainType"], "InternalRelay");
    // The details pane (`GetForSDO`).
    let r = ddi(&e, &e.admin, "GetObject", "schema=AcceptedDomains&workflow=GetForSDO", &format!("{{\"identity\":{id}}}")).await;
    let (v, lv) = (r.json(), lab("n-get-sdo.json"));
    assert_eq!(keys(&v["d"]["Output"][0]), keys(&lv["d"]["Output"][0]), "{}", r.body());
    // The list: both domains, the default one flagged, `DisplayName` carries the default's suffix.
    let r = ddi(&e, &e.admin, "GetList", q, r#"{"filter":{"Parameters":{}},"sort":{"Direction":0,"PropertyName":"Name"}}"#).await;
    let out = r.json()["d"]["Output"].as_array().unwrap().clone();
    let dflt = out.iter().find(|o| o["Default"] == true).expect("a default domain");
    assert!(dflt["DisplayName"].as_str().unwrap().len() > dflt["Name"].as_str().unwrap().len(), "{}", r.body());
    assert!(out.iter().any(|o| o["DomainName"] == "zz-ecp10.test" && o["Default"] == false));
    // Set: MatchSubDomains, then the default flag (`MakeDefault`), which moves it.
    let r = ddi(&e, &e.admin, "SetObject", q, &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"MatchSubDomains\":true}}}}}}")).await;
    assert_eq!(r.json()["d"]["Cmdlets"], serde_json::json!(["Set-AcceptedDomain", "Get-AcceptedDomain"]), "{}", r.body());
    assert_eq!(keys(&r.json()["d"]["Output"][0]), keys(&lab("n-set-msd.json")["d"]["Output"][0]));
    let r = ddi(&e, &e.admin, "GetObject", q, &format!("{{\"identity\":{id}}}")).await;
    assert_eq!(r.json()["d"]["Output"][0]["MatchSubDomains"], true, "{}", r.body());
    let r = ddi(&e, &e.admin, "SetObject", q, &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"Default\":true}}}}}}")).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let r = ddi(&e, &e.admin, "GetObject", q, &format!("{{\"identity\":{id}}}")).await;
    assert_eq!(r.json()["d"]["Output"][0]["Default"], true, "{}", r.body());
    // The default domain cannot be removed (the page hides Delete for it; the cmdlet refuses).
    let r = ddi(&e, &e.admin, "RemoveObjects", q, &format!("{{\"identities\":[{id}],\"parameters\":null}}")).await;
    assert_eq!(r.json()["d"]["ErrorRecords"].as_array().unwrap().len(), 1, "{}", r.body());
    // Make the other one the default again, then remove ours.
    let other = out.iter().find(|o| o["Default"] == true).unwrap()["Identity"].clone();
    let r = ddi(&e, &e.admin, "SetObject", q, &format!("{{\"identity\":{other},\"properties\":{{\"Parameters\":{{\"Default\":true}}}}}}")).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let r = ddi(&e, &e.admin, "RemoveObjects", q, &format!("{{\"identities\":[{id}],\"parameters\":null}}")).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let r = ddi(&e, &e.admin, "GetList", q, r#"{"filter":null,"sort":null}"#).await;
    assert!(!r.body().contains("zz-ecp10.test"), "{}", r.body());
    // A user without the role runs nothing.
    let r = ddi(&e, &e.user, "GetList", q, r#"{"filter":null,"sort":null}"#).await;
    assert!(r.status.as_u16() >= 400 || r.json()["d"]["Output"].as_array().is_none_or(Vec::is_empty), "{}", r.body());
}

async fn page(e: &Env, cookies: &str, path: &str) -> Resp {
    run(ex_ecp::handle(e.state.clone(), request("GET", path, &[("cookie", cookies)], Vec::new()))).await
}

// ---- remote domains ------------------------------------------------------------------------------------------------------

/// The remote domain pages are behind the `Eac.RemoteDomain` flight, which an on-premises server without flights has off: the lab answers
/// `403` with the `noroles` page for every one of them (captures `rd-*`), also for an Organization Management member; the other mail flow
/// pages open.
#[tokio::test]
async fn remote_domain_pages_are_refused_as_the_lab_does() {
    if !operator_has("AcceptedDomains") {
        return;
    }
    let e = env_with(true).await;
    for p in ["RemoteDomains.slab", "RemoteDomainsDetails.aspx?id=Default", "EditRemoteDomain.aspx?pwmcid=1&id=Default", "NewRemoteDomain.aspx?pwmcid=1"] {
        let r = page(&e, &e.admin, &format!("/ecp/RemoteDomain/{p}")).await;
        assert_eq!(r.status.as_u16(), 403, "{p}");
        let b = r.body();
        assert!(b.contains("You don't have permission to open this page.") && b.contains("Sign Out"), "{p}: {b}");
        assert_eq!(r.headers.get("x-frame-options").and_then(|v| v.to_str().ok()), Some("SameOrigin"), "{p}");
    }
    // IIS and ASP.NET match paths without regard to case; so does the check.
    for p in ["/ECP/RemoteDomain/RemoteDomains.slab", "/Ecp/remotedomain/REMOTEDOMAINS.SLAB", "/ecp/RemoteDomain/RemoteDomains.Slab", "/ECP/RemoteDomain/EditRemoteDomain.aspx?pwmcid=1&id=Default"] {
        assert_eq!(page(&e, &e.admin, p).await.status.as_u16(), 403, "{p}");
    }
    assert_eq!(page(&e, &e.user, "/ECP/AcceptedDomain/AcceptedDomains.slab").await.status.as_u16(), 403);
    assert_eq!(page(&e, &e.admin, "/ECP/AcceptedDomain/AcceptedDomains.SLAB").await.status.as_u16(), 200);
    assert_eq!(page(&e, &e.admin, "/ecp/AcceptedDomain/AcceptedDomains.slab").await.status.as_u16(), 200);
    // a user without any admin role is refused everywhere
    assert_eq!(page(&e, &e.user, "/ecp/AcceptedDomain/AcceptedDomains.slab").await.status.as_u16(), 403);
}

/// `PickerForm.OnLoad`: a picker page without a valid `mode` is the `badqueryparameter` error page (400, `X-ECP-ERROR` names the exception);
/// with `mode` it is the page. (Lab: `mode=single|Single|MULTIPLE|1` 200; empty, `x`, missing 400.)
#[tokio::test]
async fn picker_page_without_mode_is_a_bad_query() {
    if !operator_has("AcceptedDomains") {
        return;
    }
    let e = env_with(true).await;
    for (q, status) in [("", 400), ("?mode=x", 400), ("?mode=", 400), ("?mode=single", 200), ("?mode=MULTIPLE", 200), ("?mode=1", 200)] {
        let r = page(&e, &e.admin, &format!("/ecp/Pickers/MailboxPicker.aspx{q}")).await;
        assert_eq!(r.status.as_u16(), status, "{q}: {}", &r.body()[..r.body().len().min(300)]);
        if status == 400 {
            let x = r.headers.get("x-ecp-error").and_then(|v| v.to_str().ok()).unwrap_or("");
            assert!(x.contains("BadQueryParameterException"), "{q}: {x}");
        }
    }
}
