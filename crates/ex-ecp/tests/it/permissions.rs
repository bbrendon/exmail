//! The permissions services (`AdminRoleGroups.svc`, `RoleAssignmentPolicies.svc`, ...) through the real handler, as users with different
//! roles: nothing a role group's owner or the delegating assignments do not allow may change.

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


#[allow(dead_code)]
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


struct Users {
    admin: String,
    manager: String,
    nobody: String,
}

async fn env() -> (Env, Users) {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(&ecp).unwrap();
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    for (a, n) in [("alice@example.test", "Alice"), ("bob@example.test", "Bob"), ("carol@example.test", "Carol")] {
        store.create_account(a, n, Some(&hash)).await.unwrap();
    }
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut e = Env { state, _dir: dir, admin: String::new(), user: String::new() };
    cmdlet(&e, &["Add-RoleGroupMember", "Organization Management", "-Member", "alice@example.test"]).await;
    // bob holds the Role Management role through a custom group (he is not in Organization Management)
    cmdlet(&e, &["New-RoleGroup", "ZZ-rm", "-Roles", "Role Management", "-Members", "bob@example.test"]).await;
    let u = Users { admin: login(&e.state, "alice@example.test").await, manager: login(&e.state, "bob@example.test").await, nobody: login(&e.state, "carol@example.test").await };
    e.admin = u.admin.clone();
    (e, u)
}

async fn canary(e: &Env, cookies: &str) -> String {
    let r = run(ex_ecp::handle(e.state.clone(), request("GET", "/ecp/error.aspx?cause=unexpected", &[("cookie", cookies)], Vec::new()))).await;
    let c = r.set_cookies().into_iter().find(|c| c.starts_with("msExchEcpCanary=")).expect("canary");
    c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned()
}

async fn svc(e: &Env, cookies: &str, service: &str, method: &str, body: &str) -> Resp {
    let c = canary(e, cookies).await;
    let all = format!("{cookies}; msExchEcpCanary={c}");
    let path = format!("/ecp/UsersGroups/{service}.svc/{method}?msExchEcpCanary={c}");
    run(ex_ecp::handle(e.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await
}

/// The role groups as the shell shows them: `name -> members text`.
async fn shell(e: &Env, line: &[&str]) -> String {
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
    String::from_utf8(out).unwrap()
}

fn id(raw: &str) -> String {
    format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"x\",\"RawIdentity\":\"{raw}\"}}")
}

fn errors(r: &Resp) -> Vec<String> {
    r.json()["d"]["ErrorRecords"].as_array().map(|a| a.iter().map(|e| e["Message"].as_str().unwrap().to_owned()).collect()).unwrap_or_default()
}

/// The `RawIdentity` of the group `name` in a list answer.
fn group_id(list: &Resp, name: &str) -> String {
    list.json()["d"]["Output"].as_array().unwrap().iter().find(|r| r["Name"] == name).unwrap_or_else(|| panic!("{name} in {}", list.body()))["Identity"]["RawIdentity"].as_str().unwrap().to_owned()
}

const NOT_MANAGER: &str = "You don't have sufficient permissions. This operation can only be performed by a manager of the group.";

#[tokio::test]
async fn a_user_without_roles_is_refused_by_every_service_method() {
    let (e, u) = env().await;
    let before = shell(&e, &["Get-RoleGroupMember", "Organization Management"]).await;
    let oid = id("Organization Management");
    for (service, method, body) in [
        ("AdminRoleGroups", "GetList", r#"{"filter":null,"sort":null}"#.to_owned()),
        ("AdminRoleGroups", "GetObject", format!("{{\"identity\":{oid}}}")),
        ("AdminRoleGroups", "NewObject", r#"{"properties":{"Name":"ZZ-evil","Roles":[],"Members":[]}}"#.to_owned()),
        ("AdminRoleGroups", "SetObject", format!("{{\"identity\":{oid},\"properties\":{{\"Members\":[{}]}}}}", id("carol@example.test"))),
        ("AdminRoleGroups", "RemoveObjects", format!("{{\"identities\":[{oid}],\"parameters\":null}}")),
        ("ViewAdminRoleGroups", "GetObject", format!("{{\"identity\":{oid}}}")),
        ("ManagementRoles", "GetList", r#"{"filter":null,"sort":null}"#.to_owned()),
        ("EndUserRoles", "GetList", r#"{"filter":null,"sort":null}"#.to_owned()),
        ("ManagementScopes", "GetList", r#"{"filter":null,"sort":null}"#.to_owned()),
        ("RoleAssignmentPolicies", "GetList", r#"{"filter":null,"sort":null}"#.to_owned()),
        ("RoleAssignmentPolicies", "NewObject", r#"{"properties":{"Name":"ZZ-evil"}}"#.to_owned()),
        ("RoleAssignmentPolicies", "SetObject", format!("{{\"identity\":{},\"properties\":{{\"Description\":\"x\"}}}}", id("Default Role Assignment Policy"))),
        ("RoleAssignmentPolicies", "RemoveObjects", format!("{{\"identities\":[{}],\"parameters\":null}}", id("Default Role Assignment Policy"))),
    ] {
        let r = svc(&e, &u.nobody, service, method, &body).await;
        assert_eq!(r.status.as_u16(), 500, "{service}.{method}: {}", r.body());
        assert!(r.h("jsonerror") == "true" && !r.body().contains("\"Output\""), "{service}.{method}: {}", r.body());
    }
    assert_eq!(shell(&e, &["Get-RoleGroupMember", "Organization Management"]).await, before);
    assert!(!shell(&e, &["Get-RoleGroup"]).await.contains("ZZ-evil"));
    assert!(!shell(&e, &["Get-RoleAssignmentPolicy"]).await.contains("ZZ-evil"));
}

#[tokio::test]
async fn a_role_manager_cannot_put_himself_in_organization_management() {
    let (e, u) = env().await;
    let list = svc(&e, &u.admin, "AdminRoleGroups", "GetList", r#"{"filter":null,"sort":null}"#).await;
    let om = group_id(&list, "Organization Management");
    let before = shell(&e, &["Get-RoleGroupMember", "Organization Management"]).await;
    // bob has the Role Management role (the service runs), but is not an owner of the group
    let body = format!("{{\"identity\":{},\"properties\":{{\"Members\":[{},{}]}}}}", id(&om), id("alice@example.test"), id("bob@example.test"));
    let r = svc(&e, &u.manager, "AdminRoleGroups", "SetObject", &body).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    assert_eq!(errors(&r), vec![NOT_MANAGER.to_owned()], "{}", r.body());
    assert_eq!(shell(&e, &["Get-RoleGroupMember", "Organization Management"]).await, before);
    // nor can he take the group over, or delete it
    let r = svc(&e, &u.manager, "AdminRoleGroups", "RemoveObjects", &format!("{{\"identities\":[{}],\"parameters\":null}}", id(&om))).await;
    assert!(!errors(&r).is_empty(), "{}", r.body());
    // a new group with a role he does not delegate is refused and not created
    let roles = svc(&e, &u.manager, "ManagementRoles", "GetList", r#"{"filter":null,"sort":null}"#).await;
    let mail = roles.json()["d"]["Output"].as_array().unwrap().iter().find(|r| r["Name"] == "Mail Recipients").unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let body = format!("{{\"properties\":{{\"Name\":\"ZZ-grab\",\"Roles\":[{}],\"Members\":[{}]}}}}", id(&mail), id("bob@example.test"));
    let r = svc(&e, &u.manager, "AdminRoleGroups", "NewObject", &body).await;
    assert!(errors(&r).iter().any(|m| m.contains("delegating role assignment")), "{}", r.body());
    assert!(!shell(&e, &["Get-RoleGroup"]).await.contains("ZZ-grab"));
    // the administrator may
    let body = format!("{{\"identity\":{},\"properties\":{{\"Members\":[{},{}]}}}}", id(&om), id("alice@example.test"), id("carol@example.test"));
    let r = svc(&e, &u.admin, "AdminRoleGroups", "SetObject", &body).await;
    assert!(errors(&r).is_empty(), "{}", r.body());
    assert!(shell(&e, &["Get-RoleGroupMember", "Organization Management"]).await.contains("Carol"));
}

#[tokio::test]
async fn the_owner_of_a_group_changes_it_and_a_role_holder_who_is_not_an_owner_does_not() {
    let (e, u) = env().await;
    // alice creates a group through the service: she and Organization Management own it, bob does not
    let roles = svc(&e, &u.admin, "ManagementRoles", "GetList", r#"{"filter":null,"sort":null}"#).await;
    let mail = roles.json()["d"]["Output"].as_array().unwrap().iter().find(|r| r["Name"] == "Mail Recipients").unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let r = svc(&e, &u.admin, "AdminRoleGroups", "NewObject", &format!("{{\"properties\":{{\"Name\":\"ZZ-own\",\"Roles\":[{}]}}}}", id(&mail))).await;
    assert!(errors(&r).is_empty(), "{}", r.body());
    let list = svc(&e, &u.admin, "AdminRoleGroups", "GetList", r#"{"filter":{"SearchText":"ZZ-own"},"sort":null}"#).await;
    let gid = group_id(&list, "ZZ-own");
    let add = |who: &str| format!("{{\"identity\":{},\"properties\":{{\"Members\":[{}]}}}}", id(&gid), id(who));
    let r = svc(&e, &u.manager, "AdminRoleGroups", "SetObject", &add("bob@example.test")).await;
    assert_eq!(errors(&r), vec![NOT_MANAGER.to_owned()], "{}", r.body());
    assert!(!shell(&e, &["Get-RoleGroupMember", "ZZ-own"]).await.contains("Bob"));
    let r = svc(&e, &u.admin, "AdminRoleGroups", "SetObject", &add("carol@example.test")).await;
    assert!(errors(&r).is_empty(), "{}", r.body());
    assert!(shell(&e, &["Get-RoleGroupMember", "ZZ-own"]).await.contains("Carol"));
    // the owner list is the one the cmdlet shows
    assert!(shell(&e, &["Get-RoleGroup", "ZZ-own", "--fl", "ManagedBy"]).await.contains("Alice"));
    // the role of the group changes only through the owner's delegating assignments: carol cannot take roles away
    let r = svc(&e, &u.nobody, "AdminRoleGroups", "SetObject", &add("carol@example.test")).await;
    assert_eq!(r.status.as_u16(), 500);
}

#[tokio::test]
async fn the_permissions_slabs_and_the_owa_policy_page_are_refused_like_a_missing_role() {
    // There are no `Get-OwaMailboxPolicy` cmdlets and OWA reads no such policy: its slab needs a role nobody holds.
    let (e, u) = env().await;
    for who in [&u.admin, &u.nobody] {
        let r = run(ex_ecp::handle(e.state.clone(), request("GET", "/ecp/OwaMailboxPolicy/OwaMailboxPolicy.slab", &[("cookie", who)], Vec::new()))).await;
        assert!(r.status.as_u16() == 403 || r.status.as_u16() == 404, "{}: {}", r.status, r.body());
    }
}
