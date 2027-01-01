//! The permission pages (`AdminRoleGroups.svc`, `RoleAssignmentPolicies.svc`, ...) through the real handler, as users with different
//! roles: nothing a role group's owner or the delegating assignments do not allow may change.

#![allow(dead_code)]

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



/// The operator's own page files (never committed): the pages need them.
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";

fn operator_present() -> bool {
    std::path::Path::new(OPERATOR).join("default.aspx").is_file()
}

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
    let ecp = std::path::PathBuf::from(OPERATOR);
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


async fn page(e: &Env, cookies: &str, path: &str) -> Resp {
    run(ex_ecp::handle(e.state.clone(), request("GET", path, &[("cookie", cookies)], Vec::new()))).await
}

fn pages(rg: &str, pol: &str) -> Vec<(&'static str, String)> {
    vec![
        ("AdminRoleGroups.slab", "/ecp/UsersGroups/AdminRoleGroups.slab".to_owned()),
        ("RoleAssignmentPolicies.slab", "/ecp/UsersGroups/RoleAssignmentPolicies.slab".to_owned()),
        ("NewAdminRoleGroup", "/ecp/UsersGroups/NewAdminRoleGroup.aspx?pwmcid=1".to_owned()),
        ("CopyAdminRoleGroup", format!("/ecp/UsersGroups/CopyAdminRoleGroup.aspx?pwmcid=1&id={rg}")),
        ("EditAdminRoleGroup", format!("/ecp/UsersGroups/EditAdminRoleGroup.aspx?pwmcid=1&id={rg}")),
        ("ViewAdminRoleGroupDetails", format!("/ecp/UsersGroups/ViewAdminRoleGroupDetails.aspx?pwmcid=1&id={rg}")),
        ("NewRoleAssignmentPolicy", "/ecp/UsersGroups/NewRoleAssignmentPolicy.aspx?pwmcid=1".to_owned()),
        ("EditRoleAssignmentPolicy", format!("/ecp/UsersGroups/EditRoleAssignmentPolicy.aspx?pwmcid=1&id={pol}")),
        ("ViewRoleAssignmentPolicy", format!("/ecp/UsersGroups/ViewRoleAssignmentPolicy.aspx?pwmcid=1&id={pol}")),
    ]
}

async fn ids(e: &Env, u: &Users) -> (String, String) {
    let rg = group_id(&svc(e, &u.admin, "AdminRoleGroups", "GetList", r#"{"filter":null,"sort":null}"#).await, "Organization Management");
    let pol = group_id(&svc(e, &u.admin, "RoleAssignmentPolicies", "GetList", r#"{"filter":null,"sort":null}"#).await, "Default Role Assignment Policy");
    (rg, pol)
}

/// The pages are guarded by the `<location>` rules of `UsersGroups/Web.config` and by their controls' `SetRoles`; a mailbox user
/// without the roles gets the "no access" page and not a byte of the pane, its roles or its groups.
#[tokio::test]
async fn a_user_without_roles_gets_none_of_the_permission_pages() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let (rg, pol) = ids(&e, &u).await;
    let before = shell(&e, &["Get-RoleGroupMember", "Organization Management"]).await;
    for (name, p) in pages(&rg, &pol) {
        let r = page(&e, &u.nobody, &p).await;
        assert_eq!(r.status.as_u16(), 403, "{name}");
        let b = r.body();
        assert!(!b.contains("PropertyPage") && !b.contains("propPane") && !b.contains("Help Desk") && !b.contains("MyContactInformation") && !b.contains("Organization Management"), "{name}: {b}");
    }
    assert_eq!(shell(&e, &["Get-RoleGroupMember", "Organization Management"]).await, before);
}

#[tokio::test]
async fn a_user_whose_roles_lack_the_cmdlet_of_the_page_is_refused() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    cmdlet(&e, &["New-RoleGroup", "ZZ-mr", "-Roles", "Mail Recipients", "-Members", "carol@example.test"]).await;
    let carol = login(&e.state, "carol@example.test").await;
    let r = page(&e, &carol, "/ecp/UsersGroups/NewAdminRoleGroup.aspx?pwmcid=1").await;
    assert_eq!(r.status.as_u16(), 403, "{}", r.body());
    assert_eq!(page(&e, &u.manager, "/ecp/UsersGroups/NewAdminRoleGroup.aspx?pwmcid=1").await.status.as_u16(), 200);
    let sp = shell(&e, &["Get-SecurityPrincipal", "-Types", "User"]).await;
    assert!(sp.contains("EXAMPLE\\Alice"), "{sp}");
    assert!(shell(&e, &["Get-ExchangeServer"]).await.contains("Mailbox"));
}

#[tokio::test]
async fn the_administrator_gets_the_pages_with_the_data_of_the_services() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let (rg, pol) = ids(&e, &u).await;
    for who in [&u.admin, &u.manager] {
        for (name, p) in pages(&rg, &pol) {
            let r = page(&e, who, &p).await;
            assert_eq!(r.status.as_u16(), 200, "{name}: {}", r.body());
            let b = r.body();
            if name.ends_with(".slab") {
                assert!(b.contains("ResultPanePlaceHolder") && !b.contains("Unsupported"), "{name}");
            } else if name.starts_with("New") {
                assert!(b.contains("$create(PropertyPage") && !b.contains("JsonResults"), "{name}");
            } else {
                assert!(b.contains("$create(PropertyPage") && b.contains("JsonResults"), "{name}");
            }
        }
    }
    // the copy starts from the role group's data: name "Copy of ...", no members
    let r = page(&e, &u.admin, &format!("/ecp/UsersGroups/CopyAdminRoleGroup.aspx?pwmcid=1&id={rg}")).await;
    let b = r.body();
    assert!(b.contains("Copy of Organization Management") && b.contains("\\\"Members\\\":[]"), "{}", &b[b.find("JsonResults").unwrap_or(0)..][..600.min(b.len())]);
    // a role holder gets the roles of the policy list through the page, as the service answers them
    let r = page(&e, &u.admin, &format!("/ecp/UsersGroups/ViewRoleAssignmentPolicy.aspx?pwmcid=1&id={pol}")).await;
    assert!(r.body().contains("ReadOnlyGroupedCheckBoxControl") && r.body().contains("MyBaseOptions"), "{}", r.body());
}

/// The query's `id` goes to the page as data: it cannot break out of the descriptor or the markup, and an object that does not exist makes
/// no page.
#[tokio::test]
async fn the_identity_of_the_query_is_data() {
    if !operator_present() {
        return;
    }
    let (e, u) = env().await;
    let evil = "%22%3E%3Cscript%3Ealert(1)%3C%2Fscript%3E";
    for p in [
        format!("/ecp/UsersGroups/ViewAdminRoleGroupDetails.aspx?pwmcid=1&id={evil}"),
        format!("/ecp/UsersGroups/CopyAdminRoleGroup.aspx?pwmcid=1&id={evil}"),
        format!("/ecp/UsersGroups/EditRoleAssignmentPolicy.aspx?pwmcid=1&id={evil}"),
        format!("/ecp/UsersGroups/ViewRoleAssignmentPolicy.aspx?pwmcid=1&id={evil}"),
        "/ecp/UsersGroups/EditRoleAssignmentPolicy.aspx?pwmcid=1".to_owned(),
        "/ecp/UsersGroups/ViewAdminRoleGroupDetails.aspx?pwmcid=1".to_owned(),
    ] {
        let r = page(&e, &u.admin, &p).await;
        assert!(!r.body().contains("<script>alert(1)"), "{p}: {}", r.body());
        assert!(!r.body().contains("alert(1)</script>"), "{p}");
    }
}

/// `GetObjectForNew` is no operation of the web service (the page calls it itself): the route answers like an unknown method, whoever asks.
#[tokio::test]
async fn get_object_for_new_is_not_a_web_operation() {
    let (e, u) = env().await;
    let oid = id("Organization Management");
    for who in [&u.admin, &u.manager, &u.nobody] {
        let r = svc(&e, who, "AdminRoleGroups", "GetObjectForNew", &format!("{{\"identity\":{oid}}}")).await;
        assert_eq!(r.status.as_u16(), 404, "{}", r.body());
        assert!(!r.body().contains("Copy of"), "{}", r.body());
    }
}
