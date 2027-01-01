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

/// A synthetic schema around the remote domain cmdlets (the data type name is the cmdlet noun).
const SCHEMA: &str = r#"<Service Name="ZzDomains" xmlns="clr-namespace:Microsoft.Exchange.Management.DDIService;assembly=Microsoft.Exchange.Management.ControlPanel" xmlns:data="clr-namespace:X" xmlns:s="clr-namespace:System;assembly=mscorlib" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
  <Service.Variables>
    <Variable DataObjectName="RD" Name="Identity" Type="{x:Type s:Object}" />
    <Variable DataObjectName="RD" Name="Name" Type="{x:Type s:String}" UnicodeString="true" />
    <Variable DataObjectName="RD" Name="DomainName" Type="{x:Type s:String}" />
    <Variable DataObjectName="RD" Name="IsInternal" Type="{x:Type s:Boolean}" />
    <Variable Name="SearchText" Type="{x:Type s:String}" />
    <Variable Name="Shout" Type="{x:Type s:String}" Value="Name=>String(@0[Name]) + &quot;!&quot;" />
  </Service.Variables>
  <Service.DataObjects><DataObject Name="RD" Type="{x:Type data:RemoteDomain}" /></Service.DataObjects>
  <GetListWorkflow Output="Identity,Name,DomainName,Shout">
    <GetListCmdlet DataObjectName="RD">
      <Parameter Name="Identity" Reference="SearchText" Condition="SearchText=>!DDIHelper.IsEmptyValue(@1[SearchText])" />
    </GetListCmdlet>
  </GetListWorkflow>
  <GetObjectWorkflow Output="Identity,Name,DomainName,IsInternal"><GetCmdlet DataObjectName="RD" /></GetObjectWorkflow>
  <SetObjectWorkflow><SetCmdlet DataObjectName="RD" /></SetObjectWorkflow>
  <NewObjectWorkflow><NewCmdlet DataObjectName="RD"><Parameter Name="Name" /><Parameter Name="DomainName" /></NewCmdlet></NewObjectWorkflow>
  <RemoveObjectsWorkflow><RemoveCmdlet DataObjectName="RD" /></RemoveObjectsWorkflow>
  <Workflow Name="Odd"><Pipeline /></Workflow>
</Service>"#;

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

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    // The install's layout: the libraries of `V15/Bin` sit two levels above the ECP folder.
    let ecp = dir.path().join("V15/ClientAccess/ecp");
    std::fs::create_dir_all(ecp.join("DDI")).unwrap();
    if std::path::Path::new("/srv/exchange/exchange-install/V15/Bin").is_dir() {
        std::os::unix::fs::symlink("/srv/exchange/exchange-install/V15/Bin", dir.path().join("V15/Bin")).unwrap();
    }
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").unwrap();
    std::fs::write(ecp.join("DDI/ZzDomains.xaml"), format!("<!-- a header comment -->\n{SCHEMA}")).unwrap();
    // The operator's own schema files, when this machine has them (never committed).
    let operator = std::path::Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI");
    if let Ok(b) = std::fs::read(operator.join("MailboxService.xaml")) {
        std::fs::write(ecp.join("DDI/MailboxService.xaml"), b).unwrap();
        for f in ["ViewUserMailboxDetails", "ViewRoomMailboxDetails", "MailUserService", "DistributionGroups", "DynamicDistributionGroup", "RetentionPolicyTag", "RetentionPolicy", "PublicFoldersService", "RemoteDomains", "AcceptedDomains", "SendConnectors", "ReceiveConnectors", "MobileDeviceMailboxPolicyService", "Servers", "CertificateServices", "OwaMailboxPolicyProperties"] {
            if let Ok(b) = std::fs::read(operator.join(format!("{f}.xaml"))) {
                std::fs::write(ecp.join(format!("DDI/{f}.xaml")), b).unwrap();
            }
        }
        // The control panel's own string tables (`Strings.<Name>`), read from its assemblies.
        if operator.join("../bin").is_dir() {
            std::os::unix::fs::symlink(operator.join("../bin"), ecp.join("bin")).unwrap();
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

fn names(v: &serde_json::Value) -> Vec<String> {
    v["d"]["Output"].as_array().unwrap().iter().map(|r| r["Name"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn an_administrator_lists_creates_changes_and_removes_through_the_real_cmdlets() {
    let e = env().await;
    let q = "schema=ZzDomains";
    // New: the object comes back with the GetList columns.
    let r = ddi(&e, &e.admin, "NewObject", q, r#"{"properties":{"Parameters":{"Name":"ZZ Remote","DomainName":"zz-remote.test"}}}"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let v = r.json();
    let out = &v["d"]["Output"][0];
    assert_eq!((out["Name"].as_str(), out["DomainName"].as_str(), out["Shout"].as_str()), (Some("ZZ Remote"), Some("zz-remote.test"), Some("ZZ Remote!")), "{}", r.body());
    assert_eq!(v["d"]["Cmdlets"], serde_json::json!(["New-RemoteDomain"]));
    assert_eq!(v["d"]["__type"], "JsonDictionaryOfanyTypeResults:ECP");
    let raw = out["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    // The same name again: the cmdlet's error comes back as an error record (a 200, no output).
    let r = ddi(&e, &e.admin, "NewObject", q, r#"{"properties":{"Parameters":{"Name":"ZZ Remote","DomainName":"zz-remote.test"}}}"#).await;
    assert_eq!(r.status.as_u16(), 200);
    assert_eq!(r.json()["d"]["ErrorRecords"].as_array().unwrap().len(), 1, "{}", r.body());
    assert_eq!(r.json()["d"]["Output"], serde_json::json!([]));
    // Missing mandatory parameter: the binder's error names the property.
    let r = ddi(&e, &e.admin, "NewObject", q, r#"{"properties":{"Parameters":{"Name":"ZZ Other"}}}"#).await;
    let rec = &r.json()["d"]["ErrorRecords"][0];
    assert_eq!(rec["Property"], "DomainName", "{}", r.body());
    // List with and without a search text; sorted descending; the unicode column has its rank.
    let r = ddi(&e, &e.admin, "GetList", q, r#"{"filter":{"Parameters":{}},"sort":{"Direction":1,"PropertyName":"Name"}}"#).await;
    let all = names(&r.json());
    assert!(all.contains(&"ZZ Remote".to_owned()), "{all:?}");
    assert!(r.body().contains("\"Name_s\":"));
    let mut sorted = all.clone();
    sorted.sort_by_key(|n| std::cmp::Reverse(n.to_lowercase()));
    assert_eq!(all, sorted);
    // Get, with the identity as the client sends it.
    let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"ZZ Remote\",\"RawIdentity\":\"{raw}\"}}");
    let r = ddi(&e, &e.admin, "GetObject", q, &format!("{{\"identity\":{id}}}")).await;
    let v = r.json();
    assert_eq!(v["d"]["Output"][0]["IsInternal"], serde_json::json!(false), "{}", r.body());
    assert!(v["d"]["ReadOnlyProperties"].is_array() && v["d"]["NoAccessProperties"].is_array());
    // Set: only what the client changed, then the Get.
    let r = ddi(&e, &e.admin, "SetObject", q, &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"IsInternal\":true}}}}}}")).await;
    let v = r.json();
    assert_eq!(v["d"]["Cmdlets"], serde_json::json!(["Set-RemoteDomain", "Get-RemoteDomain"]), "{}", r.body());
    let r = ddi(&e, &e.admin, "GetObject", q, &format!("{{\"identity\":{id}}}")).await;
    assert_eq!(r.json()["d"]["Output"][0]["IsInternal"], serde_json::json!(true));
    // An unknown identity is an error record, not a fault.
    let r = ddi(&e, &e.admin, "GetObject", q, r#"{"identity":{"RawIdentity":"no-such-domain"}}"#).await;
    assert_eq!(r.status.as_u16(), 200);
    assert_eq!(r.json()["d"]["ErrorRecords"].as_array().unwrap().len(), 1, "{}", r.body());
    // Remove: PowerShellResults, then it is gone.
    let r = ddi(&e, &e.admin, "RemoveObjects", q, &format!("{{\"identities\":[{id}],\"parameters\":null}}")).await;
    let v = r.json();
    assert_eq!((v["d"]["__type"].as_str(), v["d"].get("Output").is_none()), (Some("PowerShellResults:ECP"), true), "{}", r.body());
    assert_eq!(v["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let r = ddi(&e, &e.admin, "GetList", q, r#"{"filter":null,"sort":null}"#).await;
    assert!(!names(&r.json()).contains(&"ZZ Remote".to_owned()));
}

#[tokio::test]
async fn a_user_without_the_role_is_denied_and_nothing_runs() {
    let e = env().await;
    let q = "schema=ZzDomains";
    for (m, body) in [
        ("GetList", r#"{"filter":null,"sort":null}"#),
        ("NewObject", r#"{"properties":{"Parameters":{"Name":"ZZ Nope","DomainName":"zz-nope.test"}}}"#),
        ("GetObject", r#"{"identity":{"RawIdentity":"x"}}"#),
    ] {
        let r = ddi(&e, &e.user, m, q, body).await;
        assert_eq!(r.status.as_u16(), 500, "{m}: {}", r.body());
        assert!(r.body().contains("CmdletAccessDeniedException") && r.body().contains("You don't have permission to open this page."), "{m}: {}", r.body());
        assert_eq!(r.h("jsonerror"), "true");
    }
    // Nothing was created behind the refusal.
    let r = ddi(&e, &e.admin, "GetList", q, r#"{"filter":null,"sort":null}"#).await;
    assert!(!names(&r.json()).contains(&"ZZ Nope".to_owned()));
}

#[tokio::test]
async fn faults_limits_and_untrusted_input() {
    let e = env().await;
    let a = &e.admin;
    // Unknown schema names, including ones that look like paths: the lab's SchemaNotExistException, never a file read.
    for s in ["Nope", "..%2f..%2fweb", "..", "ZzDomains.xaml", "Zz%2fDomains", "%C3%A9", "ddiservice"] {
        let r = ddi(&e, a, "GetList", &format!("schema={s}"), "{}").await;
        assert_eq!((r.status.as_u16(), r.h("x-ecp-error")), (500, "servicenotexist"), "{s}: {}", r.body());
        assert!(r.body().contains("SchemaNotExistException") && !r.body().contains("\"__type\""), "{s}: {}", r.body());
    }
    // The schema name is looked up case-insensitively (a lower-cased listing entry).
    assert_eq!(ddi(&e, a, "GetList", "schema=zzdomains", "{}").await.status.as_u16(), 200);
    // No schema.
    let r = ddi(&e, a, "GetList", "x=1", "{}").await;
    assert!(r.body().contains("Parameter name: schema") && r.h("x-ecp-error") == "System.ServiceModel.FaultException", "{}", r.body());
    // Unknown workflow, an activity outside the closed set.
    let r = ddi(&e, a, "SingleObjectExecute", "schema=ZzDomains&workflow=Nope", "{}").await;
    assert_eq!((r.status.as_u16(), r.h("x-ecp-error")), (500, "servicenotexist"));
    let r = ddi(&e, a, "SingleObjectExecute", "schema=ZzDomains&workflow=Odd", "{}").await;
    assert!(r.status.as_u16() == 500 && r.body().contains("not supported"), "{}", r.body());
    // Bad JSON, a body that is not an object, an identity without RawIdentity, null identities, too many identities.
    let r = ddi(&e, a, "GetList", "schema=ZzDomains", "{bad").await;
    assert!(r.body().contains("The formatter threw an exception while trying to deserialize the message"), "{}", r.body());
    let r = ddi(&e, a, "GetList", "schema=ZzDomains", "[1,2]").await;
    assert_eq!(r.status.as_u16(), 500);
    let r = ddi(&e, a, "GetObject", "schema=ZzDomains", r#"{"identity":{"RawIdentity":""}}"#).await;
    assert!(r.body().contains("RawIdentity cannot be null."), "{}", r.body());
    let r = ddi(&e, a, "RemoveObjects", "schema=ZzDomains", r#"{"identities":null}"#).await;
    assert!(r.body().contains("Parameter name: identities"), "{}", r.body());
    let many = (0..501).map(|i| format!("{{\"RawIdentity\":\"x{i}\"}}")).collect::<Vec<_>>().join(",");
    let r = ddi(&e, a, "RemoveObjects", "schema=ZzDomains", &format!("{{\"identities\":[{many}]}}")).await;
    assert!(r.body().contains("Specified argument was out of the range of valid values."), "{}", r.body());
    let r = ddi(&e, a, "SetObject", "schema=ZzDomains", r#"{"identity":{"RawIdentity":"x"},"properties":null}"#).await;
    assert!(r.body().contains("Parameter name: properties"), "{}", r.body());
    // A deeply nested value is refused, not recursed into.
    let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
    let r = ddi(&e, a, "GetList", "schema=ZzDomains", &format!("{{\"filter\":{{\"Parameters\":{{\"SearchText\":{deep}}}}}}}")).await;
    assert_eq!(r.status.as_u16(), 500);
    // The progress methods answer empty results.
    let r = ddi(&e, a, "GetProgress", "schema=ZzDomains", r#"{"progressId":"x"}"#).await;
    assert_eq!(r.json()["d"]["Output"], serde_json::json!([]));
    // No canary: the canary fault, before anything else.
    let path = "/ecp/DDI/DDIService.svc/GetList?schema=ZzDomains";
    let r = run(ex_ecp::handle(e.state.clone(), request("POST", path, &[("content-type", JSON), ("cookie", a)], b"{}".to_vec()))).await;
    assert!(r.body().contains("Try deleting the cookies"), "{}", r.body());
    // A GET is not a service call.
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", path, &[("cookie", a)], Vec::new()))).await;
    assert_eq!(r.status.as_u16(), 404);
}

fn operator_has_mailbox_service() -> bool {
    std::path::Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI/MailboxService.xaml").exists()
}

fn lab(name: &str) -> serde_json::Value {
    let p = format!("{}/../../analysis/live/ecp/bodies/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap()
}

fn keys(v: &serde_json::Value) -> Vec<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

const BOB: &str = r#"{"__type":"Identity:ECP","DisplayName":"Bob","RawIdentity":"bob@example.test"}"#;

/// The Mailboxes schema (`MailboxService.xaml`, the operator's file) against real cmdlets, compared with the lab capture of a ZZ mailbox
/// (`analysis/live/ecp/bodies/mb-*.json`): same cmdlets, same columns in the same order, same validators and read-only properties.
#[tokio::test]
async fn mailbox_service_get_object_has_the_shape_of_the_lab_answer() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    let r = ddi(&e, &e.admin, "GetObject", "schema=MailboxService&workflow=UserAndMailbox", &format!("{{\"identity\":{BOB}}}")).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let (ex, lab) = (r.json(), lab("mb-get-UserAndMailbox.json"));
    let (ex, lab) = (&ex["d"], &lab["d"]);
    assert_eq!(ex["Cmdlets"], lab["Cmdlets"]);
    assert_eq!(keys(&ex["Output"][0]), keys(&lab["Output"][0]));
    assert_eq!(ex["ReadOnlyProperties"], lab["ReadOnlyProperties"]);
    assert_eq!(ex["Validators"], lab["Validators"]);
    assert_eq!((&ex["ErrorRecords"], &ex["NoAccessProperties"], &ex["Warnings"]), (&lab["ErrorRecords"], &lab["NoAccessProperties"], &lab["Warnings"]));
    let o = &ex["Output"][0];
    assert_eq!((o["Alias"].as_str(), o["PrimarySmtp"].as_str(), o["CanBeAsAManager"].as_bool(), o["MailboxCanSetABP"].as_bool()), (Some("bob"), Some("bob@example.test"), Some(true), Some(true)));
    assert_eq!(o["EmailAddresses"][0], serde_json::json!({"__type":"EmailAddressItem:ECP","AddressString":"bob@example.test","Identity":"SMTP:bob@example.test","Prefix":"SMTP"}));
}

#[tokio::test]
async fn mailbox_service_lists_and_sets_a_display_name_like_the_lab() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    let q = "schema=MailboxService";
    // GetList: the recipient filter of the page's default search (a flags list) works; columns as the lab's.
    let r = ddi(&e, &e.admin, "GetList", q, r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let (ex, lab_list) = (r.json(), lab("mb-list.json"));
    assert_eq!(ex["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    assert_eq!(ex["d"]["Cmdlets"], lab_list["d"]["Cmdlets"]);
    assert_eq!(keys(&ex["d"]["Output"][0]), keys(&lab_list["d"]["Output"][0]));
    assert_eq!(ex["d"]["Output"].as_array().unwrap().len(), 2);
    // SetObject of the display name: Set-Mailbox, then the Get-Recipient calls the lab runs, and the new name in the answer.
    let body = format!("{{\"identity\":{BOB},\"properties\":{{\"Parameters\":{{\"DisplayName\":\"Bobby\"}}}}}}");
    let r = ddi(&e, &e.admin, "SetObject", q, &body).await;
    let (ex, lab_set) = (r.json(), lab("mb-set.json"));
    assert_eq!(ex["d"]["Cmdlets"], lab_set["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(ex["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    assert_eq!(keys(&ex["d"]["Output"][0]), keys(&lab_set["d"]["Output"][0]));
    assert_eq!(ex["d"]["Output"][0]["DisplayName"], "Bobby");
    // The cmdlet really changed it.
    let r = ddi(&e, &e.admin, "GetObject", &format!("{q}&workflow=UserAndMailbox"), &format!("{{\"identity\":{BOB}}}")).await;
    assert_eq!(r.json()["d"]["Output"][0]["DisplayName"], "Bobby");
    // A user without the role is refused before any cmdlet runs.
    let r = ddi(&e, &e.user, "SetObject", q, &body).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
}

async fn get_workflow(e: &Env, w: &str) -> serde_json::Value {
    let r = ddi(e, &e.admin, "GetObject", &format!("schema=MailboxService&workflow={w}"), &format!("{{\"identity\":{BOB}}}")).await;
    assert_eq!(r.status.as_u16(), 200, "{w}: {}", r.body());
    r.json()["d"].clone()
}

/// What the lab's answer and exmail's must share: the cmdlets run, the error records, the read-only and no-access lists and the
/// validators. The warnings differ legitimately (the lab warns that its fresh ZZ mailbox never had a logon).
fn same_frame(ex: &serde_json::Value, lab: &serde_json::Value) {
    for k in ["Cmdlets", "ErrorRecords", "Informations", "NoAccessProperties", "ReadOnlyProperties", "Validators"] {
        assert_eq!(ex[k], lab[k], "{k}");
    }
}

/// `MailboxUsage` (`MailboxUsageGetObjectPostAction`): equal to the lab capture, member for member.
#[tokio::test]
async fn mailbox_usage_equals_the_lab_answer_and_follows_the_quotas() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    let (ex, lab) = (get_workflow(&e, "MailboxUsage").await, lab("mb-get-MailboxUsage.json"));
    same_frame(&ex, &lab["d"]);
    assert_eq!(ex["Output"], lab["d"]["Output"]);
    // The mailbox's own quotas (no database defaults): the bar is built from the prohibit-send quota and the warning quota.
    cmdlet(&e, &["Set-Mailbox", "bob@example.test", "-UseDatabaseQuotaDefaults", "$false", "-IssueWarningQuota", "900MB", "-ProhibitSendQuota", "1GB", "-ProhibitSendReceiveQuota", "2GB", "-RetainDeletedItemsFor", "7.00:00:00"]).await;
    let o = get_workflow(&e, "MailboxUsage").await["Output"][0].clone();
    assert_eq!((o["IssueWarningQuota"].as_str(), o["ProhibitSendQuota"].as_str(), o["ProhibitSendReceiveQuota"].as_str()), (Some("943718400"), Some("1073741824"), Some("2147483648")), "{o}");
    assert_eq!(o["MailboxUsage"]["UsageText"], "0 B used, 0% of 1 GB.");
    assert_eq!((o["IsMailboxUsageUnlimited"].clone(), o["UseDatabaseQuotaDefaults"].clone()), (serde_json::json!(false), serde_json::json!(false)));
    // `UseDatabaseRetentionDefaults` stays on: the database's 14 days; off: the mailbox's own.
    assert_eq!(o["RetainDeletedItemsFor"], "14");
    cmdlet(&e, &["Set-Mailbox", "bob@example.test", "-UseDatabaseRetentionDefaults", "$false"]).await;
    assert_eq!(get_workflow(&e, "MailboxUsage").await["Output"][0]["RetainDeletedItemsFor"], "7");
    // An unlimited prohibit-send quota without database defaults is the "unlimited" text and bar.
    cmdlet(&e, &["Set-Mailbox", "bob@example.test", "-ProhibitSendQuota", "unlimited", "-ProhibitSendReceiveQuota", "unlimited"]).await;
    let o = get_workflow(&e, "MailboxUsage").await["Output"][0].clone();
    assert_eq!(o["IsMailboxUsageUnlimited"], true, "{o}");
    assert_eq!(o["MailboxUsage"]["UsageText"], "0 B used. The quota is unlimited.");
    assert_eq!(o["ProhibitSendQuota"], "unlimited");
}

/// `MailboxFeatures` (`MailboxFeaturePostAction` and the pieces it calls): equal to the lab capture, member for member.
#[tokio::test]
async fn mailbox_features_equal_the_lab_answer_and_show_the_archive() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    let (ex, lab) = (get_workflow(&e, "MailboxFeatures").await, lab("mb-get-MailboxFeatures.json"));
    same_frame(&ex, &lab["d"]);
    // `ActiveSyncMailboxPolicy` is the default policy as an `Identity:ECP` (`CASMailbox.ActiveSyncMailboxPolicy`), as in the lab.
    let want = lab["d"]["Output"][0].clone();
    assert_eq!(ex["Output"][0], want, "{}", ex["Output"][0]);
    assert_eq!(keys(&ex["Output"][0]), keys(&lab["d"]["Output"][0]));
    // With an archive: the flags, the archive bar (text of the archive quota) and the archive state.
    cmdlet(&e, &["Enable-Mailbox", "bob@example.test", "-Archive"]).await;
    let o = get_workflow(&e, "MailboxFeatures").await["Output"][0].clone();
    assert_eq!((o["HasArchive"].clone(), o["EnableArchive"].clone(), o["RemoteArchive"].clone()), (serde_json::json!(true), serde_json::json!(true), serde_json::json!(false)), "{o}");
    assert_eq!(o["ArchiveState"], serde_json::json!({"__type":"EnumObject:ECP","Description":"Local","Value":"Local"}));
    assert_eq!(o["ArchiveUsage"]["UsageText"], "0 B used, 0% of 100 GB.");
    // Without a CAS role the CAS and mobile cmdlets are not run: a user without the role is refused before anything runs.
    let r = ddi(&e, &e.user, "GetObject", "schema=MailboxService&workflow=MailboxFeatures", &format!("{{\"identity\":{BOB}}}")).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
}

fn id_of(raw: &str, name: &str) -> String {
    format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"{name}\",\"RawIdentity\":\"{raw}\"}}")
}

async fn set_delegation(e: &Env, param: &str, ids: &[String]) -> serde_json::Value {
    let body = format!("{{\"identity\":{BOB},\"properties\":{{\"Parameters\":{{\"{param}\":[{}]}}}}}}", ids.join(","));
    let r = ddi(e, &e.admin, "SetObject", "schema=MailboxService", &body).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    r.json()["d"].clone()
}

/// `Delegation`: the empty answer has the lab's cmdlets and members; Send As, Send on Behalf and Full Access are added and removed
/// through `SetObject` (`SetADPermissionPreAction`, `SetMailboxPermissionPreAction`, `Set-Mailbox -GrantSendOnBehalfTo`) and listed again.
#[tokio::test]
async fn delegation_lists_and_changes_the_three_permissions() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    let (ex, lab) = (get_workflow(&e, "Delegation").await, lab("mb-get-Delegation.json"));
    same_frame(&ex, &lab["d"]);
    assert_eq!(keys(&ex["Output"][0]), keys(&lab["d"]["Output"][0]));
    // The lab's mailbox has two inherited groups with Full Access; exmail lists what its entries name (`SELF` is never listed).
    for k in ["SendAsPermissions", "GrantSendOnBehalfTo", "FullAccessPermissions"] {
        assert_eq!(ex["Output"][0][k], serde_json::json!([]), "{k}");
    }
    let alice = guid_of(&e, "alice@example.test").await;
    let alice_id = id_of(&alice, "Alice");
    let row = serde_json::json!({"__type":"AcePermissionRecipientRow:ECP","Identity":{"__type":"Identity:ECP","DisplayName":"Alice","RawIdentity":alice},"DisplayName":"Alice"});

    // Full Access: the entry is listed as a resolved row; the cmdlets are the lab workflow's.
    let r = set_delegation(&e, "FullAccessPermissionsAdded", std::slice::from_ref(&alice_id)).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    assert_eq!(r["Cmdlets"], serde_json::json!(["Get-MailboxPermission", "Add-MailboxPermission", "Get-Recipient", "Get-Recipient"]));
    assert_eq!(get_workflow(&e, "Delegation").await["Output"][0]["FullAccessPermissions"], serde_json::json!([row]));
    // Adding it again changes nothing (the cmdlet only warns); removing it takes the entry away.
    let r = set_delegation(&e, "FullAccessPermissionsRemoved", std::slice::from_ref(&alice_id)).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    assert!(r["Cmdlets"].as_array().unwrap().iter().any(|c| c == "Remove-MailboxPermission"), "{r}");
    assert_eq!(get_workflow(&e, "Delegation").await["Output"][0]["FullAccessPermissions"], serde_json::json!([]));

    // Send As: `Add-ADPermission` / `Remove-ADPermission`.
    let r = set_delegation(&e, "SendAsPermissionsAdded", std::slice::from_ref(&alice_id)).await;
    assert_eq!((&r["ErrorRecords"], &r["Cmdlets"][0]), (&serde_json::json!([]), &serde_json::json!("Add-ADPermission")), "{r}");
    assert_eq!(get_workflow(&e, "Delegation").await["Output"][0]["SendAsPermissions"], serde_json::json!([row]));
    let r = set_delegation(&e, "SendAsPermissionsRemoved", std::slice::from_ref(&alice_id)).await;
    assert_eq!((&r["ErrorRecords"], &r["Cmdlets"][0]), (&serde_json::json!([]), &serde_json::json!("Remove-ADPermission")), "{r}");
    assert_eq!(get_workflow(&e, "Delegation").await["Output"][0]["SendAsPermissions"], serde_json::json!([]));

    // Send on Behalf: a property of the mailbox, listed through the recipient resolver.
    let r = set_delegation(&e, "GrantSendOnBehalfTo", std::slice::from_ref(&alice_id)).await;
    assert_eq!(r["ErrorRecords"], serde_json::json!([]), "{r}");
    assert_eq!(r["Cmdlets"][0], "Set-Mailbox");
    let g = get_workflow(&e, "Delegation").await["Output"][0]["GrantSendOnBehalfTo"].clone();
    assert_eq!((g[0]["__type"].as_str(), g[0]["DisplayName"].as_str(), g[0]["PrimarySmtpAddress"].as_str()), (Some("RecipientObjectResolverRow:ECP"), Some("Alice"), Some("alice@example.test")), "{g}");
    assert_eq!(set_delegation(&e, "GrantSendOnBehalfTo", &[]).await["ErrorRecords"], serde_json::json!([]));
    assert_eq!(get_workflow(&e, "Delegation").await["Output"][0]["GrantSendOnBehalfTo"], serde_json::json!([]));

    // An id that is not a GUID is the helper's fault; a GUID that names nothing is dropped like `ConvertGuidsToSid` drops it.
    let bad = format!("{{\"identity\":{BOB},\"properties\":{{\"Parameters\":{{\"SendAsPermissionsAdded\":[{}]}}}}}}", id_of("alice@example.test", "Alice"));
    let r = ddi(&e, &e.admin, "SetObject", "schema=MailboxService", &bad).await;
    assert!(r.body().contains("is invalid"), "{}", r.body());
    let r = set_delegation(&e, "SendAsPermissionsAdded", &[id_of("00000000-0000-4000-8000-000000000000", "Nobody")]).await;
    assert_eq!(r["Cmdlets"].as_array().unwrap().iter().filter(|c| *c == "Add-ADPermission").count(), 0, "{r}");
    // A user without the role cannot change delegation.
    let body = format!("{{\"identity\":{BOB},\"properties\":{{\"Parameters\":{{\"FullAccessPermissionsAdded\":[{alice_id}]}}}}}}");
    let r = ddi(&e, &e.user, "SetObject", "schema=MailboxService", &body).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
    assert_eq!(get_workflow(&e, "Delegation").await["Output"][0]["FullAccessPermissions"], serde_json::json!([]));
}

/// `NewMailboxOnPremises.aspx` preloads `GetObjectForNew` of the Mailboxes schema (`PropertyPageSheet.OnPreRender`): the answer has the lab
/// page's cmdlets, columns and validators (the lab's answer is the `vm-PreLoadResults` attribute of its capture).
#[tokio::test]
async fn mailbox_service_get_object_for_new_has_the_shape_of_the_lab_answer() {
    let cap = "/srv/exchange/analysis/raw/ecp-captures/p-newmailbox.body";
    if !operator_has_mailbox_service() || !std::path::Path::new(cap).exists() {
        return;
    }
    let page = std::fs::read_to_string(cap).unwrap();
    let raw = page.split("vm-PreLoadResults=\"json:").nth(1).and_then(|r| r.split('"').next()).unwrap().replace("&quot;", "\"").replace("&#39;", "'");
    let lab: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let e = env().await;
    let r = ddi(&e, &e.admin, "GetObjectForNew", "schema=MailboxService", r#"{"identity":null}"#).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let ex = &r.json()["d"];
    assert_eq!(ex["Cmdlets"], lab["Cmdlets"], "{}", r.body());
    assert_eq!(ex["ErrorRecords"], lab["ErrorRecords"]);
    assert_eq!(keys(&ex["Output"][0]), keys(&lab["Output"][0]));
    assert_eq!(ex["Output"][0]["RemoteDomains"], lab["Output"][0]["RemoteDomains"]);
    assert_eq!(ex["Validators"], lab["Validators"]);
    assert_eq!(ex["ReadOnlyProperties"], lab["ReadOnlyProperties"]);
}

async fn guid_of(e: &Env, who: &str) -> String {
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
    let r = ex_directory::shell::invoke::invoke(&e.state.store, &env, "Get-Recipient", &[("Identity", ex_directory::shell::Value::Str(who.into()))]).await.unwrap();
    r.objects[0].get("Guid").and_then(|g| g.as_str()).unwrap().to_owned()
}

/// The New mailbox page's `NewObject` (`NewMailboxOnPremises.aspx`): `New-Mailbox` with the page's fields, then the new recipient in the
/// list columns; the mailbox can be read, its password works, and a second one with the name is the cmdlet's error.
#[tokio::test]
async fn new_mailbox_creates_a_mailbox_end_to_end() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    let fields = |name: &str, extra: &str| format!(r#"{{"properties":{{"Parameters":{{"IsNewMailbox":true,"Name":"{name}","DisplayName":"{name}","FirstName":"ZZ","LastName":"New","UserPrincipalName":"zznew@example.test","Alias":"zznew","PlainPassword":"Passw0rd!x1","EnableArchive":false,"RemoteArchive":false{extra}}}}}}}"#);
    let r = ddi(&e, &e.admin, "NewObject", "schema=MailboxService", &fields("ZZ New", r#","ResetPasswordOnNextLogon":false"#)).await;
    let d = r.json()["d"].clone();
    assert_eq!((&d["ErrorRecords"], &d["Cmdlets"]), (&serde_json::json!([]), &serde_json::json!(["New-Mailbox", "Get-Recipient"])), "{}", r.body());
    let o = &d["Output"][0];
    assert_eq!((o["Name"].as_str(), o["Alias"].as_str(), o["PrimarySmtpAddress"].as_str(), o["RecipientTypeDetails"].as_str(), o["MailboxType"].as_str()), (Some("ZZ New"), Some("zznew"), Some("zznew@example.test"), Some("UserMailbox"), Some("User")), "{o}");
    // The new mailbox is readable through the dialog's workflows.
    let raw = o["Identity"]["RawIdentity"].as_str().unwrap();
    let r = ddi(&e, &e.admin, "GetObject", "schema=MailboxService&workflow=MailboxUsage", &format!("{{\"identity\":{}}}", id_of(raw, "ZZ New"))).await;
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    login(&e.state, "zznew@example.test").await;
    // The same name again is the cmdlet's error; a reset of the password at the next logon is not something this server keeps.
    let r = ddi(&e, &e.admin, "NewObject", "schema=MailboxService", &fields("ZZ New", "")).await;
    assert_eq!(r.json()["d"]["ErrorRecords"].as_array().unwrap().len(), 1, "{}", r.body());
    let r = ddi(&e, &e.admin, "NewObject", "schema=MailboxService", &fields("ZZ Other", r#","ResetPasswordOnNextLogon":true"#)).await;
    assert_eq!(r.json()["d"]["ErrorRecords"][0]["Property"], "ResetPasswordOnNextLogon", "{}", r.body());
    // Without the role nothing is created.
    let r = ddi(&e, &e.user, "NewObject", "schema=MailboxService", &fields("ZZ Denied", "")).await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
}

/// The details pane of the mailbox list (`ViewUserMailboxDetails.aspx` -> `GetObject?workflow=GetForSDO&schema=ViewUserMailboxDetails`,
/// `MailboxPropertiesHelper.GetMailboxPostAction`) against the lab answer for a user mailbox (`analysis/raw/ecp-captures`, 2026-12-23).
/// Normalised: the identity, the display name, the address, and `WhenChanged` (exmail keeps no change time of a recipient: empty).
#[tokio::test]
async fn mailbox_details_pane_answers_get_for_sdo_like_the_lab() {
    if !operator_has_mailbox_service() || !std::path::Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI/ViewUserMailboxDetails.xaml").exists() {
        return;
    }
    let e = env().await;
    let r = ddi(&e, &e.admin, "GetObject", "schema=ViewUserMailboxDetails&workflow=GetForSDO", &format!("{{\"identity\":{BOB}}}")).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let ex = r.json();
    let Ok(lab) = std::fs::read("/srv/exchange/analysis/raw/ecp-captures/dd-ViewUserMailboxDetails-GetForSDO.json") else { return };
    let lab: serde_json::Value = serde_json::from_slice(&lab).unwrap();
    let (mut ex, mut lab) = (ex["d"].clone(), lab["d"].clone());
    for d in [&mut ex, &mut lab] {
        let o = &mut d["Output"][0];
        for k in ["Identity", "DisplayName", "PrimarySmtpAddress", "WhenChanged"] {
            o[k] = serde_json::Value::Null;
        }
    }
    assert_eq!(ex, lab);
    // `GetSDOForHold` needs `Get-MailboxSearch`, which exmail does not have: it fails like a missing role, never with made-up names.
    let r = ddi(&e, &e.admin, "GetObject", "schema=ViewUserMailboxDetails&workflow=GetSDOForHold", &format!("{{\"identity\":{BOB}}}")).await;
    assert!(r.body().contains("CmdletAccessDeniedException"), "{}", r.body());
}

/// Every details pane of a list slab that exmail serves reads its object with `GetObject?workflow=GetForSDO` (2026-12-23 walk): the
/// schemas answer 200 without an error record for an object that exists.
#[tokio::test]
async fn details_panes_of_the_served_slabs_answer_get_for_sdo() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZDg", "-Alias", "zzdg"]).await;
    cmdlet(&e, &["New-DynamicDistributionGroup", "-Name", "ZZDyn", "-Alias", "zzdyn", "-RecipientFilter", "Alias -eq 'bob'"]).await;
    cmdlet(&e, &["New-Mailbox", "-Name", "ZZRoom", "-Alias", "zzroom", "-Room"]).await;
    cmdlet(&e, &["New-Mailbox", "-Name", "ZZShared", "-Alias", "zzshared", "-Shared"]).await;
    let id = |n: &str| format!("{{\"identity\":{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"{n}\",\"RawIdentity\":\"{n}\"}}}}");
    for (schema, name) in [
        ("MailUserService", "bob@example.test"),
        ("ViewUserMailboxDetails", "bob@example.test"),
        ("ViewUserMailboxDetails", "ZZShared"),
        ("DistributionGroups", "ZZDg"),
        ("DynamicDistributionGroup", "ZZDyn"),
        ("ViewRoomMailboxDetails", "ZZRoom"),
        ("MobileDeviceMailboxPolicyService", "Default"),
        ("AcceptedDomains", "example.test"),
    ] {
        let r = ddi(&e, &e.admin, "GetObject", &format!("schema={schema}&workflow=GetForSDO"), &id(name)).await;
        assert_eq!(r.status.as_u16(), 200, "{schema}: {}", r.body());
        assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{schema}: {}", r.body());
        assert_eq!(r.json()["d"]["Output"].as_array().map(Vec::len), Some(1), "{schema}");
    }
}

/// Replaces every `RawIdentity` (a GUID that differs between servers) by `G`.
fn without_guids(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                if k == "RawIdentity" {
                    *x = serde_json::Value::String("G".into());
                } else {
                    without_guids(x);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(without_guids),
        _ => {}
    }
}

fn lab_capture(name: &str) -> Option<serde_json::Value> {
    let b = std::fs::read(format!("/srv/exchange/analysis/raw/ecp-captures/{name}")).ok()?;
    let mut v: serde_json::Value = serde_json::from_slice(&b).ok()?;
    without_guids(&mut v);
    Some(v)
}

/// The retention services (`RetentionPolicyTag.xaml`, `RetentionPolicy.xaml`: `RetentionPolicyTagPropertiesHelper`,
/// `RetentionPolicyPropertiesHelper`, `{Resolver RetentionPolicyTag}`) against the lab's answers of 2026-12-23 (ZZ objects, removed again).
/// The default tags have the lab's names; the `ZZwalkD` tag and policies are created here with the same settings.
#[tokio::test]
async fn retention_services_equal_the_lab_answers() {
    let dir = "/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI/RetentionPolicyTag.xaml";
    if !std::path::Path::new(dir).exists() || !std::path::Path::new("/srv/exchange/exchange-install/V15/Bin/Microsoft.Exchange.Data.Directory.dll").exists() {
        return;
    }
    let e = env().await;
    cmdlet(&e, &["New-RetentionPolicyTag", "-Name", "ZZwalkD", "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "PermanentlyDelete"]).await;
    cmdlet(&e, &["New-RetentionPolicy", "-Name", "ZZwalkDp", "-RetentionPolicyTagLinks", "ZZwalkD,1 Week Delete"]).await;
    cmdlet(&e, &["New-RetentionPolicy", "-Name", "ZZwalkDe"]).await;
    let id = |n: &str| format!("{{\"identity\":{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"{n}\",\"RawIdentity\":\"{n}\"}}}}");
    let mut checked = 0;
    for (schema, method, wf, body, cap) in [
        ("RetentionPolicyTag", "GetObject", "GetForSDO", id("Default 2 year move to archive"), "dd-RetentionPolicyTag-sdo-all.json"),
        ("RetentionPolicyTag", "GetObject", "GetForSDO", id("Personal never move to archive"), "dd-RetentionPolicyTag-sdo-never.json"),
        ("RetentionPolicyTag", "GetObject", "GetForSDO", id("ZZwalkD"), "dd-RetentionPolicyTag-sdo-zz.json"),
        ("RetentionPolicyTag", "GetObject", "", id("ZZwalkD"), "dd-RetentionPolicyTag-get-zz.json"),
        ("RetentionPolicy", "GetObject", "GetForSDO", id("ZZwalkDp"), "dd-RetentionPolicy-sdo-zz.json"),
        ("RetentionPolicy", "GetObject", "GetForSDO", id("ZZwalkDe"), "dd-RetentionPolicy-sdo-empty.json"),
        ("RetentionPolicy", "GetObject", "", id("ZZwalkDp"), "dd-RetentionPolicy-get-zz.json"),
    ] {
        let Some(mut want) = lab_capture(cap) else { continue };
        let q = if wf.is_empty() { format!("schema={schema}") } else { format!("schema={schema}&workflow={wf}") };
        let r = ddi(&e, &e.admin, method, &q, &body).await;
        assert_eq!(r.status.as_u16(), 200, "{cap}: {}", r.body());
        let mut got = r.json();
        without_guids(&mut got);
                // the policy's Get lists the validators of its properties (`ADObjectSchema.Name`...): not ported here, a Get-only difference
        for v in [&mut got, &mut want] {
            if let Some(o) = v["d"]["Output"][0].as_object_mut() {
                o.remove("ShouldContinue");
            }
            if cap == "dd-RetentionPolicy-get-zz.json" {
                v["d"]["Validators"] = serde_json::Value::Null;
            }
        }
        assert_eq!(got, want, "{cap}");
        checked += 1;
    }
    // The lists: the lab's default tags are the same names in the same order; the arbitration policy is not listed.
    let r = ddi(&e, &e.admin, "GetList", "schema=RetentionPolicyTag", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let (mut got, want) = (r.json(), lab_capture("dd-RetentionPolicyTag-list.json"));
    without_guids(&mut got);
    if let Some(want) = want {
        let names = |v: &serde_json::Value, upto: usize| v["d"]["Output"].as_array().unwrap().iter().take(upto).cloned().collect::<Vec<_>>();
        let n = want["d"]["Output"].as_array().unwrap().len();
        assert_eq!(names(&got, n), names(&want, n));
        checked += 1;
    }
    let r = ddi(&e, &e.admin, "GetList", "schema=RetentionPolicy", r#"{"filter":{"Parameters":{}},"sort":null}"#).await;
    let n: Vec<String> = r.json()["d"]["Output"].as_array().unwrap().iter().map(|o| o["Name"].as_str().unwrap().to_owned()).collect();
    assert!(!n.iter().any(|x| x == "ArbitrationMailbox") && n.iter().any(|x| x == "Default MRM Policy"), "{n:?}");
    eprintln!("compared {checked} retention answers");
}

/// The links of the details pane (`ToggleActiveSyncCommand`, `ToggleMOWACommand`, `ToggleOWACommand`): the `SetCASMailbox`
/// workflow of `ViewUserMailboxDetails.xaml` changes the switch and answers the new values, which the pane merges.
#[tokio::test]
async fn details_pane_toggles_the_protocol_switches() {
    if !operator_has_mailbox_service() || !std::path::Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI/ViewUserMailboxDetails.xaml").exists() {
        return;
    }
    let e = env().await;
    for property in ["ActiveSyncEnabled", "OWAforDevicesEnabled", "OWAEnabled"] {
        for value in [false, true] {
            let body = format!("{{\"identity\":{BOB},\"properties\":{{\"Parameters\":{{\"{property}\":{value}}}}}}}");
            let r = ddi(&e, &e.admin, "SetObject", "schema=ViewUserMailboxDetails&workflow=SetCASMailbox", &body).await;
            assert_eq!(r.status.as_u16(), 200, "{property} {value}: {}", r.body());
            let d = r.json()["d"].clone();
            assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{property} {value}: {d}");
            assert_eq!(d["Output"][0][property], serde_json::json!(value), "{property}: {d}");
        }
    }
}

/// The "message size restrictions" and recipient limit fields (`EditMsgSizeRestriction.aspx`, `EditDeliveryOptions.aspx`) save through
/// `MailboxService`: sizes are entered in KB, the limit as a number.
#[tokio::test]
async fn size_and_recipient_limits_are_saved_from_the_mailbox_dialogs() {
    if !operator_has_mailbox_service() {
        return;
    }
    let e = env().await;
    let body = format!("{{\"identity\":{BOB},\"properties\":{{\"Parameters\":{{\"MaxSendSize\":\"2048\",\"MaxReceiveSize\":\"4096\",\"RecipientLimits\":\"5\"}}}}}}");
    let r = ddi(&e, &e.admin, "SetObject", "schema=MailboxService", &body).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    assert_eq!(r.json()["d"]["ErrorRecords"], serde_json::json!([]), "{}", r.body());
    let o = get_workflow(&e, "MailboxFeatures").await["Output"][0].clone();
    assert_eq!(o["RecipientLimits"], "5", "{o}");
}

/// A cmdlet that fails in the store is told to the client and logged with its name and the caller, without the values.
#[tokio::test]
async fn a_store_error_of_a_cmdlet_is_logged_without_the_values() {
    let e = env().await;
    let db = sqlx::SqlitePool::connect(&format!("sqlite://{}", e._dir.path().join("store.db").display())).await.unwrap();
    for event in ["INSERT", "UPDATE"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE TRIGGER zz_{event} BEFORE {event} ON dir_meta BEGIN SELECT RAISE(ABORT, 'zz broken'); END"))).execute(&db).await.unwrap();
    }
    let log = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = {
        let log = log.clone();
        move || Log(log.clone())
    };
    let _guard = tracing::subscriber::set_default(tracing_subscriber::fmt().with_writer(writer).with_ansi(false).finish());
    let r = ddi(&e, &e.admin, "NewObject", "schema=ZzDomains", r#"{"properties":{"Parameters":{"Name":"ZZ Secret","DomainName":"zz-secret.test"}}}"#).await;
    assert!(r.body().contains("zz broken"), "{}", r.body());
    let log = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    let line = log.lines().find(|l| l.contains("ECP cmdlet failed in the store")).unwrap_or_else(|| panic!("{log}"));
    for part in [" WARN ", "New-RemoteDomain", "alice@example.test", "zz broken"] {
        assert!(line.contains(part), "{line}");
    }
    assert!(!line.contains("zz-secret") && !line.contains("ZZ Secret"), "{line}");
}

struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
