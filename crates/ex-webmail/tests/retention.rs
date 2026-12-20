//! Assign policy (`retentionPolicy` of messages and folders) through the real request handler with a temp-dir store.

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
    #[allow(dead_code)]
    async fn get(&self, env: &Env, path: &str) -> Resp {
        self.call(env, Method::GET, path, None, &[]).await
    }
    async fn ok(&self, env: &Env, method: Method, path: &str, body: Option<Value>) -> Value {
        let r = self.call(env, method.clone(), path, body, &[]).await;
        assert!(r.status.is_success(), "{method} {path}: {} {}", r.status, r.text());
        if r.body.is_empty() { Value::Null } else { r.json() }
    }
}


use ex_store::mrm::{MrmConfig, StoreContent, StoreTag, flags};
use uuid::Uuid;

fn tag(name: &str, kind: &str, days: f64, archive: bool, visible: bool) -> StoreTag {
    let id = Uuid::new_v4();
    StoreTag {
        object_guid: Uuid::new_v4(),
        retention_id: id,
        name: name.to_owned(),
        comment: String::new(),
        kind: kind.to_owned(),
        is_archive: archive,
        default_archive: false,
        must_display_comment: false,
        is_visible: visible,
        opted_into: false,
        localized_names: vec![],
        localized_comments: vec![],
        content: vec![StoreContent { guid: Uuid::new_v4(), age_days: days, message_class: "*".into(), action: if archive { "MoveToArchive" } else { "DeleteAndAllowRecovery" }.into() }],
    }
}

/// "Assign policy" of a message and a folder: the tags of the mailbox's `MRM` configuration, Exchange's validation
/// (`RetentionTagPropertyBase.SetProperty`) and the properties `PolicyTagHelper` writes.
#[tokio::test]
async fn assign_policy_to_a_message_and_a_folder() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let acct = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let inbox = env.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let raw = b"From: Carol <carol@example.net>\r\nTo: alice@example.com\r\nSubject: Keep\r\nMessage-ID: <k@example.net>\r\n\r\nBody\r\n";
    let item = env.store.append_message(acct.id, inbox.id, raw, Flags::default(), &[], Some(Utc::now() - Duration::days(10))).await.unwrap();
    let id = item.id.to_string();

    // No retention policy yet: the list is empty and a tag is unknown.
    assert_eq!(alice.ok(&env, Method::GET, "/me/settings/retentionPolicies", None).await["value"].as_array().unwrap().len(), 0);
    let keep = tag("1 Year Delete", "Personal", 365.0, false, true);
    let r = alice.call(&env, Method::POST, &format!("/me/messages/{id}/retentionPolicy"), Some(json!({"retentionId": keep.retention_id.to_string()})), &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"]["code"], "ErrorInvalidRetentionTagNone");

    let archive = tag("1 Month Archive", "Personal", 30.0, true, true);
    let hidden = tag("Hidden", "Personal", 5.0, false, false);
    env.store.set_mrm_config(acct.id, &MrmConfig { tags: vec![keep.clone(), archive.clone(), hidden.clone()], ..Default::default() }).await.unwrap();
    let list = alice.ok(&env, Method::GET, "/me/settings/retentionPolicies", None).await;
    let names: Vec<&str> = list["value"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["1 Year Delete", "1 Month Archive"]);

    // The item has no tag; assigning one writes PolicyTag, RetentionPeriod, StartDateEtc and RetentionDate.
    let base = format!("/me/messages/{id}/retentionPolicy");
    assert_eq!(alice.ok(&env, Method::GET, &base, None).await, json!({"id": null, "isExplicit": false}));
    let set = alice.ok(&env, Method::POST, &base, Some(json!({"retentionId": keep.retention_id.to_string()}))).await;
    assert_eq!(set, json!({"id": keep.retention_id.to_string(), "isExplicit": true}));
    let p = env.store.item_retention(acct.id, item.id).await.unwrap();
    assert_eq!(p.policy_tag, Some(keep.retention_id));
    assert_eq!(p.period, Some(365));
    let (days, start) = p.start_date_etc.unwrap();
    assert_eq!(days, 365);
    assert_eq!(start.unwrap().timestamp(), item.received_at.timestamp());
    assert_eq!(p.retention_date.unwrap().timestamp(), start.unwrap().timestamp() + 365 * 86_400);

    // Archive tags and invisible tags are refused with Exchange's error codes; "Use parent folder policy" clears.
    let code = |r: &Resp| r.json()["error"]["code"].as_str().unwrap().to_owned();
    let r = alice.call(&env, Method::POST, &base, Some(json!({"retentionId": archive.retention_id.to_string()})), &[]).await;
    assert_eq!((r.status, code(&r).as_str()), (StatusCode::BAD_REQUEST, "ErrorInvalidRetentionTagTypeMismatch"));
    let r = alice.call(&env, Method::POST, &base, Some(json!({"retentionId": hidden.retention_id.to_string()})), &[]).await;
    assert_eq!((r.status, code(&r).as_str()), (StatusCode::BAD_REQUEST, "ErrorInvalidRetentionTagInvisible"));
    assert_eq!(alice.call(&env, Method::POST, &base, Some(json!({"retentionId": "nope"})), &[]).await.status, StatusCode::BAD_REQUEST);
    let cleared = alice.ok(&env, Method::POST, &base, Some(json!({"retentionId": null}))).await;
    assert_eq!(cleared, json!({"id": null, "isExplicit": false}));
    let p = env.store.item_retention(acct.id, item.id).await.unwrap();
    assert!(p.policy_tag.is_none() && p.period.is_none() && p.retention_date.is_none());

    // A folder: PolicyTag, RetentionPeriod and RetentionFlags |= explicit | personal (9).
    let made = alice.ok(&env, Method::POST, "/me/mailFolders", Some(json!({"displayName": "Projects"}))).await;
    let fid = made["id"].as_str().unwrap().to_owned();
    let fbase = format!("/me/mailFolders/{fid}/retentionPolicy");
    assert_eq!(alice.ok(&env, Method::GET, &fbase, None).await, json!({"id": null, "isExplicit": false}));
    let set = alice.ok(&env, Method::POST, &fbase, Some(json!({"retentionId": keep.retention_id.to_string()}))).await;
    assert_eq!(set, json!({"id": keep.retention_id.to_string(), "isExplicit": true}));
    let fp = env.store.folder_retention(acct.id, fid.parse().unwrap()).await.unwrap();
    assert_eq!((fp.policy_tag, fp.period, fp.flags.map(|f| f & 9)), (Some(keep.retention_id), Some(365), Some(flags::EXPLICIT_TAG | flags::PERSONAL_TAG)));
    alice.ok(&env, Method::POST, &fbase, Some(json!({"retentionId": null}))).await;
    let fp = env.store.folder_retention(acct.id, fid.parse().unwrap()).await.unwrap();
    assert!(fp.policy_tag.is_none() && fp.period.is_none() && fp.flags.unwrap_or(0) & 9 == 0);

    // Another user's mailbox is out of reach.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(bob.call(&env, Method::POST, &base, Some(json!({"retentionId": null})), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.call(&env, Method::POST, &fbase, Some(json!({"retentionId": null})), &[]).await.status, StatusCode::NOT_FOUND);
}

/// "Mail sent to public groups" picks groups only: `$filter=personType/class eq 'Group'` leaves out contacts, recent
/// recipients and mailboxes (Graph's people filter; the GAL's distribution groups answer as class Group).
#[tokio::test]
async fn people_filter_offers_only_groups() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    env.store.create_group(ex_store::NewGroup { name: "Example team".into(), address: Some("team@example.com".into()), ..Default::default() }).await.unwrap();
    let all = alice.get(&env, "/me/people?$search=example").await.json();
    assert!(all["value"].as_array().unwrap().len() > 1, "{all}");
    let only = alice.get(&env, "/me/people?$search=example&$filter=personType%2Fclass%20eq%20%27Group%27").await.json();
    let v = only["value"].as_array().unwrap();
    assert_eq!(v.len(), 1, "{only}");
    assert_eq!((v[0]["personType"]["class"].as_str(), v[0]["scoredEmailAddresses"][0]["address"].as_str()), (Some("Group"), Some("team@example.com")));
}
