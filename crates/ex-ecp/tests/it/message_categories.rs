//! `MessageCategories.svc` through the real `/ecp` handler with a temp-dir store, against the lab answers of `ZZr12dcat1`
//! (`analysis/live/ecp/bodies/r12d-messagecategories-*.json`): an ordinary mailbox user sees her own master categories only
//! (`MyBaseOptions`, scope `Self`); see `analysis/112-ecp-options-trace.md` section 17.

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
const CATS: &str = "/ecp/RulesEditor/MessageCategories.svc";

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

struct Site {
    state: AppState,
    _dir: tempfile::TempDir,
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
    Site {
        state: AppState {
            config: Arc::new(config),
            store,
            tls: None,
        },
        _dir: dir,
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

async fn run(h: impl std::future::Future<Output = axum::response::Response>) -> Resp {
    let (parts, body) = h.await.into_parts();
    Resp {
        status: parts.status,
        headers: parts.headers,
        bytes: axum::body::to_bytes(body, 64 << 20).await.unwrap().to_vec(),
    }
}

/// A logged-on user: the forms logon of OWA, then the canary of the first `/ecp` answer.
struct User {
    cookies: String,
    canary: String,
}

async fn login(s: &Site, who: &str) -> User {
    let body = format!(
        "destination=%2Fecp%2F&flags=4&username={who}%40example.test&password=secret&forcedownlevel=0"
    );
    let r = run(ex_owa::handle(
        s.state.clone(),
        request(
            "POST",
            "/owa/auth.owa",
            &[("content-type", FORM)],
            body.into_bytes(),
        ),
    ))
    .await;
    assert_eq!(r.status, StatusCode::FOUND);
    let cookies = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|c| c.split(';').next())
        .filter(|c| !c.ends_with('='))
        .collect::<Vec<_>>()
        .join("; ");
    let r = run(ex_ecp::handle(
        s.state.clone(),
        request(
            "GET",
            "/ecp/error.aspx?cause=unexpected",
            &[("cookie", &cookies)],
            Vec::new(),
        ),
    ))
    .await;
    let c = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|c| c.starts_with("msExchEcpCanary="))
        .expect("canary")
        .to_owned();
    let canary = c
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("msExchEcpCanary=")
        .to_owned();
    User { cookies, canary }
}

async fn svc(s: &Site, u: &User, path: &str, method: &str, body: &str) -> Resp {
    let h = [
        ("cookie", u.cookies.as_str()),
        ("content-type", JSON),
        ("msExchEcpCanary", u.canary.as_str()),
    ];
    run(ex_ecp::handle(
        s.state.clone(),
        request(
            "POST",
            &format!("{path}/{method}"),
            &h,
            body.as_bytes().to_vec(),
        ),
    ))
    .await
}

const LAB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../analysis/live/ecp/bodies");

fn lab_body(name: &str) -> String {
    std::fs::read_to_string(format!("{LAB}/r12d-messagecategories-{name}.json")).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The lab mailbox: three categories, one with a comma in the name and one with a duplicate name (the original skips both).
const LIST: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><categories xmlns=\"CategoryList.xsd\">\
<category name=\"ZZ Alpha\" color=\"1\" keyboardShortcut=\"0\" renameOnFirstUse=\"0\" guid=\"{11111111-2222-3333-4444-555555555501}\"/>\
<category name=\"zz beta, extra\" color=\"5\" guid=\"{11111111-2222-3333-4444-5555555555ff}\"/>\
<category name=\"zz beta\" color=\"5\" guid=\"{11111111-2222-3333-4444-555555555502}\"/>\
<category name=\"ZZ BETA\" color=\"6\" guid=\"{11111111-2222-3333-4444-555555555599}\"/>\
<category name=\"Mid category\" color=\"-1\" guid=\"{11111111-2222-3333-4444-555555555503}\"/></categories>";

/// Stores `xml` as alice's `CategoryList` user configuration, the message OWA and Outlook keep.
async fn seed(s: &Site, who: &str, xml: &str) {
    let id = s.state.store.account_by_address(who).await.unwrap().unwrap().id;
    let cal = s.state.store.folder_by_role(id, ex_store::FolderRole::Calendar).await.unwrap();
    let cfg = ex_store::userconfig::Stored { item: None, types: ex_store::userconfig::T_XML, dictionary: Vec::new(), xml: xml.as_bytes().to_vec(), binary: Vec::new(), rev: 0 };
    ex_store::userconfig::save(&s.state.store, id, &cal, "CategoryList", &cfg).await.unwrap();
}

async fn list(s: &Site, u: &User, body: &str) -> Resp {
    svc(s, u, CATS, "GetList", body).await
}

#[tokio::test]
async fn the_list_answers_like_the_lab() {
    let s = site(None).await;
    seed(&s, "alice@example.test", LIST).await;
    let a = login(&s, "alice").await;
    let b = login(&s, "bob").await;
    for (name, body) in [
        ("nullfilter-nullsort", r#"{"filter":null,"sort":null}"#),
        ("sort-displaytext-asc", r#"{"filter":{},"sort":{"Direction":0,"PropertyName":"DisplayText"}}"#),
        ("sort-value-desc", r#"{"filter":{},"sort":{"Direction":1,"PropertyName":"Value"}}"#),
        ("sort-lowercase-value", r#"{"filter":{},"sort":{"Direction":0,"PropertyName":"value"}}"#),
        ("sort-identity", r#"{"filter":{},"sort":{"Direction":0,"PropertyName":"Identity"}}"#),
        ("sort-empty", r#"{"filter":{},"sort":{"Direction":0,"PropertyName":""}}"#),
    ] {
        let r = list(&s, &a, body).await;
        assert_eq!(r.status, StatusCode::OK, "{name}: {}", r.body());
        assert_eq!(r.body().trim(), lab_body(name).trim(), "{name}");
    }
    // a mailbox without a stored list: the cmdlet does not seed the defaults (lab: an empty `Output`)
    let r = list(&s, &b, "{}").await;
    assert_eq!(r.body().trim(), lab_body("empty-store").trim());
    // a property the row type lacks is a fault of the service (lab)
    let r = list(&s, &a, r#"{"filter":{},"sort":{"Direction":0,"PropertyName":"Name"}}"#).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.body().contains("The server can't sort by the requested property."), "{}", r.body());
    // `GetObject` is no operation of the service
    let r = svc(&s, &a, CATS, "GetObject", "{}").await;
    assert_ne!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn a_user_sees_her_own_categories_only_and_a_user_without_the_role_none() {
    let s = site(None).await;
    seed(&s, "alice@example.test", LIST).await;
    seed(&s, "bob@example.test", "<categories xmlns=\"CategoryList.xsd\"><category name=\"Bob secret\" color=\"2\" guid=\"{aaaaaaaa-2222-3333-4444-555555555501}\"/></categories>").await;
    let a = login(&s, "alice").await;
    let b = login(&s, "bob").await;
    let r = list(&s, &a, "{}").await;
    assert!(!r.body().contains("Bob secret") && r.body().contains("ZZ Alpha"), "{}", r.body());
    let r = list(&s, &b, "{}").await;
    assert!(r.body().contains("Bob secret") && !r.body().contains("ZZ Alpha"), "{}", r.body());
    // the request cannot name another mailbox: the filter has no members
    let r = list(&s, &b, r#"{"filter":{"Mailbox":"alice@example.test","Identity":"alice@example.test\\x"},"sort":null}"#).await;
    assert!(!r.body().contains("ZZ Alpha"), "{}", r.body());
    // no session
    let r = run(ex_ecp::handle(s.state.clone(), request("POST", &format!("{CATS}/GetList"), &[("content-type", JSON)], b"{}".to_vec()))).await;
    assert_ne!(r.status, StatusCode::OK);
    // a user whose `MyBaseOptions` assignment is gone gets the denied fault and no data
    let env = ex_directory::shell::Env {
        hostname: HOST.into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: s.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    let name = "MyBaseOptions-Default Role Assignment Policy".to_owned();
    ex_directory::shell::run(&s.state.store, &env, &["Remove-ManagementRoleAssignment".to_owned(), name, "-Confirm:$false".to_owned()], &mut out, &mut err).await.unwrap();
    let r = list(&s, &a, "{}").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body());
    assert!(r.body().contains("CmdletAccessDeniedException") && !r.body().contains("ZZ Alpha"), "{}", r.body());
}
