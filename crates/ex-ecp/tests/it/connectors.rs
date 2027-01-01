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

fn id_json(name: &str, raw: &str) -> String {
    format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":{},\"RawIdentity\":{}}}", serde_json::to_string(name).unwrap(), serde_json::to_string(raw).unwrap())
}

// ---- accepted domains -----------------------------------------------------------------------------------------------

/// The lab answer with the GUIDs of the lab's objects replaced by `G` (they differ per installation).
fn norm(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        J::String(s) if s.len() > 10 && s.as_bytes()[0].is_ascii_digit() && s.contains('/') && (s.ends_with(" AM") || s.ends_with(" PM")) => J::String("T".into()),
        J::String(s) if s.len() == 36 && s.matches('-').count() == 4 => J::String("G".into()),
        J::Array(a) => J::Array(a.iter().map(norm).collect()),
        J::Object(o) => J::Object(o.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        o => o.clone(),
    }
}

/// Equal when the lab's host-specific values (names, GUIDs, versions, sites) are taken out of both.
fn same(got: &serde_json::Value, lab: &serde_json::Value, what: &str) {
    let g = serde_json::to_string_pretty(&norm(got)).unwrap().replace("MAIL", "TEXCH").replace("mail.example.test", "texch.contoso.com").replace("example.test", "contoso.com");
    let l = serde_json::to_string_pretty(&norm(lab)).unwrap().replace("2562.17", "2562.57");
    if g != l {
        let d: Vec<String> = g.lines().zip(l.lines()).enumerate().filter(|(_, (a, b))| a != b).take(40).map(|(i, (a, b))| format!("{i}: got {a}\n    lab {b}")).collect();
        panic!("{what} differs from the lab ({} vs {} lines):\n{}", g.lines().count(), l.lines().count(), d.join("\n"));
    }
}

const RC: &str = "schema=ReceiveConnectors";
const SC: &str = "schema=SendConnectors";

#[tokio::test]
async fn new_connector_defaults_equal_the_lab() {
    if !operator_has("ReceiveConnectors") {
        return;
    }
    let e = env().await;
    for (q, f) in [(RC, "rc-getfornew.json"), (SC, "sc-getfornew.json")] {
        let r = ddi(&e, &e.admin, "GetObjectForNew", q, r#"{"identity":null}"#).await;
        same(&r.json(), &lab(f), f);
    }
}

#[tokio::test]
async fn receive_connector_lists_equal_the_lab() {
    if !operator_has("ReceiveConnectors") {
        return;
    }
    let e = env().await;
    let r = ddi(&e, &e.admin, "GetList", "schema=ReceiveConnectors&workflow=GetServerDropDown", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    same(&r.json(), &lab("rc-servers.json"), "server drop down");
    let sel = r#"{"filter":{"Parameters":{"SelectedView":"mail.example.test,Mixed"}},"sort":{"Direction":0,"PropertyName":"Name"}}"#;
    let r = ddi(&e, &e.admin, "GetList", RC, sel).await;
    same(&r.json(), &lab("rc-list.json"), "list");
    let r = ddi(&e, &e.admin, "GetList", "schema=ServerPicker", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    same(&r.json(), &lab("sp-list.json"), "server picker");
}

#[tokio::test]
async fn receive_connector_reads_equal_the_lab() {
    if !operator_has("ReceiveConnectors") {
        return;
    }
    let e = env().await;
    let sel = r#"{"filter":{"Parameters":{"SelectedView":"mail.example.test,Mixed"}},"sort":null}"#;
    let list = ddi(&e, &e.admin, "GetList", RC, sel).await.json();
    for (n, who) in [("defaultfront", "Default Frontend MAIL"), ("defaulttexch", "Default MAIL"), ("clientfronte", "Client Frontend MAIL"), ("clientproxyt", "Client Proxy MAIL"), ("outboundprox", "Outbound Proxy Frontend MAIL")] {
        let o = list["d"]["Output"].as_array().unwrap().iter().find(|o| o["Name"] == who).unwrap();
        let id = id_json(who, o["Identity"]["RawIdentity"].as_str().unwrap());
        let r = ddi(&e, &e.admin, "GetObject", RC, &format!("{{\"identity\":{id}}}")).await;
        same(&r.json(), &lab(&format!("rc-get-{n}.json")), &format!("GetObject {who}"));
        let r = ddi(&e, &e.admin, "GetObject", "schema=ReceiveConnectors&workflow=GetForSDO", &format!("{{\"identity\":{id}}}")).await;
        same(&r.json(), &lab(&format!("rc-getsdo-{n}.json")), &format!("GetForSDO {who}"));
    }
}

async fn zz_send_connector(e: &Env) {
    cmdlet(
        e,
        &["New-SendConnector", "-Name", "ZZ ecp10c send", "-Usage", "Custom", "-AddressSpaces", "smtp:zz-ecp10c.test;5", "-DNSRoutingEnabled", "$false", "-SmartHosts", "relay.zz-ecp10c.test", "-SmartHostAuthMechanism", "BasicAuth", "-AuthenticationCredential", "zzuser:zz-throwaway-1", "-Comment", "zz"],
    )
    .await;
}

#[tokio::test]
async fn send_connector_reads_equal_the_lab() {
    if !operator_has("SendConnectors") || !std::path::Path::new(&format!("{}/../../analysis/live/ecp/bodies/sc-get-zz.json", env!("CARGO_MANIFEST_DIR"))).exists() {
        return;
    }
    let e = env().await;
    zz_send_connector(&e).await;
    let list = ddi(&e, &e.admin, "GetList", SC, r#"{"filter":null,"sort":{"Direction":0,"PropertyName":"Name"}}"#).await;
    same(&list.json(), &lab("sc-list-zz.json"), "send list");
    let id = list.json()["d"]["Output"][0]["Identity"].to_string();
    let r = ddi(&e, &e.admin, "GetObject", SC, &format!("{{\"identity\":{id}}}")).await;
    same(&r.json(), &lab("sc-get-zz.json"), "send GetObject");
    let r = ddi(&e, &e.admin, "GetObject", "schema=SendConnectors&workflow=GetForSDO", &format!("{{\"identity\":{id}}}")).await;
    same(&r.json(), &lab("sc-getsdo-zz.json"), "send GetForSDO");
}

fn out0(r: &Resp) -> serde_json::Value {
    r.json()["d"]["Output"][0].clone()
}

#[tokio::test]
async fn receive_connector_actions_run_on_the_real_cmdlets() {
    if !operator_has("ReceiveConnectors") {
        return;
    }
    let e = env().await;
    // New (the wizard's request: `Usage` is the connector type, `TransportRole` the role).
    let body = r#"{"properties":{"Parameters":{"Name":"ZZ ecp10c recv","ReceiveConnectorType":"Custom","RoleType":"HubTransport","Server":"mail.example.test",
        "Bindings":[{"__type":"IPBindingEntry:ECP","Address":"0.0.0.0","DisplayAddress":"(All available IPv4)","IPBindingKey":"0.0.0.0:2525","Port":2525}],
        "RemoteIPRanges":[{"__type":"IPAddressEntry:ECP","Address":"10.9.0.0-10.9.0.255"}]}}}"#;
    let r = ddi(&e, &e.admin, "NewObject", RC, body).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    assert_eq!(r.json()["d"]["Cmdlets"], serde_json::json!(["New-ReceiveConnector"]));
    let o = out0(&r);
    assert_eq!((o["Name"].as_str(), o["Enabled"].as_bool(), o["TransportRole"].as_str()), (Some("ZZ ecp10c recv"), Some(true), Some("HubTransport")));
    let id = serde_json::to_string(&o["Identity"]).unwrap();
    // Read it back: the entries the dialogs edit.
    let g = out0(&ddi(&e, &e.admin, "GetObject", RC, &format!("{{\"identity\":{id}}}")).await);
    assert_eq!(g["Bindings"][0]["IPBindingKey"], "0.0.0.0:2525");
    assert_eq!(g["RemoteIPRanges"][0]["Address"], "10.9.0.0-10.9.0.255");
    assert_eq!(g["Server"]["ServerRole"], "Mailbox");
    // Set: comment, message size in MB, an extra binding and range.
    let set = r#"{"properties":{"Parameters":{"Comment":"zz","MaxMessageSize":"20",
        "Bindings":[{"__type":"IPBindingEntry:ECP","Address":"0.0.0.0","DisplayAddress":"x","IPBindingKey":"0.0.0.0:2526","Port":2526}]}}}"#;
    let set = set.replace("{\"properties\"", &format!("{{\"identity\":{id},\"properties\""));
    let r = ddi(&e, &e.admin, "SetObject", RC, &set).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let g = out0(&ddi(&e, &e.admin, "GetObject", RC, &format!("{{\"identity\":{id}}}")).await);
    assert_eq!((g["Comment"].as_str(), g["MaxMessageSize"].as_str()), (Some("zz"), Some("20")));
    assert_eq!(g["Bindings"][0]["Port"], 2526);
    // The status command of the details pane.
    let r = ddi(&e, &e.admin, "SingleObjectExecute", "schema=ReceiveConnectors&workflow=SetReceiveConnectorStatus", &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"Enabled\":false}}}}}}")).await;
    assert_eq!(out0(&r)["Status"], "Disabled", "{}", r.body());
    let r = ddi(&e, &e.admin, "SingleObjectExecute", "schema=ReceiveConnectors&workflow=SetReceiveConnectorStatus", &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"ProtocolLoggingLevel\":\"Verbose\"}}}}}}")).await;
    assert_eq!(out0(&r)["LoggingSwitch"], true, "{}", r.body());
    // Settings the SMTP server does not carry out are refused as a missing role is.
    for p in [r#""MaxHopCount":30"#, r#""MaxLocalHopCount":5"#, r#""DomainSecureEnabled":false"#] {
        let r = ddi(&e, &e.admin, "SetObject", RC, &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{{p}}}}}}}")).await;
        assert_eq!(r.status.as_u16(), 500, "{p}: {}", r.body());
        assert!(r.body().contains("CmdletAccessDeniedException"), "{p}: {}", r.body());
    }
    // Remove.
    let r = ddi(&e, &e.admin, "RemoveObjects", RC, &format!("{{\"identities\":[{id}],\"parameters\":null}}")).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let l = ddi(&e, &e.admin, "GetList", RC, r#"{"filter":{"Parameters":{"SelectedView":"mail.example.test,Mixed"}},"sort":null}"#).await;
    assert!(!l.body().contains("ZZ ecp10c recv"));
}

#[tokio::test]
async fn send_connector_actions_run_on_the_real_cmdlets() {
    if !operator_has("SendConnectors") {
        return;
    }
    let e = env().await;
    // New: the unsupported settings at their defaults are dropped (the wizard sends every control).
    let body = r#"{"properties":{"Parameters":{"Name":"ZZ ecp10c send2","SendConnectorType":"Custom","DNSRoutingEnabled":false,
        "SmartHosts":[{"__type":"CommonDomainEntry:ECP","Address":"relay.example.test"}],"SmartHostAuthMechanism":"BasicAuth","SmartHostAuthMechanismBasicAuth":true,
        "Username":"u1","PlainPassword":"p1","UseExternalDNSServersEnabled":false,"IsScopedConnector":false,
        "AddressSpaces":[{"__type":"AddressSpaceEntry:ECP","Address":"*","AddressSpaceKey":"SMTP:*;1","Cost":1,"Type":"SMTP"}]}}}"#;
    let r = ddi(&e, &e.admin, "NewObject", SC, body).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let id = serde_json::to_string(&out0(&r)["Identity"]).unwrap();
    let g = out0(&ddi(&e, &e.admin, "GetObject", SC, &format!("{{\"identity\":{id}}}")).await);
    assert_eq!((g["Username"].as_str(), g["PlainPassword"].as_str(), g["SmartHosts"][0]["Address"].as_str()), (Some("u1"), Some("p1"), Some("relay.example.test")));
    // `AddressSpace` lower-cases the address type
    assert_eq!(g["AddressSpaces"][0]["AddressSpaceKey"], "smtp:*;1");
    // Set: size in MB or `unlimited`, new credentials, and the DNS switch (which sends `DomainSecureEnabled=false`).
    let set = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"MaxMessageSize\":\"unlimited\",\"Username\":\"u2\",\"PlainPassword\":\"p2\",\"DNSRoutingEnabled\":false,\"SmartHosts\":[{{\"__type\":\"CommonDomainEntry:ECP\",\"Address\":\"relay2.example.test\"}}]}}}}}}");
    let r = ddi(&e, &e.admin, "SetObject", SC, &set).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let g = out0(&ddi(&e, &e.admin, "GetObject", SC, &format!("{{\"identity\":{id}}}")).await);
    assert_eq!((g["MaxMessageSize"].as_str(), g["Username"].as_str(), g["SmartHosts"][0]["Address"].as_str()), (Some("unlimited"), Some("u2"), Some("relay2.example.test")));
    // An empty password is the fault `StringExtension.ToSecureString` throws.
    let bad = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"Username\":\"u2\",\"PlainPassword\":\"\"}}}}}}");
    let r = ddi(&e, &e.admin, "SetObject", SC, &bad).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
    // The settings exmail's SMTP does not carry out: refused as a missing role is.
    for p in [r#""IsScopedConnector":true"#, r#""UseExternalDNSServersEnabled":true"#, r#""FrontendProxyEnabled":true"#, r#""CloudServicesMailEnabled":true"#] {
        let r = ddi(&e, &e.admin, "SetObject", SC, &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{{p}}}}}}}")).await;
        assert_eq!(r.status.as_u16(), 500, "{p}: {}", r.body());
        assert!(r.body().contains("CmdletAccessDeniedException"), "{p}: {}", r.body());
    }
    // The status command, then remove.
    let r = ddi(&e, &e.admin, "SingleObjectExecute", "schema=SendConnectors&workflow=SetSendConnectorStatus", &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"Enabled\":false}}}}}}")).await;
    assert_eq!(out0(&r)["Status"], "Disabled", "{}", r.body());
    let r = ddi(&e, &e.admin, "RemoveObjects", SC, &format!("{{\"identities\":[{id}],\"parameters\":null}}")).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
}

#[tokio::test]
async fn connector_services_refuse_a_user_without_the_role() {
    if !operator_has("ReceiveConnectors") {
        return;
    }
    let e = env().await;
    for (m, q, b) in [("GetList", RC, r#"{"filter":{"Parameters":{"SelectedView":"mail.example.test,Mixed"}},"sort":null}"#), ("GetList", SC, r#"{"filter":null,"sort":null}"#)] {
        let r = ddi(&e, &e.user, m, q, b).await;
        assert_ne!(r.status.as_u16(), 200, "{m} {q}: {}", r.body());
    }
}
