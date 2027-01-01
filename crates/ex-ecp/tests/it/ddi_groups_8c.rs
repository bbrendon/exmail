//! Slice 8c: the rest of the save workflows of the group, contact, mail user, resource and shared mailbox dialogs through the real handler,
//! against lab captures (`analysis/live/ecp/bodies/g8c-*.json`). Tests skip when the operator files are absent.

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

/// The error text of a cmdlet that must fail.
async fn try_cmdlet(e: &Env, line: &[&str]) -> String {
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
    match ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await {
        Ok(()) => panic!("{line:?} succeeded: {}", String::from_utf8_lossy(&out)),
        Err(x) => x.to_string(),
    }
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

/// The identity (JSON) of a recipient: the list of `list_schema` answers it.
async fn ident(e: &Env, name: &str) -> String {
    for s in ["DistributionGroups", "MailUserService", "ResourceMailboxService", "SharedMailboxService"] {
        let l = ddi(e, &e.admin, "GetList", &format!("schema={s}"), LIST).await.json();
        if let Some(r) = l["d"]["Output"].as_array().and_then(|a| a.iter().find(|r| r["Identity"]["DisplayName"] == name)) {
            return r["Identity"].to_string();
        }
    }
    panic!("no {name}");
}

/// The paths at which two JSON values differ (at most a few), for a readable failure.
fn diff(a: &serde_json::Value, b: &serde_json::Value, path: &str, out: &mut Vec<String>) {
    if out.len() > 12 {
        return;
    }
    match (a, b) {
        (serde_json::Value::Object(x), serde_json::Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(p, q, &format!("{path}/{k}"), out),
                    (Some(_), None) => out.push(format!("{path}/{k}: only in exmail")),
                    _ => out.push(format!("{path}/{k}: only in the lab")),
                }
            }
        }
        (serde_json::Value::Array(x), serde_json::Value::Array(y)) if x.len() == y.len() => x.iter().zip(y).enumerate().for_each(|(i, (p, q))| diff(p, q, &format!("{path}/{i}"), out)),
        _ if a != b => out.push(format!("{path}: {a} <> {b}")),
        _ => {}
    }
}

/// A cmdlet's answer as `Format-List` text (the directory seen by the shell, not by the DDI service).
async fn shell_fl(e: &Env, line: &[&str], props: &str) -> String {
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
    let mut args: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
    args.extend(["--fl".to_owned(), props.to_owned()]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
    String::from_utf8_lossy(&out).into_owned()
}

async fn set(e: &Env, schema: &str, name: &str, params: &str) -> Resp {
    let id = ident(e, name).await;
    let body = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"__type\":\"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel\",{params}}}}}}}");
    ddi(e, &e.admin, "SetObject", &format!("schema={schema}"), &body).await
}

/// The envelope of a Set/New answer equals the lab's (cmdlets in order, no errors, the output columns); `norm` changes both sides.
fn same_save(r: &Resp, capture: &str, skip: &[&str]) {
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    let (ex, lab) = (r.json(), lab(capture));
    for k in ["Cmdlets", "ErrorRecords", "Informations", "Warnings", "NoAccessProperties", "ReadOnlyProperties"] {
        assert_eq!(ex["d"][k], lab["d"][k], "{k}: {}", r.body());
    }
    let (a, b) = (&ex["d"]["Output"][0], &lab["d"]["Output"][0]);
    assert_eq!(keys(a), keys(b), "output keys: {}", r.body());
    for k in keys(b) {
        if skip.contains(&k.as_str()) {
            continue;
        }
        assert_eq!(a[&k].to_string().to_lowercase().replace("@example.test", "@contoso.com").replace("example.test/", "contoso.com/"), b[&k].to_string().to_lowercase(), "{k}");
    }
}


const BOB: &str = r#"{"__type":"Identity:ECP","DisplayName":"Bob","RawIdentity":"bob@example.test"}"#;

async fn new_object(e: &Env, schema: &str, params: &str) -> Resp {
    let body = format!(r#"{{"properties":{{"Parameters":{{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel",{params}}}}}}}"#);
    ddi(e, &e.admin, "NewObject", &format!("schema={schema}"), &body).await
}







/// The objects the lab captures were taken with (`ZZ8C*`, same names).
async fn make8c(e: &Env) {
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ8CDist", "-Alias", "zz8cdist"]).await;
    cmdlet(e, &["New-DistributionGroup", "-Name", "ZZ8CSec", "-Alias", "zz8csec", "-Type", "Security"]).await;
    cmdlet(e, &["New-MailUser", "-Password", "P@ssw0rd-1x", "-Name", "ZZ8CMu", "-Alias", "zz8cmu", "-ExternalEmailAddress", "zz8cmu@example.com"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8CRoom", "-Alias", "zz8croom", "-Room"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8CEquip", "-Alias", "zz8cequip", "-Equipment"]).await;
    cmdlet(e, &["New-Mailbox", "-Name", "ZZ8CShared", "-Alias", "zz8cshared", "-Shared"]).await;
}

/// `Identity:ECP` of the recipient `name` as the DDI lists show it.
async fn id(e: &Env, name: &str) -> String {
    ident(e, name).await
}

#[tokio::test]
async fn contact_new_and_set_equal_the_lab_and_change_the_directory() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let r = new_object(&e, "MailContact", r#""Name":"ZZ8CNewContact","Alias":"zz8cnewcontact","DisplayName":"ZZ8CNewContact","FirstName":"ZZ","LastName":"EightC","ExternalEmailAddress":"zz8cnewcontact@example.org""#).await;
    // the lab's address policy adds a default domain address to a contact
    same_save(&r, "g8c-new-contact.json", &["Identity", "WhenChanged", "EmailAddressesTxt"]);
    let fl = shell_fl(&e, &["Get-Contact", "ZZ8CNewContact"], "FirstName,LastName,DisplayName").await;
    assert!(fl.contains("ZZ") && fl.contains("EightC"), "{fl}");
    let r = set(&e, "MailContact", "ZZ8CNewContact", r#""DisplayName":"ZZ8CNewContact D","Title":"Boss","Company":"ZZ Co","City":"Paris","Phone":"123","Notes":"n1","Office":"O1","Department":"D1","StateOrProvince":"S1","PostalCode":"7","StreetAddress":"Main 1","Fax":"9","MobilePhone":"8","HomePhone":"7""#).await;
    same_save(&r, "g8c-set-contact.json", &["Identity", "WhenChanged", "EmailAddressesTxt"]);
    let fl = shell_fl(&e, &["Get-Contact", "ZZ8CNewContact"], "Title,Company,City,Phone,Office,Department,StateOrProvince,PostalCode,StreetAddress,Fax,MobilePhone,HomePhone").await;
    for v in ["Boss", "ZZ Co", "Paris", "123", "O1", "D1", "S1", "Main 1"] {
        assert!(fl.contains(v), "{v}: {fl}");
    }
    // `Set-MailContact -ExternalEmailAddress` with a text that is no address (lab: refused because it would change the primary address)
    let r = set(&e, "MailContact", "ZZ8CNewContact", r#""ExternalEmailAddress":"not an address""#).await;
    let (ex, want) = (r.json(), lab("g8c-set-contact-bad.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(ex["d"]["ErrorRecords"].as_array().map(Vec::len), want["d"]["ErrorRecords"].as_array().map(Vec::len), "{}", r.body());
    let r = set(&e, "MailContact", "ZZ8CNewContact", r#""ExternalEmailAddress":"zz8cnewcontact2@example.org","FirstName":"F","LastName":"L","Initials":"I","CountryOrRegion":"France""#).await;
    same_save(&r, "g8c-set-contact-addr.json", &["Identity", "WhenChanged", "EmailAddressesTxt"]);
    let fl = shell_fl(&e, &["Get-MailContact", "ZZ8CNewContact"], "ExternalEmailAddress").await;
    assert!(fl.contains("zz8cnewcontact2@example.org"), "{fl}");
    // a second contact of the name is refused by the cmdlet
    let r = new_object(&e, "MailContact", r#""Name":"ZZ8CNewContact","Alias":"zz8cnewcontact","DisplayName":"ZZ8CNewContact","ExternalEmailAddress":"zz8cnewcontact@example.org""#).await;
    let (ex, want) = (r.json(), lab("g8c-new-contact-dup.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(ex["d"]["ErrorRecords"].as_array().map(Vec::len), Some(1), "{}", r.body());
}

#[tokio::test]
async fn mail_user_new_equals_the_lab_and_creates_the_mail_user() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let base = r#""IsNewMailUser":true,"Initials":"X","Name":"ZZ8CNewMu2","Alias":"zz8cnewmu2","DisplayName":"ZZ8CNewMu2","FirstName":"ZZ","LastName":"Mu","ExternalEmailAddress":"zz8cnewmu2@example.org","UserPrincipalName":"zz8cnewmu2@contoso.com""#;
    // the password is mandatory (lab: `New-MailUser` fails before it creates anything)
    let r = new_object(&e, "MailUserService", &format!(r#"{base},"ResetPasswordOnNextLogon":false"#)).await;
    let (ex, want) = (r.json(), lab("g8c-new-mu-nopw.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(ex["d"]["ErrorRecords"][0]["Message"], want["d"]["ErrorRecords"][0]["Message"], "{}", r.body());
    let r = new_object(&e, "MailUserService", &format!(r#"{base},"PlainPassword":"Zz8c!Passw0rd#1","ResetPasswordOnNextLogon":true"#)).await;
    same_save(&r, "g8c-new-mu.json", &["Identity", "WhenChanged", "EmailAddressesTxt"]);
    let fl = shell_fl(&e, &["Get-MailUser", "ZZ8CNewMu2"], "FirstName,ExternalEmailAddress,UserPrincipalName").await;
    assert!(fl.contains("zz8cnewmu2@example.org") && fl.contains("zz8cnewmu2@contoso.com"), "{fl}");
    let fl = shell_fl(&e, &["Get-User", "ZZ8CNewMu2"], "FirstName,LastName").await;
    assert!(fl.contains("ZZ") && fl.contains("Mu"), "{fl}");
}

#[tokio::test]
async fn resource_new_and_set_equal_the_lab_and_change_the_directory() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let r = new_object(&e, "ResourceMailboxService", r#""Name":"ZZ8CNewRoom","PrimarySmtpAddress":"zz8cnewroom@contoso.com","Room":true,"ResourceCapacity":"8","Office":"Office 1","Phone":"999","AutomateProcessingAuto":true"#).await;
    println!("{}", r.body());
    let skip = ["Identity", "Database", "DatabaseTxt", "WhenChanged", "EmailAddressesTxt", "EmailAddressPolicyEnabled"];
    same_save(&r, "g8c-new-room.json", &skip);
    let fl = shell_fl(&e, &["Get-Mailbox", "ZZ8CNewRoom"], "RecipientTypeDetails,ResourceCapacity,Office,Phone").await;
    assert!(fl.contains("RoomMailbox") && fl.contains("Office 1") && fl.contains("999") && fl.contains('8'), "{fl}");
    let fl = shell_fl(&e, &["Get-CalendarProcessing", "ZZ8CNewRoom"], "AutomateProcessing").await;
    assert!(fl.contains("AutoAccept"), "{fl}");
    let r = new_object(&e, "ResourceMailboxService", r#""Name":"ZZ8CNewEquip","PrimarySmtpAddress":"zz8cnewequip@contoso.com","Equipment":true,"AutomateProcessingAuto":true"#).await;
    same_save(&r, "g8c-new-equip.json", &skip);
    let fl = shell_fl(&e, &["Get-Mailbox", "ZZ8CNewEquip"], "RecipientTypeDetails").await;
    assert!(fl.contains("EquipmentMailbox"), "{fl}");
    // a second room of the name is refused by the cmdlet (the lab's text names the directory object: only the cmdlet is compared)
    let r = new_object(&e, "ResourceMailboxService", r#""Name":"ZZ8CNewRoom","PrimarySmtpAddress":"zz8cnewroom2@contoso.com","Room":true,"AutomateProcessingAuto":true"#).await;
    let (ex, want) = (r.json(), lab("g8c-new-room-dup.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(ex["d"]["ErrorRecords"].as_array().map(Vec::len), Some(1), "{}", r.body());

    cmdlet(&e, &["New-Mailbox", "-Name", "ZZ8CRoom", "-Alias", "zz8croom", "-Room"]).await;
    cmdlet(&e, &["New-Mailbox", "-Name", "ZZ8CEquip", "-Alias", "zz8cequip", "-Equipment"]).await;
    let r = set(&e, "ResourceMailboxService", "ZZ8CRoom", r#""DisplayName":"ZZ8CRoom D","ResourceCapacity":"12","Office":"O2","Phone":"555","City":"Rome","Notes":"rn","AutomateProcessingAuto":true,"AutomateProcessingManual":false,"AllowRecurringMeetings":false,"ScheduleOnlyDuringWorkHours":true,"EnforceSchedulingHorizon":true,"BookingWindowInDays":90,"MaximumDurationInMinutes":120,"AddAdditionalResponse":true,"AdditionalResponse":"Welcome""#).await;
    println!("{}", r.body());
    same_save(&r, "g8c-set-room.json", &skip);
    let fl = shell_fl(&e, &["Get-CalendarProcessing", "ZZ8CRoom"], "AllowRecurringMeetings,ScheduleOnlyDuringWorkHours,BookingWindowInDays,MaximumDurationInMinutes,AddAdditionalResponse,AdditionalResponse").await;
    for v in ["90", "120", "Welcome"] {
        assert!(fl.contains(v), "{v}: {fl}");
    }
    let fl = shell_fl(&e, &["Get-Mailbox", "ZZ8CRoom"], "ResourceCapacity,DisplayName").await;
    assert!(fl.contains("12") && fl.contains("ZZ8CRoom D"), "{fl}");
    let r = set(&e, "ResourceMailboxService", "ZZ8CEquip", r#""DisplayName":"ZZ8CEquip D","ResourceCapacity":"3","AutomateProcessingAuto":false,"AutomateProcessingManual":true"#).await;
    same_save(&r, "g8c-set-equip.json", &skip);
    let fl = shell_fl(&e, &["Get-CalendarProcessing", "ZZ8CEquip"], "AutomateProcessing,AllBookInPolicy,AllRequestInPolicy").await;
    assert!(fl.contains("AutoAccept") && fl.contains("AllRequestInPolicy : True"), "{fl}");
}

#[tokio::test]
async fn shared_mailbox_new_equals_the_lab_and_grants_access() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let r = new_object(&e, "SharedMailboxService", r#""DisplayName":"ZZ8CNewShared","PrimarySmtpAddress":"zz8cnewshared@contoso.com","Alias":"zz8cnewshared","Shared":true,"EnableArchive":false"#).await;
    println!("{}", r.body());
    same_save(&r, "g8c-new-shared.json", &["Identity", "WhenChanged", "EmailAddressesTxt", "Database", "DatabaseTxt", "EmailAddressPolicyEnabled"]);
    let fl = shell_fl(&e, &["Get-Mailbox", "ZZ8CNewShared"], "RecipientTypeDetails").await;
    assert!(fl.contains("SharedMailbox"), "{fl}");
    let r = new_object(&e, "SharedMailboxService", r#""DisplayName":"ZZ8CNewShared2","PrimarySmtpAddress":"zz8cnewshared2@contoso.com","Shared":true,"EnableArchive":false,"SharedMailboxMemberPermissionsAdded":[{"__type":"Identity:ECP","DisplayName":"Bob","RawIdentity":"bob@example.test"}]"#).await;
    println!("{}", r.body());
    let (ex, want) = (r.json(), lab("g8c-new-shared-perm.json"));
    // the lab runs `Add-ADPermission` (Enterprise role) for the send-as right; exmail's role set runs `Add-RecipientPermission`
    let first = |v: &serde_json::Value| v["d"]["Cmdlets"].as_array().map(|a| a.iter().take(2).cloned().collect::<Vec<_>>());
    assert_eq!(first(&ex), first(&want), "{}", r.body());
    assert!(ex["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let fl = shell_fl(&e, &["Get-MailboxPermission", "ZZ8CNewShared2", "-User", "bob@example.test"], "AccessRights").await;
    assert!(fl.contains("FullAccess"), "{fl}");
    // the duplicate name is refused by the cmdlet
    let r = new_object(&e, "SharedMailboxService", r#""DisplayName":"ZZ8CNewShared","PrimarySmtpAddress":"zz8cnewshared3@contoso.com","Shared":true,"EnableArchive":false"#).await;
    let (ex, want) = (r.json(), lab("g8c-new-shared-dup.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(ex["d"]["ErrorRecords"].as_array().map(Vec::len), Some(1), "{}", r.body());
}

#[tokio::test]
async fn group_owners_moderation_and_delivery_through_the_dialog_service() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make8c(&e).await;
    let adm = BOB.to_string();
    let sec = id(&e, "ZZ8CSec").await;
    let shared = id(&e, "ZZ8CShared").await;
    let room = id(&e, "ZZ8CRoom").await;
    let dg = id(&e, "ZZ8CDist").await;
    let skip = ["Identity", "WhenChanged", "EmailAddressesTxt", "Status", "RecipientTypeDetails"];
    // owners: a shared mailbox and a security group are accepted
    let r = set(&e, "UniversalGroups", "ZZ8CDist", &format!(r#""ManagedBy":[{shared}]"#)).await;
    same_save(&r, "g8c-set-dg-owner-shared.json", &skip);
    let r = set(&e, "UniversalGroups", "ZZ8CDist", &format!(r#""ManagedBy":[{adm},{sec}]"#)).await;
    same_save(&r, "g8c-set-dg-owner-sec.json", &skip);
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8CDist"], "ManagedBy").await;
    assert!(fl.contains("ZZ8CSec") && fl.contains("Bob"), "{fl}");
    // a room and a distribution group are refused with the cmdlet's text
    for (who, cap) in [(&room, "g8c-set-dg-owner-room.json"), (&dg, "g8c-set-dg-owner-dg.json")] {
        let r = set(&e, "UniversalGroups", "ZZ8CDist", &format!(r#""ManagedBy":[{who}]"#)).await;
        let (ex, want) = (r.json(), lab(cap));
        assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
        let norm = |v: &serde_json::Value| v["d"]["ErrorRecords"][0]["Message"].as_str().map(|m| m.replace("example.test", "contoso.com"));
        assert_eq!(norm(&ex), norm(&want), "{}", r.body());
    }
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8CDist"], "ManagedBy").await;
    assert!(fl.contains("ZZ8CSec"), "the refused change left the owners alone: {fl}");
    // moderation by a mailbox, delivery management by a mailbox and a group (the dialog has no reject list: `UniversalGroups.xaml`)
    let r = set(&e, "UniversalGroups", "ZZ8CDist", &format!(r#""ModerationEnabled":true,"ModeratedBy":[{adm}],"SendModerationNotifications":"Internal""#)).await;
    println!("{}", r.body());
    assert_eq!(r.json()["d"]["Cmdlets"], lab("g8c-set-dg-mod.json")["d"]["Cmdlets"], "{}", r.body());
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8CDist"], "ModerationEnabled,ModeratedBy,SendModerationNotifications").await;
    assert!(fl.contains("True") && fl.contains("Bob") && fl.contains("Internal"), "{fl}");
    let r = set(&e, "UniversalGroups", "ZZ8CDist", &format!(r#""AcceptMessagesOnlyFromSendersOrMembers":[{adm},{sec}]"#)).await;
    assert_eq!(r.json()["d"]["Cmdlets"], lab("g8c-set-dg-deliv.json")["d"]["Cmdlets"], "{}", r.body());
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8CDist"], "AcceptMessagesOnlyFromSendersOrMembers").await;
    assert!(fl.contains("ZZ8CSec") && fl.contains("Bob"), "{fl}");
    // a group as its own moderator is refused (lab: "isn't a mailbox user or mail-enabled user")
    let r = set(&e, "UniversalGroups", "ZZ8CDist", &format!(r#""ModeratedBy":[{dg}]"#)).await;
    let (ex, want) = (r.json(), lab("g8c-set-dg-mod-dg.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    assert_eq!(ex["d"]["ErrorRecords"].as_array().map(Vec::len), Some(1), "{}", r.body());
    // clearing the lists
    let r = set(&e, "UniversalGroups", "ZZ8CDist", r#""AcceptMessagesOnlyFromSendersOrMembers":[]"#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8CDist"], "AcceptMessagesOnlyFromSendersOrMembers").await;
    assert!(!fl.contains("ZZ8CSec"), "{fl}");
}

#[tokio::test]
async fn view_details_get_for_sdo_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make8c(&e).await;
    // the lab's creator (Administrator, svc-rea) owns what it creates
    cmdlet(&e, &["Set-DistributionGroup", "ZZ8CDist", "-ManagedBy", "bob@example.test"]).await;
    let r = set(&e, "ResourceMailboxService", "ZZ8CRoom", r#""DisplayName":"ZZ8CRoom D","ResourceCapacity":"12","Office":"O2","Phone":"555","AutomateProcessingAuto":true"#).await;
    assert!(r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.body());
    let skip = ["Identity", "WhenChanged", "ExchangeVersion", "Database", "DatabaseTxt", "EmailAddressPolicyEnabled", "FullAccessPermissions", "Guid", "DisplayedManagedBy"];
    for (schema, name, cap) in [
        ("DistributionGroups", "ZZ8CDist", "g8c-sdo-dg.json"),
        ("DistributionGroups", "ZZ8CSec", "g8c-sdo-sg.json"),
        ("ViewRoomMailboxDetails", "ZZ8CRoom", "g8c-sdo-room.json"),
    ] {
        let lookup_schema = if schema == "ViewRoomMailboxDetails" { "ResourceMailboxService" } else { schema };
        let id = ident(&e, name).await;
        let r = ddi(&e, &e.admin, "GetObject", &format!("schema={schema}&workflow=GetForSDO"), &format!("{{\"identity\":{id}}}")).await;
        let _ = lookup_schema;
        assert_eq!(r.status.as_u16(), 200, "{schema} {name}: {}", r.body());
        let (ex, lab) = (r.json(), lab(cap));
        let norm = |v: &serde_json::Value| -> serde_json::Value { serde_json::from_str(&v.to_string().replace("@example.test", "@contoso.com").replace("example.test/", "contoso.com/").to_lowercase()).unwrap() };
        let mut d = Vec::new();
        for k in ["Cmdlets", "ErrorRecords", "Output"] {
            let (a, b) = (norm(&ex["d"][k]), norm(&lab["d"][k]));
            if k == "Output" {
                let (a, b) = (&a[0], &b[0]);
                for key in keys(b).into_iter().chain(keys(a)) {
                    if skip.iter().any(|s| s.eq_ignore_ascii_case(&key)) {
                        continue;
                    }
                    diff(&a[&key], &b[&key], &key, &mut d);
                }
            } else {
                diff(&a, &b, k, &mut d);
            }
        }
        assert!(d.is_empty(), "{schema} {name}: {d:#?}");
        if name == "ZZ8CDist" {
            assert_eq!(ex["d"]["Output"][0]["DisplayedManagedBy"], serde_json::json!(["Bob"]), "{}", r.body());
        }
    }
}

#[tokio::test]
async fn group_new_with_organizational_unit_equals_the_lab() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let ou = |n: &str| format!(r#""OrganizationalUnit":{{"__type":"Identity:ECP","DisplayName":"{n}","RawIdentity":"{n}"}}"#);
    let r = new_object(&e, "UniversalGroups", &format!(r#""Name":"ZZ8CNewOu","Alias":"zz8cnewou","ManagedBy":[{BOB}],"Members":[],"MemberJoinRestriction":"Open","MemberDepartRestriction":"Closed",{}"#, ou("example.test/Users"))).await;
    same_save(&r, "g8c-new-dg-ou.json", &[]);
    let fl = shell_fl(&e, &["Get-DistributionGroup", "ZZ8CNewOu"], "OrganizationalUnit").await;
    assert!(fl.contains("example.test/Users"), "{fl}");
    // an unknown unit is refused by the cmdlet with the lab's text and help link
    let r = new_object(&e, "UniversalGroups", &format!(r#""Name":"ZZ8CNewOu2","Alias":"zz8cnewou2","ManagedBy":[{BOB}],{}"#, ou("example.test/Nope"))).await;
    let (ex, want) = (r.json(), lab("g8c-new-dg-ou-bad.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    let norm = |v: &serde_json::Value| v["d"]["ErrorRecords"][0].to_string().replace("example.test", "contoso.com");
    assert_eq!(norm(&ex), norm(&want), "{}", r.body());
    let l = ddi(&e, &e.admin, "GetList", "schema=DistributionGroups", LIST).await.json();
    let names: Vec<&str> = l["d"]["Output"].as_array().unwrap().iter().filter_map(|r| r["Identity"]["DisplayName"].as_str()).collect();
    assert!(names.contains(&"ZZ8CNewOu") && !names.contains(&"ZZ8CNewOu2"), "{names:?}");
}

#[tokio::test]
async fn upn_suffix_list_equals_the_lab_and_enable_mail_user_fails_as_exchange_does() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make8c(&e).await;
    let body = r#"{"filter":{"Parameters":{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel"}},"sort":{"Direction":0,"PropertyName":"UPNDomainName"}}"#;
    let r = ddi(&e, &e.admin, "GetList", "schema=MailUserService&workflow=GetUPNDomainSuffix", body).await;
    let (ex, want) = (r.json(), lab("g8c-upnsuffix.json"));
    assert_eq!(ex["d"]["Cmdlets"], want["d"]["Cmdlets"], "{}", r.body());
    // the lab's one domain is `contoso.com`, exmail's the default domain
    let norm = |v: &serde_json::Value| v["d"]["Output"].to_string().replace("example.test", "contoso.com");
    assert_eq!(norm(&ex), norm(&want), "{}", r.body());
    // a mail user and a mailbox are not users to mail-enable; an unknown name is not found
    for (who, msg) in [("ZZ8CMu", "is of type MailUser"), ("Bob", "is of type UserMailbox"), ("ZZ8CRoom", "is of type UserMailbox")] {
        let err = try_cmdlet(&e, &["Enable-MailUser", who, "-ExternalEmailAddress", "zz@example.org"]).await;
        assert!(err.contains("This task does not support recipients of this type") && err.contains(msg), "{who}: {err}");
    }
    for who in ["ZZNoSuch8C", "ZZ8CSec"] {
        let err = try_cmdlet(&e, &["Enable-MailUser", who, "-ExternalEmailAddress", "zz@example.org"]).await;
        assert!(err.contains("couldn't be found"), "{who}: {err}");
    }
}

#[tokio::test]
async fn edit_members_equals_the_lab_and_changes_the_membership() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    make8c(&e).await;
    cmdlet(&e, &["New-MailContact", "-Name", "ZZ8CNewContact", "-ExternalEmailAddress", "zz8cnewcontact@example.org"]).await;
    let dist = id(&e, "ZZ8CDist").await;
    let (mu, con, sec, room) = (id(&e, "ZZ8CMu").await, id(&e, "ZZ8CNewContact").await, id(&e, "ZZ8CSec").await, id(&e, "ZZ8CRoom").await);
    let edit = |adds: String, rems: String| {
        let (e, dist) = (&e, dist.clone());
        async move {
            let body = format!(r#"{{"identity":{dist},"properties":{{"Parameters":{{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel","MembersToAdd":[{adds}],"MembersToRemove":[{rems}]}}}}}}"#);
            ddi(e, &e.admin, "SetObject", "schema=DistributionGroups&workflow=EditMembers", &body).await
        }
    };
    // the lab's group has the creator as owner: the warning texts carry the group's identity, normalised
    let same = |r: &Resp, cap: &str| {
        let (ex, want) = (r.json(), lab(cap));
        assert_eq!(r.status.as_u16(), 200, "{}", r.body());
        for k in ["Cmdlets", "ErrorRecords"] {
            assert_eq!(ex["d"][k], want["d"][k], "{cap} {k}: {}", r.body());
        }
        // Deviation: an identity that resolves to nothing is named by its RawIdentity here, by its display name in the lab.
        let norm = |v: &serde_json::Value| v["d"]["Warnings"].to_string().replace("example.test", "contoso.com").replace("nope-id", "Nope");
        assert_eq!(no_guids(&norm(&ex)), no_guids(&norm(&want)), "{cap} warnings: {}", r.body());
    };
    let r = edit(format!("{mu},{con},{sec}"), String::new()).await;
    same(&r, "g8c-editmembers-add.json");
    let fl = shell_fl(&e, &["Get-DistributionGroupMember", "ZZ8CDist"], "Name").await;
    assert!(fl.contains("ZZ8CMu") && fl.contains("ZZ8CNewContact") && fl.contains("ZZ8CSec"), "{fl}");
    // a member twice is a warning (`ErrorBehavior="ErrorAsWarning"`), not an error
    let r = edit(mu.clone(), String::new()).await;
    same(&r, "g8c-editmembers-dup.json");
    let r = edit(String::new(), format!("{mu},{con}")).await;
    same(&r, "g8c-editmembers-remove.json");
    let fl = shell_fl(&e, &["Get-DistributionGroupMember", "ZZ8CDist"], "Name").await;
    assert!(!fl.contains("ZZ8CMu") && !fl.contains("ZZ8CNewContact") && fl.contains("ZZ8CSec"), "{fl}");
    let r = edit(room, String::new()).await;
    same(&r, "g8c-editmembers-room.json");
    let r = edit(r#"{"__type":"Identity:ECP","DisplayName":"Nope","RawIdentity":"nope-id"}"#.to_owned(), String::new()).await;
    same(&r, "g8c-editmembers-bad.json");
    // removing what is not a member is a warning too
    let r = edit(String::new(), format!("{mu},{sec}")).await;
    same(&r, "g8c-editmembers-end.json");
}

/// The text with every GUID replaced by `<guid>` (the lab's and exmail's objects have other ones).
fn no_guids(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < text.len() {
        let is_guid = i + 36 <= text.len()
            && text.is_char_boundary(i + 36)
            && text[i..i + 36].bytes().enumerate().all(|(k, c)| if matches!(k, 8 | 13 | 18 | 23) { c == b'-' } else { c.is_ascii_hexdigit() });
        if is_guid {
            out.push_str("<guid>");
            i += 36;
        } else {
            let ch = text[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    let _ = b;
    out
}

/// The Edit mailbox dialog asks for the suffixes of the unit the mailbox lies in (`GetUPNDomainSuffixForEdit` with the
/// `OrganizationalUnit` it has just read). An account synchronised from Active Directory lies in a unit of that directory: the call
/// failed for it and the dialog closed (seen on the test server, 2026-12-25). Exchange adds the unit's domain
/// (`GetUserPrincipalNamesSuffix.InternalProcessRecord`).
#[tokio::test]
async fn the_edit_dialog_of_an_account_in_a_unit_of_active_directory_opens() {
    if !have_operator() {
        return;
    }
    let e = env().await;
    let id = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    e.state.store.set_account_source(id, ex_store::Source::Ad, None, Some("CN=Bob,OU=People,DC=ad,DC=example,DC=test")).await.unwrap();
    let list = ddi(&e, &e.admin, "GetList", "schema=MailboxService", LIST).await.json();
    let who = list["d"]["Output"].as_array().unwrap().iter().find(|o| o["PrimarySmtpAddress"] == "bob@example.test").unwrap()["Identity"].clone();
    let r = ddi(&e, &e.admin, "GetObject", "schema=MailboxService&workflow=UserAndMailbox", &format!("{{\"identity\":{who}}}")).await;
    let unit = r.json()["d"]["Output"][0]["OrganizationalUnit"].clone();
    assert_eq!(unit, "ad.example.test/People", "{}", r.body());
    let ask = |unit: &serde_json::Value| {
        format!(r#"{{"filter":{{"Parameters":{{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel","OrganizationalUnit":{unit}}}}},"sort":null}}"#)
    };
    for workflow in ["GetUPNDomainSuffixForEdit", "GetUPNDomainSuffix"] {
        let r = ddi(&e, &e.admin, "GetList", &format!("schema=MailboxService&workflow={workflow}"), &ask(&unit)).await;
        let v = r.json();
        assert_eq!(v["d"]["ErrorRecords"].as_array().map(Vec::len), Some(0), "{}", r.body());
        let names: Vec<&str> = v["d"]["Output"].as_array().unwrap().iter().filter_map(|o| o["UPNDomainName"].as_str()).collect();
        assert_eq!(names, ["example.test", "ad.example.test"], "{workflow}");
    }
    // A unit nobody has is still refused.
    let r = ddi(&e, &e.admin, "GetList", "schema=MailboxService&workflow=GetUPNDomainSuffixForEdit", &ask(&"ad.example.test/Nope".into())).await;
    assert!(r.body().contains("couldn't be found on"), "{}", r.body());
}
