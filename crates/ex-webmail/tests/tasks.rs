//! The To Do endpoints (`/me/todo/...`) through the real request handler with a temp-dir store.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};
use chrono::{Duration, Utc};
use ex_core::Config;
use ex_http::AppState;
use ex_store::{Flags, FolderRole, Store};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Env {
    _dir: tempfile::TempDir,
    app: Router,
    store: Store,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {:?}\n[webmail]\nenabled = true\n", data)).unwrap();
    let store = Store::open(&data).await.unwrap();
    store.create_account("alice@example.com", "Alice Example", Some(&ex_auth::hash_password("alice-pw"))).await.unwrap();
    store.create_account("bob@example.com", "Bob Example", Some(&ex_auth::hash_password("bob-pw"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    async fn h(State(s): State<AppState>, req: Request) -> Response {
        ex_webmail::handle(s, req).await
    }
    Env { _dir: dir, app: Router::new().fallback(h).with_state(state), store }
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A signed-in user: the cookie and the CSRF token.
struct User {
    cookie: String,
    csrf: String,
}

async fn raw(env: &Env, method: Method, uri: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut b = Request::builder().method(method).uri(uri).header("host", "mail.example.com");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = env.app.clone().oneshot(b.body(Body::from(body.to_owned())).unwrap()).await.unwrap();
    let (parts, body) = resp.into_parts();
    Resp { status: parts.status, headers: parts.headers, body: body.collect().await.unwrap().to_bytes().to_vec() }
}

async fn login(env: &Env, user: &str, pw: &str) -> User {
    let body = json!({ "username": user, "password": pw }).to_string();
    let r = raw(env, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let cookie = r.headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    User { cookie, csrf: r.json()["csrfToken"].as_str().unwrap().to_owned() }
}

impl User {
    async fn call(&self, env: &Env, method: Method, path: &str, body: Option<Value>, extra: &[(&str, &str)]) -> Resp {
        let mut h: Vec<(&str, &str)> = vec![("cookie", &self.cookie), ("x-csrf-token", &self.csrf), ("content-type", "application/json")];
        h.extend_from_slice(extra);
        raw(env, method, &format!("/mail/api/v1{path}"), &h, &body.map(|b| b.to_string()).unwrap_or_default()).await
    }
    async fn get(&self, env: &Env, path: &str) -> Resp {
        self.call(env, Method::GET, path, None, &[]).await
    }
    async fn ok(&self, env: &Env, method: Method, path: &str, body: Option<Value>) -> Value {
        let r = self.call(env, method.clone(), path, body, &[]).await;
        assert!(r.status.is_success(), "{method} {path}: {} {}", r.status, r.text());
        if r.body.is_empty() { Value::Null } else { r.json() }
    }
}

fn day(days: i64) -> String {
    (Utc::now() + Duration::days(days)).format("%Y-%m-%d").to_string()
}

#[tokio::test]
async fn lists_tasks_and_flagged_email() {
    let env = env().await;
    // Unauthenticated and CSRF-less calls are refused.
    assert_eq!(raw(&env, Method::GET, "/mail/api/v1/me/todo/lists", &[], "").await.status, StatusCode::UNAUTHORIZED);
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let r = raw(&env, Method::POST, "/mail/api/v1/me/todo/lists", &[("cookie", &alice.cookie), ("content-type", "application/json")], "{}").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let lists = alice.ok(&env, Method::GET, "/me/todo/lists", None).await;
    let names: Vec<&str> = lists["value"].as_array().unwrap().iter().map(|l| l["wellknownListName"].as_str().unwrap()).collect();
    assert_eq!(names, ["defaultList", "flaggedEmails"]);
    let default = lists["value"][0]["id"].as_str().unwrap().to_owned();

    // A user list: create, duplicate, rename, delete.
    let made = alice.ok(&env, Method::POST, "/me/todo/lists", Some(json!({"displayName": "Groceries"}))).await;
    let lid = made["id"].as_str().unwrap().to_owned();
    let dup = alice.call(&env, Method::POST, "/me/todo/lists", Some(json!({"displayName": "groceries"})), &[]).await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    assert_eq!(alice.call(&env, Method::POST, "/me/todo/lists", Some(json!({"displayName": " "})), &[]).await.status, StatusCode::BAD_REQUEST);
    let renamed = alice.ok(&env, Method::PATCH, &format!("/me/todo/lists/{lid}"), Some(json!({"displayName": "Shopping"}))).await;
    assert_eq!(renamed["displayName"], "Shopping");
    assert_eq!(alice.call(&env, Method::DELETE, &format!("/me/todo/lists/{default}"), None, &[]).await.status, StatusCode::FORBIDDEN);

    // Tasks.
    let due = format!("{}T00:00:00", day(3));
    let t = alice.ok(&env, Method::POST, &format!("/me/todo/lists/{lid}/tasks"), Some(json!({
        "title": "Buy milk", "importance": "high", "dueDateTime": {"dateTime": due, "timeZone": "UTC"},
        "body": {"content": "2 litres", "contentType": "text"}, "categories": ["Errand"], "repeat": "weekly"
    }))).await;
    let tid = t["id"].as_str().unwrap().to_owned();
    assert_eq!(t["status"], "notStarted");
    assert_eq!(t["importance"], "high");
    assert_eq!(t["repeat"], "weekly");
    assert_eq!(t["body"]["content"], "2 litres");
    assert_eq!(t["categories"][0], "Errand");
    // The typed task the other protocols read.
    let acct = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let item = env.store.item(acct.id, tid.parse().unwrap()).await.unwrap();
    assert_eq!(item.item_class, "IPM.Task");
    assert!(ex_pim::Task::from_props(&item.props).recurrence.is_some());

    // Malformed input is refused.
    for bad in [json!({"title": 5}), json!({"title": "x", "importance": "urgent"}), json!({"title": "x", "dueDateTime": "tomorrow"}), json!({"title": "x", "repeat": "daily"}), json!({"title": ""})] {
        let r = alice.call(&env, Method::POST, &format!("/me/todo/lists/{lid}/tasks"), Some(bad.clone()), &[]).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(alice.get(&env, "/me/todo/lists/9999999/tasks").await.status, StatusCode::NOT_FOUND);

    // Completing a recurring task leaves a completed copy and moves the master on.
    let done = alice.ok(&env, Method::PATCH, &format!("/me/todo/lists/{lid}/tasks/{tid}"), Some(json!({"status": "completed"}))).await;
    assert_eq!(done["status"], "notStarted", "the master advanced");
    let all = alice.ok(&env, Method::GET, &format!("/me/todo/lists/{lid}/tasks"), None).await;
    let statuses: Vec<&str> = all["value"].as_array().unwrap().iter().map(|t| t["status"].as_str().unwrap()).collect();
    assert_eq!(all["@odata.count"], 2);
    assert!(statuses.contains(&"completed") && statuses.contains(&"notStarted"), "{statuses:?}");
    assert_eq!(alice.ok(&env, Method::GET, "/me/todo/tasks", None).await["@odata.count"], 2);

    // A plain task: complete, reopen, edit, delete.
    let p = alice.ok(&env, Method::POST, &format!("/me/todo/lists/{default}/tasks"), Some(json!({"title": "Call"}))).await;
    let pid = p["id"].as_str().unwrap().to_owned();
    let c = alice.ok(&env, Method::PATCH, &format!("/me/todo/lists/{default}/tasks/{pid}"), Some(json!({"status": "completed"}))).await;
    assert_eq!(c["status"], "completed");
    assert!(c["completedDateTime"].is_object());
    let o = alice.ok(&env, Method::PATCH, &format!("/me/todo/lists/{default}/tasks/{pid}"), Some(json!({"status": "notStarted", "title": "Call Bob"}))).await;
    assert_eq!((o["status"].as_str(), o["title"].as_str()), (Some("notStarted"), Some("Call Bob")));
    // A task is only reachable through its own list.
    assert_eq!(alice.get(&env, &format!("/me/todo/lists/{lid}/tasks/{pid}")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(alice.call(&env, Method::DELETE, &format!("/me/todo/lists/{default}/tasks/{pid}"), None, &[]).await.status, StatusCode::NO_CONTENT);
    assert_eq!(alice.get(&env, &format!("/me/todo/lists/{default}/tasks/{pid}")).await.status, StatusCode::NOT_FOUND);

    // Another account sees none of it.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(bob.get(&env, &format!("/me/todo/lists/{lid}/tasks")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.ok(&env, Method::GET, "/me/todo/tasks", None).await["@odata.count"], 0);

    // Flagged email.
    let inbox = env.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let raw_msg = b"From: bob@example.com\r\nTo: alice@example.com\r\nSubject: Follow up\r\nMessage-ID: <f1@example.com>\r\n\r\nhello\r\n";
    let msg = env.store.append_message(acct.id, inbox.id, raw_msg, Flags::default(), &[], None).await.unwrap();
    let mid = msg.id.to_string();
    alice.ok(&env, Method::PATCH, &format!("/me/messages/{mid}"), Some(json!({"flag": {"flagStatus": "flagged"}}))).await;
    let fl = alice.ok(&env, Method::GET, "/me/todo/lists/flagged/tasks", None).await;
    assert_eq!(fl["value"][0]["title"], "Follow up");
    assert_eq!(fl["value"][0]["linkedResources"][0]["externalId"], mid);
    let l = alice.ok(&env, Method::GET, "/me/todo/lists", None).await;
    assert_eq!(l["value"].as_array().unwrap().last().unwrap()["openTaskCount"], 1);
    let c = alice.ok(&env, Method::PATCH, &format!("/me/todo/lists/flagged/tasks/{mid}"), Some(json!({"status": "completed"}))).await;
    assert_eq!(c["status"], "completed");
    let m = alice.ok(&env, Method::GET, &format!("/me/messages/{mid}"), None).await;
    assert_eq!(m["flag"]["flagStatus"], "complete");
    assert!(alice.ok(&env, Method::GET, "/me/todo/lists/flagged/tasks", None).await["value"].as_array().unwrap().is_empty());
    assert_eq!(alice.call(&env, Method::POST, "/me/todo/lists/flagged/tasks", Some(json!({"title": "x"})), &[]).await.status, StatusCode::BAD_REQUEST);

    // Deleting a list moves it to Deleted Items; its tasks leave the To Do lists.
    assert_eq!(alice.call(&env, Method::DELETE, &format!("/me/todo/lists/{lid}"), None, &[]).await.status, StatusCode::NO_CONTENT);
    assert_eq!(alice.ok(&env, Method::GET, "/me/todo/tasks", None).await["@odata.count"], 0);
}

/// "Create task" from a message: the message travels with the task as a `message/rfc822` attachment (Outlook's drag of a
/// message onto Tasks); the attachments are listed, read back byte for byte and bounded.
#[tokio::test]
async fn task_attachments_carry_a_message() {
    use base64::Engine as _;
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let lists = alice.ok(&env, Method::GET, "/me/todo/lists", None).await;
    let default = lists["value"][0]["id"].as_str().unwrap().to_owned();
    let t = alice.ok(&env, Method::POST, &format!("/me/todo/lists/{default}/tasks"), Some(json!({"title": "Reply to Carol"}))).await;
    let tid = t["id"].as_str().unwrap().to_owned();
    assert_eq!(t["hasAttachments"], false);
    let base = format!("/me/todo/lists/{default}/tasks/{tid}/attachments");
    assert_eq!(alice.ok(&env, Method::GET, &base, None).await["value"].as_array().unwrap().len(), 0);

    let eml = b"From: Carol <carol@example.net>\r\nTo: alice@example.com\r\nSubject: Lunch?\r\n\r\nNoon?\r\n";
    let made = alice
        .ok(&env, Method::POST, &base, Some(json!({"@odata.type": "#microsoft.graph.taskFileAttachment", "name": "Lunch?.eml", "contentType": "message/rfc822", "contentBytes": base64::engine::general_purpose::STANDARD.encode(eml)})))
        .await;
    assert_eq!(made["name"], "Lunch?.eml");
    assert_eq!(made["contentType"], "message/rfc822");
    assert_eq!(made["size"], eml.len());
    let aid = made["id"].as_str().unwrap().to_owned();
    let list = alice.ok(&env, Method::GET, &base, None).await;
    assert_eq!(list["value"][0]["id"], aid.as_str());
    assert!(list["value"][0].get("contentBytes").is_none());
    assert_eq!(alice.ok(&env, Method::GET, &format!("/me/todo/lists/{default}/tasks/{tid}"), None).await["hasAttachments"], true);
    let one = alice.ok(&env, Method::GET, &format!("{base}/{aid}"), None).await;
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(one["contentBytes"].as_str().unwrap()).unwrap(), eml);
    let raw = alice.call(&env, Method::GET, &format!("{base}/{aid}/$value"), None, &[]).await;
    assert_eq!(raw.status, StatusCode::OK);
    assert_eq!(raw.body, eml);
    assert_eq!(raw.headers["content-type"], "message/rfc822");
    assert!(raw.headers["content-disposition"].to_str().unwrap().starts_with("attachment;"));

    // Bounds and errors.
    assert_eq!(alice.call(&env, Method::POST, &base, Some(json!({"name": "x", "contentBytes": "!!!"})), &[]).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.call(&env, Method::POST, &base, Some(json!({"name": "x"})), &[]).await.status, StatusCode::BAD_REQUEST);
    let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 9 << 20]);
    assert_eq!(alice.call(&env, Method::POST, &base, Some(json!({"name": "big", "contentBytes": big})), &[]).await.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(alice.call(&env, Method::GET, &format!("{base}/999"), None, &[]).await.status, StatusCode::NOT_FOUND);
    // Another user cannot reach it.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(bob.call(&env, Method::GET, &base, None, &[]).await.status, StatusCode::NOT_FOUND);
}
