//! `MailboxFolders.svc` through the real `/ecp` handler with a temp-dir store: an ordinary mailbox user sees and extends her own
//! folders only (`MyBaseOptions`, scope `Self`); see `analysis/112-ecp-options-trace.md` section 14.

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
const FOLDERS: &str = "/ecp/RulesEditor/MailboxFolders.svc";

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
    std::fs::read_to_string(format!("{LAB}/{name}.json")).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// What legitimately differs between the lab answer and ours: the folder ids, the display name of the lab user, the error help link
/// text of the lab (identical here), the lab's user name inside a message.
fn norm(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s.trim();
    while let Some(p) = rest.find("\"ID\":\"") {
        out.push_str(&rest[..p]);
        out.push_str("\"ID\":\"#\"");
        let after = &rest[p + 6..];
        let end = after.find('"').unwrap_or(after.len());
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out.replace("\"Name\":\"ZZr12d1\"", "\"Name\":\"#\"").replace("\"Name\":\"Alice\"", "\"Name\":\"#\"")
}

async fn get_list(s: &Site, u: &User, picker: u8) -> Resp {
    svc(s, u, FOLDERS, "GetList", &format!("{{\"filter\":{{\"FolderPickerType\":{picker}}},\"sort\":null}}")).await
}

fn child_names(v: &serde_json::Value) -> Vec<String> {
    v["Children"].as_array().map(|c| c.iter().map(|x| x["Name"].as_str().unwrap_or_default().to_owned()).collect()).unwrap_or_default()
}

#[tokio::test]
async fn the_folder_pickers_answer_like_the_lab() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let r = get_list(&s, &a, 0).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    assert_eq!(norm(&r.body()), norm(&lab_body("r12d-mailboxfolders-rules")), "RulesFolderPicker");
    let r = get_list(&s, &a, 1).await;
    assert_eq!(norm(&r.body()), norm(&lab_body("r12d-mailboxfolders-voicemail")), "VoiceMailFolderPicker");
    // a filter that is not there, a picker type the class does not know (lab: the faults of the original)
    let r = svc(&s, &a, FOLDERS, "GetList", "{\"filter\":null,\"sort\":null}").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.body().contains("Object reference not set to an instance of an object."), "{}", r.body());
    let r = get_list(&s, &a, 7).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.body().contains("Specified method is not supported."), "{}", r.body());
}

#[tokio::test]
async fn a_user_creates_a_folder_and_it_joins_the_tree_sorted() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let tree = get_list(&s, &a, 0).await.json()["d"]["Output"][0].clone();
    // the root is named after the user; the first four children are Inbox, Drafts, Sent Items, Deleted Items (`FoldersToShowFirst`)
    assert_eq!(tree["Name"], "Alice");
    let inbox = tree["Children"][0].clone();
    assert_eq!(inbox["Name"], "Inbox");
    assert_eq!(inbox["IsInboxFolder"], true);
    let parent = format!("alice@example.test:{}", inbox["ID"].as_str().unwrap());
    for name in ["ZZb", "ZZa"] {
        let r = svc(&s, &a, FOLDERS, "NewObject", &format!("{{\"properties\":{{\"Name\":\"{name}\",\"Parent\":{}}}}}", serde_json::json!(parent))).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body());
        if name == "ZZb" {
            assert_eq!(norm(&r.body()).replace("ZZb", "ZZn1"), norm(&lab_body("r12d-mailboxfolders-new-ok")), "NewObject");
        }
    }
    let r = svc(&s, &a, FOLDERS, "NewObject", &format!("{{\"properties\":{{\"Name\":\"ZZa\",\"Parent\":{}}}}}", serde_json::json!(parent))).await;
    assert_eq!(r.json()["d"]["ErrorRecords"][0]["Message"], "The folder name \"ZZa\" already exists. Choose a different name.");
    let tree = get_list(&s, &a, 0).await.json()["d"]["Output"][0].clone();
    assert_eq!(child_names(&tree["Children"][0]), ["ZZa", "ZZb"]);
    // the identity is the folder id with the mailbox of the caller: a bare id names a mailbox that does not exist (lab)
    let r = svc(&s, &a, FOLDERS, "NewObject", &format!("{{\"properties\":{{\"Name\":\"ZZq\",\"Parent\":{}}}}}", inbox["ID"])).await;
    let e = r.json()["d"]["ErrorRecords"][0]["Message"].as_str().unwrap().to_owned();
    assert!(e.starts_with("The specified mailbox \"") && e.ends_with("\" doesn't exist."), "{e}");
    let r = svc(&s, &a, FOLDERS, "NewObject", "{\"properties\":null}").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.body().contains("Parameter name: properties"));
}

#[tokio::test]
async fn a_user_sees_and_extends_only_her_own_folders() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let b = login(&s, "bob").await;
    let at = get_list(&s, &a, 0).await.json()["d"]["Output"][0].clone();
    let bt = get_list(&s, &b, 0).await.json()["d"]["Output"][0].clone();
    assert_eq!(at["Name"], "Alice");
    assert_eq!(bt["Name"], "Bob");
    assert_ne!(at["Children"][0]["ID"], bt["Children"][0]["ID"]);
    // alice gives bob's folder id with bob's address, or her own id with bob's address: out of her scope, as unknown as a missing mailbox
    for parent in [format!("bob@example.test:{}", bt["Children"][0]["ID"].as_str().unwrap()), "bob@example.test:\\Inbox".to_owned(), format!("alice@example.test:{}", bt["Children"][0]["ID"].as_str().unwrap())] {
        let r = svc(&s, &a, FOLDERS, "NewObject", &format!("{{\"properties\":{{\"Name\":\"ZZx\",\"Parent\":{}}}}}", serde_json::json!(parent))).await;
        let rec = r.json()["d"]["ErrorRecords"][0]["Message"].as_str().map(str::to_owned).unwrap_or_else(|| panic!("{}", r.body()));
        assert!(rec.contains("doesn't exist") || rec.contains("couldn't be found"), "{rec}");
    }
    assert!(child_names(&get_list(&s, &b, 0).await.json()["d"]["Output"][0]["Children"][0]).is_empty());
}

#[tokio::test]
async fn an_unknown_method_and_a_caller_without_a_session_are_refused() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    // `GetObject` is no operation of the service (lab: 404)
    let r = svc(&s, &a, FOLDERS, "GetObject", "{\"identity\":null}").await;
    assert_ne!(r.status, StatusCode::OK);
    let r = run(ex_ecp::handle(s.state.clone(), request("POST", &format!("{FOLDERS}/GetList"), &[("content-type", JSON)], b"{\"filter\":{\"FolderPickerType\":0}}".to_vec()))).await;
    assert_ne!(r.status, StatusCode::OK);
}
