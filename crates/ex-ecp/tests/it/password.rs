//! The "change password" options page (`PersonalSettings/Password.aspx`, `PasswordService.xaml`) through the real `/ecp`
//! handler: `Set-Mailbox -OldPassword -NewPassword` of the signed-in user. See `analysis/117-ecp-controls-trace.md`.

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
const DDI: &str = "/ecp/DDI/DDIService.svc";

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|e| panic!("{e}: {}", self.body()))
    }
}

struct Site {
    state: AppState,
    _dir: tempfile::TempDir,
}

/// The operator's client files, when present (the pages need them; the services do not).
fn operator_dir() -> Option<std::path::PathBuf> {
    let p = std::path::PathBuf::from("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
    p.join("default.aspx").exists().then_some(p)
}

async fn site(client_dir: Option<std::path::PathBuf>) -> Site {
    let dir = tempfile::tempdir().unwrap();
    let ecp = client_dir.unwrap_or_else(|| {
        let e = dir.path().join("ecp");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("web.config"), "<configuration/>").unwrap();
        e
    });
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    for (a, n) in [("alice@example.test", "Alice"), ("bob@example.test", "Bob")] {
        store.create_account(a, n, Some(&hash)).await.unwrap();
    }
    Site { state: AppState { config: Arc::new(config), store, tls: None }, _dir: dir }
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

/// A logged-on user: the forms logon of OWA, then the canary of the first `/ecp` answer.
struct User {
    cookies: String,
    canary: String,
}

async fn login(s: &Site, who: &str) -> User {
    let body = format!("destination=%2Fecp%2F&flags=4&username={who}%40example.test&password=secret&forcedownlevel=0");
    let r = run(ex_owa::handle(s.state.clone(), request("POST", "/owa/auth.owa", &[("content-type", FORM)], body.into_bytes()))).await;
    assert_eq!(r.status, StatusCode::FOUND);
    let cookies = r.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).filter_map(|c| c.split(';').next()).filter(|c| !c.ends_with('=')).collect::<Vec<_>>().join("; ");
    let r = run(ex_ecp::handle(s.state.clone(), request("GET", "/ecp/error.aspx?cause=unexpected", &[("cookie", &cookies)], Vec::new()))).await;
    let c = r.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).find(|c| c.starts_with("msExchEcpCanary=")).expect("canary").to_owned();
    let canary = c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned();
    User { cookies, canary }
}

async fn svc(s: &Site, u: &User, path: &str, method: &str, body: &str) -> Resp {
    let h = [("cookie", u.cookies.as_str()), ("content-type", JSON), ("msExchEcpCanary", u.canary.as_str())];
    run(ex_ecp::handle(s.state.clone(), request("POST", &format!("{path}/{method}"), &h, body.as_bytes().to_vec()))).await
}

const SCHEMA: &str = "PasswordService";

async fn set(s: &Site, u: &User, old: Option<&str>, new: Option<&str>) -> serde_json::Value {
    let mut p = serde_json::Map::new();
    if let Some(o) = old {
        p.insert("PlainOldPassword".into(), o.into());
    }
    if let Some(n) = new {
        p.insert("PlainPassword".into(), n.into());
    }
    let got = svc(s, u, DDI, &format!("GetObject?schema={SCHEMA}"), "{\"identity\":null}").await.json();
    let body = serde_json::json!({"identity": got["d"]["Output"][0]["Identity"], "properties": {"Parameters": p}});
    svc(s, u, DDI, &format!("SetObject?schema={SCHEMA}"), &body.to_string()).await.json()
}

fn error(v: &serde_json::Value) -> Option<String> {
    v["d"]["ErrorRecords"].as_array()?.first()?["Message"].as_str().map(str::to_owned)
}

async fn can_log_in(s: &Site, password: &str) -> bool {
    let body = format!("destination=%2Fecp%2F&flags=4&username=alice%40example.test&password={password}&forcedownlevel=0");
    let r = run(ex_owa::handle(s.state.clone(), request("POST", "/owa/auth.owa", &[("content-type", FORM)], body.into_bytes()))).await;
    r.headers.get_all(header::SET_COOKIE).iter().any(|c| c.to_str().is_ok_and(|c| c.starts_with("cadata=") && !c.starts_with("cadata=;")))
}

#[tokio::test]
async fn a_user_changes_the_own_password_with_the_old_one() {
    let Some(dir) = operator_dir() else { return };
    let s = site(Some(dir)).await;
    let a = login(&s, "alice").await;
    let got = svc(&s, &a, DDI, &format!("GetObject?schema={SCHEMA}"), "{\"identity\":null}").await.json();
    let o = &got["d"]["Output"][0];
    assert_eq!(o["DomainUserName"], "EXAMPLE\\alice", "{got}");
    assert!(o.get("PlainPassword").is_none() && o.get("PlainOldPassword").is_none(), "{got}");

    // `ValidateParametersForChangingPassword`: one without the other
    let both = "In order to change a password both the OldPassword and NewPassword parameters are required.";
    assert_eq!(error(&set(&s, &a, None, Some("next-secret")).await).as_deref(), Some(both));
    assert_eq!(error(&set(&s, &a, Some("secret"), None).await).as_deref(), Some(both));
    assert_eq!(
        error(&set(&s, &a, Some("wrong"), Some("next-secret")).await).as_deref(),
        Some("The old password isn't correct. Please retype it. You have to type letters in passwords using the correct case.")
    );
    assert!(can_log_in(&s, "secret").await);
    assert_eq!(error(&set(&s, &a, Some("secret"), Some("next-secret")).await), None);
    assert!(can_log_in(&s, "next-secret").await);
    assert!(!can_log_in(&s, "secret").await);
}

/// The page itself for the signed-in user, and the two combined resource scripts it names.
#[tokio::test]
async fn the_password_page_and_its_scripts_are_served() {
    let Some(dir) = operator_dir() else { return };
    let s = site(Some(dir)).await;
    let a = login(&s, "alice").await;
    let get = async |path: &str| run(ex_ecp::handle(s.state.clone(), request("GET", path, &[("cookie", &a.cookies)], Vec::new()))).await;
    let page = get("/ecp/PersonalSettings/Password.aspx?showhelp=false").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body().contains("tbxOldPassword"), "{}", page.body());
    for resources in ["ResetPassword", "OWA"] {
        let r = get(&format!("/ecp/15.2.2562.57/scripts/js.axd?resources={resources}&v=15.2.2562.57&c=en-US")).await;
        assert_eq!(r.status, StatusCode::OK, "{resources}");
        assert!(r.bytes.len() > 100, "{resources}: {}", r.body());
    }
}
