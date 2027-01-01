//! `MyGroups/SearchAllGroups.svc` through the real handler as an end user, against the lab answers `g9-sag-*.json` (taken as a mailbox
//! user with no admin role). Tests skip when the operator files are absent.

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






fn lab(name: &str) -> serde_json::Value {
    let p = format!("{}/../../analysis/live/ecp/bodies/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap()
}

fn have_operator() -> bool {
    std::path::Path::new(OPERATOR).join("DDI/DistributionGroups.xaml").exists() && std::path::Path::new(OPERATOR).join("Pickers/RecipientPicker.svc").exists()
}

/// Posts to a typed service as the account of `cookies`, with its canary.
async fn svc(e: &Env, cookies: &str, path: &str, body: &str) -> Resp {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let sep = if path.contains('?') { '&' } else { '?' };
    let path = format!("/ecp/{path}{sep}msExchEcpCanary={c}");
    run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await
}


fn envelope(v: &serde_json::Value) -> serde_json::Value {
    let mut d = v["d"].clone();
    d["Output"] = serde_json::Value::Null;
    d
}

const USER: &str = "zzecpcontrols@example.test";

async fn setup() -> (Env, String) {
    let e = env().await;
    cmdlet(&e, &["New-Mailbox", "-Name", "ZZecpcontrols", "-Alias", "zzecpcontrols", "-Password", "P@ssw0rd-1x", "-UserPrincipalName", USER]).await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZecpcontrolsOwn", "-ManagedBy", "ZZecpcontrols", "-Members", "ZZecpcontrols"]).await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZecpcontrolsOther", "-MemberJoinRestriction", "Open", "-MemberDepartRestriction", "Open"]).await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZecpcontrolsClosed", "-MemberJoinRestriction", "Closed", "-MemberDepartRestriction", "Closed", "-Members", "ZZecpcontrols", "-Notes", "ZZ notes"]).await;
    cmdlet(&e, &["Set-DistributionGroup", "ZZecpcontrolsClosed", "-MailTip", "ZZ tip"]).await;
    let body = format!("destination=%2Fecp%2F&flags=4&username={}&password=P%40ssw0rd-1x&forcedownlevel=0", USER.replace('@', "%40"));
    let r = run(ex_owa::handle(e.state.clone(), request("POST", "/owa/auth.owa", &[("content-type", FORM)], body.into_bytes()))).await;
    assert_eq!(r.status, StatusCode::FOUND);
    let user = r.set_cookies().iter().filter_map(|c| c.split(';').next()).filter(|c| !c.ends_with('=')).collect::<Vec<_>>().join("; ");
    (e, user)
}

async fn guid(e: &Env, user: &str, name: &str) -> String {
    let v = svc(e, user, "MyGroups/SearchAllGroups.svc/GetList", &format!(r#"{{"filter":{{"SearchText":"{name}"}},"sort":null}}"#)).await.json();
    v["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap_or_else(|| panic!("{v}")).to_owned()
}

fn identity(name: &str, raw: &str) -> String {
    format!(r#"{{"__type":"Identity:ECP","DisplayName":"{name}","RawIdentity":"{raw}"}}"#)
}

/// Both sides without GUIDs and with the lab's domain.
fn norm(v: &serde_json::Value) -> serde_json::Value {
    let s = v.to_string().replace("@example.test", "@contoso.com").replace("example.test", "contoso.com").replace(",DC=example,DC=test", ",DC=contoso,DC=com");
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(c) = rest.chars().next() {
        let guid = rest.len() >= 36 && rest.is_char_boundary(36) && rest[..36].chars().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() });
        if guid {
            out.push_str("GUID");
            rest = &rest[36..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    serde_json::from_str(&out).unwrap()
}

#[tokio::test]
async fn search_all_groups_answers_like_the_lab() {
    if !have_operator() {
        return;
    }
    let (e, user) = setup().await;
    let call = |m: &'static str, body: String| {
        let (e, user) = (&e, &user);
        async move { svc(e, user, &format!("MyGroups/SearchAllGroups.svc/{m}"), &body).await.json() }
    };
    let list = call("GetList", r#"{"filter":{"SearchText":"ZZecpcontrols"},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#.to_owned()).await;
    let want = lab("g9-sag-list.json");
    assert_eq!(envelope(&list), envelope(&want), "{list}");
    let names = |v: &serde_json::Value| v["d"]["Output"].as_array().unwrap().iter().map(|r| r["DisplayName"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(names(&list), ["ZZecpcontrolsClosed", "ZZecpcontrolsOther", "ZZecpcontrolsOwn"]);
    let row = |v: &serde_json::Value| norm(&v["d"]["Output"].as_array().unwrap().iter().find(|r| r["DisplayName"] == "ZZecpcontrolsOther").unwrap().clone());
    let low = |v: serde_json::Value| v.to_string().to_lowercase();
    assert_eq!(low(row(&list)), low(row(&want)));

    let own = guid(&e, &user, "ZZecpcontrolsOwn").await;
    let other = guid(&e, &user, "ZZecpcontrolsOther").await;
    let closed = guid(&e, &user, "ZZecpcontrolsClosed").await;
    let id = |n: &str, g: &str| format!(r#"{{"identity":{}}}"#, identity(n, g));
    // the whole object of the group the user owns, and the flags of the others
    let got = call("GetObject", id("ZZecpcontrolsOwn", &own)).await;
    assert_eq!(low(norm(&got)), low(norm(&lab("g9-sag-get-own.json"))), "{got}");
    for (n, g, cap) in [("ZZecpcontrolsOther", &other, "g9-sag-get-other.json"), ("ZZecpcontrolsClosed", &closed, "g9-sag-get-closed.json")] {
        let (mut a, mut b) = (norm(&call("GetObject", id(n, g)).await), norm(&lab(cap)));
        // the lab's group owner is its administrator (a user without a mailbox); here the groups have none
        a["d"]["Output"][0]["ManagedBy"] = serde_json::Value::Null;
        b["d"]["Output"][0]["ManagedBy"] = serde_json::Value::Null;
        assert_eq!(low(a), low(b), "{n}");
    }

    // join, join again, leave, leave again, a closed group, several groups
    assert_eq!(norm(&call("JoinGroup", id("ZZecpcontrolsOther", &other)).await), norm(&lab("g9-sag-join.json")));
    assert_eq!(low(norm(&call("JoinGroup", id("ZZecpcontrolsOther", &other)).await)), low(norm(&lab("g9-sag-join-again.json"))));
    assert_eq!(norm(&call("LeaveGroup", id("ZZecpcontrolsOther", &other)).await), norm(&lab("g9-sag-leave.json")));
    assert_eq!(low(norm(&call("LeaveGroup", id("ZZecpcontrolsOther", &other)).await)), low(norm(&lab("g9-sag-leave-again.json"))));
    assert_eq!(low(norm(&call("LeaveGroup", id("ZZecpcontrolsClosed", &closed)).await)), low(norm(&lab("g9-sag-leave-closed.json"))));
    let joins = call("JoinGroups", format!(r#"{{"identities":[{}]}}"#, identity("ZZecpcontrolsOther", &other))).await;
    assert_eq!(joins, lab("g9-sag-joins.json"), "{joins}");
    let both = format!(r#"{{"identities":[{},{}]}}"#, identity("ZZecpcontrolsOther", &other), identity("ZZecpcontrolsOwn", &own));
    assert_eq!(low(norm(&call("JoinGroups", both).await)), low(norm(&lab("g9-sag-joins2.json"))));

    // a user who does not own a security group cannot join it; a closed one refuses him
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZecpcontrolsSec", "-Type", "Security"]).await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "ZZecpcontrolsShut", "-MemberJoinRestriction", "Closed"]).await;
    let sec = guid(&e, &user, "ZZecpcontrolsSec").await;
    let v = call("GetObject", id("ZZecpcontrolsSec", &sec)).await;
    assert_eq!(v["d"]["Output"][0]["IsSecurityGroupType"], true, "{v}");
    for (n, text) in [("ZZecpcontrolsSec", "manager of the group"), ("ZZecpcontrolsShut", "closed to new membership requests")] {
        let g = guid(&e, &user, n).await;
        let v = call("JoinGroup", id(n, &g)).await;
        assert!(v["d"]["ErrorRecords"][0]["Message"].as_str().is_some_and(|m| m.contains(text)), "{v}");
    }
}

/// The write scope `MyDistributionGroups`: a user with the role changes the groups he manages and no others.
#[tokio::test]
async fn my_distribution_groups_reaches_only_managed_groups() {
    if !have_operator() {
        return;
    }
    let (e, user) = setup().await;
    let own = guid(&e, &user, "ZZecpcontrolsOwn").await;
    let other = guid(&e, &user, "ZZecpcontrolsOther").await;
    let remove = |n: &str, g: &str| format!(r#"{{"identities":[{}],"parameters":null}}"#, identity(n, g));
    // without the role the service is not there for him
    let r = svc(&e, &user, "MyGroups/OwnedGroups.svc/RemoveObjects", &remove("ZZecpcontrolsOther", &other)).await;
    assert!(r.status != StatusCode::OK || !r.json()["d"]["ErrorRecords"].as_array().is_some_and(Vec::is_empty), "{}", r.json());
    cmdlet(&e, &["New-ManagementRoleAssignment", "-Name", "ZZecpcontrolsMDG", "-Role", "MyDistributionGroups", "-User", "ZZecpcontrols"]).await;
    let list = svc(&e, &user, "MyGroups/OwnedGroups.svc/GetList", r#"{"filter":{"SearchText":""},"sort":{"Direction":0,"PropertyName":"DisplayName"}}"#).await.json();
    let mut want = norm(&lab("g9-own-list.json"));
    let mut got = norm(&list);
    assert_eq!(got.to_string().to_lowercase(), want.to_string().to_lowercase(), "{list}");
    let refused = svc(&e, &user, "MyGroups/OwnedGroups.svc/RemoveObjects", &remove("ZZecpcontrolsOther", &other)).await.json();
    // the role that lets him join a group does not let him add others to a group he does not manage
    let rbac = ex_directory::rbac_model::Rbac::load(&e.state.store).await.unwrap();
    let dir = ex_directory::Directory::new(e.state.store.clone());
    let snap = dir.snapshot().await.unwrap();
    let account = e.state.store.account_by_address(USER).await.unwrap().unwrap().id;
    let ctx = ex_directory::rbac_query::RbacContext::load(&rbac, &snap, account);
    let env = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|_| String::new()),
        nt_hash: Box::new(|_| [0; 16]),
        data_dir: std::path::PathBuf::new(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let params = [("Identity", ex_directory::shell::Value::Str("ZZecpcontrolsOther".into())), ("Member", ex_directory::shell::Value::Str(USER.into()))];
    let Err(err) = ex_directory::shell::invoke::invoke_as(&e.state.store, &env, &ctx, "Add-DistributionGroupMember", &params).await else { panic!("added") };
    assert!(format!("{err:?}").contains("insufficient permissions"), "{err:?}");
    want = lab("g9-own-remove-other.json");
    got = refused.clone();
    assert_eq!(got, want, "{refused}");
    let removed = svc(&e, &user, "MyGroups/OwnedGroups.svc/RemoveObjects", &remove("ZZecpcontrolsOwn", &own)).await.json();
    assert_eq!(removed["d"]["ErrorRecords"], serde_json::json!([]), "{removed}");
    assert!(svc(&e, &user, "MyGroups/SearchAllGroups.svc/GetList", r#"{"filter":{"SearchText":"ZZecpcontrolsOwn"},"sort":null}"#).await.json()["d"]["Output"].as_array().unwrap().is_empty());
}

/// `OwnedGroups.svc` `GetObject`, `GetObjectForList` and `SetObject` without the role, against the lab answers `g10-own-*.json` (a user
/// with the default role assignment policy).
#[tokio::test]
async fn owned_group_reads_like_the_lab_and_needs_the_role_to_write() {
    if !have_operator() {
        return;
    }
    let (e, user) = setup().await;
    let own = guid(&e, &user, "ZZecpcontrolsOwn").await;
    let body = format!(r#"{{"identity":{}}}"#, identity("ZZecpcontrolsOwn", &own));
    let got = svc(&e, &user, "MyGroups/OwnedGroups.svc/GetObject", &body).await.json();
    let want = lab("g10-own-get-own.json");
    assert_eq!(envelope(&got), envelope(&want), "{got}");
    let keys = |v: &serde_json::Value| v["d"]["Output"][0].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&got), keys(&want), "{got}");
    for k in ["__type", "LocRecipientTypeDetails", "RecipientTypeDetails", "SpriteId", "GroupType", "AcceptMessagesOnlyFromSendersOrMembers", "HiddenFromAddressListsEnabled", "IsSecurityGroupType", "MailTip", "MemberDepartRestriction", "ModerationEnabled", "RequireSenderAuthenticationEnabled", "SendModerationNotifications"] {
        assert_eq!(got["d"]["Output"][0][k], want["d"]["Output"][0][k], "{k} {got}");
    }
    let got = svc(&e, &user, "MyGroups/OwnedGroups.svc/GetObjectForList", &body).await.json();
    let want = lab("g10-own-row-own.json");
    assert_eq!(envelope(&got), envelope(&want), "{got}");
    assert_eq!(keys(&got), keys(&want), "{got}");
    for properties in [r#"{"Notes":"ZZ changed"}"#, r#"{"MemberJoinRestriction":"Open"}"#, r#"{"Members":[]}"#, "{}"] {
        let body = format!(r#"{{"identity":{},"properties":{properties}}}"#, identity("ZZecpcontrolsOwn", &own));
        let r = svc(&e, &user, "MyGroups/OwnedGroups.svc/SetObject", &body).await;
        assert_eq!((r.status, &r.json()["Message"]), (StatusCode::INTERNAL_SERVER_ERROR, &lab("g10-own-set-notes-own.json")["Message"]), "{}", r.body());
    }
}

/// With `MyDistributionGroups` a user changes the groups she manages and no others; a narrower write scope is respected.
#[tokio::test]
async fn owned_group_writes_stay_with_the_owner() {
    if !have_operator() {
        return;
    }
    let (e, user) = setup().await;
    let own = guid(&e, &user, "ZZecpcontrolsOwn").await;
    let other = guid(&e, &user, "ZZecpcontrolsOther").await;
    cmdlet(&e, &["New-ManagementRoleAssignment", "-Name", "ZZecpcontrolsMDG", "-Role", "MyDistributionGroups", "-User", "ZZecpcontrols"]).await;
    let set = async |name: &str, id: &str, properties: &str| {
        let body = format!(r#"{{"identity":{},"properties":{properties}}}"#, identity(name, id));
        svc(&e, &user, "MyGroups/OwnedGroups.svc/SetObject", &body).await.json()
    };
    let read = async |name: &str, id: &str| {
        let body = format!(r#"{{"identity":{}}}"#, identity(name, id));
        svc(&e, &user, "MyGroups/OwnedGroups.svc/GetObject", &body).await.json()["d"]["Output"][0].clone()
    };
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let bob = identity("Bob", &bob.primary_address);
    let before = read("ZZecpcontrolsOther", &other).await;
    // every write of another user's group
    for (properties, cmdlet_name) in [
        (r#"{"Notes":"ZZ taken"}"#.to_owned(), "Set-Group"),
        (format!(r#"{{"Members":[{bob}]}}"#), "Update-DistributionGroupMember"),
        (r#"{"MemberJoinRestriction":"Closed"}"#.to_owned(), "Set-DistributionGroup"),
        (format!(r#"{{"ManagedBy":[{bob}]}}"#), "Set-DistributionGroup"),
        (r#"{"DisplayName":"ZZ taken"}"#.to_owned(), "Set-DistributionGroup"),
        (format!(r#"{{"GrantSendOnBehalfTo":[{bob}]}}"#), "Set-DistributionGroup"),
        (format!(r#"{{"SendAsPermissionsEnterprise":{{"Added":[{bob}]}}}}"#), "Add-ADPermission"),
    ] {
        let v = set("ZZecpcontrolsOther", &other, &properties).await;
        // the send-as list is only read for the `Enterprise` role; either way nothing may change
        if cmdlet_name != "Add-ADPermission" {
            assert_eq!(v["d"]["Cmdlets"], serde_json::json!([cmdlet_name]), "{properties} {v}");
            assert!(v["d"]["ErrorRecords"][0]["Message"].as_str().is_some_and(|m| m.contains("insufficient permissions")), "{properties} {v}");
        } else if v["d"]["Cmdlets"].as_array().unwrap().iter().any(|c| c == cmdlet_name) {
            assert!(!v["d"]["ErrorRecords"].as_array().unwrap().is_empty(), "{v}");
        }
    }
    assert_eq!(read("ZZecpcontrolsOther", &other).await, before);
    let v = svc(&e, &user, "MyGroups/OwnedGroups.svc/RemoveObjects", &format!(r#"{{"identities":[{}],"parameters":null}}"#, identity("ZZecpcontrolsOther", &other))).await.json();
    assert!(!v["d"]["ErrorRecords"].as_array().unwrap().is_empty(), "{v}");

    // her own group: the three cmdlets, then the row
    let v = set("ZZecpcontrolsOwn", &own, &format!(r#"{{"ReturnObjectType":1,"Notes":"ZZ changed","Members":[{bob}],"MailTip":"<b>ZZ</b>","MemberJoinRestriction":"Open"}}"#)).await;
    assert_eq!(v["d"]["ErrorRecords"], serde_json::json!([]), "{v}");
    assert_eq!(v["d"]["Cmdlets"], serde_json::json!(["Set-Group", "Update-DistributionGroupMember", "Set-DistributionGroup", "Get-Recipient"]), "{v}");
    assert_eq!(v["d"]["Output"][0]["DisplayName"], "ZZecpcontrolsOwn", "{v}");
    let g = read("ZZecpcontrolsOwn", &own).await;
    assert_eq!((g["Notes"].as_str(), g["MemberJoinRestriction"].as_str()), (Some("ZZ changed"), Some("Open")), "{g}");
    assert!(g["MailTip"].as_str().is_some_and(|t| t.contains("ZZ")), "{g}");
    assert_eq!(g["Members"].as_array().unwrap().len(), 1, "{g}");
    // `ReturnObjectType` 0: the whole object; nothing sent: no write
    let v = set("ZZecpcontrolsOwn", &own, "{}").await;
    assert_eq!((&v["d"]["Cmdlets"], v["d"]["Output"][0]["__type"].as_str()), (&serde_json::json!(["Get-DistributionGroup", "Get-Group"]), Some("DistributionGroup:ECP")), "{v}");
    // a group keeps an owner, and a refused step ends the call
    let v = set("ZZecpcontrolsOwn", &own, r#"{"ManagedBy":[]}"#).await;
    assert!(v["d"]["ErrorRecords"][0]["Message"].as_str().is_some_and(|m| m.contains("at least one owner")), "{v}");
    let v = set("ZZecpcontrolsOwn", &own, r#"{"Members":[{"RawIdentity":"ZZnobody"}],"MailTip":"ZZ no"}"#).await;
    assert_eq!(v["d"]["Cmdlets"], serde_json::json!(["Update-DistributionGroupMember"]), "{v}");
    // malformed members are a bad request, not a change
    for bad in [r#"{"Members":"x"}"#, r#"{"Members":[{}]}"#, r#"{"ModerationEnabled":null}"#, r#"{"ReturnObjectType":7}"#, "[]"] {
        let body = format!(r#"{{"identity":{},"properties":{bad}}}"#, identity("ZZecpcontrolsOwn", &own));
        assert_eq!(svc(&e, &user, "MyGroups/OwnedGroups.svc/SetObject", &body).await.status, StatusCode::INTERNAL_SERVER_ERROR, "{bad}");
    }

    // the same role with a write scope that reaches no group
    cmdlet(&e, &["Remove-ManagementRoleAssignment", "ZZecpcontrolsMDG", "-Confirm:$false"]).await;
    cmdlet(&e, &["New-ManagementRoleAssignment", "-Name", "ZZecpcontrolsMDG", "-Role", "MyDistributionGroups", "-User", "ZZecpcontrols", "-RecipientRelativeWriteScope", "None"]).await;
    let body = format!(r#"{{"identity":{},"properties":{{"Notes":"ZZ narrow"}}}}"#, identity("ZZecpcontrolsOwn", &own));
    let r = svc(&e, &user, "MyGroups/OwnedGroups.svc/SetObject", &body).await;
    let refused = r.status != StatusCode::OK || !r.json()["d"]["ErrorRecords"].as_array().unwrap().is_empty();
    assert!(refused, "{}", r.body());
    assert_eq!(read("ZZecpcontrolsOwn", &own).await["Notes"], "ZZ changed");
}

/// `EditDistributionGroup.aspx` for a user without the role (every control disabled or read only), against the lab page of such a user
/// (`analysis/raw/ecp-captures/g10-EditMyDG-own.body`): the disabled controls and the client bindings.
#[tokio::test]
async fn edit_owned_group_page_disables_like_the_lab() {
    let cap = "/srv/exchange/analysis/raw/ecp-captures/g10-EditMyDG-own.body";
    let Ok(want) = std::fs::read_to_string(cap) else { return };
    if !have_operator() {
        return;
    }
    let (mut e, user) = setup().await;
    let own = guid(&e, &user, "ZZecpcontrolsOwn").await;
    // the pages are rendered from the whole operator folder
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = \"{OPERATOR}\"\n", e._dir.path())).unwrap();
    e.state = AppState { config: Arc::new(config), store: e.state.store.clone(), tls: None };
    let path = format!("/ecp/MyGroups/EditDistributionGroup.aspx?id={own}");
    let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120 Safari/537.36";
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", &path, &[("cookie", &user), ("user-agent", ua)], Vec::new()))).await;
    let got = r.body();
    assert_eq!(r.status, StatusCode::OK, "{got}");
    let disabled = |s: &str| {
        s.split('<')
            .filter(|t| ["rbacDisabled", "aspNetDisabled", "disabled=\"disabled\"", "readonly=\"readonly\""].iter().any(|m| t.contains(m)))
            // the script handlers of a text area depend on the browser the page was asked for
            .map(|t| t.split('>').next().unwrap_or("").split(" style=").next().unwrap_or("").replace("\r\n", "").trim_end_matches(['/', ' ']).to_owned())
            // (their order in the tag, too)
            .map(|t| match t.find(" helpId=\"\"") {
                Some(i) if t.starts_with("textarea ") => t[..i].to_owned(),
                _ => t,
            })
            .collect::<Vec<_>>()
    };
    let (a, b) = (disabled(&got), disabled(&want));
    assert_eq!(a, b, "\n{}\n---\n{}", a.join("\n"), b.join("\n"));
    let bindings = |s: &str| s.split("new DataContractBinding(Object,").nth(1).and_then(|t| t.split(")})").next()).map(str::to_owned);
    assert_eq!(bindings(&got), bindings(&want));
}
