//! The web mail client through its real request handler, with a temp-dir store.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};
use ex_core::Config;
use ex_http::AppState;
use ex_store::{Flags, FolderRole, Store};
use http_body_util::BodyExt;
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

struct Env {
    dir: tempfile::TempDir,
    app: Router,
    store: Store,
}

async fn env(webmail: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {:?}\n{webmail}",
        data
    ))
    .unwrap();
    let store = Store::open(&data).await.unwrap();
    store.create_account("alice@example.com", "Alice Example", Some(&ex_auth::hash_password("alice-pw"))).await.unwrap();
    store.create_account("bob@example.com", "Bob Example", Some(&ex_auth::hash_password("bob-pw"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    async fn h(State(s): State<AppState>, req: Request) -> Response {
        ex_webmail::handle(s, req).await
    }
    Env { dir, app: Router::new().fallback(h).with_state(state), store }
}

async fn enabled() -> Env {
    env("[webmail]\nenabled = true\nproduct_name = \"Contoso <Mail>\"\n").await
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

async fn send(env: &Env, method: Method, uri: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut b = Request::builder().method(method).uri(uri).header("host", "mail.example.com");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = env.app.clone().oneshot(b.body(Body::from(body.to_owned())).unwrap()).await.unwrap();
    let (parts, body) = resp.into_parts();
    Resp { status: parts.status, headers: parts.headers, body: body.collect().await.unwrap().to_bytes().to_vec() }
}

/// Signs in; returns the `Cookie` header value and the CSRF token.
async fn login(env: &Env, user: &str, pw: &str) -> (String, String) {
    let body = serde_json::json!({ "username": user, "password": pw }).to_string();
    let r = send(env, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let set = r.headers["set-cookie"].to_str().unwrap().to_owned();
    for attr in ["; Path=/mail/", "; HttpOnly", "; Secure", "; SameSite=Strict"] {
        assert!(set.contains(attr), "{set}");
    }
    let cookie = set.split(';').next().unwrap().to_owned();
    assert!(cookie.starts_with("exmail_webmail=") && cookie.len() > 40, "{cookie}");
    let csrf = r.json()["csrfToken"].as_str().unwrap().to_owned();
    assert_eq!(r.json()["user"]["mail"], "alice@example.com".replace("alice", user.split('@').next().unwrap()));
    (cookie, csrf)
}

#[tokio::test]
async fn disabled_answers_like_an_unrouted_path() {
    for cfg in ["", "[webmail]\nenabled = false\n"] {
        let env = env(cfg).await;
        for (m, p) in [(Method::GET, "/mail/"), (Method::GET, "/mail/api/v1/me"), (Method::POST, "/mail/api/v1/session")] {
            let r = send(&env, m, p, &[("content-type", "application/json")], "{}").await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{p}");
            assert_eq!(r.headers.len(), 2, "{:?}", r.headers);
            assert_eq!((r.headers["server"].to_str().unwrap(), r.headers["content-length"].to_str().unwrap()), ("Microsoft-IIS/10.0", "0"));
            assert!(r.body.is_empty());
        }
        assert!(!ex_webmail::claims(&Config::from_toml(&format!("hostname = \"h\"\n{cfg}")).unwrap(), "/mail/"));
    }
}

#[tokio::test]
async fn claims_only_the_mail_vdir_when_enabled() {
    let c = Config::from_toml("hostname = \"h\"\n[webmail]\nenabled = true\n").unwrap();
    for p in ["/mail", "/mail/", "/Mail/x", "/MAIL/api/v1/me"] {
        assert!(ex_webmail::claims(&c, p), "{p}");
    }
    for p in ["/mailx", "/owa/mail", "/", "/ews/mail"] {
        assert!(!ex_webmail::claims(&c, p), "{p}");
    }
}

#[tokio::test]
async fn redirects_to_the_canonical_vdir() {
    let env = enabled().await;
    let r = send(&env, Method::GET, "/mail", &[], "").await;
    assert_eq!((r.status, r.headers["location"].to_str().unwrap()), (StatusCode::MOVED_PERMANENTLY, "/mail/"));
    let r = send(&env, Method::GET, "/Mail/inbox?x=1", &[], "").await;
    assert_eq!((r.status, r.headers["location"].to_str().unwrap()), (StatusCode::MOVED_PERMANENTLY, "/mail/inbox?x=1"));
}

#[tokio::test]
async fn unauthenticated_api_is_401_without_a_browser_challenge() {
    let env = enabled().await;
    for p in ["/mail/api/v1/me", "/mail/api/v1/me/mailFolders", "/mail/api/v1/session", "/mail/api/v1/nothing"] {
        let r = send(&env, Method::GET, p, &[], "").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{p}");
        assert!(!r.headers.contains_key("www-authenticate"));
        assert_eq!(r.json()["error"]["code"], "InvalidAuthenticationToken");
        assert_eq!(r.headers["cache-control"], "no-store");
    }
    let r = send(&env, Method::GET, "/mail/api/v1/me", &[("cookie", "exmail_webmail=forged")], "").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // The public configuration needs no session.
    let r = send(&env, Method::GET, "/mail/api/v1/config", &[], "").await;
    assert_eq!((r.status, r.json()["productName"].as_str()), (StatusCode::OK, Some("Contoso <Mail>")));
}

#[tokio::test]
async fn login_refuses_bad_credentials_and_bad_requests() {
    let env = enabled().await;
    let json = [("content-type", "application/json")];
    let r = send(&env, Method::POST, "/mail/api/v1/session", &json, r#"{"username":"alice@example.com","password":"wrong"}"#).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(!r.headers.contains_key("set-cookie") && !r.headers.contains_key("www-authenticate"));
    let r = send(&env, Method::POST, "/mail/api/v1/session", &json, r#"{"username":"nobody@example.com","password":"x"}"#).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Another user's password is not this user's.
    let r = send(&env, Method::POST, "/mail/api/v1/session", &json, r#"{"username":"alice@example.com","password":"bob-pw"}"#).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // A form post (what a cross-site page can send without a preflight) is refused.
    let r = send(&env, Method::POST, "/mail/api/v1/session", &[("content-type", "application/x-www-form-urlencoded")], "username=alice%40example.com&password=alice-pw").await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let ok = r#"{"username":"alice@example.com","password":"alice-pw"}"#;
    for h in [("origin", "https://evil.example.net"), ("sec-fetch-site", "cross-site")] {
        let r = send(&env, Method::POST, "/mail/api/v1/session", &[json[0], h], ok).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{h:?}");
    }
    let r = send(&env, Method::POST, "/mail/api/v1/session", &[json[0], ("origin", "https://mail.example.com"), ("sec-fetch-site", "same-origin")], ok).await;
    assert_eq!(r.status, StatusCode::OK);
    for bad in ["", "{", "[]", r#"{"username":"alice@example.com"}"#, r#"{"username":1,"password":"x"}"#] {
        let r = send(&env, Method::POST, "/mail/api/v1/session", &json, bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let big = format!(r#"{{"username":"alice@example.com","password":"{}"}}"#, "x".repeat(10_000));
    assert_eq!(send(&env, Method::POST, "/mail/api/v1/session", &json, &big).await.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn signed_in_user_sees_self_and_mail_folders() {
    let env = enabled().await;
    let alice = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let inbox = env.store.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let raw = b"From: x@example.net\r\nTo: alice@example.com\r\nSubject: hi\r\n\r\nbody\r\n";
    env.store.append_message(alice.id, inbox.id, raw, Flags::default(), &[], None).await.unwrap();
    env.store.append_message(alice.id, inbox.id, raw, Flags::SEEN, &[], None).await.unwrap();
    let (cookie, csrf) = login(&env, "alice@example.com", "alice-pw").await;
    let c = [("cookie", cookie.as_str())];

    let me = send(&env, Method::GET, "/mail/api/v1/me", &c, "").await;
    assert_eq!(me.status, StatusCode::OK);
    let me = me.json();
    assert_eq!((me["displayName"].as_str(), me["mail"].as_str()), (Some("Alice Example"), Some("alice@example.com")));

    let s = send(&env, Method::GET, "/mail/api/v1/session", &c, "").await.json();
    assert_eq!(s["csrfToken"], csrf.as_str());

    let r = send(&env, Method::GET, "/mail/api/v1/me/mailFolders", &c, "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let list = r.json()["value"].as_array().unwrap().clone();
    let names: Vec<&str> = list.iter().filter_map(|f| f["wellKnownName"].as_str()).collect();
    for n in ["inbox", "drafts", "sentitems", "deleteditems", "junkemail"] {
        assert!(names.contains(&n), "{n} in {names:?}");
    }
    for n in ["calendar", "contacts", "tasks", "root", "msgfolderroot"] {
        assert!(!names.contains(&n), "{n} not listed");
    }
    let ib = list.iter().find(|f| f["wellKnownName"] == "inbox").unwrap();
    assert_eq!(ib["id"], inbox.id.to_string());
    assert_eq!((ib["totalItemCount"].as_i64(), ib["unreadItemCount"].as_i64()), (Some(2), Some(1)));
    assert_eq!(ib["displayName"], "Inbox");
    assert!(ib["parentFolderId"].is_string());

    // By id and by well-known name.
    for id in [inbox.id.to_string(), "inbox".to_owned(), "Inbox".to_owned()] {
        let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/{id}"), &c, "").await;
        assert_eq!((r.status, r.json()["id"].clone()), (StatusCode::OK, Value::from(inbox.id.to_string())), "{id}");
    }
    // Child folders.
    env.store.create_folder(alice.id, inbox.id, "Projects", "IPF.Note").await.unwrap();
    let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/{}/childFolders", inbox.id), &c, "").await;
    let kids = r.json()["value"].as_array().unwrap().clone();
    assert_eq!(kids.len(), 1);
    assert_eq!((kids[0]["displayName"].as_str(), kids[0]["wellKnownName"].is_null()), (Some("Projects"), true));

    // Paging: bounded, with a next link; bad values are 400.
    let r = send(&env, Method::GET, "/mail/api/v1/me/mailFolders?$top=2", &c, "").await.json();
    assert_eq!(r["value"].as_array().unwrap().len(), 2);
    assert_eq!(r["@odata.nextLink"], "/mail/api/v1/me/mailFolders?$top=2&$skip=2");
    let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders?$top=2&$skip={}", list.len()), &c, "").await.json();
    assert!(r["value"].as_array().unwrap().is_empty() && r.get("@odata.nextLink").is_none());
    for q in ["$top=abc", "$top=0", "$skip=-1", "$skip=1000000"] {
        let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders?{q}"), &c, "").await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}");
    }
    // Unknown resources and methods.
    // GET /me/messages is the search and needs $search.
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me/messages", &c, "").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me/mailFolders/999999", &c, "").await.status, StatusCode::NOT_FOUND);
    let csrf_h = [c[0], ("x-csrf-token", csrf.as_str())];
    assert_eq!(send(&env, Method::PUT, "/mail/api/v1/me", &csrf_h, "").await.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn an_account_cannot_reach_another_accounts_folders() {
    let env = enabled().await;
    let bob = env.store.account_by_address("bob@example.com").await.unwrap().unwrap();
    let bob_inbox = env.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let bob_kid = env.store.create_folder(bob.id, bob_inbox.id, "Bob only", "IPF.Note").await.unwrap();
    let (cookie, _) = login(&env, "alice@example.com", "alice-pw").await;
    let c = [("cookie", cookie.as_str())];
    for p in [
        format!("/mail/api/v1/me/mailFolders/{}", bob_inbox.id),
        format!("/mail/api/v1/me/mailFolders/{}", bob_kid.id),
        format!("/mail/api/v1/me/mailFolders/{}/childFolders", bob_inbox.id),
    ] {
        let r = send(&env, Method::GET, &p, &c, "").await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{p}");
    }
    let list = send(&env, Method::GET, "/mail/api/v1/me/mailFolders", &c, "").await.json();
    let ids: Vec<String> = list["value"].as_array().unwrap().iter().map(|f| f["id"].as_str().unwrap().to_owned()).collect();
    assert!(!ids.contains(&bob_inbox.id.to_string()));
    let me = send(&env, Method::GET, "/mail/api/v1/me", &c, "").await.json();
    assert_eq!(me["mail"], "alice@example.com");
}

#[tokio::test]
async fn non_get_requests_need_the_csrf_token() {
    let env = enabled().await;
    let (cookie, csrf) = login(&env, "alice@example.com", "alice-pw").await;
    let c = ("cookie", cookie.as_str());
    for (m, p) in [(Method::DELETE, "/mail/api/v1/session"), (Method::POST, "/mail/api/v1/me/mailFolders"), (Method::PATCH, "/mail/api/v1/me")] {
        let r = send(&env, m.clone(), p, &[c], "").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{m} {p}");
        let r = send(&env, m.clone(), p, &[c, ("x-csrf-token", "wrong")], "").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{m} {p} wrong token");
    }
    // Still signed in; another session's token does not work for this one.
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me", &[c], "").await.status, StatusCode::OK);
    let (_, other_csrf) = login(&env, "alice@example.com", "alice-pw").await;
    assert_eq!(send(&env, Method::DELETE, "/mail/api/v1/session", &[c, ("x-csrf-token", other_csrf.as_str())], "").await.status, StatusCode::FORBIDDEN);
    // Logout with the token ends the session and clears the cookie.
    let r = send(&env, Method::DELETE, "/mail/api/v1/session", &[c, ("x-csrf-token", csrf.as_str())], "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let set = r.headers["set-cookie"].to_str().unwrap();
    assert!(set.starts_with("exmail_webmail=;") && set.contains("Max-Age=0") && set.contains("Path=/mail/"), "{set}");
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me", &[c], "").await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_password_change_ends_the_session() {
    let env = enabled().await;
    let (cookie, _) = login(&env, "alice@example.com", "alice-pw").await;
    let c = [("cookie", cookie.as_str())];
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me", &c, "").await.status, StatusCode::OK);
    let alice = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    ex_auth::set_password(&env.store, alice.id, "new-pw").await.unwrap();
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me", &c, "").await.status, StatusCode::UNAUTHORIZED);
}

/// An AD user's password is in AD only: the session ends when the AD sync has read a new `pwdLastSet`.
#[tokio::test]
async fn an_ad_password_change_ends_the_session() {
    let env = enabled().await;
    let alice = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let set = |v: &'static str| env.store.set_attr(alice.id, ex_store::attrs::PWD_LAST_SET, v, ex_store::Source::Ad);
    set("133800000000000000").await.unwrap();
    let (cookie, _) = login(&env, "alice@example.com", "alice-pw").await;
    let c = [("cookie", cookie.as_str())];
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me", &c, "").await.status, StatusCode::OK);
    set("133900000000000000").await.unwrap();
    assert_eq!(send(&env, Method::GET, "/mail/api/v1/me", &c, "").await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_app_page_is_served_for_client_routes() {
    let env = enabled().await;
    for p in ["/mail/", "/mail/index.html", "/mail/inbox", "/mail/inbox/id/AAMkAD", "/mail/calendar/view/week/", "/mail/deeplink/compose/42", "/mail/compose/42"] {
        let r = send(&env, Method::GET, p, &[], "").await;
        assert_eq!(r.status, StatusCode::OK, "{p}");
        assert_eq!(r.headers["content-type"], "text/html; charset=utf-8");
        assert!(r.headers["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"));
        assert_eq!(r.headers["x-content-type-options"], "nosniff");
        let html = r.text();
        assert!(html.contains("<title>Contoso &lt;Mail&gt;</title>"), "{html}");
        assert!(!html.contains("__PRODUCT_NAME__"));
        // No assets_dir: no font rules (the client would request missing files).
        assert!(!html.contains("exmail-fonts"), "{html}");
    }
    let r = send(&env, Method::HEAD, "/mail/inbox", &[], "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.is_empty());
    // A missing file and a missing owner asset are 404s, not the app page; only GET and HEAD.
    assert_eq!(send(&env, Method::GET, "/mail/static/missing.js", &[], "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::GET, "/mail/assets/fonts/x", &[], "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&env, Method::POST, "/mail/inbox", &[], "").await.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn owner_assets_are_served_without_escaping_the_directory() {
    let probe = tempfile::tempdir().unwrap();
    let assets = probe.path().join("assets");
    std::fs::create_dir_all(assets.join("fonts")).unwrap();
    std::fs::write(assets.join("fonts/segoe.woff2"), b"font-bytes").unwrap();
    std::fs::write(assets.join("theme.css"), b"body{}").unwrap();
    std::fs::write(probe.path().join("secret.txt"), b"TOP-SECRET").unwrap();
    std::os::unix::fs::symlink(probe.path().join("secret.txt"), assets.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(probe.path(), assets.join("up")).unwrap();
    let env = env(&format!("[webmail]\nenabled = true\nassets_dir = {:?}\n", assets)).await;

    let r = send(&env, Method::GET, "/mail/assets/fonts/segoe.woff2", &[], "").await;
    assert_eq!((r.status, r.body.as_slice()), (StatusCode::OK, b"font-bytes".as_slice()));
    assert_eq!(r.headers["content-type"], "font/woff2");
    let r = send(&env, Method::GET, "/mail/assets/theme.css", &[], "").await;
    assert_eq!((r.status, r.headers["content-type"].to_str().unwrap()), (StatusCode::OK, "text/css; charset=utf-8"));

    for p in [
        "/mail/assets/../secret.txt",
        "/mail/assets/..%2fsecret.txt",
        "/mail/assets/%2e%2e/secret.txt",
        "/mail/assets/%2e%2e%2fsecret.txt",
        "/mail/assets/fonts/..%2f..%2fsecret.txt",
        "/mail/assets/..%5csecret.txt",
        "/mail/assets/link.txt",
        "/mail/assets/up/secret.txt",
        "/mail/assets/.%2e/secret.txt",
        "/mail/assets/",
        "/mail/assets/fonts",
    ] {
        let r = send(&env, Method::GET, p, &[], "").await;
        assert!(r.status == StatusCode::NOT_FOUND || r.status == StatusCode::BAD_REQUEST, "{p}: {}", r.status);
        assert!(!r.text().contains("TOP-SECRET"), "{p}");
    }

    // The app page asks the client for its Segoe UI rules only once the owner's files are there.
    assert!(!send(&env, Method::GET, "/mail/", &[], "").await.text().contains("exmail-fonts"));
    std::fs::create_dir_all(assets.join("fonts/segoeui-westeuropean")).unwrap();
    std::fs::write(assets.join("fonts/segoeui-westeuropean/segoeui-regular.woff2"), b"wOF2").unwrap();
    for p in ["/mail/", "/mail/inbox"] {
        let html = send(&env, Method::GET, p, &[], "").await.text();
        assert!(html.contains("<meta name=\"exmail-fonts\" content=\"segoeui-westeuropean\">\n</head>"), "{p}: {html}");
    }
    drop(env.dir);
}

// ---------------------------------------------------------------------------------------------- slice 2: messages

/// Appends a message to a folder of `user`, delivered at `minute` minutes after a fixed instant.
async fn deliver(env: &Env, user: &str, role: FolderRole, raw: &str, flags: Flags, minute: i64) -> ex_store::Item {
    let acct = env.store.account_by_address(user).await.unwrap().unwrap();
    let f = env.store.folder_by_role(acct.id, role).await.unwrap();
    let at = chrono_at(minute);
    env.store.append_message(acct.id, f.id, raw.as_bytes(), flags, &[], Some(at)).await.unwrap()
}

fn chrono_at(minute: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap()
}

fn simple(subject: &str) -> String {
    format!("From: \"Carol Sender\" <carol@example.net>\r\nTo: Alice Example <alice@example.com>\r\nSubject: {subject}\r\nX-Priority: 1\r\n\r\nHello   there,\r\n  this is {subject}.\r\n")
}

async fn signed_in(env: &Env) -> (String, String) {
    login(env, "alice@example.com", "alice-pw").await
}

#[tokio::test]
async fn message_list_is_newest_first_with_graph_fields_and_bounded_paging() {
    let env = enabled().await;
    for i in 0..5 {
        deliver(&env, "alice@example.com", FolderRole::Inbox, &simple(&format!("m{i}")), if i == 1 { Flags::SEEN } else { Flags::default() }, i).await;
    }
    let (cookie, _) = signed_in(&env).await;
    let c = [("cookie", cookie.as_str())];
    let r = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages?$top=2", &c, "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let v = j["value"].as_array().unwrap();
    assert_eq!(v.iter().map(|m| m["subject"].as_str().unwrap()).collect::<Vec<_>>(), ["m4", "m3"]);
    let m = &v[0];
    assert_eq!(m["from"]["emailAddress"]["address"], "carol@example.net");
    assert_eq!(m["from"]["emailAddress"]["name"], "Carol Sender");
    assert_eq!(m["toRecipients"][0]["emailAddress"]["address"], "alice@example.com");
    assert_eq!(m["bodyPreview"], "Hello there, this is m4.");
    assert_eq!((m["isRead"].as_bool(), m["importance"].as_str(), m["hasAttachments"].as_bool()), (Some(false), Some("high"), Some(false)));
    assert_eq!(m["flag"]["flagStatus"], "notFlagged");
    assert_eq!(m["receivedDateTime"], "2027-01-15T08:04:00Z");
    assert!(m["conversationId"].as_str().is_some_and(|s| s.len() == 32));
    assert!(m.get("body").is_none(), "no body in the list");
    let next = j["@odata.nextLink"].as_str().unwrap().to_owned();
    assert!(next.ends_with("/messages?$top=2&$skip=2"), "{next}");
    let j = send(&env, Method::GET, &next, &c, "").await.json();
    assert_eq!(j["value"].as_array().unwrap().iter().map(|m| m["subject"].as_str().unwrap()).collect::<Vec<_>>(), ["m2", "m1"]);
    assert_eq!(j["value"][1]["isRead"], true);
    let j = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages?$top=2&$skip=4", &c, "").await.json();
    assert_eq!(j["value"].as_array().unwrap().len(), 1);
    assert!(j.get("@odata.nextLink").is_none());
    // $top is capped (200) and bad paging is a 400.
    for i in 5..206 {
        deliver(&env, "alice@example.com", FolderRole::Inbox, &simple(&format!("bulk{i}")), Flags::default(), i).await;
    }
    let j = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages?$top=100000", &c, "").await.json();
    assert_eq!(j["value"].as_array().unwrap().len(), 200);
    assert!(j["@odata.nextLink"].as_str().unwrap().contains("$top=200&$skip=200"));
    let j = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages", &c, "").await.json();
    assert_eq!(j["value"].as_array().unwrap().len(), 50, "default page");
    for q in ["$top=0", "$top=x", "$skip=-1", "$skip=100001"] {
        let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/inbox/messages?{q}"), &c, "").await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}");
    }
    // Folders the client does not list have no messages here.
    for f in ["calendar", "msgfolderroot", "999999"] {
        let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/{f}/messages"), &c, "").await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{f}");
    }
}

const HTML_MAIL: &str = "From: carol@example.net\r\nTo: alice@example.com\r\nSubject: rich\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
--outer\r\nContent-Type: multipart/related; boundary=\"rel\"\r\n\r\n\
--rel\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
<p onclick=\"steal()\">Hi <b>there</b><script>alert(1)</script></p><img src=\"https://tracker.example.net/p.gif\"><img src=\"cid:logo@x\"><a href=\"javascript:alert(2)\">x</a><iframe src=\"https://evil.example.net\"></iframe>\r\n\
--rel\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n\
--rel--\r\n\
--outer\r\nContent-Type: application/pdf; name=\"Report \\\"Q4\\\".pdf\"\r\nContent-Disposition: attachment; filename=\"Report Q4.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQ=\r\n\
--outer--\r\n";

#[tokio::test]
async fn a_message_body_is_sanitized_and_attachments_download_safely() {
    let env = enabled().await;
    let item = deliver(&env, "alice@example.com", FolderRole::Inbox, HTML_MAIL, Flags::default(), 0).await;
    let (cookie, _) = signed_in(&env).await;
    let c = [("cookie", cookie.as_str())];
    let r = send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{}", item.id), &c, "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let m = r.json();
    assert_eq!(m["body"]["contentType"], "html");
    let html = m["body"]["content"].as_str().unwrap();
    assert!(html.contains("<b>there</b>"), "{html}");
    for bad in ["<script", "onclick", "steal()", "tracker.example.net", "javascript:", "<iframe", "evil.example.net", "cid:"] {
        assert!(!html.contains(bad), "{bad} in {html}");
    }
    assert!(html.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""), "own image inlined: {html}");
    // The same filter as OWA's, external images blocked.
    let raw_html = "<p onclick=\"steal()\">Hi <b>there</b><script>alert(1)</script></p><img src=\"https://tracker.example.net/p.gif\">";
    assert!(ex_owa::htmlfilter::filter(raw_html, true).1.blocked_images);
    assert_eq!(m["hasBlockedImages"], true);
    assert_eq!(m["hasAttachments"], true);
    let atts = m["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 1, "the inline image is not listed: {atts:?}");
    assert_eq!((atts[0]["name"].as_str(), atts[0]["contentType"].as_str(), atts[0]["size"].as_u64()), (Some("Report Q4.pdf"), Some("application/pdf"), Some(8)));
    let list = send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{}/attachments", item.id), &c, "").await.json();
    assert_eq!(list["value"], m["attachments"]);
    let aid = atts[0]["id"].as_str().unwrap();
    let r = send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{}/attachments/{aid}/$value", item.id), &c, "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, b"%PDF-1.4");
    assert_eq!(r.headers["content-type"], "application/pdf");
    assert_eq!(r.headers["x-content-type-options"], "nosniff");
    assert_eq!(r.headers["cache-control"], "no-store");
    let cd = r.headers["content-disposition"].to_str().unwrap();
    assert!(cd.starts_with("attachment; filename=\"Report Q4.pdf\"; filename*=UTF-8''Report%20Q4%2Epdf"), "{cd}");
    assert!(r.headers["content-security-policy"].to_str().unwrap().starts_with("sandbox"));
    // The body parts are not attachments.
    for aid in ["0", "1", "2", "99", "x"] {
        let r = send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{}/attachments/{aid}/$value", item.id), &c, "").await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{aid}");
    }
    // A plain-text message comes as text (the client escapes it).
    let t = deliver(&env, "alice@example.com", FolderRole::Inbox, "From: a@example.net\r\nSubject: t\r\n\r\n<b>not html</b>\r\n", Flags::default(), 1).await;
    let m = send(&env, Method::GET, &format!("/mail/api/v1/me/messages/{}", t.id), &c, "").await.json();
    assert_eq!((m["body"]["contentType"].as_str(), m["hasBlockedImages"].as_bool()), (Some("text"), Some(false)));
    assert!(m["body"]["content"].as_str().unwrap().contains("<b>not html</b>"));
}

#[tokio::test]
async fn read_flag_move_and_delete_like_outlook() {
    let env = enabled().await;
    let item = deliver(&env, "alice@example.com", FolderRole::Inbox, &simple("act"), Flags::default(), 0).await;
    let alice = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let inbox = env.store.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let (cookie, csrf) = signed_in(&env).await;
    let h = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str()), ("content-type", "application/json")];
    let url = format!("/mail/api/v1/me/messages/{}", item.id);

    // Without the CSRF token nothing changes.
    let r = send(&env, Method::PATCH, &url, &h[..1], r#"{"isRead":true}"#).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(&env, Method::PATCH, &url, &h, r#"{"isRead":true,"flag":{"flagStatus":"flagged"}}"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!((r.json()["isRead"].as_bool(), r.json()["flag"]["flagStatus"].as_str()), (Some(true), Some("flagged")));
    let now = env.store.item(alice.id, item.id).await.unwrap();
    assert!(now.flags.contains(Flags::SEEN) && now.flags.contains(Flags::FLAGGED));
    assert_eq!(env.store.folder_counts(alice.id, inbox.id).await.unwrap().unread, 0);
    let r = send(&env, Method::PATCH, &url, &h, r#"{"isRead":false,"flag":{"flagStatus":"notFlagged"}}"#).await;
    assert_eq!((r.json()["isRead"].as_bool(), r.json()["flag"]["flagStatus"].as_str()), (Some(false), Some("notFlagged")));
    for bad in [r#"{"isRead":"yes"}"#, r#"{"flag":{"flagStatus":"snoozed"}}"#, r#"{"isPinned":"yes"}"#, "[]", "x"] {
        assert_eq!(send(&env, Method::PATCH, &url, &h, bad).await.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // A PATCH may carry a draft's body: the bound is the request that can hold the largest message (2 x 10 MB + 64 KB).
    let big = format!(r#"{{"isRead":true,"x":"{}"}}"#, "x".repeat(21 << 20));
    assert_eq!(send(&env, Method::PATCH, &url, &h, &big).await.status, StatusCode::PAYLOAD_TOO_LARGE);

    // Move by well-known name and by id; the id stays.
    let r = send(&env, Method::POST, &format!("{url}/move"), &h, r#"{"destinationId":"junkemail"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let junk = env.store.folder_by_role(alice.id, FolderRole::JunkEmail).await.unwrap();
    assert_eq!((r.json()["id"].as_str(), r.json()["parentFolderId"].clone()), (Some(item.id.to_string().as_str()), serde_json::json!(junk.id.to_string())));
    let r = send(&env, Method::POST, &format!("{url}/move"), &h, &format!(r#"{{"destinationId":"{}"}}"#, inbox.id)).await;
    assert_eq!(r.status, StatusCode::CREATED);
    for bad in [r#"{"destinationId":"calendar"}"#, r#"{"destinationId":"msgfolderroot"}"#, r#"{"destinationId":"424242"}"#, "{}"] {
        assert_eq!(send(&env, Method::POST, &format!("{url}/move"), &h, bad).await.status, StatusCode::BAD_REQUEST, "{bad}");
    }

    // Delete: into Deleted Items, then from there for good (Recoverable Items).
    let r = send(&env, Method::DELETE, &url, &h, "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let deleted = env.store.folder_by_role(alice.id, FolderRole::DeletedItems).await.unwrap();
    assert_eq!(env.store.item(alice.id, item.id).await.unwrap().folder_id, deleted.id);
    let j = send(&env, Method::GET, "/mail/api/v1/me/mailFolders/deleteditems/messages", &h[..1], "").await.json();
    assert_eq!(j["value"][0]["id"], item.id.to_string());
    let r = send(&env, Method::DELETE, &url, &h, "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(env.store.folder_counts(alice.id, deleted.id).await.unwrap().total, 0);
    assert_eq!(send(&env, Method::GET, &url, &h[..1], "").await.status, StatusCode::NOT_FOUND, "Recoverable Items is not listed");
    assert_eq!(send(&env, Method::DELETE, &url, &h, "").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn message_endpoints_need_a_session_and_never_reach_another_account() {
    let env = enabled().await;
    let bobs = deliver(&env, "bob@example.com", FolderRole::Inbox, HTML_MAIL, Flags::default(), 0).await;
    let bob = env.store.account_by_address("bob@example.com").await.unwrap().unwrap();
    let bob_inbox = env.store.folder_by_role(bob.id, FolderRole::Inbox).await.unwrap();
    let own = deliver(&env, "alice@example.com", FolderRole::Inbox, &simple("own"), Flags::default(), 0).await;
    // A message in a folder the client does not list (Calendar) is not reachable either.
    let hidden = deliver(&env, "alice@example.com", FolderRole::Calendar, &simple("cal"), Flags::default(), 0).await;
    let paths = |id: i64| {
        vec![
            (Method::GET, format!("/mail/api/v1/me/messages/{id}"), String::new()),
            (Method::PATCH, format!("/mail/api/v1/me/messages/{id}"), r#"{"isRead":true}"#.to_owned()),
            (Method::DELETE, format!("/mail/api/v1/me/messages/{id}"), String::new()),
            (Method::POST, format!("/mail/api/v1/me/messages/{id}/move"), r#"{"destinationId":"inbox"}"#.to_owned()),
            (Method::GET, format!("/mail/api/v1/me/messages/{id}/attachments"), String::new()),
            (Method::GET, format!("/mail/api/v1/me/messages/{id}/attachments/5/$value"), String::new()),
        ]
    };
    // No session: 401 everywhere, events included.
    let mut all = paths(own.id);
    all.push((Method::GET, "/mail/api/v1/me/mailFolders/inbox/messages".into(), String::new()));
    all.push((Method::GET, "/mail/api/v1/events".into(), String::new()));
    for (m, p, b) in &all {
        let r = send(&env, m.clone(), p, &[("content-type", "application/json")], b).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {p}");
    }
    let (cookie, csrf) = signed_in(&env).await;
    let h = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str()), ("content-type", "application/json")];
    for id in [bobs.id, hidden.id] {
        for (m, p, b) in paths(id) {
            let r = send(&env, m.clone(), &p, &h, &b).await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{m} {p}");
        }
    }
    let r = send(&env, Method::GET, &format!("/mail/api/v1/me/mailFolders/{}/messages", bob_inbox.id), &h, "").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Alice cannot move her message into Bob's folder.
    let r = send(&env, Method::POST, &format!("/mail/api/v1/me/messages/{}/move", own.id), &h, &format!(r#"{{"destinationId":"{}"}}"#, bob_inbox.id)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Bob's message is untouched.
    let b = env.store.item(bob.id, bobs.id).await.unwrap();
    assert_eq!((b.folder_id, b.flags.contains(Flags::SEEN)), (bob_inbox.id, false));
    // Unknown methods.
    assert_eq!(send(&env, Method::PUT, &format!("/mail/api/v1/me/messages/{}", own.id), &h, "").await.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(send(&env, Method::POST, "/mail/api/v1/events", &h, "").await.status, StatusCode::METHOD_NOT_ALLOWED);
}

/// The next SSE chunk of a streaming body, or `None` when nothing came within `ms`.
async fn next_chunk(body: &mut Body, ms: u64) -> Option<String> {
    match tokio::time::timeout(std::time::Duration::from_millis(ms), body.frame()).await {
        Ok(Some(Ok(f))) => f.into_data().ok().map(|d| String::from_utf8_lossy(&d).into_owned()),
        _ => None,
    }
}

async fn open_events(env: &Env, cookie: &str) -> Response {
    let req = Request::builder().method(Method::GET).uri("/mail/api/v1/events").header("host", "mail.example.com").header("cookie", cookie).body(Body::empty()).unwrap();
    env.app.clone().oneshot(req).await.unwrap()
}

#[tokio::test]
async fn events_deliver_own_changes_only_and_are_capped_per_account() {
    let env = enabled().await;
    let alice = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    let inbox = env.store.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let (cookie, _) = signed_in(&env).await;
    let before = env.store.change_subscribers();
    let resp = open_events(&env, &cookie).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream; charset=utf-8");
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let mut body = resp.into_body();
    let first = next_chunk(&mut body, 5000).await.unwrap();
    assert!(first.contains("event: ready\n"), "{first}");
    assert_eq!(env.store.change_subscribers(), before + 1);
    // Bob's mail first, then Alice's: the next event names Alice's inbox only.
    deliver(&env, "bob@example.com", FolderRole::Inbox, &simple("for bob"), Flags::default(), 0).await;
    deliver(&env, "alice@example.com", FolderRole::Inbox, &simple("for alice"), Flags::default(), 0).await;
    let ev = next_chunk(&mut body, 5000).await.unwrap();
    assert_eq!(ev, format!("event: change\ndata: {{\"folderIds\":[\"{}\"]}}\n\n", inbox.id));
    // Only Bob's changes: nothing for Alice.
    deliver(&env, "bob@example.com", FolderRole::Inbox, &simple("bob again"), Flags::default(), 1).await;
    assert_eq!(next_chunk(&mut body, 400).await, None);

    // At most 8 streams per account: the 9th is refused, Bob still gets his.
    let mut open = vec![body];
    for _ in 1..8 {
        let r = open_events(&env, &cookie).await;
        assert_eq!(r.status(), StatusCode::OK);
        open.push(r.into_body());
    }
    let r = open_events(&env, &cookie).await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    let (bob_cookie, _) = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(open_events(&env, &bob_cookie).await.status(), StatusCode::OK);
    // A closed stream frees its slot.
    drop(open.pop());
    assert_eq!(open_events(&env, &cookie).await.status(), StatusCode::OK);
}

/// Marks the mailbox as `[ldap.sync]` does when its AD user is gone, or clears the mark.
async fn ad_gone(store: &Store, id: i64, on: bool) {
    store.set_account_source(id, ex_store::Source::Ad, Some("00000000000000000000000000000001"), Some("CN=Bob,DC=example,DC=com")).await.unwrap();
    store.sync_attr(id, "ad_missing", on.then_some("1")).await.unwrap();
}

#[tokio::test]
async fn a_mailbox_whose_ad_user_is_gone_loses_its_session_and_cannot_sign_in() {
    let env = enabled().await;
    let alice = env.store.account_by_address("alice@example.com").await.unwrap().unwrap();
    ad_gone(&env.store, alice.id, false).await;
    let (cookie, _) = login(&env, "alice@example.com", "alice-pw").await;
    let ask = async || send(&env, Method::GET, "/mail/api/v1/me/mailFolders", &[("cookie", &cookie)], "").await.status;
    assert_eq!(ask().await, StatusCode::OK);
    ad_gone(&env.store, alice.id, true).await;
    assert_eq!(ask().await, StatusCode::UNAUTHORIZED);
    let body = r#"{"username":"alice@example.com","password":"alice-pw"}"#;
    let r = send(&env, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], body).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}
