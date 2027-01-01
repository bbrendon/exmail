//! `/ecp/DDI/DDIService.svc` through the real handler: logon cookies, canary, the operator's schema files (synthetic here), the real
//! cmdlets of `ex-directory` and the caller's role set. The engine's own unit tests are in `src/ddi`.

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


/// The operator's own schema and page files, when this machine has them (never committed).
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

fn operator_present() -> bool {
    std::path::Path::new(OPERATOR).join("DDI/MobileMailboxService.xaml").is_file()
}

async fn env() -> Env {
    env_on(None).await
}

/// `client` = the operator's whole control panel folder instead of a temporary one with the schema files.
async fn env_on(client: Option<&std::path::Path>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("DDI")).unwrap();
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").unwrap();
    let op = std::path::Path::new(OPERATOR);
    if operator_present() && client.is_none() {
        for f in ["MobileMailboxService", "MobileDeviceMailboxPolicyService", "ActiveSyncSettings", "MobileDeviceService", "MailboxService"] {
            if let Ok(b) = std::fs::read(op.join("DDI").join(format!("{f}.xaml"))) {
                std::fs::write(ecp.join("DDI").join(format!("{f}.xaml")), b).unwrap();
            }
        }
        if op.join("bin").is_dir() {
            std::os::unix::fs::symlink(op.join("bin"), ecp.join("bin")).unwrap();
        }
    }
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), client.unwrap_or(&ecp))).unwrap();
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

async fn ddi(e: &Env, cookies: &str, method: &str, query: &str, body: &str) -> Resp {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/DDI/DDIService.svc/{method}?{query}&msExchEcpCanary={c}");
    run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await
}

fn id_of(raw: &str, name: &str) -> String {
    format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"{name}\",\"RawIdentity\":\"{raw}\"}}")
}


/// One request of ActiveSync device `device` of bob (`protocol` 12.1: the status is the HTTP code; 14.1: the body's status).
async fn eas(e: &Env, protocol: &str, device: &str) -> (u16, Option<String>, Option<String>) {
    use base64::Engine as _;
    use ex_wbxml::{Element, tags::folderhierarchy as fh};
    let body = ex_wbxml::encode(&Element::new(fh::FOLDER_SYNC).with(Element::text(fh::SYNC_KEY, "0")));
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.test:secret"));
    let req = request(
        "POST",
        &format!("/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob@example.test&DeviceId={device}&DeviceType=iPhone"),
        &[("authorization", &auth), ("ms-asprotocolversion", protocol), ("content-type", "application/vnd.ms-sync.wbxml")],
        body,
    );
    let r = run(ex_eas::handle(e.state.clone(), req)).await;
    let throttle = r.headers.get("x-ms-asthrottle").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let status = ex_wbxml::decode(&r.bytes).ok().and_then(|x| x.text_of(fh::STATUS).map(str::to_owned));
    (r.status.as_u16(), throttle, status)
}

/// The `MobileDevices` row of `device` in the mailbox dialog's data.
async fn row(e: &Env, device: &str) -> serde_json::Value {
    let r = ddi(e, &e.admin, "GetObject", "schema=MobileMailboxService", &format!("{{\"identity\":{}}}", id_of("example.test/Users/Bob", "Bob"))).await;
    let v: serde_json::Value = serde_json::from_slice(&r.bytes).unwrap_or_else(|x| panic!("{x}: {}", r.body()));
    // `CASMailbox.Identity` is an `ADObjectId`: its guid, not the canonical name (lab `GetObject MobileMailboxService`)
    assert_eq!(v["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().map(str::len), Some(36), "{}", r.body());
    v["d"]["Output"][0]["MobileDevices"].as_array().unwrap_or_else(|| panic!("{}", r.body())).iter().find(|d| d["Identity"]["DisplayName"].as_str().is_some_and(|n| n.contains(device))).cloned().unwrap_or_else(|| panic!("no device {device}: {}", r.body()))
}

/// SetObject of the mailbox dialog with one device row carrying `command`.
async fn command(e: &Env, device: &str, command: &str) -> Resp {
    let mut d = row(e, device).await;
    d["PendingCommand"] = serde_json::Value::String(command.to_owned());
    let body = serde_json::json!({"identity": serde_json::from_str::<serde_json::Value>(&id_of("example.test/Users/Bob", "Bob")).unwrap(), "properties": {"Parameters": {"MobileDevices": [d]}}});
    ddi(e, &e.admin, "SetObject", "schema=MobileMailboxService", &body.to_string()).await
}

#[tokio::test]
async fn a_device_blocked_in_the_mailbox_dialog_gets_the_blocked_status_in_activesync() {
    if !operator_present() {
        return;
    }
    let e = env().await;
    assert_eq!(eas(&e, "12.1", "ACC1").await, (200, None, Some("1".into())));
    assert_eq!(eas(&e, "14.1", "ACC2").await.2.as_deref(), Some("1"));
    let r = command(&e, "ACC1", "Block").await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    // the pre-14.0 protocol answers with the HTTP status, the later ones with the status in the body
    assert_eq!(eas(&e, "12.1", "ACC1").await, (403, Some("Individual".into()), None));
    assert_eq!(eas(&e, "14.1", "ACC1").await.1.as_deref(), Some("Individual"));
    assert_eq!(eas(&e, "14.1", "ACC1").await.2.as_deref(), Some("129"));
    // the other device of the mailbox is not touched
    assert_eq!(eas(&e, "14.1", "ACC2").await.2.as_deref(), Some("1"));
    // the list holds the id once, the device is listed as blocked
    let cas = ddi(&e, &e.admin, "GetObject", "schema=MobileMailboxService", &format!("{{\"identity\":{}}}", id_of("example.test/Users/Bob", "Bob"))).await;
    assert!(cas.body().contains("\"ActiveSyncBlockedDeviceIDs\":[\"ACC1\"]"), "{}", cas.body());
    command(&e, "ACC1", "Block").await;
    let cas = ddi(&e, &e.admin, "GetObject", "schema=MobileMailboxService", &format!("{{\"identity\":{}}}", id_of("example.test/Users/Bob", "Bob"))).await;
    assert!(cas.body().contains("\"ActiveSyncBlockedDeviceIDs\":[\"ACC1\"]"), "{}", cas.body());
    // Allow puts the id on the allow list and leaves the block list alone: the block still wins (`DetermineDeviceAccessState`)
    command(&e, "ACC2", "Allow").await;
    assert!(ddi(&e, &e.admin, "GetObject", "schema=MobileMailboxService", &format!("{{\"identity\":{}}}", id_of("example.test/Users/Bob", "Bob"))).await.body().contains("\"ActiveSyncAllowedDeviceIDs\":[\"ACC2\"]"));
}

#[tokio::test]
async fn the_default_access_level_of_the_settings_page_decides_new_devices() {
    if !operator_present() {
        return;
    }
    let e = env().await;
    assert_eq!(eas(&e, "14.1", "OLD1").await.2.as_deref(), Some("1"));
    let r = ddi(&e, &e.admin, "SetObject", "schema=ActiveSyncSettings", r#"{"properties":{"Parameters":{"DefaultAccessLevel":"Block"}}}"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    // a device the state of which was stamped before is evaluated again on every request
    assert_eq!(eas(&e, "14.1", "NEW1").await.2.as_deref(), Some("129"));
    assert_eq!(eas(&e, "12.1", "NEW2").await, (403, Some("Global".into()), None));
    let r = ddi(&e, &e.admin, "GetObject", "schema=ActiveSyncSettings", "{}").await;
    assert!(r.body().contains("\"DefaultAccessLevel\":\"Block\""), "{}", r.body());
    let r = ddi(&e, &e.admin, "SetObject", "schema=ActiveSyncSettings", r#"{"properties":{"Parameters":{"DefaultAccessLevel":"Allow"}}}"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    assert_eq!(eas(&e, "14.1", "NEW1").await.2.as_deref(), Some("1"));
    // a user without the role is refused
    let r = ddi(&e, &e.user, "SetObject", "schema=ActiveSyncSettings", r#"{"properties":{"Parameters":{"DefaultAccessLevel":"Block"}}}"#).await;
    assert_eq!(r.status.as_u16(), 500);
    assert_eq!(eas(&e, "14.1", "NEW3").await.2.as_deref(), Some("1"));
}

// ---- MobileDeviceMailboxPolicyService (slice 11b): the code-behind of the policy pages, golden against the lab captures ----

/// A lab answer of 2026-12-23 (`analysis/raw/ecp-captures/m11b-*`, git-ignored: the answers hold Microsoft's strings).
fn lab11(name: &str) -> Option<serde_json::Value> {
    let p = format!("{}/../../analysis/raw/ecp-captures/m11b-{name}.json", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(p).ok()?;
    let text = String::from_utf8(bytes).ok()?.trim().replace('\r', "\\r").replace('\n', "\\n");
    serde_json::from_str(&text).ok()
}

/// The values that legitimately differ: guids and the times of the objects.
fn normalise(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                if k == "StackTrace" {
                    // the lab's faults carry .NET stacks; exmail sends none (analysis/95-ecp-plan.md 8.1)
                    *x = serde_json::Value::Null;
                } else if k == "RawIdentity" || k == "WhenChangedUTC" || (k == "Modified" && x.as_str().is_some_and(|s| !s.is_empty())) {
                    *x = serde_json::Value::String("<normalised>".into());
                } else {
                    normalise(x);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(normalise),
        _ => {}
    }
}

async fn pol_call(e: &Env, method: &str, query: &str, body: &str) -> serde_json::Value {
    let r = ddi(e, &e.admin, method, query, body).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let mut v: serde_json::Value = serde_json::from_slice(&r.bytes).unwrap();
    normalise(&mut v);
    v
}

async fn policy_id(e: &Env, name: &str) -> String {
    let r = ddi(e, &e.admin, "GetList", "schema=MobileDeviceMailboxPolicyService", r#"{"filter":{"Parameters":{}},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#).await;
    let v: serde_json::Value = serde_json::from_slice(&r.bytes).unwrap();
    let o = v["d"]["Output"].as_array().unwrap().iter().find(|o| o["Identity"]["DisplayName"] == name).unwrap_or_else(|| panic!("{}", r.body()));
    serde_json::to_string(&o["Identity"]).unwrap()
}

#[tokio::test]
async fn the_policy_schema_answers_equal_the_lab_answers() {
    let (Some(list), Some(get_def), Some(get_zz), Some(sdo), Some(fornew), Some(defpol)) =
        (lab11("pol-list"), lab11("pol-get-default"), lab11("pol-get-zz"), lab11("pol-getforsdo-zz"), lab11("pol-getfornew"), lab11("pol-getdefault"))
    else {
        return;
    };
    if !operator_present() {
        return;
    }
    let e = env().await;
    cmdlet(&e, &["New-MobileDeviceMailboxPolicy", "-Name", "ZZ11bP", "-PasswordEnabled", "$true", "-MinPasswordLength", "6", "-MaxInactivityTimeLock", "00:20:00", "-MaxPasswordFailedAttempts", "5", "-AlphanumericPasswordRequired", "$true"]).await;
    let q = "schema=MobileDeviceMailboxPolicyService";
    let got = pol_call(&e, "GetList", q, r#"{"filter":{"Parameters":{}},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#).await;
    let mut want = list.clone();
    normalise(&mut want);
    assert_eq!(got, want, "GetList");
    let (def, zz) = (policy_id(&e, "Default").await, policy_id(&e, "ZZ11bP").await);
    for (id, lab, w) in [(&def, &get_def, "default"), (&zz, &get_zz, "zz")] {
        let got = pol_call(&e, "GetObject", q, &format!("{{\"identity\":{id}}}")).await;
        let mut want = lab.clone();
        normalise(&mut want);
        assert_eq!(got, want, "GetObject {w}");
    }
    let got = pol_call(&e, "GetObject", &format!("{q}&workflow=GetForSDO"), &format!("{{\"identity\":{zz}}}")).await;
    let mut want = sdo.clone();
    normalise(&mut want);
    assert_eq!(got, want, "GetForSDO");
    let got = pol_call(&e, "GetObjectForNew", q, r#"{"identity":null}"#).await;
    let mut want = fornew.clone();
    normalise(&mut want);
    assert_eq!(got, want, "GetObjectForNew");
    // the lab's list holds the default policy only
    let got = pol_call(&e, "GetList", &format!("{q}&workflow=GetDefaultPolicy"), r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let mut want = defpol.clone();
    normalise(&mut want);
    assert_eq!(got, want, "GetDefaultPolicy");
}

/// Phase 1 of ActiveSync `Provision` for bob: the policy document the device is given.
async fn provision_doc(e: &Env, device: &str) -> ex_wbxml::Element {
    use base64::Engine as _;
    use ex_wbxml::tags::settings as se;
    use ex_wbxml::{Element, tags::provision as pr};
    let info = Element::new(se::DEVICE_INFORMATION).with(Element::new(se::SET).with(Element::text(se::MODEL, "iPhone 15")).with(Element::text(se::OS, "iOS 17")));
    let body = ex_wbxml::encode(&Element::new(pr::PROVISION).with(info).with(Element::new(pr::POLICIES).with(Element::new(pr::POLICY).with(Element::text(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML")))));
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.test:secret"));
    let req = request(
        "POST",
        &format!("/Microsoft-Server-ActiveSync?Cmd=Provision&User=bob@example.test&DeviceId={device}&DeviceType=iPhone"),
        &[("authorization", &auth), ("ms-asprotocolversion", "14.1"), ("content-type", "application/vnd.ms-sync.wbxml")],
        body,
    );
    let r = run(ex_eas::handle(e.state.clone(), req)).await;
    assert_eq!(r.status.as_u16(), 200);
    ex_wbxml::decode(&r.bytes).unwrap()
}

fn doc_text(d: &ex_wbxml::Element, tag: ex_wbxml::Tag) -> Option<String> {
    use ex_wbxml::tags::provision as pr;
    d.path(&[pr::POLICIES, pr::POLICY, pr::DATA, pr::EAS_PROVISIONINGDOC]).and_then(|x| x.text_of(tag)).map(str::to_owned)
}

#[tokio::test]
async fn a_policy_made_and_changed_in_the_control_panel_reaches_activesync_provision() {
    use ex_wbxml::tags::provision as pr;
    if !operator_present() {
        return;
    }
    let e = env().await;
    let q = "schema=MobileDeviceMailboxPolicyService";
    let new = r#"{"properties":{"Parameters":{"Name":"ZZ11bN","IsDefault":false,"PasswordEnabled":true,"IsMinPasswordLengthSet":true,"MinPasswordLength":"5","IsMaxInactivityTimeLockSet":true,"MaxInactivityTimeLock":"10","IsPasswordExpirationSet":true,"PasswordExpiration":"30","IsMaxPasswordFailedAttemptsSet":false,"MaxPasswordFailedAttempts":"8","AllowNonProvisionableDevices":false,"AlphanumericPasswordRequired":true,"RequireDeviceEncryption":true,"AllowSimplePassword":false,"PasswordHistory":2}}}"#;
    let r = pol_call(&e, "NewObject", q, new).await;
    if let Some(mut lab) = lab11("pol-new2") {
        normalise(&mut lab);
        assert_eq!(r, lab, "NewObject");
    }
    // the cmdlet has what the lab's has (`Get-MobileDeviceMailboxPolicy | fl`, 2026-12-23): 5, 10 minutes, 30 days, unlimited attempts, complexity 3
    let mut out = Vec::new();
    let env_ = ex_directory::shell::Env { hostname: HOST.into(), domains: vec!["example.test".into()], hash_password: Box::new(ex_auth::hash_password), nt_hash: Box::new(ex_auth::nt_hash), data_dir: e.state.config.data_dir.clone(), devices: None, inbox_rules: None, dkim: None, certificates: None };
    ex_directory::shell::run(&e.state.store, &env_, &["Get-MobileDeviceMailboxPolicy".into(), "ZZ11bN".into()], &mut out, &mut Vec::new()).await.unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    for want in ["MinPasswordLength", "MaxInactivityTimeLock", "00:10:00", "30.00:00:00", "Unlimited"] {
        assert!(text.contains(want), "{want}: {text}");
    }
    // assign it to bob: a device gets its limits in `Provision`
    cmdlet(&e, &["Set-CASMailbox", "bob@example.test", "-ActiveSyncMailboxPolicy", "ZZ11bN"]).await;
    let d = provision_doc(&e, "POL1").await;
    assert_eq!(doc_text(&d, pr::DEVICE_PASSWORD_ENABLED).as_deref(), Some("1"));
    assert_eq!(doc_text(&d, pr::MIN_DEVICE_PASSWORD_LENGTH).as_deref(), Some("5"));
    assert_eq!(doc_text(&d, pr::MAX_INACTIVITY_TIME_DEVICE_LOCK).as_deref(), Some("600"));
    let zz = policy_id(&e, "ZZ11bN").await;
    // Set: the password limits off (`IsXSet` false: unlimited, or no minimum length)
    let r = pol_call(&e, "SetObject", q, &format!("{{\"identity\":{zz},\"properties\":{{\"Parameters\":{{\"IsMinPasswordLengthSet\":false,\"IsMaxInactivityTimeLockSet\":false,\"IsPasswordExpirationSet\":false,\"IsMaxPasswordFailedAttemptsSet\":false,\"MaxPasswordFailedAttempts\":\"8\",\"MinPasswordLength\":\"4\"}}}}}}")).await;
    if let Some(mut lab) = lab11("pol-set-unlimited") {
        normalise(&mut lab);
        assert_eq!(r, lab, "SetObject");
    }
    if let Some(mut lab) = lab11("pol-get-n2") {
        normalise(&mut lab);
        assert_eq!(pol_call(&e, "GetObject", q, &format!("{{\"identity\":{zz}}}")).await, lab, "GetObject after the change");
    }
    let d = provision_doc(&e, "POL2").await;
    // an unlimited inactivity lock is not sent to the device (`ex-eas` `policy::build_doc`)
    assert_eq!(doc_text(&d, pr::MAX_INACTIVITY_TIME_DEVICE_LOCK), None);
    assert_eq!(doc_text(&d, pr::MIN_DEVICE_PASSWORD_LENGTH).as_deref(), Some("4"));
    // an unparsable number is the cmdlet's error, a number out of range is the cmdlet's range error
    for (n, body) in [("pol-set-bad", r#"{"MaxPasswordFailedAttempts":"abc","IsMaxPasswordFailedAttemptsSet":true}"#), ("pol-set-range", r#"{"MaxPasswordFailedAttempts":"99","IsMaxPasswordFailedAttemptsSet":true}"#)] {
        let got = pol_call(&e, "SetObject", q, &format!("{{\"identity\":{zz},\"properties\":{{\"Parameters\":{body}}}}}")).await;
        if let Some(mut lab) = lab11(n) {
            normalise(&mut lab);
            assert_eq!(got["d"]["ErrorRecords"][0]["Property"], lab["d"]["ErrorRecords"][0]["Property"], "{n}");
            assert_eq!(got["d"]["ErrorRecords"][0]["Message"], lab["d"]["ErrorRecords"][0]["Message"], "{n}: {got}");
        }
    }
    // Remove: the mailbox that had it falls back to the default policy
    let r = pol_call(&e, "RemoveObjects", q, &format!("{{\"identities\":[{zz}],\"parameters\":null}}")).await;
    assert_eq!(r["d"]["ErrorRecords"], serde_json::json!([]), "{r}");
}

#[tokio::test]
async fn the_mailbox_features_show_the_assigned_or_default_policy_as_an_identity() {
    if !operator_present() {
        return;
    }
    let e = env().await;
    let get = |e: &Env| {
        let b = format!("{{\"identity\":{}}}", id_of("example.test/Users/Bob", "Bob"));
        let e2 = e.state.clone();
        let admin = e.admin.clone();
        async move {
            let e = Env { state: e2, _dir: tempfile::tempdir().unwrap(), admin: admin.clone(), user: String::new() };
            let r = ddi(&e, &admin, "GetObject", "schema=MailboxService&workflow=MailboxFeatures", &b).await;
            serde_json::from_slice::<serde_json::Value>(&r.bytes).unwrap_or_else(|x| panic!("{x}: {}", r.body()))["d"]["Output"][0].clone()
        }
    };
    if !std::path::Path::new(OPERATOR).join("DDI/MailboxService.xaml").is_file() {
        return;
    }
    // unassigned: the default policy, as in the lab capture (`ddi.rs` compares the whole answer)
    let d = get(&e).await["ActiveSyncMailboxPolicy"].clone();
    assert_eq!((d["__type"].as_str(), d["DisplayName"].as_str()), (Some("Identity:ECP"), Some("Default")), "{d}");
    cmdlet(&e, &["New-MobileDeviceMailboxPolicy", "-Name", "ZZ11bP"]).await;
    cmdlet(&e, &["Set-CASMailbox", "bob@example.test", "-ActiveSyncMailboxPolicy", "ZZ11bP"]).await;
    let o = get(&e).await;
    let p = &o["ActiveSyncMailboxPolicy"];
    assert_eq!((p["__type"].as_str(), p["DisplayName"].as_str()), (Some("Identity:ECP"), Some("ZZ11bP")), "{o}");
    assert_eq!(o["IsDefault"], serde_json::json!(false));
    if let Some(lab) = lab11("mbf-assigned") {
        let lp = &lab["d"]["Output"][0]["ActiveSyncMailboxPolicy"];
        assert_eq!(p["__type"], lp["__type"]);
    }
}

// ---- ActiveSyncSettings.svc, DeviceAccessRules.svc, QuarantinedDevices.svc (slice 11b): golden against the lab answers of 2026-12-23 ----

async fn svc(e: &Env, cookies: &str, service: &str, method: &str, body: &str) -> (u16, serde_json::Value) {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/PhoneVoice/{service}.svc/{method}?msExchEcpCanary={c}");
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await;
    (r.status.as_u16(), serde_json::from_slice(&r.bytes).unwrap_or_else(|x| panic!("{x}: {}", r.body())))
}

fn lab_of(name: &str) -> Option<serde_json::Value> {
    let mut v = lab11(name)?;
    normalise(&mut v);
    Some(v)
}

async fn svc_eq(e: &Env, service: &str, method: &str, body: &str, lab: &str) -> serde_json::Value {
    let Some(want) = lab_of(lab) else { return serde_json::Value::Null };
    let (status, mut got) = svc(e, &e.admin, service, method, body).await;
    normalise(&mut got);
    assert_eq!(got, want, "{lab}");
    assert_eq!(status, if want.get("ExceptionDetail").is_some() { 500 } else { 200 }, "{lab}");
    got
}

// Device access rules are enforced by `ex-eas` (`eas.rs`).
#[tokio::test]
async fn the_active_sync_access_services_answer_like_the_lab() {
    if !operator_present() || lab11("as-get").is_none() {
        return;
    }
    let e = env().await;
    // settings: the lab answer, `Identity` ignored, a change and the object again
    svc_eq(&e, "ActiveSyncSettings", "GetObject", r#"{"identity":null}"#, "as-get").await;
    svc_eq(&e, "ActiveSyncSettings", "GetObject", r#"{"identity":{"__type":"Identity:ECP","DisplayName":"x","RawIdentity":"x"}}"#, "as-get-id").await;
    svc_eq(&e, "ActiveSyncSettings", "SetObject", r#"{"identity":null,"properties":{"DefaultAccessLevel":"Allow","UserMailInsert":""}}"#, "as-set").await;
    svc_eq(&e, "ActiveSyncSettings", "SetObject", r#"{"identity":null,"properties":null}"#, "as-set-null").await;
    svc_eq(&e, "ActiveSyncSettings", "SetObject", r#"{"identity":null,"properties":{"DefaultAccessLevel":"Bogus"}}"#, "as-set-bad").await;
    // quarantined devices: none
    svc_eq(&e, "QuarantinedDevices", "GetList", r#"{"filter":{},"sort":null}"#, "qd-list").await;
    svc_eq(&e, "QuarantinedDevices", "AllowDevice", r#"{"identities":[],"parameters":null}"#, "qd-allow-empty").await;
    // rules: the lab's validation faults, then a rule of each kind
    svc_eq(&e, "DeviceAccessRules", "GetList", r#"{"filter":{},"sort":null}"#, "ar-list0").await;
    for (body, lab) in [
        (r#"{"properties":{"DeviceTypeQueryString":{"IsWildcard":false,"QueryString":"ZZType11b"},"AccessLevel":"Block"}}"#, "ar-new-nomodel"),
        (r#"{"properties":{"DeviceTypeQueryString":{"IsWildcard":false,"QueryString":"ZZType11b"},"DeviceModelQueryString":{"IsWildcard":false,"QueryString":"ZZModel"},"AccessLevel":"Block"}}"#, "ar-new-both"),
        (r#"{"properties":{"DeviceTypeQueryString":{"IsWildcard":true,"QueryString":"All"},"DeviceModelQueryString":{"IsWildcard":true,"QueryString":"All"},"AccessLevel":"Block"}}"#, "ar-new-bothwild"),
        (r#"{"properties":null}"#, "ar-new-bad"),
    ] {
        let (status, mut got) = svc(&e, &e.admin, "DeviceAccessRules", "NewObject", body).await;
        assert_eq!(status, 500, "{lab}");
        let mut want = lab_of(lab).unwrap();
        // the stack of the fault is the one difference: the lab's is .NET's, exmail sends none
        for v in [&mut got, &mut want] {
            v["ExceptionDetail"]["StackTrace"] = serde_json::Value::Null;
        }
        assert_eq!(got["Message"], want["Message"], "{lab}");
        assert_eq!(got["ExceptionType"], want["ExceptionType"], "{lab}");
    }
    svc_eq(&e, "DeviceAccessRules", "NewObject", r#"{"properties":{"DeviceTypeQueryString":{"IsWildcard":false,"QueryString":"ZZType11b"},"DeviceModelQueryString":{"IsWildcard":true,"QueryString":"All"},"AccessLevel":"Block"}}"#, "ar-new").await;
    svc_eq(&e, "DeviceAccessRules", "NewObject", r#"{"properties":{"DeviceTypeQueryString":{"IsWildcard":true,"QueryString":"All"},"DeviceModelQueryString":{"IsWildcard":false,"QueryString":"ZZModel11b"},"AccessLevel":"Quarantine"}}"#, "ar-new-model").await;
    svc_eq(&e, "DeviceAccessRules", "GetList", r#"{"filter":{},"sort":{"Direction":0,"PropertyName":"Name"}}"#, "ar-list").await;
    let list = svc(&e, &e.admin, "DeviceAccessRules", "GetList", r#"{"filter":{},"sort":{"Direction":0,"PropertyName":"Name"}}"#).await.1;
    let id = list["d"]["Output"].as_array().unwrap().iter().find(|o| o["QueryString"] == "ZZType11b").unwrap()["Identity"].to_string();
    svc_eq(&e, "DeviceAccessRules", "GetObject", &format!("{{\"identity\":{id}}}"), "ar-get").await;
    svc_eq(&e, "DeviceAccessRules", "GetObjectForList", &format!("{{\"identity\":{id}}}"), "ar-getforlist").await;
    svc_eq(&e, "DeviceAccessRules", "SetObject", &format!("{{\"identity\":{id},\"properties\":{{\"AccessLevel\":\"Quarantine\"}}}}"), "ar-set").await;
    svc_eq(&e, "DeviceAccessRules", "RemoveObjects", &format!("{{\"identities\":[{id}],\"parameters\":null}}"), "ar-remove").await;
    // a rule made on the page is enforced by ActiveSync (`Command.DetermineDeviceAccessState`), a removed one is not
    assert_eq!(eas(&e, "14.1", "RULE0").await.2.as_deref(), Some("1"));
    let (st, made) = svc(&e, &e.admin, "DeviceAccessRules", "NewObject", r#"{"properties":{"DeviceTypeQueryString":{"IsWildcard":false,"QueryString":"iPhone"},"DeviceModelQueryString":{"IsWildcard":true,"QueryString":"All"},"AccessLevel":"Block"}}"#).await;
    assert_eq!(st, 200, "{made}");
    // (a device counts for the rules once it has sent its device information, here with `Provision`)
    provision_doc(&e, "RULE1").await;
    assert_eq!(eas(&e, "14.1", "RULE1").await.2.as_deref(), Some("129"));
    let rid = made["d"]["Output"][0]["Identity"].to_string();
    svc(&e, &e.admin, "DeviceAccessRules", "RemoveObjects", &format!("{{\"identities\":[{rid}],\"parameters\":null}}")).await;
    provision_doc(&e, "RULE2").await;
    assert_eq!(eas(&e, "14.1", "RULE2").await.2.as_deref(), Some("1"));
    // a user without the roles is refused before anything runs
    let (status, _) = svc(&e, &e.user, "DeviceAccessRules", "GetList", r#"{"filter":{},"sort":null}"#).await;
    assert_eq!(status, 500);
}

// Two users with different regional settings see the same
// policy date in their own formats; the lab shows `12/5/2026 1:40 AM` for the lab user (M/d/yyyy h:mm tt, Pacific).
#[tokio::test]
async fn list_dates_follow_the_regional_formats_of_each_user() {
    if !operator_present() {
        return;
    }
    let e = env().await;
    let hash = ex_auth::hash_password("secret");
    e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    cmdlet(&e, &["Add-RoleGroupMember", "Organization Management", "-Member", "carol@example.test"]).await;
    let carol = login(&e.state, "carol@example.test").await;
    cmdlet(&e, &["Set-MailboxRegionalConfiguration", "-Identity", "alice@example.test", "-Language", "en-US", "-TimeZone", "Pacific Standard Time"]).await;
    cmdlet(&e, &["Set-MailboxRegionalConfiguration", "-Identity", "carol@example.test", "-Language", "de-DE", "-DateFormat", "dd.MM.yyyy", "-TimeFormat", "HH:mm", "-TimeZone", "W. Europe Standard Time"]).await;
    let list = |who: String| {
        let e = &e;
        async move {
            let r = ddi(e, &who, "GetList", "schema=MobileDeviceMailboxPolicyService", r#"{"filter":{"Parameters":{}},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#).await;
            let v: serde_json::Value = serde_json::from_slice(&r.bytes).unwrap_or_else(|x| panic!("{x}: {}", r.body()));
            v["d"]["Output"][0]["Modified"].as_str().unwrap_or_else(|| panic!("{}", r.body())).to_owned()
        }
    };
    let (a, c) = (list(e.admin.clone()).await, list(carol).await);
    // `M/d/yyyy h:mm tt` against `dd.MM.yyyy HH:mm`
    assert!(a.ends_with(" AM") || a.ends_with(" PM"), "{a}");
    assert_eq!(a.matches('/').count(), 2, "{a}");
    assert_eq!(c.matches('.').count(), 2, "{c}");
    assert!(!c.contains('/') && !c.contains("AM") && !c.contains("PM"), "{c}");
    assert_eq!(c.len(), "05.12.2026 01:40".len(), "{c}");
    assert_ne!(a, c);
}

// ---- Pickers/DeviceClassPicker.svc (`analysis/122-ecp-device-classes-trace.md`) ----

async fn classes(e: &Env, cookies: &str, body: &str) -> (u16, serde_json::Value) {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/Pickers/DeviceClassPicker.svc/GetList?msExchEcpCanary={c}");
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await;
    (r.status.as_u16(), serde_json::from_slice(&r.bytes).unwrap_or_else(|x| panic!("{x}: {}", r.body())))
}

fn lab_classes(name: &str) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(format!("/srv/exchange/analysis/raw/ecp-captures/dcp-svc-{name}.json")).ok()?).ok()
}

/// `(family, model, has an identity)` of every row.
fn class_rows(v: &serde_json::Value) -> Vec<(String, String, bool)> {
    let text = |r: &serde_json::Value, n: &str| r[n].as_str().unwrap_or_default().to_owned();
    v["d"]["Output"].as_array().unwrap_or_else(|| panic!("{v}")).iter().map(|r| (text(r, "DeviceTypeString"), text(r, "DeviceModelString"), r.get("Identity").is_some())).collect()
}

#[tokio::test]
async fn the_device_class_picker_lists_the_synchronized_families_and_models() {
    if !operator_present() {
        return;
    }
    let e = env().await;
    if let Some(want) = lab_classes("none") {
        let (status, got) = classes(&e, &e.admin, r#"{"filter":{"DeviceType":"ZZnothing"},"sort":null}"#).await;
        assert_eq!((status, got), (200, want));
    }
    provision_doc(&e, "PH1").await;
    provision_doc(&e, "PH2").await;
    let row = |t: &str, m: &str, i: bool| (t.to_owned(), m.to_owned(), i);
    let (status, all) = classes(&e, &e.admin, r#"{"filter":{},"sort":null}"#).await;
    assert_eq!(status, 200, "{all}");
    // two partnerships of one model are one class, named `<family>§<model>`
    assert_eq!(class_rows(&all), [row("iPhone", "iPhone 15", true)]);
    let first = &all["d"]["Output"][0];
    assert_eq!(first["Identity"]["DisplayName"], "iPhone\u{a7}iPhone 15");
    assert_eq!(first["Identity"]["RawIdentity"].as_str().map(str::len), Some(36));
    if let Some(lab) = lab_classes("empty") {
        let mut want: Vec<&String> = lab["d"]["Output"][0].as_object().unwrap().keys().collect();
        let mut got: Vec<&String> = first.as_object().unwrap().keys().collect();
        want.sort();
        got.sort();
        assert_eq!(got, want);
    }
    let (_, grouped) = classes(&e, &e.admin, r#"{"filter":{"GroupDeviceType":true},"sort":{"Direction":1,"PropertyName":"DeviceTypeString"}}"#).await;
    assert_eq!(class_rows(&grouped), [row("All families", "All models", false), row("iPhone", "iPhone 15", true)]);
    let (_, family) = classes(&e, &e.admin, r#"{"filter":{"DeviceType":"iphone"},"sort":null}"#).await;
    assert_eq!(class_rows(&family), [row("iphone", "All models", false), row("iPhone", "iPhone 15", true)]);
    for (lab, body) in [("quote", r#"{"filter":{"DeviceType":"a'b"},"sort":null}"#), ("quote2", r#"{"filter":{"DeviceType":"a''b"},"sort":null}"#)] {
        let Some(want) = lab_classes(lab) else { continue };
        let (status, got) = classes(&e, &e.admin, body).await;
        assert_eq!(status, 200, "{got}");
        assert_eq!(got["d"]["Output"], want["d"]["Output"], "{lab}");
        // the first line and the property: exmail's filter parser counts the position of a syntax error differently (shared by every cmdlet)
        let messages = |v: &serde_json::Value| v["d"]["ErrorRecords"].as_array().unwrap().iter().map(|r| (r["Message"].as_str().and_then(|m| m.lines().next()).map(str::to_owned), r["Property"].clone())).collect::<Vec<_>>();
        assert_eq!(messages(&got), messages(&want), "{lab}");
    }
    let (status, fault) = classes(&e, &e.admin, r#"{"filter":null,"sort":null}"#).await;
    assert_eq!((status, fault["Message"].as_str()), (500, Some("Object reference not set to an instance of an object.")));
    // a user without the organization role
    let (status, denied) = classes(&e, &e.user, r#"{"filter":{},"sort":null}"#).await;
    assert!(status != 200 && denied.get("d").is_none(), "{status} {denied}");
}

#[tokio::test]
async fn the_device_access_page_renders_for_an_administrator() {
    if !operator_present() {
        return;
    }
    let e = env_on(Some(std::path::Path::new(OPERATOR))).await;
    for query in ["", "?showhelp=false"] {
        let path = format!("/ecp/PhoneVoice/ActiveSyncAccess.aspx{query}");
        let r = run(ex_ecp::handle(e.state.clone(), request("GET", &path, &[("cookie", &e.admin)], Vec::new()))).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert!(r.body().contains("QuarantinedDevices") && r.body().contains("ActiveSyncSettings.svc"), "{path}");
    }
}
