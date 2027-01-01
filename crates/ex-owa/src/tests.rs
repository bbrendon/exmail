//! HTTP-level tests: the logon flow, cookies, canary and the JSON service against a temp-dir store.

use crate::handle;
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
};
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use serde_json::{Value, json};
use std::sync::Arc;

const PW: &str = "secret";

struct Env {
    state: AppState,
    dir: tempfile::TempDir,
}

async fn env_with(extra: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n{extra}",
        dir.path()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password(PW);
    let alice = store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    let bob = store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    // Alice and Bob have chosen their language and time zone; Carol has not (the language page comes first for her).
    for a in [&alice, &bob] {
        crate::regional::save(&state, a, "en-US", "UTC", false).await.unwrap();
    }
    Env { state, dir }
}

async fn env() -> Env {
    env_with("").await
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Resp {
    fn header(&self, n: &str) -> &str {
        self.headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("")
    }
    /// `name=value` of every Set-Cookie that sets a value.
    fn cookies(&self) -> Vec<(String, String)> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|c| c.split(';').next()?.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
            .filter(|(_, v)| !v.is_empty())
            .collect()
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
}

async fn send(e: &Env, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut b = Request::builder().method(method).uri(path).header("host", "mail.example.test");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = handle(e.state.clone(), b.body(Body::from(body.to_owned())).unwrap()).await;
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    Resp { status: parts.status, headers: parts.headers, body: String::from_utf8_lossy(&bytes).into_owned() }
}

fn basic(user: &str, pw: &str) -> String {
    use base64::Engine;
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}")))
}

const FORM: &str = "application/x-www-form-urlencoded";

/// Logs on through the form and returns the `Cookie` header value.
async fn logon(e: &Env, user: &str, pw: &str, flags: &str) -> String {
    let body = format!("destination=%2Fowa%2F&flags={flags}&username={user}&password={pw}&forcedownlevel=0");
    let r = send(e, "POST", "/owa/auth.owa", &[("content-type", FORM)], &body).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    cookie_header(&r.cookies())
}

fn cookie_header(c: &[(String, String)]) -> String {
    c.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
}

/// A page request with cookies, returning the response and the canary cookie the server set.
async fn get_canary(e: &Env, cookies: &str) -> (String, String) {
    let r = send(e, "GET", "/owa/", &[("cookie", cookies)], "").await;
    assert_eq!(r.status, StatusCode::OK);
    let canary = r.cookies().into_iter().find(|(k, _)| k == "X-OWA-CANARY").expect("canary cookie").1;
    (format!("{cookies}; X-OWA-CANARY={canary}"), canary)
}

async fn service(e: &Env, cookies: &str, canary: &str, action: &str, body: &Value) -> Resp {
    let path = format!("/owa/service.svc?action={action}&EP=1");
    send(
        e,
        "POST",
        &path,
        &[("cookie", cookies), ("x-owa-canary", canary), ("action", action), ("content-type", "application/json; charset=utf-8")],
        &body.to_string(),
    )
    .await
}

#[tokio::test]
async fn unauthenticated_requests_go_to_the_logon_form() {
    let e = env().await;
    // GET: 302 to the logon page with the requested URL and reason 0 (FbaModule.RedirectToFbaLogon).
    let r = send(&e, "GET", "/owa/?path=/mail", &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(
        r.header("location"),
        "https://mail.example.test/owa/auth/logon.aspx?url=https%3a%2f%2fmail.example.test%2fowa%2f%3fpath%3d%2fmail&reason=0"
    );
    // POST and other methods: 440 Login Timeout.
    let r = send(&e, "POST", "/owa/service.svc", &[], "{}").await;
    assert_eq!(r.status.as_u16(), 440);
    assert!(r.body.contains("440 Login Timeout") && r.body.contains("<SCRIPT>"), "{}", r.body);
    assert_eq!(r.header("connection"), "close");
    let r = send(&e, "PUT", "/owa/service.svc", &[], "{}").await;
    assert_eq!(r.status.as_u16(), 440);
    assert_eq!(r.body, "<HTML><BODY>440 Login Timeout</BODY></HTML>");
    // `/owa/auth.owa` as a GET behaves like a page request.
    assert_eq!(send(&e, "GET", "/owa/auth.owa", &[], "").await.status, StatusCode::FOUND);
}

#[tokio::test]
async fn logon_page_has_the_exchange_form() {
    let e = env().await;
    let r = send(&e, "GET", "/owa/auth/logon.aspx?url=https%3A%2F%2Fmail.example.test%2Fowa%2F&reason=2", &[], "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("content-type").starts_with("text/html"));
    assert_eq!(r.header("x-frame-options"), "SAMEORIGIN");
    for needle in [
        "action=\"/owa/auth.owa\"",
        "name=\"destination\" value=\"https://mail.example.test/owa/\"",
        "name=\"flags\" value=\"4\"",
        "name=\"username\"",
        "name=\"password\"",
        "The user name or password you entered isn&#39;t correct. Try entering it again.",
    ] {
        assert!(r.body.contains(needle), "missing {needle}: {}", r.body);
    }
    // The destination is escaped, not injected.
    let r = send(&e, "GET", "/owa/auth/logon.aspx?url=%22%3E%3Cscript%3E", &[], "").await;
    assert!(!r.body.contains("<script>") && r.body.contains("&quot;&gt;&lt;script&gt;"), "{}", r.body);
    // reason 1/3 texts.
    assert!(send(&e, "GET", "/owa/auth/logon.aspx?reason=1", &[], "").await.body.contains("successfully signed out"));
    assert!(send(&e, "GET", "/owa/auth/logon.aspx?reason=3", &[], "").await.body.contains("session has timed out"));
}

#[tokio::test]
async fn forms_post_sets_cookies_and_redirects_to_the_destination() {
    let e = env().await;
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], "destination=%2Fowa%2F%3Fa%3D1&flags=4&username=alice%40example.test&password=secret").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(r.header("location"), "https://mail.example.test/owa/?a=1");
    let names: Vec<String> = r.cookies().into_iter().map(|(k, _)| k).collect();
    for n in ["cadata", "cadataTTL", "cadataSig"] {
        assert!(names.contains(&n.to_owned()), "{names:?}");
    }
    for c in r.headers.get_all(header::SET_COOKIE) {
        let c = c.to_str().unwrap().to_ascii_lowercase();
        assert!(c.contains("httponly") && c.contains("secure"), "{c}");
    }
    // The cookies authenticate the next request; `DOMAIN\user` style names work too.
    let cookies = cookie_header(&r.cookies());
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &cookies)], "").await.status, StatusCode::OK);
    assert!(!logon(&e, "alice", "secret", "0").await.is_empty());

    // Wrong password: back to the form with reason 2, destination kept, no cookies.
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], "destination=%2Fowa%2F&flags=4&username=alice%40example.test&password=nope").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(r.header("location"), "https://mail.example.test/owa/auth/logon.aspx?url=https%3a%2f%2fmail.example.test%2fowa%2f&reason=2");
    assert!(r.cookies().is_empty());

    // Missing field, or a destination on another host: 400 (HandleFbaAuthFormPost, CheckPostDestination).
    for body in [
        "destination=%2Fowa%2F&username=alice&password=secret",
        "flags=4&username=alice&password=secret",
        "destination=%2Fowa%2F&flags=4&password=secret",
        "destination=https%3A%2F%2Fevil.example%2F&flags=4&username=alice&password=secret",
        "destination=%2F%2Fevil.example%2F&flags=4&username=alice&password=secret",
        "destination=&flags=4&username=alice&password=secret",
        // What a browser reads as another host.
        "destination=https%3A%2F%2Fevil.example%5C%40mail.example.test%2F&flags=4&username=alice&password=secret",
        "destination=%2F%5Cevil.example%2F&flags=4&username=alice&password=secret",
        "destination=%2F%2Fevil.example%2F%3F%3A%2F%2Fmail.example.test%2F&flags=4&username=alice&password=secret",
        "destination=http%3A%2Fevil.example%2F%3F%3A%2F%2Fmail.example.test%2F&flags=4&username=alice&password=secret",
        "destination=%2F%09%2Fevil.example%2F&flags=4&username=alice&password=secret",
        "destination=javascript%3A%2F%2Fmail.example.test%2F%250aalert(1)&flags=4&username=alice&password=secret",
    ] {
        let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[tokio::test]
async fn session_timeouts_follow_the_flags_and_expired_cookies_say_timeout() {
    let e = env().await;
    // Private computer (4): 3 * 480/2 h... = 720 min; public: 22.5 min (FbaModule key intervals).
    let key = crate::session::key(&e.state.config.data_dir);
    let c = crate::session::issue(&key, 1, "x", 4, 0);
    let cookies = cookie_header(&c.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect::<Vec<_>>());
    // A cookie whose TTL has passed: redirect with reason 3 on GET, 440 on POST.
    let r = send(&e, "GET", "/owa/", &[("cookie", &cookies)], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").ends_with("&reason=3"), "{}", r.header("location"));
    assert_eq!(send(&e, "POST", "/owa/service.svc", &[("cookie", &cookies)], "{}").await.status.as_u16(), 440);
    // Forged cookies are just "not logged on" (reason 0).
    let forged = "cadata=abc.def; cadataTTL=abc.def; cadataSig=zzz";
    let r = send(&e, "GET", "/owa/", &[("cookie", forged)], "").await;
    assert!(r.header("location").ends_with("&reason=0"));
    // The `[owa]` timeouts are validated.
    assert!(Config::from_toml("hostname = \"h\"\n[owa]\nprivate_timeout_minutes = 0\n").is_err());
    assert!(Config::from_toml("hostname = \"h\"\n[owa]\nprivate_timeout_minutes = 43200\npublic_timeout_minutes = 1\n").is_ok());
}

#[tokio::test]
async fn changing_the_password_ends_the_session() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &cookies)], "").await.status, StatusCode::OK);
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    e.state.store.set_password_hash(alice.id, &ex_auth::hash_password("other")).await.unwrap();
    let r = send(&e, "GET", "/owa/", &[("cookie", &cookies)], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").ends_with("&reason=2"));
}

#[tokio::test]
async fn basic_authentication_still_works_and_wrong_credentials_redirect() {
    let e = env().await;
    let ok = basic("alice@example.test", PW);
    assert_eq!(send(&e, "GET", "/owa/", &[("authorization", &ok)], "").await.status, StatusCode::OK);
    let bad = basic("alice@example.test", "wrong");
    let r = send(&e, "GET", "/owa/", &[("authorization", &bad)], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").ends_with("&reason=2"));
    // Without forms authentication the 401 challenge stays.
    let e2 = env_with("[owa]\nforms = false\n").await;
    let r = send(&e2, "GET", "/owa/", &[], "").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.headers.get_all("www-authenticate").iter().any(|v| v.to_str().unwrap().starts_with("Basic")));
}

#[tokio::test]
async fn canary_is_required_on_posts() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    // No canary yet: the POST gets 449 and a canary cookie to retry with.
    let r = send(&e, "POST", "/owa/service.svc", &[("cookie", &cookies), ("action", "PingOwa")], "{}").await;
    assert_eq!(r.status.as_u16(), 449);
    assert!(r.cookies().iter().any(|(k, _)| k == "X-OWA-CANARY"));
    let (cookies, canary) = get_canary(&e, &cookies).await;
    // Wrong header value: 449 again. Right value: served.
    assert_eq!(service(&e, &cookies, "nope", "PingOwa", &json!({})).await.status.as_u16(), 449);
    assert_eq!(service(&e, &cookies, &canary, "PingOwa", &json!({})).await.status, StatusCode::OK);
    // A canary of another user does not work.
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let bob_cookies = format!("{bob}; X-OWA-CANARY={canary}");
    assert_eq!(service(&e, &bob_cookies, &canary, "PingOwa", &json!({})).await.status.as_u16(), 449);
}

#[tokio::test]
async fn boot_data_and_user_configuration() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;

    let r = send(&e, "GET", "/owa/userbootsettings.ashx", &[("cookie", &cookies)], "").await;
    assert_eq!(r.status, StatusCode::OK);
    let v = r.json();
    assert_eq!(v["culture"], "en-US");
    assert_eq!(v["serverOwsVersion"], "V2017_08_18");
    assert_eq!(v["language"], "en");

    let r = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &Value::Null).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "application/json; charset=utf-8");
    assert_eq!(r.header("x-owa-httphandler"), "true");
    let cfg = r.json();
    let s = &cfg["SessionSettings"];
    assert_eq!(s["UserEmailAddress"], "alice@example.test");
    assert_eq!(s["UserDisplayName"], "Alice");
    assert!(s["UserLegacyExchangeDN"].as_str().unwrap().starts_with("/o=First Organization/"));
    // Index 5 of the default folder arrays is the Inbox (SessionDataHandler reads DefaultFolderIds[5]).
    assert_eq!(s["DefaultFolderNames"][5], "inbox");
    assert!(s["DefaultFolderIds"][5]["Id"].as_str().is_some_and(|i| !i.is_empty()), "{}", s["DefaultFolderIds"]);
    assert_eq!(s["DefaultFolderNames"][0], "None");

    let r = send(&e, "POST", "/owa/sessiondata.ashx?appcacheclient=0", &[("cookie", &cookies)], "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "application/x-javascript");
    assert_eq!(r.header("cache-control"), "no-cache, no-store");
    let sd = r.json();
    assert_eq!(sd["owaUserConfig"]["SessionSettings"]["UserEmailAddress"], "alice@example.test");
    let folders = &sd["findFolders"]["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(folders["ResponseClass"], "Success", "{folders}");
    let names: Vec<&str> = folders["RootFolder"]["Folders"].as_array().unwrap().iter().filter_map(|f| f["DisplayName"].as_str()).collect();
    // The client lists the folders in the order of the answer (`FoldersToMoveToTop`).
    assert_eq!(names[..4], ["Inbox", "Drafts", "Sent Items", "Deleted Items"], "{names:?}");
    // The mouse layout asks for conversations (`SessionDataHandler.GetFindConversationJsonRequest`).
    let fc = &sd["findConversation"];
    assert_eq!(fc["Header"]["ServerVersionInfo"]["Version"], "V2017_08_18");
    assert_eq!((fc["Body"]["ResponseClass"].clone(), fc["Body"]["ResponseCode"].clone()), (json!("Success"), json!("NoError")), "{fc}");
    assert_eq!(fc["Body"]["TotalConversationsInView"], 0);
    assert!(sd.get("findMailFolderItem").is_none());
}

/// Alice sends Bob a message and a reply to it: Bob sees one conversation of two messages in the inbox, found by
/// `FindConversation`, opened by `GetConversationItems` (nodes by Internet message id, linked by `In-Reply-To`).
#[tokio::test]
async fn conversations_group_by_topic_and_open_as_nodes() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    let req = |body: Value| json!({"__type": "X", "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"}, "Body": body});
    let send_mail = |who: &'static str, subject: &'static str, text: &'static str, to: &'static str| {
        let (e, who_c, who_k) = (&e, if who == "alice" { alice.clone() } else { bob.clone() }, if who == "alice" { a_canary.clone() } else { b_canary.clone() });
        async move {
            let r = service(e, &who_c, &who_k, "CreateItem", &req(json!({
                "__type": "CreateItemRequest:#Exchange", "MessageDisposition": "SendAndSaveCopy",
                "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}},
                "Items": [{"__type": "Message:#Exchange", "Subject": subject,
                    "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": text},
                    "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": to, "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]
            }))).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        }
    };
    send_mail("alice", "Plan", "first", "bob@example.test").await;
    let find = |folder: &'static str| {
        let (e, c, k) = (&e, bob.clone(), b_canary.clone());
        async move {
            service(e, &c, &k, "FindConversation", &json!({"__type": "FindConversationJsonRequest:#Exchange", "Header": {"RequestServerVersion": "Exchange2013"},
                "Body": {"__type": "FindConversationRequest:#Exchange", "ShapeName": "ConversationListView",
                    "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "IdOnly"},
                    "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": folder}},
                    "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 25},
                    "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}}]}})).await
        }
    };
    // Delivery is asynchronous: the reply is sent once the first message has arrived, so the order is the order of sending.
    for _ in 0..50 {
        if find("inbox").await.json()["Body"]["Conversations"][0]["MessageCount"] == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    send_mail("alice", "RE: Plan", "second", "bob@example.test").await;
    let mut conv = Value::Null;
    let mut last = String::new();
    for _ in 0..50 {
        let r = find("inbox").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        last = r.body.clone();
        let body = r.json()["Body"].clone();
        if body["Conversations"][0]["MessageCount"] == 2 {
            conv = body;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!conv.is_null(), "no conversation of two messages arrived: {last}");
    let c = &conv["Conversations"][0];
    assert_eq!(conv["TotalConversationsInView"], 1, "{conv:#}");
    assert_eq!(conv["IndexedOffset"], 1);
    assert_eq!((c["ConversationTopic"].clone(), c["UnreadCount"].clone(), c["GlobalMessageCount"].clone()), (json!("Plan"), json!(2), json!(2)), "{c}");
    assert_eq!(c["UniqueSenders"], json!(["Alice"]));
    assert_eq!(c["Preview"], "second");
    assert_eq!(c["FamilyId"], c["ConversationId"]);
    assert_eq!((c["IsLocked"].clone(), c["MailboxScope"].clone()), (json!(false), Value::Null));
    assert_eq!(c["ItemIds"].as_array().unwrap().len(), 2);
    // The sender's Sent Items hold the same conversation: the folder numbers are the folder's, the global ones the mailbox's.
    let r = service(&e, &alice, &a_canary, "FindConversation", &json!({"Header": {"RequestServerVersion": "Exchange2013"},
        "Body": {"ConversationShape": {"BaseShape": "Default"},
            "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}}}})).await;
    let s = r.json()["Body"]["Conversations"][0].clone();
    assert_eq!((s["MessageCount"].clone(), s["GlobalMessageCount"].clone(), s["UnreadCount"].clone()), (json!(2), json!(2), json!(0)), "{s}");
    // Open it: nodes of one item each, the reply points at the first message.
    let r = service(&e, &bob, &b_canary, "GetConversationItems", &json!({"Header": {"RequestServerVersion": "Exchange2013"},
        "Body": {"ShapeName": "ItemPart", "ItemShape": {"BaseShape": "IdOnly"}, "SortOrder": "DateOrderAscending", "MaxItemsToReturn": 20,
            "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": c["ConversationId"]["Id"]}}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = r.json()["Body"]["ResponseMessages"]["Items"][0].clone();
    assert_eq!(m["ResponseCode"], "NoError", "{m}");
    let nodes = m["Conversation"]["ConversationNodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2, "{m}");
    assert_eq!(m["Conversation"]["TotalConversationNodesCount"], 2);
    assert_eq!(nodes[0]["Items"][0]["Subject"], "Plan");
    assert_eq!(nodes[1]["Items"][0]["Subject"], "RE: Plan");
    assert_eq!(nodes[1]["IsRootNode"], false);
    assert!(nodes[1]["Items"][0]["UniqueBody"]["Value"].as_str().unwrap().contains("second"));
    // Bob answers with a response object: RE: is not doubled, the thread headers link it, the original shows as replied to.
    let last_id = nodes[1]["Items"][0]["ItemId"].clone();
    let r = service(&e, &bob, &b_canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"},
        "Body": {"MessageDisposition": "SendAndSaveCopy",
            "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}},
            "Items": [{"__type": "ReplyToItem:#Exchange", "ReferenceItemId": {"__type": "ItemId:#Exchange", "Id": last_id["Id"], "ChangeKey": last_id["ChangeKey"]},
                "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "thanks"}}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let again = find("inbox").await.json()["Body"]["Conversations"][0].clone();
    assert_eq!((again["IconIndex"].clone(), again["GlobalMessageCount"].clone()), (json!("MailReplied"), json!(3)), "{again}");
    // An id of another mailbox's conversation, and a conversation without messages, are errors.
    let r = service(&e, &bob, &b_canary, "GetConversationItems", &json!({"Header": {"RequestServerVersion": "Exchange2013"},
        "Body": {"ItemShape": {"BaseShape": "IdOnly"}, "Conversations": [{"ConversationId": {"Id": "AAAA"}}]}})).await;
    assert_ne!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError");
}

#[tokio::test]
async fn compose_send_and_read_through_the_json_service() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let req = |body: Value| json!({"__type": "X", "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"}, "Body": body});

    // Save a draft, then send it (CreateItem + SendItem, as OWA's compose does).
    let r = service(&e, &cookies, &canary, "CreateItem", &req(json!({
        "__type": "CreateItemRequest:#Exchange", "MessageDisposition": "SaveOnly",
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "drafts"}},
        "Items": [{"__type": "Message:#Exchange", "Subject": "Lunch?",
            "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "Noon at the usual place."},
            "ToRecipients": [{"__type": "EmailAddressWrapper:#Exchange", "Name": "Bob", "EmailAddress": "bob@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]
    }))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    assert_eq!(v["Header"]["ServerVersionInfo"]["MajorVersion"], 15);
    let msg = &v["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(msg["__type"], "ItemInfoResponseMessage:#Exchange");
    assert_eq!(msg["ResponseCode"], "NoError", "{msg}");
    let id = msg["Items"][0]["ItemId"].clone();
    assert!(id["Id"].as_str().is_some());

    let r = service(&e, &cookies, &canary, "SendItem", &req(json!({
        "__type": "SendItemRequest:#Exchange", "SaveItemToFolder": true,
        "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]}],
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}}
    }))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseClass"], "Success", "{}", r.body);

    // Bob finds it in his inbox and reads it.
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, bob_canary) = get_canary(&e, &bob).await;
    let mut found = Value::Null;
    for _ in 0..50 {
        let r = service(&e, &bob, &bob_canary, "FindItem", &req(json!({
            "__type": "FindItemRequest:#Exchange", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default"}, "Traversal": "Shallow",
            "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}],
            "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10}
        }))).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let items = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"].clone();
        if let Some(first) = items.get(0) {
            found = first.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(found["Subject"], "Lunch?", "delivery did not arrive: {found}");
    assert_eq!(found["__type"], "Message:#Exchange");
    let r = service(&e, &bob, &bob_canary, "GetItem", &req(json!({
        "__type": "GetItemRequest:#Exchange", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "AllProperties", "BodyType": "Text"},
        "ItemIds": [{"__type": "ItemId:#Exchange", "Id": found["ItemId"]["Id"]}]
    }))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0];
    assert_eq!(m["Subject"], "Lunch?");
    assert!(m["Body"]["Value"].as_str().unwrap().contains("Noon at the usual place."), "{m}");
    assert_eq!(m["From"]["Mailbox"]["EmailAddress"], "alice@example.test");
}

#[tokio::test]
async fn service_errors_and_unknown_actions() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    // Unknown action: not routed.
    assert_eq!(service(&e, &cookies, &canary, "NoSuchAction", &json!({})).await.status, StatusCode::NOT_FOUND);
    // Broken JSON: the 500 fault envelope.
    let r = send(&e, "POST", "/owa/service.svc", &[("cookie", &cookies), ("x-owa-canary", &canary), ("action", "GetItem")], "{not json").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    let b = &r.json()["Body"];
    assert_eq!((b["ErrorCode"].clone(), b["ResponseCode"].clone()), (json!(500), json!("ErrorInternalServerError")));
    // The action may also be the last path segment.
    let r = send(&e, "POST", "/owa/service.svc/PingOwa", &[("cookie", &cookies), ("x-owa-canary", &canary)], "").await;
    assert_eq!(r.status, StatusCode::OK);
    // An EWS fault (unknown folder id) keeps its ResponseCode in the response message, not as a fault.
    let r = service(&e, &cookies, &canary, "GetFolder", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "FolderShape": {"BaseShape": "IdOnly"}, "FolderIds": [{"__type": "FolderId:#Exchange", "Id": "AAAA"}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_ne!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError");
}

/// The session of an AD user ends when AD has a new password (`FbaModule` signs in with the cookie's password every time), and
/// only what the user does renews it (`Utility.IsOwaUserActivityRequest`).
#[tokio::test]
async fn sessions_end_at_an_ad_password_change_and_only_activity_renews_them() {
    let e = env().await;
    let store = &e.state.store;
    let id = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let set = |v: &'static str| async move { store.set_attr(id, ex_store::attrs::PWD_LAST_SET, v, ex_store::Source::Ad).await.unwrap() };
    set("133800000000000000").await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let get = |path: &'static str, cookies: String| {
        let e = &e;
        async move { send(e, "GET", path, &[("cookie", &cookies)], "").await }
    };
    assert_eq!(get("/owa/", cookies.clone()).await.status, StatusCode::OK);
    // A session past half of its lifetime (issued long ago, still valid).
    let key = crate::session::key(&e.state.config.data_dir);
    let tag = crate::session::current_tag(store, &store.account(id).await.unwrap()).await.unwrap();
    let now = crate::session::now();
    let cadata = crate::session::seal(&key, "cadata", &format!("{id}|{}|4|{tag}", now - 30_000));
    let ttl = crate::session::seal(&key, "cadataTTL", &format!("{}|4|{id}", now + 600));
    let old = format!("cadata={cadata}; cadataTTL={ttl}; cadataSig={}", crate::session::mac(&key, "cadataSig", &cadata));
    let renewed = |r: &Resp| r.cookies().iter().any(|(k, _)| k == "cadata");
    assert!(renewed(&get("/owa/", old.clone()).await));
    let r = get("/owa/?UA=0", old.clone()).await;
    assert!(r.status == StatusCode::OK && !renewed(&r));
    set("133900000000000000").await;
    for c in [cookies, old] {
        let r = get("/owa/", c).await;
        assert_eq!(r.status, StatusCode::FOUND);
        assert!(r.header("location").contains("/owa/auth/logon.aspx"), "{}", r.header("location"));
    }
}

/// A mailbox without a culture goes through `languageselection.aspx` and `lang.owa` once; afterwards its culture and
/// time zone are what the boot data says (and what EWS clients see in `OWA.UserOptions`).
#[tokio::test]
async fn language_selection_sets_culture_and_time_zone_per_mailbox() {
    let client = tempfile::tempdir().unwrap();
    let g = client.path().join("prem/15.2.2562.57/scripts/globalize");
    std::fs::create_dir_all(&g).unwrap();
    std::fs::write(g.join("globalize.culture.en-us.js"), "x{englishName:\"English (United States)\",nativeName:\"English (United States)\",isRTL:!1}").unwrap();
    std::fs::write(g.join("globalize.culture.de-de.js"), "x{englishName:\"German (Germany)\",nativeName:\"Deutsch (Deutschland)\",isRTL:!1}").unwrap();
    std::fs::write(g.join("globalize.culture.ar-ae.js"), "x{englishName:\"Arabic (U.A.E.)\",nativeName:\"Arabic (UAE)\",isRTL:!0}").unwrap();
    let e = env_with(&format!("[owa]\nclient_dir = {:?}\n", client.path())).await;
    let cookies = logon(&e, "carol@example.test", "secret", "4").await;
    let get = |p: &str| {
        let (cookies, e, p) = (cookies.clone(), &e, p.to_owned());
        async move { send(e, "GET", &p, &[("cookie", &cookies)], "").await }
    };
    // Before the choice: the page, sessiondata (with the wanted url) and the boot settings all lead to the language page.
    let r = get("/owa/").await;
    assert_eq!((r.status, r.header("location")), (StatusCode::FOUND, "/owa/languageselection.aspx"));
    let r = get("/owa/sessiondata.ashx?appcacheclient=0").await;
    assert_eq!(r.header("location"), "/owa/languageselection.aspx?url=/owa/?appcacheclient%3d0");
    assert_eq!(get("/owa/userbootsettings.ashx").await.header("location"), "/owa/languageselection.aspx");
    // The page lists the client's cultures and the time zones, and keeps a destination on this host only.
    let r = get("/owa/languageselection.aspx?url=%2Fowa%2F%3Fx%3D1").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let canary = r.cookies().into_iter().find(|(k, _)| k == "X-OWA-CANARY").expect("canary cookie").1;
    for needle in ["name=\"localeName\"", "value=\"de-DE\"", "Deutsch (Deutschland)", "name=\"tzid\"", "W. Europe Standard Time", "name=\"destination\" value=\"/owa/?x=1\""] {
        assert!(r.body.contains(needle), "{needle}");
    }
    let r = get("/owa/languageselection.aspx?url=https%3A%2F%2Fevil.example%2F").await;
    assert!(r.body.contains("name=\"destination\" value=\"\""), "{}", r.body);
    // The post: canary field, a supported culture and a listed time zone.
    let cookies = format!("{cookies}; X-OWA-CANARY={canary}");
    let post = |body: String| {
        let (cookies, e) = (cookies.clone(), &e);
        async move { send(e, "POST", "/owa/lang.owa", &[("cookie", &cookies), ("content-type", FORM)], &body).await }
    };
    assert_eq!(post("localeName=de-DE&tzid=W.+Europe+Standard+Time&X-OWA-CANARY=nope".into()).await.status.as_u16(), 449);
    assert_eq!(post(format!("localeName=xx-XX&tzid=UTC&X-OWA-CANARY={canary}")).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(post(format!("localeName=de-DE&tzid=Nowhere&X-OWA-CANARY={canary}")).await.status, StatusCode::BAD_REQUEST);
    let r = post(format!("destination=%2F%5Cevil.example%2F&localeName=de-de&tzid=W.+Europe+Standard+Time&X-OWA-CANARY={canary}")).await;
    assert_eq!((r.status, r.header("location")), (StatusCode::FOUND, "/owa/"));
    let r = post(format!("destination=https%3A%2F%2Fevil.example%2F&localeName=de-de&tzid=W.+Europe+Standard+Time&saveLanguageAndTimezone=1&X-OWA-CANARY={canary}")).await;
    assert_eq!((r.status, r.header("location")), (StatusCode::FOUND, "/owa/"));
    assert!(r.cookies().contains(&("mkt".to_owned(), "de-DE".to_owned())));
    // Now the mailbox has its own settings.
    let cookies2 = cookies.clone();
    let boot = send(&e, "GET", "/owa/userbootsettings.ashx", &[("cookie", &cookies2)], "").await.json();
    assert_eq!((boot["culture"].clone(), boot["language"].clone(), boot["isRtl"].clone()), (json!("de-DE"), json!("de"), json!(false)));
    let sd = send(&e, "POST", "/owa/sessiondata.ashx", &[("cookie", &cookies2)], "").await.json();
    let (s, o) = (&sd["owaUserConfig"]["SessionSettings"], &sd["owaUserConfig"]["UserOptions"]);
    assert_eq!((s["UserCulture"].clone(), o["TimeZone"].clone()), (json!("de-DE"), json!("W. Europe Standard Time")));
    let ranges = o["MailboxTimeZoneOffset"][0]["OffsetRanges"].as_array().unwrap();
    assert!(ranges.len() >= 6 && ranges.iter().all(|r| [60, 120].contains(&r["Offset"].as_i64().unwrap())), "{ranges:?}");
    // EWS sees the same `OWA.UserOptions` entry; the other mailboxes are untouched.
    let carol = e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap();
    assert_eq!(ex_ews::mailbox_option(&e.state.store, carol.id, "timezone").await.as_deref(), Some("W. Europe Standard Time"));
    let typed = |t: &str, v: &str| json!({"__type": "UserConfigurationDictionaryObject:#Exchange", "Type": t, "Value": [v]});
    let r = service(&e, &cookies, &canary, "UpdateUserConfiguration", &json!({"__type": "UpdateUserConfigurationJsonRequest:#Exchange",
        "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"},
        "Body": {"__type": "UpdateUserConfigurationRequest:#Exchange", "UserConfiguration": {"__type": "ServiceUserConfiguration:#Exchange",
            "UserConfigurationName": {"__type": "UserConfigurationNameType:#Exchange", "Name": "OWA.UserOptions",
                "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "root"}},
            "Dictionary": [{"__type": "UserConfigurationDictionaryEntry:#Exchange", "DictionaryKey": typed("String", "previewmarkasread"),
                "DictionaryValue": typed("Integer32", "2")}]}}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    for (k, v) in [("timezone", "W. Europe Standard Time"), ("previewmarkasread", "2")] {
        assert_eq!(ex_ews::mailbox_option(&e.state.store, carol.id, k).await.as_deref(), Some(v), "{k}");
    }
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let a = send(&e, "GET", "/owa/userbootsettings.ashx", &[("cookie", &alice)], "").await.json();
    assert_eq!(a["culture"], "en-US");
}

/// Downloads of attachments follow `AttachmentHandler`: always `attachment`, nosniff, force-save types `noopen`, blocked types
/// are not sent, the file name cannot leave the header value.
#[tokio::test]
async fn attachment_downloads_follow_the_policy_and_escape_file_names() {
    use base64::Engine;
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
    let files: [(&str, &str, &[u8]); 5] = [
        ("note.txt", "text/plain", b"hello"),
        ("page.html", "text/html", b"<script>alert(1)</script>"),
        ("tool.exe", "application/octet-stream", b"MZ"),
        ("we\"ird; na\u{ef}ve.txt", "text/plain", b"odd"),
        ("pic.png", "image/png", b"\x89PNG"),
    ];
    let atts: Vec<Value> = files.iter().map(|(n, c, d)| json!({"__type": "FileAttachment:#Exchange", "Name": n, "ContentType": c, "Content": b64(d)})).collect();
    let r = service(&e, &cookies, &canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "MessageDisposition": "SaveOnly",
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "drafts"}},
        "Items": [{"__type": "Message:#Exchange", "Subject": "files", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "x"}, "Attachments": atts}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let item = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"].clone();
    let r = service(&e, &cookies, &canary, "GetItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Attachments"}]},
        "ItemIds": [{"__type": "ItemId:#Exchange", "Id": item["Id"]}]}})).await;
    let listed = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["Attachments"].clone();
    let ids: Vec<String> = listed.as_array().unwrap().iter().map(|a| a["AttachmentId"]["Id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(ids.len(), 5, "{listed}");
    let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
    let get = |path: String, ua: &'static str| {
        let (cookies, e) = (cookies.clone(), &e);
        async move { send(e, "GET", &path, &[("cookie", &cookies), ("user-agent", ua)], "").await }
    };
    const CHROME: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120 Safari/537.36";
    let file = |i: usize, extra: &str| format!("/owa/service.svc/s/GetFileAttachment?id={}&isImagePreview=false&asDataUri=false{extra}&X-OWA-CANARY={}", enc(&ids[i]), enc(&canary));
    // A text file: sent, as an attachment, never sniffed.
    let r = get(file(0, ""), CHROME).await;
    assert_eq!((r.status, r.body.as_str()), (StatusCode::OK, "hello"));
    assert_eq!(r.header("content-type"), "text/plain; authoritative=true;");
    assert_eq!(r.header("content-disposition"), "attachment; filename=\"note.txt\"");
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert_eq!(r.header("cache-control"), "private");
    // HTML is force-saved: attachment, noopen, nosniff.
    let r = get(file(1, ""), CHROME).await;
    assert_eq!((r.header("content-disposition"), r.header("x-download-options"), r.header("x-content-type-options")), ("attachment; filename=\"page.html\"", "noopen", "nosniff"));
    // A blocked type is not sent without an image preview request.
    let r = get(file(2, ""), CHROME).await;
    assert_eq!((r.status, r.body.as_str(), r.header("content-type"), r.header("content-disposition")), (StatusCode::OK, "", "application/json; charset=utf-8", ""));
    // The file name is escaped for Chrome and for Firefox, and ends no header.
    let r = get(file(3, ""), CHROME).await;
    assert_eq!(r.header("content-disposition"), "attachment; filename=\"we%22ird%3b%20na%c3%afve.txt\"");
    let r = get(file(3, ""), "Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0").await;
    assert_eq!(r.header("content-disposition"), "attachment; filename*=UTF-8''we%22ird%3b%20na%c3%afve.txt");
    // Image preview: no caching; a thumbnail of an image is the image (named thumbnail_*.jpg), of other files nothing.
    let r = get(file(4, "").replace("isImagePreview=false", "isImagePreview=true"), CHROME).await;
    assert_eq!((r.header("cache-control"), r.header("pragma")), ("no-cache, no-store", "no-cache"));
    let thumb = |i: usize, kind: &str| format!("/owa/service.svc/s/GetAttachmentThumbnail?id={}&thumbnailType={kind}", enc(&ids[i]));
    let r = get(thumb(4, "Small"), CHROME).await;
    assert_eq!((!r.body.is_empty(), r.header("content-disposition")), (true, "attachment; filename=\"thumbnail_pic.jpg\""));
    let r = get(thumb(0, "Small"), CHROME).await;
    assert_eq!((r.status, r.body.as_str(), r.header("content-type")), (StatusCode::OK, "", "application/json; charset=utf-8"));
    let r = get(thumb(0, "LargeOrOriginalFile"), CHROME).await;
    assert_eq!(r.body, "hello");
    // Ranges, data URIs, and the canary.
    let r = send(&e, "GET", &file(0, ""), &[("cookie", &cookies), ("user-agent", CHROME), ("range", "bytes=1-2")], "").await;
    assert_eq!((r.status, r.body.as_str(), r.header("content-range")), (StatusCode::PARTIAL_CONTENT, "el", "bytes 1-2/5"));
    let r = get(file(0, "").replace("asDataUri=false", "asDataUri=true"), CHROME).await;
    assert_eq!(r.body, "data:text/plain;base64,aGVsbG8=");
    let no_canary = format!("/owa/service.svc/s/GetFileAttachment?id={}&isImagePreview=false&asDataUri=false", enc(&ids[0]));
    assert_eq!(get(no_canary, CHROME).await.status.as_u16(), 449);
    let r = get(format!("/owa/service.svc/s/GetFileAttachment?id=AAAA&isImagePreview=false&asDataUri=false&X-OWA-CANARY={}", enc(&canary)), CHROME).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(r.json()["Body"]["ExceptionName"], "OwaInvalidRequestException");
    // Another mailbox's attachment is not reachable with this id.
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, bob_canary) = get_canary(&e, &bob).await;
    let p = format!("/owa/service.svc/s/GetFileAttachment?id={}&isImagePreview=false&asDataUri=false&X-OWA-CANARY={}", enc(&ids[0]), enc(&bob_canary));
    let r = send(&e, "GET", &p, &[("cookie", &bob), ("user-agent", CHROME)], "").await;
    assert!(r.body.is_empty() || r.status != StatusCode::OK, "{} {}", r.status, r.body);
    assert_ne!(r.body, "hello");
}

/// The calls the real client makes at start (recorded on the lab): ping, notification channel, telemetry, small JSON
/// actions, and the `X-OWA-Version` header the client decides on.
#[tokio::test]
async fn start_up_calls_of_the_client_are_answered_like_the_lab() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let r = send(&e, "GET", "/owa/ping.owa?UA=0", &[("cookie", &cookies)], "").await;
    assert_eq!((r.status.as_u16(), r.body.as_str(), r.header("x-owa-version")), (242, "", "15.2.2562.57"));
    let r = send(&e, "POST", "/owa/ev.owa2?ns=PendingRequest&ev=FinishNotificationRequest&UA=0&Fn=1", &[("cookie", &cookies), ("x-owa-canary", &canary)], "").await;
    assert_eq!(r.body, r#"{"syncFnshRq":0}"#);
    let r = send(&e, "POST", "/owa/plt1.ashx?cId=x&msg=success;200", &[("cookie", &cookies)], "").await;
    assert_eq!((r.status, r.header("content-type")), (StatusCode::OK, "image/gif"));
    let r = send(&e, "GET", "/owa/service.svc/s/GetPersonaPhoto?email=alice%40example.test&size=HR96x96", &[("cookie", &cookies)], "").await;
    assert_eq!(r.header("content-type"), "image/gif");
    let r = service(&e, &cookies, &canary, "GetDaysUntilPasswordExpiration", &json!({})).await;
    assert_eq!((r.body.as_str(), r.header("x-owa-version"), r.header("x-owa-owsversion")), ("-1", "15.2.2562.57", "V2017_08_18"));
    let r = service(&e, &cookies, &canary, "GetUserVoiceData", &json!({})).await;
    assert_eq!((r.status, r.body.as_str()), (StatusCode::OK, ""));
    let r = service(&e, &cookies, &canary, "GetOtherMailboxConfiguration", &json!({})).await;
    assert_eq!(r.json()["OtherMailboxEntries"], json!([]));
    let r = service(&e, &cookies, &canary, "GetMailboxMessageConfiguration", &json!({})).await;
    assert_eq!((r.json()["WasSuccessful"].clone(), r.json()["Options"]["DefaultFontName"].clone()), (json!(true), json!("Calibri")));
    let r = service(&e, &cookies, &canary, "GetAllowedOptions", &json!({"Header": {"RequestServerVersion": "Exchange2013"}})).await;
    assert!(r.json()["AllowedOptions"].as_array().unwrap().contains(&json!("Regional")));
    let r = service(&e, &cookies, &canary, "GetCalendarFolders", &json!({})).await;
    let v = r.json();
    assert_eq!(v["CalendarGroups"][0]["GroupName"], "My Calendars");
    assert_eq!(v["CalendarGroups"][0]["Calendars"][0]["IsDefaultCalendar"], true);
    // Exchange's first-run provisioning creates the read-only Birthdays calendar (charm Cake, `IPF.Appointment.Birthday`).
    let cals = v["CalendarGroups"][0]["Calendars"].as_array().unwrap();
    let b = cals.iter().find(|c| c["CalendarFolderType"] == 3).expect("Birthdays calendar");
    assert_eq!((b["CalendarName"].clone(), b["IsReadOnly"].clone(), b["CanShare"].clone()), (json!("Birthdays"), json!(true), json!(false)));
    let plain = v["CalendarFolders"].as_array().unwrap().iter().find(|f| f["DisplayName"] == "Birthdays").expect("Birthdays folder");
    assert_eq!(plain["Charm"], "Cake");
    let r = service(&e, &cookies, &canary, "SubscribeToNotification", &json!({"request": {}, "subscriptionData": [
        {"SubscriptionId": "NewMailNotification", "Parameters": {"NotificationType": "NewMailNotification"}},
        {"SubscriptionId": "SuiteNotification", "Parameters": {"NotificationType": "SuiteNotification"}}]})).await;
    let v = r.json();
    assert_eq!((v[0]["SuccessfullyCreated"].clone(), v[1]["SuccessfullyCreated"].clone()), (json!(true), json!(false)));
}

/// The notification channel (`PendingRequestEventHandler`): the first finish call hands out the channel id, the pending get stays
/// open and carries the payloads of a message that arrives, in the `<script>` framing the client cuts apart.
#[tokio::test]
async fn new_mail_is_pushed_on_the_pending_get() {
    use futures_util::StreamExt;
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    let hdr = json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"});
    let r = service(&e, &bob, &b_canary, "GetFolder", &json!({"__type": "GetFolderJsonRequest:#Exchange", "Header": hdr, "Body": {"__type": "GetFolderRequest:#Exchange",
        "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"}, "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}]}})).await;
    let inbox = r.json()["Body"]["ResponseMessages"]["Items"][0]["Folders"][0]["FolderId"]["Id"].as_str().unwrap().to_owned();
    let row = format!("RowNotification{inbox}");
    let r = service(&e, &bob, &b_canary, "SubscribeToNotification", &json!({"request": {"__type": "NotificationSubscribeJsonRequest:#Exchange", "Header": {
        "__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013", "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange",
            "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "Tokyo Standard Time"}}}}, "subscriptionData": [
        {"SubscriptionId": "NewMailNotification", "Parameters": {"NotificationType": "NewMailNotification"}},
        {"SubscriptionId": row, "Parameters": {"NotificationType": "RowNotification", "FolderId": inbox, "IsConversation": true}},
        {"SubscriptionId": "HierarchyNotification", "Parameters": {"NotificationType": "HierarchyNotification"}}]})).await;
    assert_eq!(r.json()[1]["SuccessfullyCreated"], true, "{}", r.body);
    let r = send(&e, "POST", "/owa/ev.owa2?ns=PendingRequest&ev=FinishNotificationRequest&UA=0", &[("cookie", &bob), ("x-owa-canary", &b_canary)], "").await;
    let cid = r.json()["cid"].as_str().unwrap().to_owned();
    assert_eq!(r.json()["syncFnshRq"], 0);
    let path = format!("/owa/ev.owa2?ns=PendingRequest&ev=PendingNotificationRequest&UA=0&cid={cid}&brwnm=chrome&n=1");
    // The GET needs the canary (`OwaRequestHandler.IsRequestWithCanary`, Oeh): a link from another site cannot open the channel.
    for p in [path.clone(), format!("{path}&X-OWA-CANARY={a_canary}")] {
        assert_eq!(send(&e, "GET", &p, &[("cookie", &bob)], "").await.status.as_u16(), 449, "{p}");
    }
    let path = format!("{path}&X-OWA-CANARY={b_canary}");
    let req = Request::builder().method("GET").uri(path).header("host", "mail.example.test").header("cookie", &bob).body(Body::empty()).unwrap();
    let resp = handle(e.state.clone(), req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
    let mut stream = resp.into_body().into_data_stream();
    let mut seen = String::new();
    let read_until = async |stream: &mut axum::body::BodyDataStream, seen: &mut String, until: &str| {
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !seen.contains(until) {
            let chunk = tokio::time::timeout_at(end, stream.next()).await.unwrap_or_else(|_| panic!("no {until} in {seen}")).expect("stream ended").unwrap();
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
    };
    read_until(&mut stream, &mut seen, "{id:'pg',data:'noerr'}").await;
    assert!(seen.contains("{id:'pg',data:'alive1',mark:'0'}") && !seen.contains("reinitSubscription"), "{seen}");
    // A message from Alice arrives.
    let m = json!({"__type": "CreateItemJsonRequest:#Exchange", "Header": hdr, "Body": {"__type": "CreateItemRequest:#Exchange", "MessageDisposition": "SendAndSaveCopy",
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}},
        "Items": [{"__type": "Message:#Exchange", "Subject": "Push me", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "x"},
            "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "bob@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]}});
    assert_eq!(service(&e, &alice, &a_canary, "CreateItem", &m).await.status, StatusCode::OK);
    read_until(&mut stream, &mut seen, "\"EventType\":\"RowAdded\"").await;
    // The new-mail payload, the folder's new counts and the added conversation row (the lab sends the same members).
    assert!(seen.contains("\"Subject\":\"Push me\"") && seen.contains("\"Sender\":\"Alice\"") && seen.contains("\"PreviewText\":\"x\""), "{seen}");
    assert!(seen.contains(&row) && seen.contains("\"ConversationTopic\":\"Push me\"") && seen.contains("\"unreadCount\":1"), "{seen}");
    // The row's times are in the subscriber's time zone (`RowNotificationHandler.TimeZone`), like the rows of the list it goes into.
    for k in ["LastDeliveryTime", "LastDeliveryOrRenewTime"] {
        let t = seen.split(&format!("\"{k}\":\"")).nth(1).and_then(|t| t.split('"').next()).unwrap_or_default();
        assert!(t.ends_with("+09:00"), "{k} {t}: {seen}");
    }
    // The client's finish call ends the open request.
    let r = send(&e, "POST", &format!("/owa/ev.owa2?ns=PendingRequest&ev=FinishNotificationRequest&UA=0&cid={cid}"), &[("cookie", &bob), ("x-owa-canary", &b_canary)], "").await;
    assert_eq!(r.body, format!("{{\"cid\":\"{cid}\",\"syncFnshRq\":1}}"));
    read_until(&mut stream, &mut seen, "{id:'pg',data:'alive0'}").await;
    // A channel id has to be a GUID (`ListenerChannelsManager.IsValidChannelId`).
    let r = send(&e, "POST", "/owa/ev.owa2?ns=PendingRequest&ev=FinishNotificationRequest&cid=not-a-guid", &[("cookie", &bob), ("x-owa-canary", &b_canary)], "").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn only_a_delivery_is_pushed_as_new_mail() {
    use futures_util::StreamExt;
    let e = env().await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, canary) = get_canary(&e, &bob).await;
    let store = &e.state.store;
    let acct = store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, ex_store::FolderRole::Inbox).await.unwrap().id;
    let drafts = store.folder_by_role(acct, ex_store::FolderRole::Drafts).await.unwrap().id;
    let raw = |subject: &str| format!("From: A <a@example.test>\r\nTo: bob@example.test\r\nSubject: {subject}\r\n\r\nx\r\n").into_bytes();
    let moved = store.append_message(acct, drafts, &raw("Moved unread"), ex_store::Flags::default(), &[], None).await.unwrap().id;
    let copied = store.append_message(acct, drafts, &raw("Copied unread"), ex_store::Flags::default(), &[], None).await.unwrap().id;
    let r = service(&e, &bob, &canary, "SubscribeToNotification", &json!({"request": {}, "subscriptionData": [
        {"SubscriptionId": "NewMailNotification", "Parameters": {"NotificationType": "NewMailNotification"}},
        {"SubscriptionId": "HierarchyNotification", "Parameters": {"NotificationType": "HierarchyNotification"}}]})).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = send(&e, "POST", "/owa/ev.owa2?ns=PendingRequest&ev=FinishNotificationRequest&UA=0", &[("cookie", &bob), ("x-owa-canary", &canary)], "").await;
    let cid = r.json()["cid"].as_str().unwrap().to_owned();
    let path = format!("/owa/ev.owa2?ns=PendingRequest&ev=PendingNotificationRequest&UA=0&cid={cid}&X-OWA-CANARY={canary}");
    let req = Request::builder().method("GET").uri(path).header("host", "mail.example.test").header("cookie", &bob).body(Body::empty()).unwrap();
    let mut stream = handle(e.state.clone(), req).await.into_body().into_data_stream();
    let mut seen = String::new();
    let read_until = async |stream: &mut axum::body::BodyDataStream, seen: &mut String, until: &str| {
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !seen.contains(until) {
            let chunk = tokio::time::timeout_at(end, stream.next()).await.unwrap_or_else(|_| panic!("no {until} in {seen}")).expect("stream ended").unwrap();
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
    };
    read_until(&mut stream, &mut seen, "{id:'pg',data:'noerr'}").await;
    store.move_item(acct, moved, inbox).await.unwrap();
    store.copy_item(acct, copied, inbox).await.unwrap();
    read_until(&mut stream, &mut seen, "\"unreadCount\":2").await;
    assert!(!seen.contains("\"Sender\""), "{seen}");
    store.append_delivered(acct, inbox, &raw("Delivered"), ex_store::Flags::default()).await.unwrap();
    read_until(&mut stream, &mut seen, "\"Subject\":\"Delivered\"").await;
    assert_eq!(seen.matches("\"Sender\"").count(), 1, "{seen}");
}

#[tokio::test]
async fn client_files_come_from_the_configured_directory_only() {
    let e = env().await;
    let client = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(client.path().join("prem/15.2.2562.57/scripts")).unwrap();
    std::fs::write(client.path().join("prem/15.2.2562.57/scripts/boot.0.wide.js"), "var a=1;").unwrap();
    std::fs::write(client.path().join("default.aspx"), "<%@ Page %>").unwrap();
    std::fs::write(client.path().join("web.config"), "secret").unwrap();
    let cfg = format!("[owa]\nclient_dir = {:?}\n", client.path());
    let e2 = env_with(&cfg).await;
    let _ = &e.dir;
    let cookies = logon(&e2, "alice@example.test", "secret", "4").await;
    let get = |p: &'static str| {
        let cookies = cookies.clone();
        let e2 = &e2;
        async move { send(e2, "GET", p, &[("cookie", &cookies)], "").await }
    };
    let r = get("/owa/prem/15.2.2562.57/scripts/boot.0.wide.js").await;
    assert_eq!((r.status, r.body.as_str()), (StatusCode::OK, "var a=1;"));
    assert_eq!(r.header("content-type"), "application/x-javascript");
    assert!(r.header("cache-control").contains("max-age=31536000"));
    let etag = r.header("etag").to_owned();
    let r2 = send(&e2, "GET", "/owa/prem/15.2.2562.57/scripts/boot.0.wide.js", &[("cookie", &cookies), ("if-none-match", &etag)], "").await;
    assert_eq!(r2.status, StatusCode::NOT_MODIFIED);
    // Templates, configs and anything outside the directory are never served.
    for p in ["/owa/web.config", "/owa/default.aspx.js", "/owa/prem/../web.config", "/owa/prem/%2e%2e/web.config", "/owa/prem/15.2.2562.57/missing.js"] {
        assert_eq!(get(p).await.status, StatusCode::NOT_FOUND, "{p}");
    }
    // Static files need a logon (except under /owa/auth/), and without client_dir there are none.
    assert_eq!(send(&e2, "GET", "/owa/prem/15.2.2562.57/scripts/boot.0.wide.js", &[], "").await.status, StatusCode::FOUND);
    assert_eq!(send(&e, "GET", "/owa/prem/15.2.2562.57/scripts/boot.0.wide.js", &[("authorization", &basic("alice@example.test", PW))], "").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn logoff_clears_cookies() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let r = send(&e, "GET", "/owa/logoff.owa", &[("cookie", &cookies)], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").ends_with("/owa/auth/logon.aspx?url=https%3a%2f%2fmail.example.test%2fowa%2f&reason=1"), "{}", r.header("location"));
    let cleared: Vec<_> = r.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).filter(|c| c.starts_with("cadata=;")).collect();
    assert_eq!(cleared.len(), 1);
}

#[tokio::test]
async fn native_actions_answer_bare_objects_like_exchange() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let tz = service(&e, &cookies, &canary, "GetTimeZone", &json!({"needTimeZoneList": true})).await.json();
    assert_eq!(tz["CurrentTimeZone"], "UTC");
    assert!(tz["TimeZoneList"].as_array().unwrap().len() > 100);
    let tz = service(&e, &cookies, &canary, "GetTimeZone", &json!({"needTimeZoneList": false})).await.json();
    assert!(tz["TimeZoneList"].is_null());
    // The favorites are made when the user context is (the page's first call).
    service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await;
    let fav = service(&e, &cookies, &canary, "GetFavorites", &Value::Null).await.json();
    assert_eq!(fav["Favorites"][0]["DisplayName"], "Inbox");
    let pf = service(&e, &cookies, &canary, "GetPeopleFilters", &Value::Null).await.json();
    let prios: Vec<i64> = pf.as_array().unwrap().iter().map(|f| f["SortGroupPriority"].as_i64().unwrap()).collect();
    assert!(prios.windows(2).all(|w| w[0] <= w[1]), "{prios:?}");
    let mcl = service(&e, &cookies, &canary, "GetMasterCategoryList", &json!({"request": {}})).await.json();
    assert_eq!(mcl["DefaultList"].as_array().unwrap().len(), 6);
    assert_eq!(service(&e, &cookies, &canary, "GetFolderMruConfiguration", &Value::Null).await.json()["FolderMruEntries"], json!([]));
    let r = service(&e, &cookies, &canary, "GetFlightsSettings", &Value::Null).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(r.json()["Body"]["ExceptionName"], "OwaNotSupportedException");
    let d = service(&e, &cookies, &canary, "GetFolderChangeDigest", &json!({"Folders": [{"IsConversationView": false}], "MaxSendersCount": 5})).await.json();
    assert_eq!(d["Folders"][0]["Completed"], true);
    assert_eq!(d["Folders"][0]["UnseenCount"], 0);
    // sessiondata is a page-load transfer: no canary header needed.
    let r = send(&e, "POST", "/owa/sessiondata.ashx?appcacheclient=0", &[("cookie", &cookies)], "").await;
    assert_eq!(r.status, StatusCode::OK);
}

/// The Tasks module needs `todosearch` in `SessionSettings.DefaultFolderIds` (`getFolderSettings(nameToId('todosearch'))` fails
/// without it and the module stays empty) and calls `GetTaskFolders`, which answers the group "My Tasks" with the To-Do search folder
/// and the Tasks folder (`Services.Wcf.GetTaskFolders`). Exchange creates the To-Do search folder when it is first asked for.
#[tokio::test]
async fn tasks_module_gets_its_folders() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let cfg = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    let s = &cfg["SessionSettings"];
    let at = |n: &str| s["DefaultFolderNames"].as_array().unwrap().iter().position(|x| x == n).unwrap();
    let todo = s["DefaultFolderIds"][at("todosearch")].clone();
    let tasks = s["DefaultFolderIds"][at("tasks")].clone();
    assert!(todo["Id"].as_str().is_some_and(|i| !i.is_empty()), "no todosearch id: {}", s["DefaultFolderIds"]);
    let r = service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let g = r.json();
    assert_eq!((g["WasSuccessful"].clone(), g["ErrorCode"].clone()), (json!(true), json!(0)), "{g}");
    let group = &g["TaskGroups"][0];
    assert_eq!((group["GroupName"].clone(), group["GroupType"].clone()), (json!("My Tasks"), json!(0)), "{g}");
    let entries = group["TaskFolders"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{g}");
    assert_eq!((entries[0]["TaskFolderEntryType"].clone(), entries[0]["TaskFolderId"]["Id"].clone()), (json!(1), todo["Id"].clone()), "{g}");
    assert_eq!((entries[1]["TaskFolderEntryType"].clone(), entries[1]["TaskFolderId"]["Id"].clone(), entries[1]["FolderName"].clone()), (json!(2), tasks["Id"].clone(), json!("Tasks")), "{g}");
    assert_eq!(entries[1]["ParentGroupId"], group["GroupId"]);
    // The To-Do search folder is a folder the client can open: a list of it is empty.
    let r = service(&e, &cookies, &canary, "FindItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": {"BaseShape": "IdOnly"}, "ParentFolderIds": [{"__type": "FolderId:#Exchange", "Id": todo["Id"]}], "Traversal": "Shallow"}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
}

/// The reading pane marks the opened conversation read with `ApplyConversationAction` (`SetReadState`, in the folder of the
/// list); a `Delete` moves it to Deleted Items. exmail answered 404 (an unrouted action), the client showed an empty pane.
#[tokio::test]
async fn apply_conversation_action_sets_read_state_and_deletes() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let r = service(&e, &alice, &a_canary, "CreateItem", &json!({"Header": hdr, "Body": {
        "MessageDisposition": "SendAndSaveCopy",
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}},
        "Items": [{"__type": "Message:#Exchange", "Subject": "Read me", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "hello"},
            "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "bob@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let find = |folder: &'static str| {
        let (e, c, k) = (&e, bob.clone(), b_canary.clone());
        async move {
            service(e, &c, &k, "FindConversation", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
                "ConversationShape": {"BaseShape": "Default"},
                "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": folder}}}})).await.json()["Body"].clone()
        }
    };
    let mut conv = Value::Null;
    for _ in 0..50 {
        let b = find("inbox").await;
        if b["Conversations"][0]["MessageCount"] == 1 {
            conv = b["Conversations"][0].clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!conv.is_null(), "the message did not arrive");
    assert_eq!(conv["UnreadCount"], 1);
    let action = |action: &'static str, extra: Value| {
        let (e, c, k, id) = (&e, bob.clone(), b_canary.clone(), conv["ConversationId"]["Id"].clone());
        async move {
            let mut a = json!({"__type": "ConversationAction:#Exchange", "Action": action, "ConversationId": {"__type": "ItemId:#Exchange", "Id": id},
                "ContextFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}}});
            a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            service(e, &c, &k, "ApplyConversationAction", &json!({"__type": "ApplyConversationActionJsonRequest:#Exchange", "Header": {"RequestServerVersion": "Exchange2013"},
                "Body": {"__type": "ApplyConversationActionRequest:#Exchange", "ConversationActions": [a]}})).await
        }
    };
    let r = action("SetReadState", json!({"IsRead": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(find("inbox").await["Conversations"][0]["UnreadCount"], 0);
    let r = action("SetReadState", json!({"IsRead": false})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(find("inbox").await["Conversations"][0]["UnreadCount"], 1);
    // Without the read state Exchange refuses (ConversationActionNeedReadStateForSetReadStateAction).
    let r = action("SetReadState", json!({})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "ErrorInvalidOperation", "{}", r.body);
    let r = action("Delete", json!({"DeleteType": "MoveToDeletedItems"})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(find("inbox").await["TotalConversationsInView"], 0);
    assert_eq!(find("deleteditems").await["TotalConversationsInView"], 1);
}

/// "Assign policy": the configuration lists the delete tags, the client's own requests put a tag on a message, a
/// conversation and a folder, and the reading pane gets the tag and the date. The same for archive tags (analysis/126).
#[tokio::test]
async fn retention_tags_are_offered_and_assigned_the_way_the_client_does_it() {
    let e = env().await;
    let store = &e.state.store;
    let shell = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    for line in [
        &["New-RetentionPolicyTag", "week", "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "7", "-RetentionAction", "DeleteAndAllowRecovery"][..],
        &["New-RetentionPolicyTag", "month", "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "30", "-RetentionAction", "PermanentlyDelete"],
        &["New-RetentionPolicyTag", "old", "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "365", "-RetentionAction", "MoveToArchive"],
        &["New-RetentionPolicyTag", "stay", "-Type", "Personal", "-RetentionEnabled", "$false", "-AgeLimitForRetention", "365", "-RetentionAction", "MoveToArchive"],
        &["New-RetentionPolicy", "p", "-RetentionPolicyTagLinks", "week,month,old,stay"],
        &["Set-Mailbox", "alice", "-RetentionPolicy", "p"],
    ] {
        let line: Vec<String> = line.iter().map(|s| (*s).to_owned()).collect();
        ex_directory::shell::run(store, &shell, &line, &mut Vec::new(), &mut Vec::new()).await.unwrap_or_else(|x| panic!("{}", x.0));
    }
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    ex_directory::mrm::run_mailbox(store, alice, chrono::Utc::now()).await.unwrap();
    // Exchange filters no tag by the mailbox having an archive (`GetOwaUserConfiguration.GetPolicyTags`).
    let without = logon(&e, "alice@example.test", "secret", "4").await;
    let (c, k) = get_canary(&e, &without).await;
    let cfg = service(&e, &c, &k, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!((cfg["SessionSettings"]["HasArchive"].clone(), cfg["RetentionPolicyTags"].as_array().unwrap().len()), (json!(false), 4));
    store.enable_archive(alice, None, "Online Archive - alice").await.unwrap();
    let inbox = store.folder_by_role(alice, ex_store::FolderRole::Inbox).await.unwrap().id;
    store.append_message(alice, inbox, b"Subject: keep me\r\n\r\nbody\r\n", ex_store::Flags::default(), &[], None).await.unwrap();

    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (c, k) = get_canary(&e, &cookies).await;
    let call = async |action: &str, body: Value| {
        let body = json!({"__type": format!("{action}JsonRequest:#Exchange"), "Header": {"RequestServerVersion": "Exchange2013"}, "Body": body});
        service(&e, &c, &k, action, &body).await.json()["Body"].clone()
    };
    let first = |b: &Value| b["ResponseMessages"]["Items"][0].clone();

    let cfg = service(&e, &c, &k, "GetOwaUserConfiguration", &json!({})).await.json();
    let tags = cfg["RetentionPolicyTags"].as_array().unwrap();
    let mut names: Vec<&str> = tags.iter().map(|t| t["DisplayName"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(names, ["month", "old", "stay", "week"], "{tags:?}");
    // "Never move to archive" is an archive tag by its action; `RetentionActionType.MoveToArchive`.
    for name in ["old", "stay"] {
        let t = tags.iter().find(|t| t["DisplayName"] == name).unwrap();
        assert_eq!((t["IsArchive"].clone(), t["IsVisible"].clone(), t["Type"].clone()), (json!(true), json!(true), json!(17)), "{t}");
    }
    let stay = tags.iter().find(|t| t["DisplayName"] == "stay").unwrap()["RetentionId"].as_str().unwrap().to_owned();
    let week = tags.iter().find(|t| t["DisplayName"] == "week").unwrap();
    // `ElcFolderType.Personal`, `RetentionActionType.DeleteAndAllowRecovery`.
    assert_eq!((week["Type"].clone(), week["RetentionAction"].clone(), week["RetentionPeriod"].clone()), (json!(17), json!(3), json!(7)));
    assert_eq!((week["IsVisible"].clone(), week["IsArchive"].clone(), week["Description"].clone()), (json!(true), json!(false), Value::Null));
    let week = week["RetentionId"].as_str().unwrap().to_owned();
    let month = tags.iter().find(|t| t["DisplayName"] == "month").unwrap()["RetentionId"].as_str().unwrap().to_owned();
    let old = tags.iter().find(|t| t["DisplayName"] == "old").unwrap()["RetentionId"].as_str().unwrap().to_owned();

    let folder_id = |name: &str| json!({"__type": "DistinguishedFolderId:#Exchange", "Id": name});
    let listed = first(&call("FindItem", json!({"__type": "FindItemRequest:#Exchange", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "ShapeName": "MailListItem", "Traversal": "Shallow", "ParentFolderIds": [folder_id("inbox")]})).await);
    let row = listed["RootFolder"]["Items"][0].clone();
    let (mut item, conversation) = (row["ItemId"].clone(), row["ConversationId"]["Id"].clone());
    item["__type"] = json!("ItemId:#Exchange");
    // The reading pane of the conversation and of the single message.
    let pane = async || {
        let got = first(&call("GetItem", json!({"__type": "GetItemRequest:#Exchange", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"},
            "ShapeName": "ItemNormalizedBody", "ItemIds": [item.clone()]})).await)["Items"][0]
            .clone();
        let conv = call("GetConversationItems", json!({"__type": "GetConversationItemsRequest:#Exchange",
            "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": conversation.clone()}}],
            "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}, "ShapeName": "ItemPart", "SortOrder": "DateOrderDescending"})).await;
        let part = first(&conv)["Conversation"]["ConversationNodes"][0]["Items"][0].clone();
        assert_eq!(part["PolicyTag"], got["PolicyTag"], "{part}");
        assert_eq!(part["RetentionDate"], got["RetentionDate"], "{part}");
        assert_eq!(part["ArchiveTag"], got["ArchiveTag"], "{part}");
        (got["PolicyTag"].clone(), got["RetentionDate"].is_string())
    };
    assert_eq!(pane().await, (Value::Null, false));

    let tag_value = |g: &str| json!({"__type": "RetentionTagType:#Exchange", "IsExplicit": true, "Value": g});
    let update_item = |update: Value| json!({"__type": "UpdateItemRequest:#Exchange", "ConflictResolution": "AlwaysOverwrite", "MessageDisposition": "SaveOnly",
        "ItemChanges": [{"__type": "ItemChange:#Exchange", "ItemId": item.clone(), "Updates": [update]}]});
    let uri = |f: &str| json!({"__type": "PropertyUri:#Exchange", "FieldURI": f});
    let r = call("UpdateItem", update_item(json!({"__type": "SetItemField:#Exchange", "Path": uri("ItemPolicyTag"),
        "Item": {"__type": "Message:#Exchange", "PolicyTag": tag_value(&week)}}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(pane().await, (json!({"IsExplicit": true, "Value": week}), true));
    // The assistant reads the same properties.
    let id = store.items(alice, inbox).await.unwrap()[0].id;
    assert_eq!(store.item_retention(alice, id).await.unwrap().period, Some(7));

    // The archive tag of one message, and what the list view's shape (`MailListItem`) answers of it.
    let archive_of_row = async || {
        first(&call("FindItem", json!({"__type": "FindItemRequest:#Exchange", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"},
            "ShapeName": "MailListItem", "Traversal": "Shallow", "ParentFolderIds": [folder_id("inbox")]})).await)["RootFolder"]["Items"][0]["ArchiveTag"]
            .clone()
    };
    let r = call("UpdateItem", update_item(json!({"__type": "SetItemField:#Exchange", "Path": uri("ItemArchiveTag"),
        "Item": {"__type": "Message:#Exchange", "ArchiveTag": tag_value(&stay)}}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(archive_of_row().await, json!({"IsExplicit": true, "Value": stay}));
    // "Use parent folder policy" of one message.
    let r = call("UpdateItem", update_item(json!({"__type": "DeleteItemField:#Exchange", "Path": uri("ItemArchiveTag")}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(archive_of_row().await, Value::Null);

    let apply = |kind: u8, tag: Option<&str>| {
        let mut a = json!({"__type": "ConversationAction:#Exchange", "Action": "SetRetentionPolicy", "ConversationId": {"__type": "ItemId:#Exchange", "Id": conversation.clone()},
            "ContextFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": folder_id("inbox")}, "RetentionPolicyType": kind});
        if let Some(t) = tag {
            a["RetentionPolicyTagId"] = json!(t);
        }
        json!({"__type": "ApplyConversationActionRequest:#Exchange", "ConversationActions": [a]})
    };
    let r = call("ApplyConversationAction", apply(0, Some(&month))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(pane().await.0["Value"], json!(month));
    // Archiving by tag: no tag is refused as for deletion, an archive tag is stored; neither touches the delete tag.
    let r = call("ApplyConversationAction", apply(1, None)).await;
    assert_eq!(r["ResponseCode"], "ErrorInternalServerError", "{r}");
    let r = call("ApplyConversationAction", apply(1, Some(&old))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(archive_of_row().await, json!({"IsExplicit": true, "Value": old}));
    // The "Assign policy" menu reads the tick from the conversation's answer after a reload.
    let conv = first(&call("GetConversationItems", json!({"__type": "GetConversationItemsRequest:#Exchange",
        "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": conversation.clone()}}],
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}, "ShapeName": "ItemPart", "SortOrder": "DateOrderDescending"})).await);
    assert_eq!(conv["Conversation"]["ConversationNodes"][0]["Items"][0]["ArchiveTag"], json!({"IsExplicit": true, "Value": old}), "{conv}");
    assert_eq!(pane().await.0["Value"], json!(month));
    // Lab: "use parent folder policy" on a conversation is refused by Exchange too (`PolicyTagSetter` with no tag).
    let r = call("ApplyConversationAction", apply(0, None)).await;
    assert_eq!(r["ResponseCode"], "ErrorInternalServerError", "{r}");
    let r = call("UpdateItem", update_item(json!({"__type": "DeleteItemField:#Exchange", "Path": uri("ItemPolicyTag")}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(pane().await.0, Value::Null);

    let mut inbox_id = first(&call("GetFolder", json!({"__type": "GetFolderRequest:#Exchange", "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "FolderIds": [folder_id("inbox")]})).await)["Folders"][0]["FolderId"]
        .clone();
    inbox_id["__type"] = json!("FolderId:#Exchange");
    let update_folder = |update: Value| json!({"__type": "UpdateFolderRequest:#Exchange",
        "FolderChanges": [{"__type": "FolderChange:#Exchange", "FolderId": inbox_id.clone(), "Updates": [update]}]});
    let folder_tag = async || {
        first(&call("GetFolder", json!({"__type": "GetFolderRequest:#Exchange", "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"},
            "ShapeName": "Folder", "FolderIds": [folder_id("inbox")]})).await)["Folders"][0]["PolicyTag"]
            .clone()
    };
    let r = call("UpdateFolder", update_folder(json!({"__type": "SetFolderField:#Exchange", "Path": uri("FolderPolicyTag"),
        "Folder": {"__type": "Folder:#Exchange", "PolicyTag": tag_value(&month)}}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(folder_tag().await, json!({"IsExplicit": true, "Value": month}));
    // `RetentionFlags`: NeedsRescan | PersonalTag | ExplicitTag (lab).
    let flags = first(&call("GetFolder", json!({"__type": "GetFolderRequest:#Exchange", "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly",
        "AdditionalProperties": [{"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": "0x301d", "PropertyType": "Integer"}]}, "FolderIds": [folder_id("inbox")]})).await)["Folders"][0]["ExtendedProperty"][0]["Value"]
        .clone();
    assert_eq!(flags, json!("137"));
    let folder_archive = async || {
        first(&call("GetFolder", json!({"__type": "GetFolderRequest:#Exchange", "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"},
            "ShapeName": "Folder", "FolderIds": [folder_id("inbox")]})).await)["Folders"][0]["ArchiveTag"]
            .clone()
    };
    let r = call("UpdateFolder", update_folder(json!({"__type": "SetFolderField:#Exchange", "Path": uri("FolderArchiveTag"),
        "Folder": {"__type": "Folder:#Exchange", "ArchiveTag": tag_value(&old)}}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(folder_archive().await, json!({"IsExplicit": true, "Value": old}));
    let r = call("UpdateFolder", update_folder(json!({"__type": "DeleteFolderField:#Exchange", "Path": uri("FolderArchiveTag")}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(folder_archive().await, Value::Null);
    // A default folder's menu names it by its distinguished id.
    let by_name = json!({"__type": "UpdateFolderRequest:#Exchange", "FolderChanges": [{"__type": "FolderChange:#Exchange",
        "FolderId": folder_id("inbox"), "Updates": [{"__type": "SetFolderField:#Exchange", "Path": uri("FolderArchiveTag"),
        "Folder": {"__type": "Folder:#Exchange", "ArchiveTag": tag_value(&stay)}}]}]});
    let r = call("UpdateFolder", by_name).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(folder_archive().await, json!({"IsExplicit": true, "Value": stay}));
    assert_eq!(folder_tag().await["Value"], json!(month));
    let r = call("UpdateFolder", update_folder(json!({"__type": "DeleteFolderField:#Exchange", "Path": uri("FolderPolicyTag")}))).await;
    assert_eq!(first(&r)["ResponseCode"], "NoError", "{r}");
    assert_eq!(folder_tag().await, Value::Null);
}

/// The Tasks list asks `FindItem` on `todosearch` with `ViewFilter` `TaskActive`; the answer lists the open task and not the
/// completed one (the EWS schema has no such attribute, the service reads it from the OWA request).
#[tokio::test]
async fn tasks_list_filters_by_view_filter() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    for (subject, status) in [("open task", "NotStarted"), ("done task", "Completed")] {
        let r = service(&e, &cookies, &canary, "CreateItem", &json!({"Header": hdr, "Body": {
            "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "tasks"}},
            "Items": [{"__type": "Task:#Exchange", "Subject": subject, "Status": status}]}})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let r = service(&e, &cookies, &canary, "FindItem", &json!({"Header": {"RequestServerVersion": "Exchange2016"}, "Body": {
        "ItemShape": {"BaseShape": "Default"}, "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "todosearch"}],
        "Traversal": "Shallow", "ViewFilter": "TaskActive"}})).await;
    let items = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"].clone();
    let subjects: Vec<&str> = items.as_array().unwrap().iter().map(|i| i["Subject"].as_str().unwrap()).collect();
    assert_eq!(subjects, vec!["open task"], "{}", r.body);
}

/// The Tasks list sends `BaseShape` `IdOnly` with `ShapeName` `TaskListItem` (`WellKnownShapes.TaskListItem`); the server stands in the
/// properties. exmail returned bare ids and the list stayed empty.
#[tokio::test]
async fn tasks_list_shape_name_gives_the_row_properties() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let r = service(&e, &cookies, &canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "tasks"}},
        "Items": [{"__type": "Task:#Exchange", "Subject": "shaped task", "Status": "NotStarted"}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = service(&e, &cookies, &canary, "FindItem", &json!({"Header": {"RequestServerVersion": "Exchange2016"}, "Body": {
        "ItemShape": {"BaseShape": "IdOnly"}, "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "todosearch"}],
        "Traversal": "Shallow", "ViewFilter": "TaskActive", "ShapeName": "TaskListItem"}})).await;
    let item = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0].clone();
    assert_eq!(item["Subject"], "shaped task", "{}", r.body);
    assert_eq!(item["ItemClass"], "IPM.Task", "{}", r.body);
    assert!(item.get("Status").is_some(), "{}", r.body);
}

/// OWA forwards in two steps: `CreateItem` `ForwardItem` `SaveOnly` with `ShapeName` `MailCompose` makes the draft and the answer
/// carries its properties (`CreateItem` answers with `Request.ItemShape`), so the editor shows "FW: <subject>" and the quoted
/// message; then `CreateItem` with `UpdateResponseItemId` sends that draft (`GetMessageToUpdate`). exmail answered the first call
/// with the id only (the client then sent the bare prefix "Fw: " as the subject) and left the draft behind after sending.
#[tokio::test]
async fn forward_draft_answers_with_its_subject_and_is_consumed_by_the_send() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let sent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}});
    let r = service(&e, &alice, &a_canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SendAndSaveCopy", "SavedItemFolderId": sent,
        "Items": [{"__type": "Message:#Exchange", "Subject": "Fwd me", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "original text"},
            "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "bob@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    async fn list(e: &Env, c: &str, k: &str, folder: &str) -> Value {
        let hdr = json!({"RequestServerVersion": "Exchange2013"});
        service(e, c, k, "FindItem", &json!({"Header": hdr, "Body": {"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
            "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": folder}]}})).await.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"].clone()
    }
    let mut orig = Value::Null;
    for _ in 0..50 {
        let items = list(&e, &bob, &b_canary, "inbox").await;
        if let Some(i) = items.as_array().and_then(|a| a.first()) {
            orig = i.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!orig.is_null(), "the message did not arrive");
    let reference = json!({"__type": "ItemId:#Exchange", "Id": orig["ItemId"]["Id"], "ChangeKey": orig["ItemId"]["ChangeKey"]});
    // Step one: the draft, answered with the compose shape.
    let r = service(&e, &bob, &b_canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SaveOnly", "ShapeName": "MailCompose",
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}, "SubjectPrefix": "Fw: ",
        "Items": [{"__type": "ForwardItem:#Exchange", "ReferenceItemId": reference, "Subject": "Fw: ", "ToRecipients": [],
            "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": ""}}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let draft = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0].clone();
    assert_eq!(draft["Subject"], "Fw: Fwd me", "{}", r.body);
    assert!(draft["Body"]["Value"].as_str().unwrap().contains("original text"), "{}", r.body);
    assert_eq!(list(&e, &bob, &b_canary, "drafts").await.as_array().map(Vec::len), Some(1));
    // Step two: send it; the draft is gone and alice gets the message.
    let r = service(&e, &bob, &b_canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SendAndSaveCopy", "ComposeOperation": "forward",
        "SavedItemFolderId": sent, "SubjectPrefix": "Fw: ",
        "Items": [{"__type": "ForwardItem:#Exchange", "ReferenceItemId": reference, "UpdateResponseItemId": draft["ItemId"], "Subject": draft["Subject"],
            "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "alice@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}],
            "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "see below"}}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(list(&e, &bob, &b_canary, "drafts").await.as_array().map(Vec::len), Some(0), "the draft stayed behind");
    let mut got = Value::Null;
    for _ in 0..50 {
        let items = list(&e, &alice, &a_canary, "inbox").await;
        if let Some(i) = items.as_array().and_then(|a| a.first()) {
            got = i.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(got["Subject"], "Fw: Fwd me", "{got}");
}

/// The answer of the OWA client is a `CreateItem` of a response object with `SendAndSaveCopy` (the lab's
/// `42-CreateItem-reply`). Exchange's `MessageItem.Send` runs `ReplyForwardUtils.UpdateOriginalItemProperties` on the
/// original: `PidTagLastVerbExecuted` 102 reply / 103 reply all / 104 forward, `PidTagLastVerbExecutionTime` = the send
/// time, `PidTagIconIndex` 261 replied / 262 forwarded and `MessageAnswered`; the message list shows the marker.
#[tokio::test]
async fn owa_reply_and_forward_stamp_the_original() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    // Alice sends Bob a message; its id in Bob's mailbox is the original the answer's `ReferenceItemId` names.
    async fn deliver(e: &Env, alice: &str, a_canary: &str, bob: &str, b_canary: &str, subject: &str) -> Value {
        let hdr = json!({"RequestServerVersion": "Exchange2013"});
        let sent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}});
        let r = service(e, alice, a_canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SendAndSaveCopy", "SavedItemFolderId": sent,
            "Items": [{"__type": "Message:#Exchange", "Subject": subject, "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "original"},
                "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "bob@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]}]}})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        for _ in 0..50 {
            let r = service(e, bob, b_canary, "FindItem", &json!({"Header": hdr, "Body": {
                "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default"}, "Traversal": "Shallow",
                "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}]}})).await;
            let items = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"].clone();
            if let Some(i) = items.as_array().and_then(|a| a.iter().find(|i| i["Subject"] == subject)) {
                return i["ItemId"].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("the message {subject} did not arrive");
    }
    // The reading pane's `ItemPart` shape carries `LastVerbExecuted` / `LastVerbExecutionTime` and the icon.
    async fn original(e: &Env, bob: &str, b_canary: &str, id: &Value) -> Value {
        service(e, bob, b_canary, "GetItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"ShapeName": "ItemPart",
            "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"},
            "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]}]}})).await.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0].clone()
    }
    let ext = |item: &Value, tag: &str| -> Option<String> {
        item["ExtendedProperty"].as_array()?.iter().find(|p| p["ExtendedFieldURI"]["PropertyTag"].as_str().is_some_and(|t| t.eq_ignore_ascii_case(tag)))
            .and_then(|p| p["Value"].as_str().map(str::to_owned))
    };
    for (kind, verb, icon) in [("ReplyToItem", "102", "MailReplied"), ("ReplyAllToItem", "103", "MailReplied"), ("ForwardItem", "104", "MailForwarded")] {
        let id = deliver(&e, &alice, &a_canary, &bob, &b_canary, &format!("stamped by {kind}")).await;
        let before = original(&e, &bob, &b_canary, &id).await;
        assert_eq!(ext(&before, "0x1081"), None, "{kind}: an untouched message has no verb");
        // A reply's recipients come from the original (the lab's request has no `ToRecipients`); a forward names them.
        let mut item = json!({"__type": format!("{kind}:#Exchange"), "ReferenceItemId": {"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]},
            "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<html><body>the answer</body></html>"}});
        if kind == "ForwardItem" {
            item["ToRecipients"] = json!([{"__type": "EmailAddress:#Exchange", "EmailAddress": "alice@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}]);
        }
        let sent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}});
        let r = service(&e, &bob, &b_canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"MessageDisposition": "SendAndSaveCopy", "SavedItemFolderId": sent,
            "Items": [item]}})).await;
        assert_eq!(r.status, StatusCode::OK, "{kind}: {}", r.body);
        assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{kind}: {}", r.body);
        let after = original(&e, &bob, &b_canary, &id).await;
        assert_eq!(ext(&after, "0x1081").as_deref(), Some(verb), "{kind}: LastVerbExecuted, {}", after);
        assert!(ext(&after, "0x1082").is_some_and(|t| t.ends_with('Z')), "{kind}: LastVerbExecutionTime, {}", after);
        assert_eq!(after["IconIndex"], icon, "{kind}: {}", after);
    }
    // The compose flow sends the draft separately: `SaveOnly` records the verb on the draft, the send with
    // `UpdateResponseItemId` stamps the original and consumes the draft.
    let id = deliver(&e, &alice, &a_canary, &bob, &b_canary, "stamped from a draft").await;
    let r = service(&e, &bob, &b_canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"MessageDisposition": "SaveOnly",
        "Items": [{"__type": "ReplyAllToItem:#Exchange", "ReferenceItemId": {"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]},
            "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "draft answer"}}]}})).await;
    let draft = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"].clone();
    assert!(draft["Id"].as_str().is_some(), "{}", r.body);
    assert_eq!(ext(&original(&e, &bob, &b_canary, &id).await, "0x1081"), None, "a draft does not stamp the original");
    let sent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}});
    let r = service(&e, &bob, &b_canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"MessageDisposition": "SendAndSaveCopy", "SavedItemFolderId": sent,
        "Items": [{"__type": "ReplyAllToItem:#Exchange", "ReferenceItemId": {"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]},
            "UpdateResponseItemId": draft, "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "draft answer"}}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let after = original(&e, &bob, &b_canary, &id).await;
    assert_eq!(ext(&after, "0x1081").as_deref(), Some("103"), "LastVerbExecuted from a draft, {}", after);
    assert_eq!(after["IconIndex"], "MailReplied", "{}", after);
    // The compose form sends the draft with `UpdateItem` (`MessageDisposition: SendAndSaveCopy`, the client's
    // `UpdateItemResponseProcessor`): the status on the draft stamps the original when the draft is sent.
    let id = deliver(&e, &alice, &a_canary, &bob, &b_canary, "stamped by UpdateItem").await;
    let r = service(&e, &bob, &b_canary, "CreateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"MessageDisposition": "SaveOnly",
        "Items": [{"__type": "ForwardItem:#Exchange", "ReferenceItemId": {"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]},
            "ToRecipients": [{"__type": "EmailAddress:#Exchange", "EmailAddress": "alice@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}],
            "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "draft forward"}}]}})).await;
    let draft = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"].clone();
    let sent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}});
    let r = service(&e, &bob, &b_canary, "UpdateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"MessageDisposition": "SendAndSaveCopy", "SavedItemFolderId": sent,
        "ItemChanges": [{"__type": "ItemChange:#Exchange", "ItemId": {"__type": "ItemId:#Exchange", "Id": draft["Id"], "ChangeKey": draft["ChangeKey"]}, "Updates": []}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let after = original(&e, &bob, &b_canary, &id).await;
    assert_eq!(ext(&after, "0x1081").as_deref(), Some("104"), "LastVerbExecuted from UpdateItem, {}", after);
    assert_eq!(after["IconIndex"], "MailForwarded", "{}", after);
}

/// The search box: `StartSearchSession`, `GetSearchSuggestions` and `ExecuteSearch` over the mailbox root
/// (`ExecuteSearchCommand`). exmail answered 404 for all three, the list stayed on "Searching...".
#[tokio::test]
async fn search_box_calls_find_the_message_in_any_folder() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let r = service(&e, &alice, &canary, "CreateItem", &json!({"Header": hdr, "Body": {
        "MessageDisposition": "SaveOnly",
        "Items": [{"__type": "Message:#Exchange", "Subject": "Zebrafinch notes", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "x"},
            // OWA's compose form sends the From; a draft saved without one has none (lab).
            "From": {"__type": "SingleRecipientType:#Exchange", "Mailbox": {"__type": "EmailAddress:#Exchange", "EmailAddress": "alice@example.test", "RoutingType": "SMTP", "MailboxType": "Mailbox"}}}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let sid = "4ccd3e96-1a7a-a24f-c5c6-557f2fb60c24";
    let r = service(&e, &alice, &canary, "StartSearchSession", &json!({"Header": hdr, "Body": {"__type": "StartSearchSessionRequest:#Exchange", "SearchSessionId": sid, "WarmupOptions": 3, "SuggestionTypes": 1, "IdFormat": "EwsId", "SearchScope": [{"FolderScope": {"BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}}}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseCode"], "NoError");
    let r = service(&e, &alice, &canary, "GetSearchSuggestions", &json!({"Header": hdr, "Body": {"SearchSessionId": sid, "Query": "Zebra"}})).await;
    assert_eq!(r.json()["Body"]["SearchSuggestions"]["Suggestions"], json!([]), "{}", r.body);
    let r = service(&e, &alice, &canary, "ExecuteSearch", &json!({"Header": hdr, "Body": {"__type": "ExecuteSearchRequest:#Exchange", "SearchSessionId": sid,
        "SearchScope": [{"__type": "PrimaryMailboxSearchScopeType:#Exchange", "FolderScope": {"__type": "SearchFolderScopeType:#Exchange",
            "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}}}],
        "Query": "Zebrafinch", "ResultRowOffset": 0, "ResultRowCount": 25, "ItemTypes": "MailConversations"}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let res = &r.json()["Body"]["SearchResults"];
    assert_eq!(res["SearchResultsCount"], 1, "{}", r.body);
    assert_eq!(res["TotalResultsCount"], 0, "the lab answers 0: {}", r.body);
    assert_eq!(res["SearchTerms"], json!(["zebrafinch"]));
    assert_eq!(res["Conversations"][0]["From"]["Mailbox"]["EmailAddress"], "alice@example.test", "{}", r.body);
    assert!(res["Conversations"][0]["ParentFolderId"]["Id"].is_string() && res["Conversations"][0]["FolderRefinerId"].is_string(), "{}", r.body);
    assert_eq!(res["Conversations"][0]["ConversationTopic"], "Zebrafinch notes", "{}", r.body);
    let r = service(&e, &alice, &canary, "ExecuteSearch", &json!({"Header": hdr, "Body": {"SearchSessionId": sid,
        "SearchScope": [{"FolderScope": {"BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}}}], "Query": "nomatchxyz", "ItemTypes": "MailConversations"}})).await;
    assert_eq!(r.json()["Body"]["SearchResults"]["Conversations"], Value::Null, "{}", r.body);
}

/// The request of the search box as the lab recorded it (`analysis/live/owa-search-*.txt`).
fn search_request(sid: &str, folder: &str, query: &str, item_types: &str, refiners: bool) -> Value {
    json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"__type": "ExecuteSearchRequest:#Exchange", "ApplicationId": "Owa", "SearchSessionId": sid,
        "SearchScope": [{"__type": "PrimaryMailboxSearchScopeType:#Exchange", "FolderScope": {"__type": "SearchFolderScopeType:#Exchange",
            "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": folder}}}],
        "Query": query, "SearchRefiners": [], "SearchRestrictions": null, "IdFormat": "EwsId", "RetrieveRefiners": refiners,
        "MaxRefinersCountPerRefinerType": 20, "ItemTypes": item_types, "ResultRowOffset": 0, "ResultRowCount": 25, "MaxResultsCountHint": 250,
        "MaxPreviewLength": 255, "PropertySetName": "Owa16"}})
}

/// `ExecuteSearch` over messages (`MailItems`), in one folder and over the whole mailbox, with the refiners, a chosen refiner, the
/// word-prefix match of the query over the body and the arguments `ExecuteSearchCommand.ValidateRequest` refuses.
#[tokio::test]
async fn search_box_message_view_refiners_and_validation() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    for (folder, subject, body) in [("drafts", "Plain subject", "the zebrafish swims here"), ("sentitems", "Other zebra mail", "nothing")] {
        let r = service(&e, &alice, &canary, "CreateItem", &json!({"Header": hdr, "Body": {
            "MessageDisposition": "SaveOnly", "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": folder}},
            "Items": [{"__type": "Message:#Exchange", "Subject": subject, "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": body}}]}})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let sid = "4ccd3e96-1a7a-a24f-c5c6-557f2fb60c24";
    let r = service(&e, &alice, &canary, "StartSearchSession", &json!({"Header": hdr, "Body": {"__type": "StartSearchSessionRequest:#Exchange", "SearchSessionId": sid,
        "WarmupOptions": 3, "SuggestionTypes": 1, "IdFormat": "EwsId", "SearchScope": [{"FolderScope": {"BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}}}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "NoError", "{}", r.body);
    // The body word "zebrafish" is found by its prefix "zebra" (lab: `ex-prefix`), in the drafts only when the scope is that folder.
    let r = service(&e, &alice, &canary, "ExecuteSearch", &search_request(sid, "drafts", "zebra", "MailItems", false)).await;
    let res = r.json()["Body"]["SearchResults"].clone();
    assert_eq!(res["Conversations"], Value::Null, "{}", r.body);
    assert_eq!(res["Items"].as_array().map(Vec::len), Some(1), "{}", r.body);
    assert_eq!(res["Items"][0]["__type"], "Message:#Exchange");
    assert_eq!(res["Items"][0]["Subject"], "Plain subject");
    assert_eq!(res["Items"][0]["ItemClass"], "IPM.Note");
    assert_eq!(res["Items"][0]["Preview"], "the zebrafish swims here", "{}", r.body);
    assert_eq!(res["Items"][0]["ExtendedProperty"][0]["Value"], "Plain subject");
    assert!(res["Items"][0]["FolderRefinerId"].as_str().is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit())), "{}", r.body);
    assert_eq!((res["SearchResultsCount"].clone(), res["MoreResultsAvailable"].clone(), res["SearchRefiners"].clone()), (json!(1), json!(false), Value::Null));
    assert_eq!(res["SearchTerms"], json!(["zebra"]));
    // "ebra" is not the start of a word.
    let r = service(&e, &alice, &canary, "ExecuteSearch", &search_request(sid, "drafts", "ebrafish", "MailItems", false)).await;
    assert_eq!(r.json()["Body"]["SearchResults"]["Items"], Value::Null, "{}", r.body);
    // All folders, with refiners: both messages, newest first, folder and attachment refiners.
    let r = service(&e, &alice, &canary, "ExecuteSearch", &search_request(sid, "msgfolderroot", "zebra", "MailItems", true)).await;
    let res = r.json()["Body"]["SearchResults"].clone();
    let subjects: Vec<&str> = res["Items"].as_array().unwrap().iter().map(|i| i["Subject"].as_str().unwrap()).collect();
    assert_eq!(subjects.len(), 2, "{}", r.body);
    assert!(subjects.contains(&"Plain subject") && subjects.contains(&"Other zebra mail"));
    let refiners = res["SearchRefiners"].as_array().unwrap();
    let folder_refiners: Vec<&Value> = refiners.iter().filter(|x| x["__type"] == "FolderRefinerType:#Exchange").collect();
    assert_eq!(folder_refiners.len(), 2, "{}", r.body);
    assert!(refiners.iter().any(|x| x["__type"] == "AttachmentRefinerType:#Exchange" && x["HasAttachment"] == false && x["ResultCount"] == 2), "{}", r.body);
    assert_eq!(folder_refiners[0]["RefinerType"], 3);
    // A chosen folder refiner narrows the rows to that folder.
    let mut again = search_request(sid, "msgfolderroot", "zebra", "MailItems", false);
    again["Body"]["SearchRefiners"] = json!([{"__type": "DynamicRefinerQueryType:#Exchange", "RefinerQuery": folder_refiners[0]["Refiner"]["RefinerQuery"], "TDRefinerId": 0}]);
    let r = service(&e, &alice, &canary, "ExecuteSearch", &again).await;
    assert_eq!(r.json()["Body"]["SearchResults"]["Items"].as_array().map(Vec::len), Some(1), "{}", r.body);
    // Paging: one row, more available.
    let mut page = search_request(sid, "msgfolderroot", "zebra", "MailItems", false);
    page["Body"]["ResultRowCount"] = json!(1);
    let r = service(&e, &alice, &canary, "ExecuteSearch", &page).await;
    let res = &r.json()["Body"]["SearchResults"];
    assert_eq!((res["SearchResultsCount"].clone(), res["MoreResultsAvailable"].clone()), (json!(1), json!(true)), "{}", r.body);
    // More results are available when the page is as long as asked for (`ExecuteSearchManager`): one match, one row asked for.
    let mut one = search_request(sid, "drafts", "zebra", "MailItems", false);
    one["Body"]["ResultRowCount"] = json!(1);
    let r = service(&e, &alice, &canary, "ExecuteSearch", &one).await;
    assert_eq!(r.json()["Body"]["SearchResults"]["MoreResultsAvailable"], true, "{}", r.body);
    // The pages after the first come without the search terms; past the last row nothing is left.
    let mut second = search_request(sid, "msgfolderroot", "zebra", "MailItems", false);
    second["Body"]["ResultRowOffset"] = json!(1);
    second["Body"]["ResultRowCount"] = json!(1);
    let r = service(&e, &alice, &canary, "ExecuteSearch", &second).await;
    let res = &r.json()["Body"]["SearchResults"];
    assert_eq!((res["SearchResultsCount"].clone(), res["SearchTerms"].clone()), (json!(1), Value::Null), "{}", r.body);
    second["Body"]["ResultRowOffset"] = json!(2);
    let r = service(&e, &alice, &canary, "ExecuteSearch", &second).await;
    let res = &r.json()["Body"]["SearchResults"];
    assert_eq!((res["Items"].clone(), res["MoreResultsAvailable"].clone()), (Value::Null, json!(false)), "{}", r.body);
    // Calendar items are not searched; a malformed folder id is the EWS error; the client's request version names the server version.
    let r = service(&e, &alice, &canary, "ExecuteSearch", &search_request(sid, "inbox", "zebra", "CalendarItems", false)).await;
    assert_eq!((r.json()["Body"]["SearchResults"]["Items"].clone(), r.json()["Body"]["SearchResults"]["Conversations"].clone()), (Value::Null, Value::Null), "{}", r.body);
    let mut bad = search_request(sid, "inbox", "zebra", "MailItems", false);
    bad["Body"]["SearchScope"][0]["FolderScope"]["BaseFolderId"] = json!({"__type": "FolderId:#Exchange", "Id": "AAAA"});
    let r = service(&e, &alice, &canary, "ExecuteSearch", &bad).await;
    assert_eq!((r.json()["Body"]["ResponseCode"].clone(), r.json()["Body"]["ResponseClass"].clone()), (json!("ErrorInvalidIdMalformed"), json!("Error")), "{}", r.body);
    assert_eq!(r.json()["Header"]["ServerVersionInfo"]["Version"], "V2017_07_11");
    let mut v16 = search_request(sid, "inbox", "zebra", "MailItems", false);
    v16["Header"]["RequestServerVersion"] = json!("V2016_06_15");
    let r = service(&e, &alice, &canary, "ExecuteSearch", &v16).await;
    assert_eq!(r.json()["Header"]["ServerVersionInfo"]["Version"], "V2017_08_18", "{}", r.body);
    // An empty query lists nothing and has no search terms (more available).
    let r = service(&e, &alice, &canary, "ExecuteSearch", &search_request(sid, "inbox", "", "MailItems", false)).await;
    let res = &r.json()["Body"]["SearchResults"];
    assert_eq!((res["Items"].clone(), res["SearchTerms"].clone(), res["MoreResultsAvailable"].clone()), (Value::Null, Value::Null, json!(true)), "{}", r.body);
    // The refusals, with the texts the lab answers.
    let refuse = |mutate: &dyn Fn(&mut Value)| {
        let mut v = search_request(sid, "inbox", "zebra", "MailItems", false);
        mutate(&mut v["Body"]);
        v
    };
    for (what, req, text) in [
        ("zero session", refuse(&|b| b["SearchSessionId"] = json!("00000000-0000-0000-0000-000000000000")), "The value specified for SessionId '00000000-0000-0000-0000-000000000000' is invalid"),
        ("no scope", refuse(&|b| b["SearchScope"] = json!([])), "No search scope specified."),
        ("negative preview", refuse(&|b| b["MaxPreviewLength"] = json!(-1)), "The value specified for MaxLength '-1' is invalid."),
        ("negative rows", refuse(&|b| b["ResultRowCount"] = json!(-1)), "The value specified for ResultRowCount '-1' is invalid."),
        ("negative offset", refuse(&|b| b["ResultRowOffset"] = json!(-1)), "The value specified for ResultRowOffset '-1' is invalid."),
        ("hint", refuse(&|b| b["MaxResultsCountHint"] = json!(-2)), "The value specified for MaxResultsCountHint '-2' is invalid."),
        ("no types", refuse(&|b| b["ItemTypes"] = json!("None")), "The value specified for ItemTypesFilter 'None'is invalid."),
        ("id format", refuse(&|b| b["IdFormat"] = json!("EwsLegacyId")), "The specified IdFormat 'EwsLegacyId' is not supported for this operation."),
    ] {
        let r = service(&e, &alice, &canary, "ExecuteSearch", &req).await;
        assert_eq!(r.status, StatusCode::OK, "{what}: {}", r.body);
        let b = &r.json()["Body"];
        assert_eq!((b["ResponseCode"].clone(), b["ResponseClass"].clone(), b["MessageText"].clone()), (json!("ErrorInvalidArgument"), json!("Error"), json!(text)), "{what}: {}", r.body);
        assert!(b.get("SearchResults").is_none(), "{what}");
    }
    // StartSearchSession refuses `WarmupOptions` None and an empty scope.
    let start = |mutate: &dyn Fn(&mut Value)| {
        let mut b = json!({"__type": "StartSearchSessionRequest:#Exchange", "SearchSessionId": sid, "WarmupOptions": 3, "SuggestionTypes": 1, "IdFormat": "EwsId",
            "SearchScope": [{"FolderScope": {"BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}}}]});
        mutate(&mut b);
        json!({"Header": hdr, "Body": b})
    };
    let r = service(&e, &alice, &canary, "StartSearchSession", &start(&|b| b["WarmupOptions"] = json!(0))).await;
    assert_eq!(r.json()["Body"]["MessageText"], "The specified WarmupOptions value 'None' is invalid. ", "{}", r.body);
    let r = service(&e, &alice, &canary, "StartSearchSession", &start(&|b| b["SearchScope"] = json!([]))).await;
    assert_eq!(r.json()["Body"]["MessageText"], "No search scope specified.", "{}", r.body);
    let r = service(&e, &alice, &canary, "EndSearchSession", &json!({"Header": hdr, "Body": {"__type": "EndSearchSessionRequest:#Exchange", "SearchSessionId": sid}})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "NoError", "{}", r.body);
}

/// `GetReminders` (`GetRemindersInternal`): an appointment with a reminder shows up with `ReminderTime` = start - reminder minutes,
/// a task with a reminder date as group 2; an appointment past its reminder window and a completed task do not. exmail answered an empty list.
#[tokio::test]
async fn get_reminders_lists_appointments_and_tasks() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let now = chrono::Utc::now();
    let at = |h: i64| (now + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let r = service(&e, &alice, &canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SaveOnly", "SendMeetingInvitations": "SendToNone",
        "Items": [{"__type": "CalendarItem:#Exchange", "Subject": "Reminder meeting", "Start": at(5), "End": at(6), "Location": "Room 9",
            "ReminderIsSet": true, "ReminderMinutesBeforeStart": 30}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let r = service(&e, &alice, &canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SaveOnly", "SendMeetingInvitations": "SendToNone",
        "Items": [{"__type": "CalendarItem:#Exchange", "Subject": "No reminder", "Start": at(5), "End": at(6), "ReminderIsSet": false}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let r = service(&e, &alice, &canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SaveOnly", "SendMeetingInvitations": "SendToNone",
        "Items": [{"__type": "Task:#Exchange", "Subject": "Reminder task", "Status": "NotStarted", "ReminderIsSet": true, "ReminderDueBy": at(3)}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let r = service(&e, &alice, &canary, "GetReminders", &json!({"Header": hdr, "Body": {"__type": "GetRemindersRequest:#Exchange",
        "EndTime": (now + chrono::Duration::days(10)).format("%Y-%m-%dT%H:%M:%S").to_string(), "MaxItems": 0}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let rem = r.json()["Body"]["Reminders"].as_array().cloned().unwrap();
    let subjects: Vec<&str> = rem.iter().map(|x| x["Subject"].as_str().unwrap()).collect();
    assert_eq!(subjects, ["Reminder task", "Reminder meeting"], "{}", r.body);
    let m = &rem[1];
    assert_eq!((m["ReminderGroupTypes"].clone(), m["Location"].clone()), (json!(1), json!("Room 9")), "{m}");
    let (start, rt) = (m["StartDate"].as_str().unwrap(), m["ReminderTime"].as_str().unwrap());
    let p = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap();
    assert_eq!(p(start) - p(rt), chrono::Duration::minutes(30), "{m}");
    assert!(m["ItemId"]["Id"].as_str().is_some_and(|i| !i.is_empty()), "{m}");
    assert_eq!(rem[0]["ReminderGroupTypes"], 2, "{}", rem[0]);
}

/// `GetUserAvailabilityInternal` (the event form's scheduling assistant): the user's own busy times as `Responses[].CalendarView.Items`
/// with the working hours as a day bitmask. exmail answered 404 and the form logged a failed call.
#[tokio::test]
async fn get_user_availability_internal_lists_busy_items() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    let now = chrono::Utc::now();
    let at = |h: i64| (now + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let r = service(&e, &alice, &canary, "CreateItem", &json!({"Header": hdr, "Body": {"MessageDisposition": "SaveOnly", "SendMeetingInvitations": "SendToNone",
        "Items": [{"__type": "CalendarItem:#Exchange", "Subject": "Avail meeting", "Start": at(5), "End": at(6), "Location": "Room 9"}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let local = |h: i64| (now + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:%S").to_string();
    let r = service(&e, &alice, &canary, "GetUserAvailabilityInternal", &json!({"request": {"__type": "GetUserAvailabilityInternalJsonRequest:#Exchange",
        "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013", "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange",
            "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "UTC"}}},
        "Body": {"__type": "GetUserAvailabilityRequest:#Exchange",
            "MailboxDataArray": [{"__type": "MailboxData:#Exchange", "Email": {"__type": "EmailAddress:#Exchange", "Address": "alice@example.test"}}],
            "FreeBusyViewOptions": {"__type": "FreeBusyViewOptions:#Exchange", "MergedFreeBusyIntervalInMinutes": 30, "RequestedView": "DetailedMerged",
                "TimeWindow": {"__type": "Duration:#Exchange", "StartTime": local(0), "EndTime": local(48)}}}}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let b = &r.json()["Body"];
    assert_eq!((b["ResponseCode"].clone(), b["Responses"][0]["ResponseMessage"]["ResponseCode"].clone()), (json!("NoError"), json!("NoError")), "{}", r.body);
    let cv = &b["Responses"][0]["CalendarView"];
    assert_eq!(cv["FreeBusyViewType"], "DetailedMerged", "{cv}");
    let it = &cv["Items"][0];
    assert_eq!((it["Subject"].clone(), it["FreeBusyType"].clone(), it["Location"]["DisplayName"].clone()), (json!("Avail meeting"), json!("Busy"), json!("Room 9")), "{cv}");
    assert!(it["Start"].as_str().is_some_and(|s| !s.ends_with('Z')), "{it}");
    assert_eq!(cv["WorkingHours"]["WorkDays"], 62, "{cv}");
    assert!(cv["MergedFreeBusy"].as_str().is_some_and(|m| m.contains('2')), "{cv}");
}

/// `JsonService.BeginCreateCalendarEvent`: the calendar form saves with a `CreateItemJsonRequest` under the action
/// `CreateCalendarEvent`; the answer is a `CreateItemJsonResponse` whose items are the created events as calendar items with
/// their properties (`CreateCalendarEventResponse.CreateResponseMessage`), even when the request asks for ids only.
#[tokio::test]
async fn create_calendar_event_saves_the_appointment() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let r = service(&e, &cookies, &canary, "CreateCalendarEvent", &json!({"__type": "CreateItemJsonRequest:#Exchange",
        "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "V2017_08_18"}, "Body": {
        "__type": "CreateItemRequest:#Exchange", "ClientSupportsIrm": true,
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}},
        // As OWA's calendar form sends it: no SendMeetingInvitations, an EnhancedLocation, client-only members.
        "Items": [{"__type": "CalendarItem:#Exchange", "ClientSeriesId": "f1ba0109-d600-ab41-ca1d-d44eb1b06b3c", "Subject": "Planning",
            "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<div>agenda</div>"},
            "Sensitivity": "Normal", "ReminderIsSet": true, "ReminderMinutesBeforeStart": 15, "IsResponseRequested": true,
            "DoNotForwardMeeting": false, "IsAllDayEvent": false, "Start": "2026-12-10T10:00:00.000", "End": "2026-12-10T11:00:00.000",
            "FreeBusyType": "Busy", "Location": {"__type": "EnhancedLocation:#Exchange", "Annotation": "", "DisplayName": "Room 1",
                "PostalAddress": {"__type": "PersonaPostalAddress:#Exchange", "Type": "Business", "LocationSource": "None"}},
            "unfoldedIndex": 0}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    let msg = &v["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(msg["ResponseClass"], "Success", "{v}");
    let item = &msg["Items"][0];
    assert_eq!(item["ItemClass"], "IPM.Appointment", "{item}");
    assert!(item["ItemId"]["Id"].as_str().is_some_and(|i| !i.is_empty()), "{item}");
    assert_eq!(item["Subject"], "Planning", "{item}");
    let r = service(&e, &cookies, &canary, "GetItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": {"BaseShape": "Default"}, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": item["ItemId"]["Id"]}]}})).await;
    let got = &r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0];
    assert_eq!((got["Subject"].as_str(), got["Location"].as_str()), (Some("Planning"), Some("Room 1")), "{got}");
}

/// A client directory with a logon/logoff page of the structure of Exchange's own (`FrontEnd\HttpProxy\owa\auth`): the
/// expressions, blocks and helper calls the real pages use, with exmail's own markup (Microsoft's files are not in the repo).
fn auth_client_dir() -> tempfile::TempDir {
    let client = tempfile::tempdir().unwrap();
    let auth = client.path().join("auth");
    let res = auth.join("15.2.2562/themes/resources");
    std::fs::create_dir_all(&res).unwrap();
    std::fs::create_dir_all(auth.join("15.2.2562/scripts/premium")).unwrap();
    std::fs::write(res.join("logon.css"), "\u{feff}body.owaLgnBdy{margin:0}").unwrap();
    std::fs::write(res.join("owafont.css"), ".f{}").unwrap();
    std::fs::write(res.join("favicon.ico"), [0u8, 1, 2]).unwrap();
    for f in ["warn.png", "olk_logo_white.png", "olk_logo_white_small.png", "owa_text_blue.png", "bg_gradient_login.png", "Sign_in_arrow.png", "Sign_in_arrow_rtl.png"] {
        std::fs::write(res.join(f), b"\x89PNG").unwrap();
    }
    for f in ["lgntopl.gif", "lgntopr.gif", "lgnbotl.gif", "lgnbotr.gif", "lgnexlogo.gif"] {
        std::fs::write(res.join(f), b"GIF8").unwrap();
    }
    std::fs::write(auth.join("15.2.2562/scripts/premium/flogon.js"), "function clkLgn(){}").unwrap();
    std::fs::write(
        auth.join("logon.aspx"),
        "\u{feff}<%@ Page language=\"c#\" Inherits=\"Microsoft.Exchange.HttpProxy.Logon\" %>\r\n<%@ Import namespace=\"Microsoft.Exchange.HttpProxy\"%>\r\n\
<html>\r\n<head>\r\n<link rel=\"shortcut icon\" href=\"<%=OwaUrl.AuthFolder.ImplicitUrl%><%ThemeManager.RenderBaseThemeFileUrl(Response.Output, ThemeFileId.FavoriteIcon, false);%>\">\r\n\
<title><%=PageTitle %></title>\r\n<%= InlineCss(ThemeFileId.LogonCss) %>\r\n<%= InlineJavascript(\"flogon.js\") %>\r\n\
<% if (!ReplaceCurrent) { %>\r\n<script>\r\nvar a_sUrl = \"&url=<%=EncodingUtilities.JavascriptEncode(HttpUtility.UrlEncode(Destination)) %>\";\r\nvar a_sLgn = \"<% RenderLogonHref(); %>\";\r\n</script>\r\n</head>\r\n<body></body>\r\n</html>\r\n\
<% } else { %>\r\n<script>var a_fLOff = <%= (Reason == LogonReason.Logoff || Reason == LogonReason.Timeout) ? 1 : 0 %>; var layout = '<%=UserAgent.LayoutString %>'; var ph = \"<%=UserNamePlaceholder %>\";</script>\r\n</head>\r\n\
<body class=\"signInBg<%=IsRtl ? \" rtl\" : \"\"%>\">\r\n<form action=\"/owa/auth.owa\" method=\"POST\" name=\"logonForm\">\r\n\
<input type=\"hidden\" name=\"destination\" value=\"<%=EncodingUtilities.HtmlEncode(Destination)%>\">\r\n\
<% if (IsEcpDestination) { %><div class=\"signInTextHeader\"><%=SignInHeader%></div><% } else { %><img src=\"<%=InlineImage(ThemeFileId.OwaHeaderTextBlue)%>\" alt=\"<%=SignInHeader%>\"><% } %>\r\n\
<div id=\"userNameLabel\"><%=UserNameLabel%></div>\r\n<div><%=LocalizedStrings.GetHtmlEncoded(Strings.IDs.PasswordColon) %></div>\r\n\
<% if (ShowOwaLightOption) { %>\r\n<% string link = string.Format(\"<a href=\\\"{1}\\\">{0}</a>\", LocalizedStrings.GetHtmlEncoded(Strings.IDs.BasicExplanationLink), OwaPage.SupportedBrowserHelpUrl); %>\r\n<div><%=link %></div>\r\n<% } %>\r\n\
<%if (Reason == LogonReason.InvalidCredentials) {%>\r\n<div id=\"signInErrorDiv\" class=\"signInError\"><%=LocalizedStrings.GetHtmlEncoded(Strings.IDs.InvalidCredentialsMessage) %></div>\r\n<% } %>\r\n\
<div id=\"expltxt\">\r\n<%if (Reason == LogonReason.Logoff)\r\n    Response.Write(LocalizedStrings.GetHtmlEncoded(Strings.IDs.LogoffMessage));\r\n  else if (Reason == LogonReason.Timeout)\r\n    Response.Write(LocalizedStrings.GetHtmlEncoded(Strings.IDs.TimeoutMessage));\r\n  else if (Reason == LogonReason.ChangePasswordLogoff)\r\n    Response.Write(LocalizedStrings.GetHtmlEncoded(Strings.IDs.LogoffChangePasswordMessage));%>\r\n</div>\r\n\
<% if (!IsDownLevelClient) { %>\r\n<span>rich</span>\r\n<% } %>\r\n<% else { %>\r\n<span>downlevel</span>\r\n<% } %>\r\n\
<span><%=LocalizedStrings.GetHtmlEncoded(Strings.IDs.LogOn)%></span>\r\n</form>\r\n</body>\r\n</html>\r\n<% } %>\r\n",
    )
    .unwrap();
    std::fs::write(
        auth.join("logoff.aspx"),
        "<%@ Page language=\"c#\" Inherits=\"Microsoft.Exchange.HttpProxy.Logoff\" %>\r\n<html><head><title><%=LocalizedStrings.GetHtmlEncoded(Strings.IDs.LogoffWindowTitle) %></title>\r\n<%= InlineCss(GetDefaultCultureCssFontFileName()) %>\r\n</head>\r\n<body><%= Message%>\r\n\
<% if (BrowserType.IE == Utilities.GetBrowserType(Request.UserAgent) && !IsDownLevelClient) { \r\n // only for IE\r\n%>\r\n<input type=\"submit\">\r\n<% } %>\r\n</body></html>",
    )
    .unwrap();
    client
}

const CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

#[tokio::test]
async fn logon_page_is_the_template_of_the_client_directory() {
    let client = auth_client_dir();
    let e = env_with(&format!("[owa]\nclient_dir = {:?}\n", client.path())).await;
    let url = "url=https%3a%2f%2fmail.example.test%2fowa%2f";
    // A browser first gets the small page whose script reloads with `replaceCurrent=1` (the lab does the same).
    let r = send(&e, "GET", &format!("/owa/auth/logon.aspx?{url}&reason=3"), &[("user-agent", CHROME)], "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "text/html; charset=utf-8");
    assert_eq!(r.header("cache-control"), "no-cache, no-store");
    assert_eq!((r.header("pragma"), r.header("expires"), r.header("x-frame-options")), ("no-cache", "-1", "SAMEORIGIN"));
    assert!(
        r.body.starts_with(
            "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">\n<!-- OwaPage = ASP.auth_logon_aspx -->\n"
        ),
        "{}",
        r.body
    );
    assert!(r.body.contains("href=\"/owa/auth/15.2.2562/themes/resources/favicon.ico\""), "{}", r.body);
    // `InlineCss` / `InlineJavascript` (BOM dropped).
    assert!(r.body.contains("<style>body.owaLgnBdy{margin:0}</style>") && r.body.contains("<script>function clkLgn(){}</script>"));
    assert!(r.body.contains("var a_sUrl = \"&url=https%3a%2f%2fmail.example.test%2fowa%2f\";"), "{}", r.body);
    assert!(r.body.contains("var a_sLgn = \"logon.aspx?replaceCurrent=1&reason=3\";"));
    assert!(!r.body.contains("<form"), "the first page is the small one");
    // The form page; the `Reason` texts come from the code behind, HTML encoded.
    let r = send(&e, "GET", &format!("/owa/auth/logon.aspx?replaceCurrent=1&{url}&reason=3"), &[("user-agent", CHROME)], "").await;
    assert!(r.body.contains("var a_fLOff = 1;") && r.body.contains("var layout = 'mouse';") && r.body.contains("var ph = \"domain\\\\user name\";"), "{}", r.body);
    assert!(r.body.contains("<form action=\"/owa/auth.owa\"") && r.body.contains("name=\"destination\" value=\"https://mail.example.test/owa/\""));
    assert!(r.body.contains("<div id=\"userNameLabel\">Domain\\user name:</div>") && r.body.contains("<div>Password:</div>"));
    assert!(r.body.contains("src=\"data:image/png;base64,iVBORw==\""), "{}", r.body);
    assert!(r.body.contains("alt=\"Outlook\"") && !r.body.contains("signInTextHeader"));
    assert!(r.body.contains("<div id=\"expltxt\">\r\nYour session has timed out."), "{}", r.body);
    assert!(!r.body.contains("signInErrorDiv"));
    assert!(r.body.contains("<span>rich</span>") && !r.body.contains("downlevel</span>") && r.body.contains("<span>sign in</span>"));
    // reason 2 writes the error div; 1 and 4 their texts; the light option block is parsed but not shown.
    let r = send(&e, "GET", "/owa/auth/logon.aspx?replaceCurrent=1&reason=2", &[("user-agent", CHROME)], "").await;
    assert!(r.body.contains("<div id=\"signInErrorDiv\" class=\"signInError\">The user name or password you entered isn&#39;t correct."), "{}", r.body);
    assert!(!r.body.contains("<a href="));
    // Without `url` the destination is the application root (`Request.GetBaseUrl()`), the logoff URL counts as none.
    for u in ["", "&url=https%3a%2f%2fmail.example.test%2fowa%2flogoff.owa"] {
        let r = send(&e, "GET", &format!("/owa/auth/logon.aspx?replaceCurrent=1{u}"), &[("user-agent", CHROME)], "").await;
        assert!(r.body.contains("name=\"destination\" value=\"https://mail.example.test/owa\""), "{}", r.body);
    }
    // A destination is encoded for the attribute; an ecp URL gets the text header.
    let r = send(&e, "GET", "/owa/auth/logon.aspx?replaceCurrent=1&url=a+b%27c%3Cd%22", &[("user-agent", CHROME)], "").await;
    assert!(r.body.contains("value=\"a b&#39;c&lt;d&quot;\""), "{}", r.body);
    let r = send(&e, "GET", "/owa/auth/logon.aspx?replaceCurrent=1&url=%2fecp%2f", &[("user-agent", CHROME)], "").await;
    assert!(r.body.contains("<title>Exchange Admin Center</title>") && r.body.contains("<div class=\"signInTextHeader\">Exchange Admin Center</div>"), "{}", r.body);
    // Down level clients (curl, phones) always get the form page.
    let r = send(&e, "GET", "/owa/auth/logon.aspx", &[("user-agent", "curl/8.5.0")], "").await;
    assert!(r.body.contains("<form action=") && r.body.contains("<span>downlevel</span>"), "{}", r.body);
    let r = send(&e, "GET", "/owa/auth/logon.aspx", &[("user-agent", "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)")], "").await;
    assert!(r.body.contains("var layout = 'tnarrow';"), "{}", r.body);
}

#[tokio::test]
async fn logoff_page_and_the_static_files_of_the_auth_folder() {
    let client = auth_client_dir();
    let e = env_with(&format!("[owa]\nclient_dir = {:?}\n", client.path())).await;
    let r = send(&e, "GET", "/owa/auth/logoff.aspx?Cmd=logoff&src=exch", &[("user-agent", CHROME)], "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("x-frame-options").is_empty(), "only the logon page sets X-Frame-Options");
    assert!(r.body.contains("<!-- OwaPage = ASP.auth_logoff_aspx -->\n") && r.body.contains("<title>Outlook - Sign out</title>"), "{}", r.body);
    assert!(r.body.contains("<style>.f{}</style>") && r.body.contains("<body>You have successfully signed out of Outlook."), "{}", r.body);
    assert!(!r.body.contains("<input"), "no OK button for a browser other than IE");
    let r = send(&e, "GET", "/owa/auth/logoff.aspx?ChgPwd=1", &[("user-agent", CHROME)], "").await;
    assert!(r.body.contains("Click OK to sign in with your new password."), "{}", r.body);
    // The page templates themselves are never served as files.
    assert_eq!(send(&e, "GET", "/owa/auth/15.2.2562/../logon.aspx", &[], "").await.status, StatusCode::NOT_FOUND);
    // The static files the page references: IIS headers of the lab.
    let r = send(&e, "GET", "/owa/auth/15.2.2562/scripts/premium/flogon.js", &[], "").await;
    assert_eq!((r.status, r.header("content-type"), r.header("cache-control")), (StatusCode::OK, "application/javascript", "public,max-age=2592000"));
    assert_eq!(r.header("accept-ranges"), "bytes");
    assert!(r.header("last-modified").ends_with(" GMT"), "{}", r.header("last-modified"));
    let r = send(&e, "GET", "/owa/auth/15.2.2562/themes/resources/logon.css", &[], "").await;
    assert_eq!((r.header("content-type"), r.header("cache-control")), ("text/css", "public,max-age=2592000"));
    let r = send(&e, "GET", "/owa/auth/15.2.2562/themes/resources/favicon.ico", &[], "").await;
    assert_eq!(r.header("content-type"), "image/x-icon");
    // Without the templates in the client directory: the plain form, and no logoff page.
    let bare = env_with(&format!("[owa]\nclient_dir = {:?}\n", tempfile::tempdir().unwrap().path())).await;
    assert_eq!(send(&bare, "GET", "/owa/auth/logoff.aspx", &[], "").await.status, StatusCode::NOT_FOUND);
    assert!(send(&bare, "GET", "/owa/auth/logon.aspx", &[], "").await.body.contains("name=\"username\""));
}

// ------------------------------------------------------------------ People: personas of contacts (analysis/live/owa-persona-*.txt)

fn fu(uri: &str, old: Value, new: Value) -> Value {
    json!({"__type": "PersonaPropertyUpdate:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": uri}, "OldValue": old, "NewValue": new})
}

/// The `TargetFolderId` the client sends (real folder ids) for the Contacts folder.
async fn contacts_target(e: &Env, cookies: &str, canary: &str) -> Value {
    let r = service(e, cookies, canary, "GetFolder", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "FolderShape": {"BaseShape": "IdOnly"}, "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "contacts"}]}})).await;
    let f = r.json()["Body"]["ResponseMessages"]["Items"][0]["Folders"][0]["FolderId"].clone();
    json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": f["Id"], "ChangeKey": f["ChangeKey"]}})
}

async fn create_persona(e: &Env, cookies: &str, canary: &str, parent: &Value, updates: Vec<Value>) -> Resp {
    service(e, cookies, canary, "CreatePersona", &json!({"request": {"__type": "CreatePersonaJsonRequest:#Exchange", "Header": {"RequestServerVersion": "Exchange2013"},
        "Body": {"__type": "CreatePersonaRequest:#Exchange", "PersonaId": null, "PersonTypeString": "Person", "PropertyUpdates": updates, "ParentFolderId": parent}}})).await
}

fn browser_updates() -> Vec<Value> {
    vec![
        fu("PersonaGivenNames", json!(""), json!("Yan")),
        fu("PersonaSurnames", json!(""), json!("Personatest")),
        fu("PersonaEmails1", Value::Null, json!("yan.personatest@example.test")),
        fu("PersonaEmails1OriginalDisplayNames", Value::Null, json!("yan.personatest@example.test")),
        fu("PersonaEmails1DisplayNames", Value::Null, Value::Null),
        fu("PersonaBusinessPhoneNumbers", json!(""), json!("+1 555 0101")),
        fu("PersonaBusinessAddresses", json!("$#$$#$$#$$#$"), json!("1 Main St$#$Springfield$#$IL$#$62701$#$USA")),
        fu("PersonaBodies", json!(""), json!("a note")),
    ]
}

async fn find_people_browse(e: &Env, cookies: &str, canary: &str, folder: &Value, q: Value) -> Value {
    let body = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "IndexedPageItemView": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 50},
        "QueryString": q, "ParentFolderId": folder,
        "PersonaShape": {"__type": "PersonaResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaAttributions"}]},
        "ShouldResolveOneOffEmailAddress": false, "SearchPeopleSuggestionIndex": false}});
    let r = service(e, cookies, canary, "FindPeople", &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.json()["Body"].clone()
}

fn fault_of(r: &Resp) -> (u16, String, Value) {
    let b = &r.json()["Body"];
    (r.status.as_u16(), b["ExceptionName"].as_str().unwrap_or_default().to_owned(), b["IsTransient"].clone())
}

#[tokio::test]
async fn persona_last_modified_time_is_the_stored_modification_time() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let parent = contacts_target(&e, &cookies, &canary).await;
    let p = create_persona(&e, &cookies, &canary, &parent, browser_updates()).await.json();
    let pid = p["PersonaId"].clone();
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let folder = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Contacts).await.unwrap();
    let item = e.state.store.items(acct.id, folder.id).await.unwrap().remove(0);
    e.state.store.set_item_times(acct.id, item.id, Some(1_600_000_000_000), Some(1_600_000_000_000)).await.unwrap();
    let get = || async {
        let gp = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"PersonaId": pid.clone()}});
        service(&e, &cookies, &canary, "GetPersona", &gp).await.json()["Body"]["Persona"]["LastModifiedTimeString"].clone()
    };
    assert_eq!(get().await, "2020-09-13T12:26:40Z");
    e.state.store.set_flags(acct.id, item.id, ex_store::Flags::SEEN, None).await.unwrap();
    assert_eq!(get().await, "2020-09-13T12:26:40Z", "a read flip is not a modification");
    let upd = json!({"request": {"__type": "UpdatePersonaJsonRequest:#Exchange", "Header": {"RequestServerVersion": "Exchange2013"},
        "Body": {"__type": "UpdatePersonaRequest:#Exchange", "PersonaId": pid.clone(), "PropertyUpdates": vec![fu("PersonaSurnames", json!("Personatest"), json!("Renamed"))], "PersonTypeString": "Person"}}});
    let u = service(&e, &cookies, &canary, "UpdatePersona", &upd).await.json();
    assert_ne!(u["LastModifiedTimeString"], "2020-09-13T12:26:40Z", "an update moves it");
    assert_ne!(get().await, "2020-09-13T12:26:40Z");
}

#[tokio::test]
async fn create_persona_saves_a_contact_every_front_end_reads() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let parent = contacts_target(&e, &cookies, &canary).await;
    let r = create_persona(&e, &cookies, &canary, &parent, browser_updates()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let p = r.json();
    assert_eq!(p["PersonaTypeString"], "Person");
    assert_eq!(p["DisplayName"], "Yan Personatest");
    assert_eq!(p["DisplayNameLastFirst"], "Personatest Yan");
    assert_eq!(p["FileAs"], "Personatest, Yan");
    assert_eq!(p["FileAsId"], "LastCommaFirst");
    assert_eq!(p["EmailAddress"]["EmailAddress"], "yan.personatest@example.test");
    assert_eq!(p["EmailAddress"]["EmailAddressIndex"], "Email1");
    assert_eq!(p["WorkCity"], "Springfield");
    assert_eq!(p["BusinessPhoneNumbersArray"][0]["Value"]["NormalizedNumber"], "+15550101");
    assert_eq!(p["BusinessAddressesArray"][0]["Value"]["PostalCode"], "62701");
    assert_eq!(p["FolderIds"].as_array().map(Vec::len), Some(2));
    assert!(p["PersonaId"]["Id"].as_str().unwrap().starts_with("AAQk"));
    let pid = p["PersonaId"]["Id"].clone();

    // The contact is in the Contacts folder: EWS GetItem reads it with the saved properties.
    let item_id = p["EmailAddress"]["ItemId"]["Id"].clone();
    let get = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"ItemShape": {"BaseShape": "AllProperties"}, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": item_id}]}});
    let g = service(&e, &cookies, &canary, "GetItem", &get).await.json();
    let c = &g["Body"]["ResponseMessages"]["Items"][0]["Items"][0];
    assert_eq!(c["ItemClass"], "IPM.Contact");
    assert_eq!(c["Subject"], "Yan Personatest");
    assert_eq!(c["GivenName"], "Yan");
    assert_eq!(c["Surname"], "Personatest");

    // The store (which EAS and MAPI read) holds a typed contact.
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let folder = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Contacts).await.unwrap();
    let items = e.state.store.items(acct.id, folder.id).await.unwrap();
    assert_eq!(items.len(), 1);
    let stored = ex_pim::Contact::from_props(&items[0].props);
    assert_eq!(stored.emails.get("EmailAddress1").map(String::as_str), Some("yan.personatest@example.test"));
    assert_eq!(stored.phones.get("BusinessPhone").map(String::as_str), Some("+1 555 0101"));
    assert_eq!(stored.addresses["Business"].city, "Springfield");
    assert_eq!(stored.body.as_ref().map(|b| b.text.as_str()), Some("a note"));

    // FindPeople browses the contact folder and the My Contacts search folder; a query matches name and address parts.
    let b = find_people_browse(&e, &cookies, &canary, &parent, Value::Null).await;
    assert_eq!(b["ResultSet"].as_array().map(Vec::len), Some(1));
    assert_eq!(b["ResultSet"][0]["PersonaId"]["Id"], pid);
    assert_eq!((b["TotalNumberOfPeopleInView"].as_i64(), b["FirstMatchingRowIndex"].as_i64(), b["FirstLoadedRowIndex"].as_i64()), (Some(1), Some(-1), Some(0)));
    assert!(b["ResultSet"][0].get("BusinessPhoneNumbersArray").is_none());
    let mine = p["FolderIds"][1].clone();
    let mc = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": mine["Id"]}});
    assert_eq!(find_people_browse(&e, &cookies, &canary, &mc, Value::Null).await["ResultSet"][0]["PersonaId"]["Id"], pid);
    let s = find_people_browse(&e, &cookies, &canary, &mc, json!("personat")).await;
    assert_eq!((s["ResultSet"].as_array().map(Vec::len), s["TotalNumberOfPeopleInView"].as_i64(), s["FirstMatchingRowIndex"].as_i64()), (Some(1), Some(0), Some(0)));
    assert_eq!(find_people_browse(&e, &cookies, &canary, &mc, json!("nobody")).await["ResultSet"].as_array().map(Vec::len), Some(0));

    // GetPersona by id and by address; an unknown id is ErrorItemNotFound; the other user's mailbox does not see it.
    let gp = |body: Value| json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body});
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({"PersonaId": {"Id": pid}}))).await.json();
    assert_eq!(g["Body"]["ResponseClass"], "Success");
    assert_eq!(g["Body"]["Persona"]["DisplayName"], "Yan Personatest");
    assert!(g["Body"]["Persona"].get("FolderIds").is_none());
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({"EmailAddress": {"__type": "EmailAddress:#Exchange", "EmailAddress": "YAN.personatest@example.test"}}))).await.json();
    assert_eq!(g["Body"]["Persona"]["PersonaId"]["Id"], pid);
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({"EmailAddress": {"EmailAddress": "nobody@example.test"}}))).await.json();
    assert_eq!(g["Body"]["ResponseCode"], "ErrorItemNotFound");
    assert_eq!(g["Body"]["Persona"], Value::Null);
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({"PersonaId": {"Id": "AAAA"}}))).await.json();
    assert_eq!(g["Body"]["ResponseCode"], "ErrorInvalidIdMalformed");
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({}))).await.json();
    assert_eq!(g["Body"]["ResponseCode"], "ErrorInvalidOperation");
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, bob_canary) = get_canary(&e, &bob).await;
    let g = service(&e, &bob, &bob_canary, "GetPersona", &gp(json!({"PersonaId": {"Id": pid}}))).await.json();
    assert_eq!(g["Body"]["ResponseCode"], "ErrorItemNotFound");

    // The notes and suggestions the client asks for next.
    let n = service(&e, &cookies, &canary, "GetNotesForPersona", &json!({"getNotesForPersonaRequest": {"PersonaId": pid.clone(), "MaxBytesToFetch": 100000}})).await.json();
    assert_eq!(n["PersonaWithNotes"]["BodiesArray"][0]["Value"]["Value"], "a note", "{n}");
    assert_eq!(service(&e, &cookies, &canary, "GetPersonaSuggestions", &json!({"personaId": {"Id": pid}})).await.json(), json!([]));
}

/// `FindPeople` over a mail folder: Exchange's `BrowsePeopleInMailbox` answers the folder's person view, which the store's
/// conversation aggregation builds - one row per conversation with a message in the folder, the conversation id as the
/// persona id, no name or address (messages carry none of the contact columns the aggregation reads), the members as
/// attributions. A people folder of contact items is browsed too (`FindPeople recipientcache` answers an empty success).
#[tokio::test]
async fn find_people_over_a_mail_folder_lists_its_conversations() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Inbox).await.unwrap();
    // Three messages; the reply prefix does not start a new conversation.
    for (subject, from) in [("Quarterly plan", "bob@example.test"), ("RE: Quarterly plan", "carol@example.test"), ("Standalone", "bob@example.test")] {
        e.state.store
            .create_item(acct.id, inbox.id, ex_store::NewItem {
                item_class: "IPM.Note".into(),
                subject: subject.into(),
                props: json!({"From": from}),
                flags: Default::default(),
                keywords: Vec::new(),
            })
            .await
            .unwrap();
    }
    let folder = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}});
    let b = find_people_browse(&e, &cookies, &canary, &folder, Value::Null).await;
    assert_eq!((b["ResponseCode"].clone(), b["ResponseClass"].clone()), (json!("NoError"), json!("Success")), "{b}");
    assert_eq!((b["TotalNumberOfPeopleInView"].as_i64(), b["FirstMatchingRowIndex"].as_i64(), b["FirstLoadedRowIndex"].as_i64()), (Some(2), Some(-1), Some(0)), "{b}");
    let rows = b["ResultSet"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{b}");
    let ids = ex_ews::EwsIds::new(&acct);
    for r in rows {
        assert_eq!(r["PersonaTypeString"], "Person");
        assert!(r["PersonaId"]["Id"].as_str().unwrap().starts_with("AAQk"));
        // The sender is no member of a conversation persona: the lab's Inbox rows carry no name or e-mail address.
        assert!(r.get("DisplayName").is_none() && r.get("EmailAddress").is_none(), "{r}");
    }
    // One persona for both messages of "Quarterly plan" (the reply shares the conversation), with both as its sources.
    let plan = ids.persona(&ex_store::conversation::id("Quarterly plan"));
    let row = rows.iter().find(|r| r["PersonaId"]["Id"] == plan).expect("one persona per conversation");
    let atts = row["AttributionsArray"].as_array().unwrap();
    assert_eq!(atts.len(), 2, "{row}");
    let items = e.state.store.items(acct.id, inbox.id).await.unwrap();
    let mut want: Vec<String> = items.iter().filter(|i| i.subject.contains("Quarterly plan")).map(|i| ids.item_of(i)).collect();
    let mut got: Vec<String> = atts.iter().map(|a| a["SourceId"]["Id"].as_str().unwrap().to_owned()).collect();
    want.sort();
    got.sort();
    assert_eq!(got, want);
    assert!(atts.iter().all(|a| a["FolderName"] == "Inbox" && a["DisplayName"] == "Outlook"), "{row}");
    let other = rows.iter().find(|r| r["PersonaId"]["Id"] != plan).unwrap();
    assert_eq!(other["AttributionsArray"].as_array().map(Vec::len), Some(1), "{other}");

    // A query filters the conversations by their messages (the words of the conversation's person); a search answer
    // reports no page totals, like the lab.
    let s = find_people_browse(&e, &cookies, &canary, &folder, json!("quarterly")).await;
    assert_eq!(
        (s["ResultSet"].as_array().map(Vec::len), s["TotalNumberOfPeopleInView"].as_i64(), s["FirstLoadedRowIndex"].as_i64(), s["FirstMatchingRowIndex"].as_i64()),
        (Some(1), Some(0), Some(0), Some(0)),
        "{s}"
    );
    assert_eq!(s["ResultSet"][0]["PersonaId"]["Id"], plan);
    let s = find_people_browse(&e, &cookies, &canary, &folder, json!("nothing-matches-this")).await;
    assert_eq!(s["ResultSet"].as_array().map(Vec::len), Some(0), "{s}");

    // A people folder is browsed as a folder, not rejected: the Recipient Cache holds no items here.
    let rc = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "recipientcache"}});
    let b = find_people_browse(&e, &cookies, &canary, &rc, Value::Null).await;
    assert_eq!((b["ResponseCode"].clone(), b["ResponseClass"].clone()), (json!("NoError"), json!("Success")), "{b}");
    assert_eq!((b["TotalNumberOfPeopleInView"].as_i64(), b["ResultSet"].as_array().map(Vec::len)), (Some(0), Some(0)), "{b}");
}

/// `FindPeople` over the From Favorite Senders folder: Exchange's `BrowsePeopleInMailFolder` answers one persona per
/// sender of the folder's mail, from the Recipient Cache (unread senders first, with their unread count), not the
/// conversation view a mail folder otherwise answers.
#[tokio::test]
async fn find_people_from_favorite_senders_lists_the_senders_from_the_recipient_cache() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let fav = e.state.store.special_folder(acct.id, "fromfavoritesenders").await.unwrap();
    let rc = e.state.store.special_folder(acct.id, "recipientcache").await.unwrap();
    let msg = |from: &str, subject: &str| format!("From: {from}\r\nTo: alice@example.test\r\nSubject: {subject}\r\n\r\nbody\r\n");
    // bob has one unread and one read message, carol one unread, dave one read.
    for (from, subject, flags) in [
        ("Bob <bob@example.test>", "one", ex_store::Flags::default()),
        ("Bob <bob@example.test>", "two", ex_store::Flags::SEEN),
        ("Carol <carol@example.test>", "three", ex_store::Flags::default()),
        ("Dave <dave@example.test>", "four", ex_store::Flags::SEEN),
    ] {
        let raw = msg(from, subject);
        e.state.store.append_message(acct.id, fav.id, raw.as_bytes(), flags, &[], None).await.unwrap();
    }
    let contact = |name: &str, address: &str, person_type: i64, score: i64| {
        let mut c = ex_pim::Contact { display_name: name.into(), ..Default::default() };
        c.emails.insert("EmailAddress1".into(), address.into());
        // PersonType and RelevanceScore are not part of the typed contact; they are stored in its extra properties.
        c.extra.insert("PersonType".into(), json!(person_type));
        c.extra.insert("RelevanceScore".into(), json!(score));
        c
    };
    let mut item_ids = Vec::new();
    for (name, address, person_type, score) in [
        ("Bob Sender", "bob@example.test", 1, 10),
        ("Carol Sender", "CAROL@example.test", 1, 20), // matched case-insensitively
        ("Dave Sender", "dave@example.test", 1, 30),
        ("Eve Stranger", "eve@example.test", 1, 5), // no message of the folder
        ("Seed list", "list@example.test", 2, 1),   // a distribution list, not a Person
        ("Bob duplicate", "bob@example.test", 1, 40), // a sender is answered once
    ] {
        let c = contact(name, address, person_type, score);
        let it = e
            .state
            .store
            .create_item(acct.id, rc.id, ex_store::NewItem { item_class: "IPM.Contact".into(), subject: c.display_name.clone(), props: c.to_props(), flags: Default::default(), keywords: Vec::new() })
            .await
            .unwrap();
        item_ids.push(it.id);
    }
    let ids = ex_ews::EwsIds::new(&acct);
    let target = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "fromfavoritesenders"}});
    let b = find_people_browse(&e, &cookies, &canary, &target, Value::Null).await;
    assert_eq!((b["ResponseCode"].clone(), b["ResponseClass"].clone()), (json!("NoError"), json!("Success")), "{b}");
    // BrowsePeopleInMailFolder answers no row counters (`FindPeopleResult.CreateMailFolderBrowseResult`).
    assert_eq!(
        (b["TotalNumberOfPeopleInView"].as_i64(), b["FirstMatchingRowIndex"].as_i64(), b["FirstLoadedRowIndex"].as_i64(), b["TotalNumberOfFavoritesInView"].as_i64()),
        (Some(0), Some(0), Some(0), Some(0)),
        "{b}"
    );
    let rows = b["ResultSet"].as_array().unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r["DisplayName"].as_str().unwrap_or_default()).collect();
    assert_eq!(names, ["Bob Sender", "Carol Sender", "Dave Sender"], "{b}");
    let persona_id = |i: usize| ids.persona(&ids.person_of_item(item_ids[i]));
    // FindPeopleImplementation.GetPersona: the id, name, first address, unread count, relevance score and type only.
    assert_eq!(rows[0]["PersonaId"]["Id"], persona_id(0));
    assert_eq!(rows[0]["PersonaTypeString"], "Person");
    assert_eq!(rows[0]["EmailAddress"], json!({"Name": "Bob Sender", "EmailAddress": "bob@example.test", "RoutingType": "SMTP"}));
    assert_eq!(rows[0]["EmailAddresses"], json!([{"Name": "Bob Sender", "EmailAddress": "bob@example.test", "RoutingType": "SMTP"}]));
    assert_eq!((rows[0]["UnreadCount"].as_i64(), rows[1]["UnreadCount"].as_i64()), (Some(1), Some(1)), "{b}");
    assert_eq!(rows[0]["RelevanceScore"].as_i64(), Some(10));
    // The senders with no unread mail fill the page after those with unread mail; a zero unread count is not serialized.
    assert!(rows[2].get("UnreadCount").is_none(), "{b}");
    let stranger = ids.persona(&ids.person_of_item(item_ids[3]));
    assert!(rows.iter().all(|r| r["PersonaId"]["Id"] != stranger), "{b}");
    // A real FolderId naming the same folder takes the same path.
    let real = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": ids.folder(fav.id)}});
    assert_eq!(find_people_browse(&e, &cookies, &canary, &real, Value::Null).await["ResultSet"].as_array().map(Vec::len), Some(3));
    // GetPersona resolves the persona of a recipient-cache contact (Person.Load searches the whole store).
    let gp = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"PersonaId": {"Id": persona_id(0)}}});
    let g = service(&e, &cookies, &canary, "GetPersona", &gp).await.json();
    assert_eq!(g["Body"]["ResponseClass"], "Success", "{g}");
    assert_eq!(g["Body"]["Persona"]["DisplayName"], "Bob Sender", "{g}");
    // BrowsePeopleInMailFolder.Validate: MaxRows > 0, no offset, no sort and no restriction.
    let page = |offset: i64, max: i64| {
        json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
            "IndexedPageItemView": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": offset, "MaxEntriesReturned": max},
            "ParentFolderId": target, "PersonaShape": {"__type": "PersonaResponseShape:#Exchange", "BaseShape": "Default"},
            "ShouldResolveOneOffEmailAddress": false, "SearchPeopleSuggestionIndex": false}})
    };
    assert_eq!(service(&e, &cookies, &canary, "FindPeople", &page(0, 1)).await.json()["Body"]["ResultSet"].as_array().map(Vec::len), Some(1));
    // `PersonaUnreadCount` is a supported additional property of the shape.
    let mut unread = page(0, 50);
    unread["Body"]["PersonaShape"]["AdditionalProperties"] = json!([{"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaUnreadCount"}]);
    let b = service(&e, &cookies, &canary, "FindPeople", &unread).await.json();
    assert_eq!((b["Body"]["ResponseClass"].clone(), b["Body"]["ResultSet"][0]["UnreadCount"].as_i64()), (json!("Success"), Some(1)), "{b}");
    let b = service(&e, &cookies, &canary, "FindPeople", &page(1, 50)).await.json();
    assert_eq!((b["Body"]["ResponseCode"].clone(), b["Body"]["MessageText"].clone()), (json!("ErrorInvalidIndexedPagingParameters"), json!("The specified indexed paging values are invalid.")), "{b}");
    let b = service(&e, &cookies, &canary, "FindPeople", &page(0, 0)).await.json();
    assert_eq!(b["Body"]["ResponseCode"], "ErrorInvalidPagingMaxRows", "{b}");
    let mut sorted = page(0, 50);
    sorted["Body"]["SortOrder"] = json!([{"__type": "SortResults:#Exchange", "Order": "Ascending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "persona:DisplayName"}}]);
    let b = service(&e, &cookies, &canary, "FindPeople", &sorted).await.json();
    assert_eq!(b["Body"]["ResponseCode"], "ErrorSortByPropertyIsNotFoundOrNotSupported", "{b}");
    let mut restricted = page(0, 50);
    restricted["Body"]["Restriction"] = json!({"Item": {"__type": "IsEqualTo:#Exchange"}});
    let b = service(&e, &cookies, &canary, "FindPeople", &restricted).await.json();
    assert_eq!(b["Body"]["ResponseCode"], "ErrorInvalidRequest", "{b}");
}

/// `GetPersona` of a conversation PersonId (the id `FindPeople` over a mail folder answers): Exchange's
/// `AllPersonContactsEnumerator` finds the items whose `MapiConversationId` is the id, so the persona of the
/// conversation is answered (its members as attributions, no name or address) instead of `ErrorItemNotFound`.
#[tokio::test]
async fn get_persona_of_a_conversation_persona_id() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Inbox).await.unwrap();
    let msg = |subject: &str| format!("From: bob@example.test\r\nTo: alice@example.test\r\nSubject: {subject}\r\n\r\nbody\r\n");
    e.state.store.append_message(acct.id, inbox.id, msg("Quarterly plan").as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    e.state.store.append_message(acct.id, inbox.id, msg("RE: Quarterly plan").as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    let folder = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}});
    let b = find_people_browse(&e, &cookies, &canary, &folder, Value::Null).await;
    let pid = b["ResultSet"][0]["PersonaId"]["Id"].clone();
    let g = service(&e, &cookies, &canary, "GetPersona", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"PersonaId": {"Id": pid}}})).await.json();
    assert_eq!(g["Body"]["ResponseCode"], "NoError", "{g}");
    let p = &g["Body"]["Persona"];
    assert_eq!(p["PersonaId"]["Id"], pid);
    assert_eq!(p["PersonaTypeString"], "Person", "{p}");
    let items = e.state.store.items(acct.id, inbox.id).await.unwrap();
    let ids = ex_ews::EwsIds::new(&acct);
    let mut want: Vec<String> = items.iter().map(|i| ids.item_of(i)).collect();
    let mut got: Vec<String> = p["AttributionsArray"].as_array().unwrap().iter().map(|a| a["SourceId"]["Id"].as_str().unwrap().to_owned()).collect();
    want.sort();
    got.sort();
    assert_eq!(got, want, "{p}");
    let latest = items.iter().map(|i| i.received_at).max().unwrap();
    assert_eq!(p["CreationTimeString"], latest.format("%Y-%m-%dT%H:%M:%SZ").to_string(), "{p}");
    assert!(p["LastModifiedTimeString"].is_string(), "{p}");
    assert!(p.get("DisplayName").is_none() && p.get("EmailAddress").is_none(), "{p}");
    // An id no item of the mailbox has is still not found.
    let unknown = ids.persona(&[7u8; 16]);
    let g = service(&e, &cookies, &canary, "GetPersona", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"PersonaId": {"Id": unknown}}})).await.json();
    assert_eq!(g["Body"]["ResponseCode"], "ErrorItemNotFound", "{g}");
}

#[tokio::test]
async fn create_persona_faults_as_exchange() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let parent = contacts_target(&e, &cookies, &canary).await;
    let msg = |r: &Resp| r.json()["Body"]["FaultMessage"].as_str().unwrap_or_default().to_owned();
    // No wrapper.
    let r = service(&e, &cookies, &canary, "CreatePersona", &json!({"Body": {}})).await;
    assert_eq!(fault_of(&r).1, "OwaSerializationException");
    assert_eq!(msg(&r), "Cannot deserialize object of type CreatePersonaRequestWrapper");
    // No parent folder.
    let r = create_persona(&e, &cookies, &canary, &Value::Null, browser_updates()).await;
    assert_eq!(fault_of(&r).1, "FaultException");
    assert!(msg(&r).starts_with("[CreatePersonaCommand::CreatePersonaCommand] CreatePersonaRequest.parentFolderId is null."));
    // An address with fewer than five parts.
    let r = create_persona(&e, &cookies, &canary, &parent, vec![fu("PersonaBusinessAddresses", json!(""), json!("a$#$b"))]).await;
    assert_eq!(fault_of(&r).1, "IndexOutOfRangeException");
    assert_eq!(msg(&r), "Index was outside the bounds of the array.");
    // A value that is no PropertyUriEnum member.
    let r = create_persona(&e, &cookies, &canary, &parent, vec![fu("persona:Foo", json!(""), json!("x"))]).await;
    assert_eq!(fault_of(&r).1, "ArgumentException");
    assert_eq!(msg(&r), "Invalid value 'persona:Foo' for enum 'Microsoft.Exchange.Services.Core.Types.PropertyUriEnum'");
    // The failures saved nothing; an empty create still saves an empty contact.
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let folder = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Contacts).await.unwrap();
    assert!(e.state.store.items(acct.id, folder.id).await.unwrap().is_empty());
    let r = create_persona(&e, &cookies, &canary, &parent, vec![]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["DisplayName"], "");
    assert_eq!(r.json()["FileAsIdsArray"][0]["Value"], "LastCommaFirst");
    assert_eq!(e.state.store.items(acct.id, folder.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn update_and_delete_persona() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let parent = contacts_target(&e, &cookies, &canary).await;
    let p = create_persona(&e, &cookies, &canary, &parent, browser_updates()).await.json();
    let pid = p["PersonaId"].clone();
    let upd = |id: &Value, ups: Vec<Value>| json!({"request": {"__type": "UpdatePersonaJsonRequest:#Exchange", "Header": {"RequestServerVersion": "Exchange2013"},
        "Body": {"__type": "UpdatePersonaRequest:#Exchange", "PersonaId": id, "PropertyUpdates": ups, "PersonTypeString": "Person"}}});

    // The edit form changes the last name; the id stays and the names are computed again.
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&pid, vec![fu("PersonaSurnames", json!("Personatest"), json!("Renamed"))])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let u = r.json();
    assert_eq!((u["DisplayName"].as_str(), u["FileAs"].as_str()), (Some("Yan Renamed"), Some("Renamed, Yan")));
    assert_eq!(u["PersonaId"], pid);
    // A stale old value is a save conflict (transient).
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&pid, vec![fu("PersonaSurnames", json!("Personatest"), json!("Again"))])).await;
    assert_eq!(fault_of(&r), (500, "SaveConflictException".into(), json!(true)));
    // Favorites.
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&pid, vec![fu("PersonaIsFavorite", json!("false"), json!("true"))])).await;
    assert_eq!(r.json()["IsFavorite"], true);
    // No change, a non-persona property, an unknown persona, a malformed id, no id.
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&pid, vec![])).await;
    assert_eq!(fault_of(&r).1, "ArgumentOutOfRangeException");
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&pid, vec![fu("item:Subject", json!(""), json!("x"))])).await;
    assert_eq!(fault_of(&r).1, "ErrorInvalidPropertyRequestException");
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let ids = ex_ews::EwsIds::new(&acct);
    let other = ids.persona(&ids.person_of_item(987654));
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&json!({"Id": other}), vec![fu("PersonaSurnames", json!(""), json!("x"))])).await;
    assert_eq!(fault_of(&r).1, "NullReferenceException");
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&json!({"Id": "AAAA"}), vec![fu("PersonaSurnames", json!(""), json!("x"))])).await;
    assert_eq!(fault_of(&r).1, "ErrorInvalidIdMalformedException");
    let r = service(&e, &cookies, &canary, "UpdatePersona", &upd(&Value::Null, vec![])).await;
    assert_eq!(fault_of(&r).1, "FaultException");

    // UpdatePersonas answers a bare array.
    let many = json!({"request": {"__type": "UpdatePersonasRequest:#Exchange", "PersonaIds": [pid.clone()], "PersonTypeStringArray": ["Person"],
        "PropertyUpdatesArray": [[fu("PersonaGivenNames", json!("Yan"), json!("Yann"))]]}});
    let r = service(&e, &cookies, &canary, "UpdatePersonas", &many).await;
    assert_eq!(r.json()[0]["DisplayName"], "Yann Renamed", "{}", r.body);

    // DeletePersona moves the contact to Deleted Items; deleting it again is no error; GetPersona still resolves it.
    let del = json!({"personaId": pid.clone(), "folderId": null});
    let r = service(&e, &cookies, &canary, "DeletePersona", &del).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let folder = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Contacts).await.unwrap();
    let deleted = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::DeletedItems).await.unwrap();
    assert!(e.state.store.items(acct.id, folder.id).await.unwrap().is_empty());
    assert_eq!(e.state.store.items(acct.id, deleted.id).await.unwrap().len(), 1);
    assert_eq!(service(&e, &cookies, &canary, "DeletePersona", &del).await.status, StatusCode::OK);
    let g = service(&e, &cookies, &canary, "GetPersona", &json!({"Header": {}, "Body": {"PersonaId": pid.clone()}})).await.json();
    assert_eq!(g["Body"]["ResponseClass"], "Success");
    assert!(find_people_browse(&e, &cookies, &canary, &parent, Value::Null).await["ResultSet"].as_array().unwrap().is_empty());
    let r = service(&e, &cookies, &canary, "DeletePersona", &json!({"personaId": null})).await;
    assert_eq!(fault_of(&r).1, "FaultException");

    // DeletePersonas (what the client calls) answers `true`; more than 50 ids are refused.
    let p2 = create_persona(&e, &cookies, &canary, &parent, browser_updates()).await.json();
    let r = service(&e, &cookies, &canary, "DeletePersonas", &json!({"request": {"__type": "DeletePersonasRequest:#Exchange", "ItemIds": [p2["PersonaId"].clone()], "ParentFolderId": parent}})).await;
    assert_eq!(r.json(), json!(true));
    assert!(e.state.store.items(acct.id, folder.id).await.unwrap().is_empty());
    let many_ids: Vec<Value> = (0..51).map(|_| pid.clone()).collect();
    let r = service(&e, &cookies, &canary, "DeletePersonas", &json!({"request": {"ItemIds": many_ids}})).await;
    assert_eq!(fault_of(&r).1, "NotSupportedException");
}

/// The `PersonId` a contact stores in `PidTagConversationIndex` (`PersonIdProperty.ConversationIndexToPersonId`).
fn contact_person(item: &ex_store::Item) -> Option<[u8; 16]> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(item.props.get("ConversationIndex")?.as_str()?).ok()?;
    (raw.len() >= 22).then(|| raw[6..22].try_into().ok()).flatten()
}

/// The `PersonId`s of `ContactSchema.LinkRejectHistory`.
fn contact_reject_history(item: &ex_store::Item) -> Vec<[u8; 16]> {
    use base64::Engine;
    item.props
        .get("LinkRejectHistory")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| base64::engine::general_purpose::STANDARD.decode(v.as_str()?).ok()?.try_into().ok())
        .collect()
}

#[tokio::test]
async fn link_and_unlink_personas() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let parent = contacts_target(&e, &cookies, &canary).await;
    let a = create_persona(
        &e,
        &cookies,
        &canary,
        &parent,
        vec![
            fu("PersonaGivenNames", json!(""), json!("Alice")),
            fu("PersonaSurnames", json!(""), json!("Linkone")),
            fu("PersonaEmails1", Value::Null, json!("alice.link@example.test")),
        ],
    )
    .await
    .json();
    let b = create_persona(&e, &cookies, &canary, &parent, vec![fu("PersonaCompanyNames", json!(""), json!("Link Co"))]).await.json();
    let pid_a = a["PersonaId"]["Id"].clone();
    let pid_b = b["PersonaId"]["Id"].clone();
    assert_ne!(pid_a, pid_b);
    let person_a = ex_ews::EwsIds::person_of_persona(pid_a.as_str().unwrap()).unwrap();
    let person_b = ex_ews::EwsIds::person_of_persona(pid_b.as_str().unwrap()).unwrap();
    assert_ne!(person_a, person_b);

    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let ids = ex_ews::EwsIds::new(&acct);
    let folder = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Contacts).await.unwrap();
    let find_items = || async {
        let items = e.state.store.items(acct.id, folder.id).await.unwrap();
        let ia = items.iter().find(|i| ex_pim::Contact::from_props(&i.props).given_name == "Alice").unwrap().clone();
        let ib = items.iter().find(|i| ex_pim::Contact::from_props(&i.props).company_name == "Link Co").unwrap().clone();
        (ia, ib)
    };
    let (ia, ib) = find_items().await;
    assert!(contact_person(&ia).is_none() && contact_person(&ib).is_none(), "an unlinked contact has no stored PersonId");

    // LinkPersonas answers the persona of PersonaIds[0].
    let r = service(&e, &cookies, &canary, "LinkPersonas", &json!({"request": {"__type": "LinkPersonasRequest:#Exchange", "PersonaIds": [pid_a, pid_b]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let p = r.json();
    assert_eq!(p["PersonaId"]["Id"], pid_a);
    assert_eq!((p["DisplayName"].as_str(), p["CompanyName"].as_str()), (Some("Alice Linkone"), Some("Link Co")));
    assert_eq!(p["AttributionsArray"].as_array().map(Vec::len), Some(2));
    assert_eq!(p["AttributedHasActiveDeals"][0]["Attributions"], json!(["0", "1"]));
    assert_eq!(p["CompanyNamesArray"][0]["Attributions"], json!(["1"]));
    assert_eq!(p["FileAsIdsArray"].as_array().map(Vec::len), Some(2));

    // Both contacts carry the link-to PersonId; both are linked and user-approved; no reject history is left.
    let (ia, ib) = find_items().await;
    for item in [&ia, &ib] {
        assert_eq!(contact_person(item), Some(person_a), "PersonId rewritten to the link-to persona");
        assert_eq!(item.props["Linked"], json!(true));
        assert_eq!(item.props["UserApprovedLink"], json!(true));
        assert!(contact_reject_history(item).is_empty());
    }
    // One persona in FindPeople.
    let f = find_people_browse(&e, &cookies, &canary, &parent, Value::Null).await;
    assert_eq!(f["ResultSet"].as_array().map(Vec::len), Some(1));
    assert_eq!(f["ResultSet"][0]["PersonaId"]["Id"], pid_a);
    assert_eq!(f["ResultSet"][0]["CompanyName"], "Link Co");

    // UnlinkPersona deserializes the contact id through VersionedIdDeserializer, which needs the ChangeKey.
    let r = service(&e, &cookies, &canary, "UnlinkPersona", &json!({"personaId": pid_a, "contactId": {"Id": ids.item_of(&ib)}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(r.json()["Body"]["ExceptionName"], "ArgumentNullException");
    assert_eq!(r.json()["Body"]["FaultMessage"], "Value cannot be null.\r\nParameter name: base64ChangeKey");

    let contact_id = json!({"Id": ids.item_of(&ib), "ChangeKey": ids.item_change_key(ib.modseq)});
    let r = service(&e, &cookies, &canary, "UnlinkPersona", &json!({"personaId": pid_a, "contactId": contact_id})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let p = r.json();
    assert_eq!(p["PersonaId"]["Id"], pid_a);
    assert_eq!(p["DisplayName"], "Alice Linkone");
    assert!(p.get("CompanyName").is_none(), "the company went with the unlinked contact: {p}");
    assert_eq!(p["AttributionsArray"].as_array().map(Vec::len), Some(1));

    // The removed contact has a new PersonId and the old one in its reject history and is no longer linked; the contact
    // left behind records the new id and is no longer a linked contact (a persona of two fell to one).
    let (ia, ib) = find_items().await;
    let new_person = contact_person(&ib).expect("the unlinked contact carries its new PersonId");
    assert_ne!(new_person, person_a);
    assert_eq!(contact_person(&ia), Some(person_a));
    assert_eq!(contact_reject_history(&ib), vec![person_a]);
    assert_eq!(contact_reject_history(&ia), vec![new_person]);
    for (item, linked, approved) in [(&ia, false, true), (&ib, false, false)] {
        assert_eq!(item.props["Linked"], json!(linked));
        assert_eq!(item.props["UserApprovedLink"], json!(approved));
    }
    let f = find_people_browse(&e, &cookies, &canary, &parent, Value::Null).await;
    let mut rows: Vec<String> = f["ResultSet"].as_array().unwrap().iter().map(|r| r["PersonaId"]["Id"].as_str().unwrap().to_owned()).collect();
    rows.sort();
    let mut want = vec![pid_a.as_str().unwrap().to_owned(), ids.persona(&new_person)];
    want.sort();
    assert_eq!(rows, want);
}

#[tokio::test]
async fn link_personas_needs_two_mailbox_personas() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let r = service(&e, &cookies, &canary, "LinkPersonas", &json!({"request": {"__type": "LinkPersonasRequest:#Exchange", "PersonaIds": []}})).await;
    assert_eq!(fault_of(&r), (500, "NotSupportedException".into(), json!(false)));
    assert_eq!(r.json()["Body"]["FaultMessage"], "Cannot link less than 2 personas.");
    let parent = contacts_target(&e, &cookies, &canary).await;
    let p = create_persona(&e, &cookies, &canary, &parent, browser_updates()).await.json();
    let r = service(&e, &cookies, &canary, "LinkPersonas", &json!({"request": {"PersonaIds": [p["PersonaId"].clone()]}})).await;
    assert_eq!(fault_of(&r).1, "NotSupportedException");
}

mod adfs_tests;
mod oidc_tests;
#[path = "options_tests.rs"]
mod options_tests;
#[path = "shell_rules_tests.rs"]
mod shell_rules_tests;
#[path = "conv_tests.rs"]
mod conv_tests;

mod calview_tests;

mod calactions_tests;

mod calevents_tests;

mod userprefs_tests;
mod migration_tests;
mod navigation_tests;
mod mailactions_tests;
mod mailextra_tests;
mod rtfbody_tests;
mod birthdayextra_tests;
mod compose_tests;
mod draftsend_tests;
mod calform_tests;
mod calshare_tests;
mod mailbulk_tests;
mod sharing_entity_tests;
mod sharing_ops_tests;
mod calsync_tests;
mod peoplesync_tests;
mod bulkactions_tests;
mod request_zone_tests;
mod photo_tests;

#[tokio::test]
async fn people_contact_folder_and_directory_actions() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let parent = contacts_target(&e, &cookies, &canary).await["BaseFolderId"].clone();
    let mk = |name: &str| json!({"parentFolderId": parent, "displayName": name, "priority": 0});
    let r = service(&e, &cookies, &canary, "CreateContactFolder", &mk("Team")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["ResponseCode"], "NoError");
    let fid = r.json()["FolderId"].clone();
    // The same name again is ErrorFolderExists with a null FolderId.
    let again = service(&e, &cookies, &canary, "CreateContactFolder", &mk("Team")).await.json();
    assert_eq!((again["ResponseCode"].clone(), again["FolderId"].clone()), (json!("ErrorFolderExists"), Value::Null));
    let moved = service(&e, &cookies, &canary, "MoveContactFolder", &json!({"folderId": fid, "priority": 3})).await.json();
    assert_eq!(moved["ResponseCode"], "NoError");
    assert_eq!(service(&e, &cookies, &canary, "DeleteContactFolder", &json!({"folderId": fid})).await.json(), json!(true));
    assert_eq!(service(&e, &cookies, &canary, "DeleteContactFolder", &json!({"folderId": fid})).await.json(), json!(false));
    assert_eq!(service(&e, &cookies, &canary, "GetPersonaLinkSuggestions", &json!({})).await.json(), json!({"Matches": []}));
    // GetGroupInfo: the validation order of GetGroupCommand.
    let g = service(&e, &cookies, &canary, "GetGroupInfo", &json!({"getGroupInfoRequest": {}})).await;
    assert_eq!(g.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(g.json()["Body"]["ExceptionName"], "ArgumentException");
    let g = service(&e, &cookies, &canary, "GetGroupInfo", &json!({"getGroupInfoRequest": {"EmailAddress": {"EmailAddress": "bob@example.test", "RoutingType": "SMTP"}}})).await;
    assert_eq!(g.json()["Body"]["ExceptionName"], "ArgumentNullException");
    let g = service(
        &e,
        &cookies,
        &canary,
        "GetGroupInfo",
        &json!({"getGroupInfoRequest": {"EmailAddress": {"EmailAddress": "bob@example.test", "RoutingType": "SMTP"}, "Paging": {"Offset": 0, "MaxEntriesReturned": 5}}}),
    )
    .await;
    assert_eq!(g.json()["MembersCount"], 0);
    let h = service(&e, &cookies, &canary, "GetPersonaOrganizationHierarchy", &json!({"galObjectGuid": "00000000-0000-0000-0000-000000000000"})).await;
    assert_eq!(h.json(), Value::Null);
}


/// A query over
/// the `directory` folder answers the directory's personas (AD persona ids, the "GAL" attribution, the display name in both
/// orders); the folder cannot be browsed; an address list can; GetPersona answers a directory persona by id and by address;
/// the aggregation restriction accepts persona members only.
#[tokio::test]
async fn directory_personas_over_find_people_and_get_persona() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let dir = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "directory"}});
    let b = find_people_browse(&e, &cookies, &canary, &dir, json!("bob")).await;
    assert_eq!(b["ResultCode"], Value::Null);
    let row = &b["ResultSet"][0];
    assert_eq!(b["ResultSet"].as_array().map(Vec::len), Some(1), "{b}");
    assert_eq!(row["PersonaTypeString"], "Person");
    assert_eq!(row["AttributionsArray"][0]["DisplayName"], "GAL");
    assert_eq!(row["EmailAddress"]["EmailAddress"], "bob@example.test");
    assert_eq!(row["EmailAddress"]["MailboxType"], "Mailbox");
    assert!(row["ADObjectId"].is_string());
    // Browsing the folder is refused; a query that matches nothing is an empty answer.
    let b = find_people_browse(&e, &cookies, &canary, &dir, Value::Null).await;
    assert_eq!((b["ResponseCode"].as_str(), b["MessageText"].as_str()), (Some("ErrorInvalidOperation"), Some("The distinguished folder name is unrecognized.")));
    assert_eq!(find_people_browse(&e, &cookies, &canary, &dir, json!("qqqzzz")).await["ResultSet"].as_array().map(Vec::len), Some(0));
    // GetPersona by the directory persona id, and by an address of the directory.
    let pid = row["PersonaId"]["Id"].clone();
    let gp = |body: Value| json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body});
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({"PersonaId": {"Id": pid}}))).await.json();
    assert_eq!(g["Body"]["Persona"]["ADObjectId"], row["ADObjectId"], "{g}");
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({"EmailAddress": {"EmailAddress": "BOB@example.test"}}))).await.json();
    assert_eq!(g["Body"]["Persona"]["PersonaId"]["Id"], row["PersonaId"]["Id"], "{g}");
    let g = service(&e, &cookies, &canary, "GetPersona", &gp(json!({"EmailAddress": {"EmailAddress": "bob@example.test"}, "ParentFolderId": dir}))).await.json();
    assert_eq!(g["Body"]["ResponseCode"], "ErrorInvalidOperation");
    // An aggregation restriction over a property outside PersonSchema is refused.
    let body = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "IndexedPageItemView": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 50}, "QueryString": "bob", "ParentFolderId": dir,
        "PersonaShape": {"__type": "PersonaResponseShape:#Exchange", "BaseShape": "Default"},
        "AggregationRestriction": {"__type": "RestrictionType:#Exchange", "Item": {"__type": "Exists:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "Subject"}}}}});
    let r = service(&e, &cookies, &canary, "FindPeople", &body).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "ErrorUnsupportedPathForQuery", "{r}");
}

/// Without a folder a search is SearchPeopleInMailboxAndDirectory. This is
/// the request of the client's "Add shared folder" dialog (FindSinglePersonViewModel): a shared mailbox that is nobody's contact
/// is found by name and by address, a contact comes before the directory and is not listed twice, and an unknown address is a
/// one-off person.
#[tokio::test]
async fn find_people_without_a_folder_searches_the_mailbox_and_the_directory() {
    let e = env().await;
    e.state.store.create_account("engbox@example.test", "engbox", None).await.unwrap();
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let search = async |q: &str| {
        let body = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
            "IndexedPageItemView": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0}, "QueryString": q,
            "AggregationRestriction": {"__type": "RestrictionType:#Exchange", "Item": {"__type": "Or:#Exchange", "Items": [
                {"__type": "Exists:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaEmailAddress"}},
                {"__type": "IsEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaType"},
                    "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": "DistributionList"}}}]}},
            "PersonaShape": {"__type": "PersonaResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaAttributions"}]},
            "ShouldResolveOneOffEmailAddress": true, "SearchPeopleSuggestionIndex": false}});
        let r = service(&e, &cookies, &canary, "FindPeople", &body).await.json();
        assert_eq!(r["Body"]["ResponseCode"], "NoError", "{r}");
        r["Body"]["ResultSet"].as_array().unwrap().clone()
    };
    for q in ["engbox", "engb", "engbox@example.test"] {
        let rows = search(q).await;
        assert_eq!(rows.len(), 1, "{q}: {rows:?}");
        assert_eq!((rows[0]["DisplayName"].as_str(), rows[0]["EmailAddress"]["EmailAddress"].as_str()), (Some("engbox"), Some("engbox@example.test")));
        assert_eq!(rows[0]["EmailAddress"]["MailboxType"], "Mailbox");
    }
    assert!(search("qqqzzz").await.is_empty());
    let rows = search("stranger@elsewhere.test").await;
    assert_eq!((rows.len(), rows[0]["EmailAddress"]["MailboxType"].as_str()), (1, Some("OneOff")), "{rows:?}");
}

#[tokio::test]
async fn find_folder_of_another_mailbox_returns_the_parent_folder_and_the_default_folders_first() {
    let e = env().await;
    let store = &e.state.store;
    let shared = store.create_account("engbox@example.test", "engbox", None).await.unwrap();
    let alice = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let ask = |name: &str| json!({"__type": "DistinguishedFolderId:#Exchange", "Id": name, "Mailbox": {"__type": "EmailAddress:#Exchange", "EmailAddress": "engbox@example.test"}});
    let body = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"__type": "FindFolderRequest:#Exchange",
        "FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"}, "ShapeName": "Folder", "Traversal": "Deep", "ReturnParentFolder": true,
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10000},
        "ParentFolderIds": [ask("msgfolderroot"), ask("inbox")], "RequiredFolders": null, "FoldersToMoveToTop": ["inbox", "drafts", "sentitems", "deleteditems"]}});
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    // Without a right on the mailbox: no folder at all.
    let r = service(&e, &cookies, &canary, "FindFolder", &body).await.json();
    let items = r["Body"]["ResponseMessages"]["Items"].as_array().unwrap();
    assert!(items.iter().all(|i| i["ResponseClass"] == "Error" && i["RootFolder"]["ParentFolder"].is_null()), "{r}");
    let calendar_request = json!({"request": {"__type": "GetCalendarFolderConfigurationRequest:#Exchange", "FolderId": ask("calendar")}});
    let r = service(&e, &cookies, &canary, "GetCalendarFolderConfiguration", &calendar_request).await.json();
    assert!(r["WasSuccessful"] != true && r["CalendarFolder"].is_null(), "{r}");
    let group = store.create_group(ex_store::NewGroup { name: "Engineers".into(), ..Default::default() }).await.unwrap();
    store.add_group_member(group.id, ex_store::Member::Account(alice.id), ex_store::Source::Local).await.unwrap();
    store.grant_mailbox_rights(shared.id, ex_store::Trustee::Group(group.id), ex_store::mailbox_rights::FULL_ACCESS, None).await.unwrap();
    let r = service(&e, &cookies, &canary, "FindFolder", &body).await.json();
    let root = &r["Body"]["ResponseMessages"]["Items"][0]["RootFolder"];
    assert_eq!((&root["ParentFolder"]["DistinguishedFolderId"], &root["ParentFolder"]["__type"]), (&json!("msgfolderroot"), &json!("Folder:#Exchange")), "{r}");
    let folders = root["Folders"].as_array().unwrap();
    let names: Vec<&str> = folders.iter().take(4).filter_map(|f| f["DistinguishedFolderId"].as_str()).collect();
    assert_eq!(names, ["inbox", "drafts", "sentitems", "deleteditems"]);
    assert!(folders.iter().any(|f| f["DistinguishedFolderId"] == "calendar"), "the rest of the hierarchy follows");
    assert_eq!(folders[0]["ParentFolderId"]["Id"], root["ParentFolder"]["FolderId"]["Id"], "the inbox is below the returned folder");
    assert_eq!(r["Body"]["ResponseMessages"]["Items"][1]["RootFolder"]["ParentFolder"]["DistinguishedFolderId"], "inbox");
    let r = service(&e, &cookies, &canary, "GetCalendarFolderConfiguration", &calendar_request).await.json();
    let calendar = folders.iter().find(|f| f["DistinguishedFolderId"] == "calendar").unwrap();
    assert_eq!((&r["WasSuccessful"], &r["CalendarFolder"]["FolderId"]["Id"]), (&json!(true), &calendar["FolderId"]["Id"]), "{r}");
}

// ---------------------------------------------------------------- the messages view: sort order (lab `owa-list-diff.txt`)

/// A raw message whose header block is at least `header_pad` bytes: the delivered messages carry the receive and
/// organization headers, the MIME-imported ones do not.
fn list_mime(subject: &str, from: &str, extra: &str, ctype: &str, body: &str, header_pad: usize) -> Vec<u8> {
    let mut h = format!(
        "From: {from}\r\nTo: alice@example.test\r\n{extra}Subject: {subject}\r\nDate: Mon, 07 Dec 2026 09:00:00 +0000\r\nMessage-ID: <{subject}@zzsender.example.org>\r\nMIME-Version: 1.0\r\nContent-Type: {ctype}\r\nContent-Transfer-Encoding: 8bit\r\n"
    );
    while h.len() < header_pad {
        h.push_str("X-MS-Exchange-Transport-EndToEndLatency: 00:00:00.0000000\r\n");
    }
    format!("{h}\r\n{body}").into_bytes()
}

/// The `Subject` of the rows `FindItem` with `ShapeName` `MailListItem` answers, the way the OWA client asks it.
async fn mail_list_rows(e: &Env, cookies: &str, canary: &str, field: &str, order: &str) -> Vec<String> {
    let body = json!({"__type": "FindItemRequest:#Exchange",
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}, "ShapeName": "MailListItem",
        "Traversal": "Shallow", "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}],
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 100},
        "SortOrder": [{"__type": "SortResults:#Exchange", "Order": order, "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": field}}]});
    let r = service(e, cookies, canary, "FindItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body})).await;
    let j = r.json();
    j["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"]
        .as_array()
        .unwrap_or_else(|| panic!("{j}"))
        .iter()
        .map(|i| i["Subject"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// SMTP sender even though EWS renders the SMTP address. The lab's `FindItem MailListItem inbox sort From` order.
#[tokio::test]
async fn mail_list_from_sort_uses_the_sender_ex_address() {
    let e = env().await;
    // A mailbox whose SMTP address sorts after the external ones, so only the EX address puts its mail first.
    e.state.store.create_account("zeno@example.test", "Zeno", None).await.unwrap();
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let store = e.state.store.clone();
    let aid = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(aid, ex_store::FolderRole::Inbox).await.unwrap().id;
    let at = Some(chrono::Utc::now());
    for (subject, from) in [
        ("ZZOwaList internal sender", "zeno@example.test"),
        ("ZZOwaList forwarded", "carol@example.test"),
        ("ZZOwaList html external", "anna@zzsender.example.org"),
        ("ZZOwaList no display name", "nameless@zzsender.example.org"),
        ("ZZOwaList meeting request", "zed@zzsender.example.org"),
    ] {
        let raw = list_mime(subject, from, "", "text/plain; charset=utf-8", "Hello,\r\n\r\nBye\r\n", 200);
        store.append_message(aid, inbox, &raw, ex_store::Flags::SEEN, &[], at).await.unwrap();
    }
    let got = mail_list_rows(&e, &cookies, &canary, "From", "Ascending").await;
    // The mailboxes of the organization ("/o=...") in creation order, then the SMTP senders by address. By the SMTP
    // addresses alone the order would be anna, carol, nameless, zed, zeno.
    assert_eq!(
        got,
        ["ZZOwaList internal sender", "ZZOwaList forwarded", "ZZOwaList html external", "ZZOwaList no display name", "ZZOwaList meeting request"]
    );
}

/// MIME content plus the property values the store keeps next to it (transport headers, native body, recipient table,
/// last-verb and calendar properties, attachments). The lab's `FindItem MailListItem inbox sort Size` order of the
/// ZZOwaList messages, which raw MIME lengths do not reproduce.
#[tokio::test]
async fn mail_list_size_sort_follows_the_stored_message_size() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let store = e.state.store.clone();
    let aid = store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(aid, ex_store::FolderRole::Inbox).await.unwrap().id;
    let at = Some(chrono::Utc::now());
    let put = |raw: Vec<u8>, flags: ex_store::Flags, keywords: &[String]| {
        let store = store.clone();
        let keywords = keywords.to_vec();
        async move { store.append_message(aid, inbox, &raw, flags, &keywords, at).await.unwrap() }
    };
    let seen = ex_store::Flags::SEEN;
    // A meeting request: its calendar properties make it the largest message.
    let cal = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:z@z\r\nDTSTART:20261215T100000Z\r\nDTEND:20261215T110000Z\r\nSUMMARY:Meet\r\nORGANIZER;CN=Zed:mailto:zed@zzsender.example.org\r\nATTENDEE;ROLE=REQ-PARTICIPANT:mailto:alice@example.test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let text = format!("Hello,\r\n\r\n{}\r\n\r\nBye\r\n", "x".repeat(420));
    let meeting = format!(
        "From: zed@zzsender.example.org\r\nTo: alice@example.test\r\nSubject: ZZOwaList meeting request\r\nDate: Mon, 07 Dec 2026 09:00:00 +0000\r\nMessage-ID: <m@z>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"B\"\r\nX-Pad: {}\r\n\r\n--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{text}--B\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n{cal}--B--\r\n",
        "p".repeat(940)
    );
    put(meeting.into_bytes(), seen, &[]).await;
    // Flagged, two categories, two recipients.
    let flagged = list_mime(
        "ZZOwaList flagged categorised",
        "zed@zzsender.example.org",
        "Cc: cc1@zzsender.example.org\r\nImportance: high\r\n",
        "text/plain; charset=utf-8",
        "Hello,\r\n\r\nBye\r\n",
        1000,
    );
    put(flagged, seen.with(ex_store::Flags::FLAGGED), &["Red category".into(), "ZZCat".into()]).await;
    // An attachment (200 decoded bytes).
    let att = format!(
        "From: alice@example.test\r\nTo: alice@example.test\r\nSubject: ZZOwaList attachment\r\nDate: Mon, 07 Dec 2026 09:00:00 +0000\r\nMessage-ID: <a@t>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"B\"\r\nX-Pad: {}\r\n\r\n--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello,\r\n\r\nBye\r\n--B\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"report.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--B--\r\n",
        "p".repeat(900),
        "A".repeat(268)
    );
    put(att.into_bytes(), seen, &[]).await;
    for (subject, flags) in [("ZZOwaList forwarded", seen.with(ex_store::Flags::FORWARDED)), ("ZZOwaList replied", seen.with(ex_store::Flags::ANSWERED))] {
        let raw = list_mime(subject, "alice@example.test", "Sender: alice@example.test\r\n", "text/plain; charset=utf-8", "Hello,\r\n\r\nthis is the   body of the message.\r\n\r\nBye\r\n", 1000);
        put(raw, flags, &[]).await;
    }
    let html = list_mime(
        "ZZOwaList html images",
        "alice@example.test",
        "",
        "text/html; charset=utf-8",
        "<html><body><p>Hello <b>there</b>.</p><img src=\"http://images.example.org/pic.png\"><p>End</p></body></html>",
        1000,
    );
    put(html, seen, &[]).await;
    for subject in ["ZZOwaList internal sender", "ZZOwaList plain"] {
        let raw = list_mime(subject, "alice@example.test", "", "text/plain; charset=utf-8", "Hello,\r\n\r\nthis is the   body of the message.\r\n\r\nBye\r\n", 1000);
        put(raw, seen, &[]).await;
    }
    // The MIME imports: no receive headers, so the smallest messages.
    let htmlext = list_mime(
        "ZZOwaList html external",
        "zed@zzsender.example.org",
        "",
        "text/html; charset=utf-8",
        "<html><body><p>Hello <b>there</b>.</p><img src=\"http://images.example.org/pic.png\"><p>End</p></body></html>",
        200,
    );
    put(htmlext, seen.with(ex_store::Flags::DRAFT), &[]).await;
    let noname = list_mime("ZZOwaList no display name", "nameless@zzsender.example.org", "Importance: low\r\n", "text/plain; charset=utf-8", "Hello,\r\n\r\nthis is the   body of the message.\r\n\r\nBye\r\n", 200);
    put(noname, seen.with(ex_store::Flags::DRAFT), &[]).await;

    let got = mail_list_rows(&e, &cookies, &canary, "Size", "Descending").await;
    assert_eq!(
        got,
        [
            "ZZOwaList meeting request",
            "ZZOwaList flagged categorised",
            "ZZOwaList attachment",
            "ZZOwaList forwarded",
            "ZZOwaList replied",
            "ZZOwaList html images",
            "ZZOwaList internal sender",
            "ZZOwaList plain",
            "ZZOwaList html external",
            "ZZOwaList no display name",
        ]
    );
}

/// The calendar group and calendar commands keep their state as navigation nodes in Common Views (what MAPI clients read), and
/// `GetCalendarFolders` reads them back.
#[tokio::test]
async fn calendar_groups_and_calendars_are_stored_as_navigation_nodes() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let call = |a: &'static str, b: Value| {
        let (e, c, k) = (&e, cookies.clone(), canary.clone());
        async move { service(e, &c, &k, a, &b).await.json() }
    };
    let first = call("GetCalendarFolders", json!({})).await;
    let my = first["CalendarGroups"][0]["GroupId"].as_str().unwrap().to_owned();
    assert_eq!(my, "0006f0b7-0000-0000-c000-000000000046");
    // The nodes are stored: associated messages of Common Views with the WunderBar link class.
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cv = e.state.store.special_folder(alice.id, "commonviews").await.unwrap();
    let nodes = e.state.store.items_filtered(alice.id, cv.id, Some(true)).await.unwrap();
    assert!(nodes.iter().filter(|i| i.item_class == "IPM.Microsoft.WunderBar.Link").count() >= 4, "{}", nodes.len());

    // Groups.
    let r = call("CreateCalendarGroup", json!({"newGroupName": "  Team  "})).await;
    assert_eq!((r["WasSuccessful"].clone(), r["ErrorCode"].clone()), (json!(true), json!(0)), "{r}");
    let (gclass, gitem) = (r["NewGroupClassId"].as_str().unwrap().to_owned(), r["NewGroupItemId"].clone());
    assert_eq!(call("CreateCalendarGroup", json!({"newGroupName": " "})).await["ErrorCode"], 1);
    let r = call("RenameCalendarGroup", json!({"groupId": gitem, "newGroupName": "Teams"})).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let v = call("GetCalendarFolders", json!({})).await;
    let groups = v["CalendarGroups"].as_array().unwrap();
    assert_eq!(groups.len(), 3, "{v}");
    assert_eq!((groups[2]["GroupName"].clone(), groups[2]["GroupId"].clone(), groups[2]["GroupType"].clone()), (json!("Teams"), json!(gclass), json!(3)));

    // Calendars.
    let r = call("CreateCalendar", json!({"newCalendarName": "Project", "parentGroupGuid": gclass, "emailAddress": null})).await;
    assert_eq!((r["WasSuccessful"].clone(), r["ErrorCode"].clone()), (json!(true), json!(0)), "{r}");
    let (entry, folder) = (r["NewCalendarEntryId"].clone(), r["NewFolderId"].clone());
    let dup = call("CreateCalendar", json!({"newCalendarName": "Project", "parentGroupGuid": gclass})).await;
    assert_eq!(dup["ErrorCode"], 14, "{dup}");
    assert_eq!(call("CreateCalendar", json!({"newCalendarName": "X", "parentGroupGuid": "nope"})).await["ErrorCode"], 3);
    assert_eq!(call("DeleteCalendarGroup", json!({"groupId": gclass})).await["ErrorCode"], 6);
    let v = call("GetCalendarFolders", json!({})).await;
    assert_eq!(v["CalendarGroups"][2]["Calendars"][0]["CalendarName"], "Project", "{v}");
    assert_eq!(v["CalendarGroups"][2]["Calendars"][0]["CalendarFolderId"]["Id"], folder["Id"]);

    let r = call("SetCalendarColor", json!({"itemId": entry, "calendarColor": 4})).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let entry = r["NewCalendarEntryId"].clone();
    let r = call("SetCalendarHexColor", json!({"itemId": entry, "hexColor": -16711936})).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let entry = r["NewCalendarEntryId"].clone();
    let v = call("GetCalendarFolders", json!({})).await;
    let c = &v["CalendarGroups"][2]["Calendars"][0];
    assert_eq!((c["CalendarColor"].clone(), c["HexColor"].clone()), (json!(4), json!(-16711936)), "{v}");
    assert_eq!(call("SetCalendarColor", json!({"itemId": {"Id": "", "ChangeKey": ""}, "calendarColor": 1})).await["ErrorCode"], 16);

    let r = call("RenameCalendar", json!({"itemId": entry, "newCalendarName": "Projects"})).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");

    // Move it into My Calendars, first.
    let r = call("MoveCalendar", json!({"calendarToMove": r["NewFolderId"], "parentGroupId": my, "calendarBefore": null})).await;
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let v = call("GetCalendarFolders", json!({})).await;
    assert_eq!(v["CalendarGroups"][0]["Calendars"][0]["CalendarName"], "Projects", "{v}");
    assert_eq!(v["CalendarGroups"][2]["Calendars"].as_array().unwrap().len(), 0);
    let entry = v["CalendarGroups"][0]["Calendars"][0]["ItemId"].clone();

    // The default calendar stays; a created one goes to Deleted Items.
    let default_entry = v["CalendarGroups"][0]["Calendars"].as_array().unwrap().iter().find(|c| c["IsDefaultCalendar"] == true).unwrap()["ItemId"].clone();
    assert_eq!(call("DeleteCalendar", json!({"itemId": default_entry})).await["ErrorCode"], 17);
    assert_eq!(call("RenameCalendar", json!({"itemId": default_entry, "newCalendarName": "Mine"})).await["ErrorCode"], 17);
    assert_eq!(call("DeleteCalendar", json!({"itemId": entry})).await["WasSuccessful"], true);
    let v = call("GetCalendarFolders", json!({})).await;
    assert!(v["CalendarGroups"][0]["Calendars"].as_array().unwrap().iter().all(|c| c["CalendarName"] != "Projects"), "{v}");

    // The empty group can go, My Calendars cannot.
    assert_eq!(call("DeleteCalendarGroup", json!({"groupId": gclass})).await["WasSuccessful"], true);
    assert_eq!(call("DeleteCalendarGroup", json!({"groupId": my})).await["ErrorCode"], 5);
}

/// The task folder commands work on the folders `GetTaskFolders` lists.
#[tokio::test]
async fn task_folders_can_be_created_renamed_and_deleted() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let g = service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await.json();
    let group = g["TaskGroups"][0]["GroupId"].clone();
    let r = service(&e, &cookies, &canary, "CreateTaskFolder", &json!({"newTaskFolderName": "Errands", "parentGroupGuid": group})).await.json();
    assert_eq!((r["WasSuccessful"].clone(), r["ErrorCode"].clone()), (json!(true), json!(0)), "{r}");
    let dup = service(&e, &cookies, &canary, "CreateTaskFolder", &json!({"newTaskFolderName": "Errands", "parentGroupGuid": group})).await.json();
    assert_eq!(dup["ErrorCode"], 7);
    let listed = service(&e, &cookies, &canary, "GetTaskFolders", &json!({})).await.json();
    assert!(listed["TaskGroups"][0]["TaskFolders"].as_array().unwrap().iter().any(|f| f["FolderName"] == "Errands"));
    let entry = r["NewTaskFolderEntryId"].clone();
    let r = service(&e, &cookies, &canary, "RenameTaskFolder", &json!({"itemId": entry, "newTaskFolderName": "Chores"})).await.json();
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let tasks = listed["TaskGroups"][0]["TaskFolders"].as_array().unwrap().iter().find(|f| f["FolderName"] == "Tasks").unwrap()["ItemId"].clone();
    assert_eq!(service(&e, &cookies, &canary, "DeleteTaskFolder", &json!({"itemId": tasks})).await.json()["ErrorCode"], 10);
    let r = service(&e, &cookies, &canary, "DeleteTaskFolder", &json!({"itemId": r["NewTaskFolderEntryId"]})).await.json();
    assert_eq!(r["WasSuccessful"], true, "{r}");
}

/// The master category list is the `IPM.Configuration.CategoryList` message of the Calendar folder: seeded with the six defaults,
/// changed by `UpdateMasterCategoryList` and read back by the boot configuration.
#[tokio::test]
async fn master_category_list_is_stored_as_the_category_list_configuration() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let names = |v: &Value| v.as_array().unwrap().iter().map(|c| c["Name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let mcl = service(&e, &cookies, &canary, "GetMasterCategoryList", &json!({"request": {}})).await.json();
    assert_eq!(names(&mcl["MasterList"]).len(), 6);
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = e.state.store.folder_by_role(alice.id, ex_store::FolderRole::Calendar).await.unwrap();
    let count = || async { e.state.store.items_filtered(alice.id, cal.id, Some(true)).await.unwrap().into_iter().filter(|i| i.item_class == "IPM.Configuration.CategoryList").count() };
    assert_eq!(count().await, 1);
    let r = service(&e, &cookies, &canary, "UpdateMasterCategoryList", &json!({"request": json!({"AddCategoryList": [{"Name": "Project", "Color": 12}, {"Name": "red CATEGORY", "Color": 2}],
        "RemoveCategoryList": ["Purple category"], "ChangeCategoryColorList": [{"Name": "Red category", "Color": 5}]})})).await.json();
    assert_eq!(r["WasSuccessful"], true, "{r}");
    let list = names(&r["MasterList"]);
    assert_eq!(list, ["Red category", "Orange category", "Yellow category", "Green category", "Blue category", "Project"]);
    assert_eq!(r["MasterList"][0]["Color"], 5);
    assert_eq!(count().await, 1);
    let boot = service(&e, &cookies, &canary, "GetOwaUserConfiguration", &json!({})).await.json();
    assert_eq!(names(&boot["MasterCategoryList"]["MasterList"]), list);
    assert_eq!(service(&e, &cookies, &canary, "UpdateMasterCategoryList", &json!({"request": {"AddCategoryList": [{"Name": "a,b", "Color": 1}]}})).await.status, StatusCode::INTERNAL_SERVER_ERROR);
}
mod small_actions_tests;
mod options_mailbox_tests;
mod misc_actions_tests;

#[tokio::test]
async fn complete_flag_is_set_and_shown_through_the_json_service() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(acct.id, ex_store::FolderRole::Inbox).await.unwrap();
    let raw = b"From: Bob <bob@example.test>\r\nTo: alice@example.test\r\nSubject: ZZFlag\r\nMessage-ID: <zzf@example.test>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nx\r\n";
    let m = e.state.store.append_message(acct.id, inbox.id, raw, ex_store::Flags::default(), &[], None).await.unwrap();
    let id = {
        let r = service(&e, &cookies, &canary, "FindItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
            "ItemShape": {"BaseShape": "IdOnly"}, "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}],
            "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10}}})).await;
        r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0]["ItemId"].clone()
    };
    let flag = json!({"__type": "FlagType:#Exchange", "FlagStatus": "Complete", "CompleteDate": "2026-12-10T15:30:00Z"});
    let r = service(&e, &cookies, &canary, "UpdateItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ConflictResolution": "AlwaysOverwrite", "MessageDisposition": "SaveOnly",
        "ItemChanges": [{"__type": "ItemChange:#Exchange", "ItemId": {"__type": "ItemId:#Exchange", "Id": id["Id"]},
            "Updates": [{"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "Flag"},
                "Item": {"__type": "Message:#Exchange", "Flag": flag}}]}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let it = e.state.store.item(acct.id, m.id).await.unwrap();
    assert_eq!(it.flags.follow_up_status(), ex_store::followup::COMPLETE);
    let shape = json!({"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Flag"}]});
    let r = service(&e, &cookies, &canary, "GetItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": shape, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id["Id"]}]}})).await;
    let f = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["Flag"].clone();
    assert_eq!(f["FlagStatus"], "Complete", "{}", r.body);
    assert!(f["CompleteDate"].as_str().is_some_and(|d| d.starts_with("2026-12-10")), "{f}");
}

/// OWA's Approve and Reject buttons of a moderation approval request: `CreateItem` with an `ApproveRequestItem` /
/// `RejectRequestItem` response object. The vote reaches the arbitration mailbox with
/// `PidLidVerbResponse` and `PidTagReportTag`, and the moderated message is released or rejected.
#[tokio::test]
async fn the_approve_and_reject_buttons_decide_a_moderated_message() {
    let e = env().await;
    // bob is moderated by alice; carol writes.
    let shell = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = ["Set-Mailbox", "bob", "-ModerationEnabled", "$true", "-ModeratedBy", "alice@example.test"].iter().map(|s| s.to_string()).collect();
    ex_directory::shell::run(&e.state.store, &shell, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    let carol = e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap();
    for subject in ["Approve me", "Reject me"] {
        let raw = format!("From: carol@example.test\r\nTo: bob@example.test\r\nSubject: {subject}\r\nMessage-ID: <{}@c.test>\r\n\r\nbody\r\n", subject.replace(' ', ""));
        ex_smtp::submit(&e.state, &carol, raw.as_bytes(), &[]).await.unwrap();
    }
    let bob_inbox = |e: &Env| {
        let st = e.state.store.clone();
        async move {
            let b = st.account_by_address("bob@example.test").await.unwrap().unwrap();
            let f = st.folder_by_role(b.id, ex_store::FolderRole::Inbox).await.unwrap();
            st.items(b.id, f.id).await.unwrap().into_iter().map(|i| i.subject).collect::<Vec<_>>()
        }
    };
    assert!(bob_inbox(&e).await.is_empty(), "held for the moderator");

    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let r = service(&e, &cookies, &canary, "FindItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Subject"}, {"__type": "PropertyUri:#Exchange", "FieldURI": "ItemClass"}]},
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}],
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10}}})).await;
    let rows = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"].clone();
    let rows = rows.as_array().unwrap_or_else(|| panic!("{}", r.body));
    let request_of = |s: &str| rows.iter().find(|i| i["Subject"].as_str().is_some_and(|x| x.contains(s))).unwrap_or_else(|| panic!("no request for {s}: {rows:?}"))["ItemId"].clone();

    // The reading pane asks for the request's data: the buttons show while it is undecided.
    let (approve, reject) = (request_of("Approve me"), request_of("Reject me"));
    let r = service(&e, &cookies, &canary, "GetItem", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "ApprovalRequestData"}]},
        "ItemIds": [{"__type": "ItemId:#Exchange", "Id": approve["Id"]}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ApprovalRequestData"]["IsUndecidedApprovalRequest"], true, "{}", r.body);

    let vote = |kind: &'static str, id: Value, body: Option<&str>| {
        let mut item = json!({"__type": format!("{kind}:#Exchange"), "ReferenceItemId": {"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]}});
        if let Some(b) = body {
            item["Body"] = json!({"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": b});
        }
        json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {"MessageDisposition": "SendAndSaveCopy",
            "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "sentitems"}},
            "Items": [item]}})
    };
    let r = service(&e, &cookies, &canary, "CreateItem", &vote("ApproveRequestItem", approve.clone(), None)).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"], json!([null]), "lab: a sent vote answers Items [null]");
    assert_eq!(bob_inbox(&e).await, ["Approve me"], "approved: delivered");
    let r = service(&e, &cookies, &canary, "CreateItem", &vote("RejectRequestItem", reject.clone(), Some("not now"))).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    assert_eq!(bob_inbox(&e).await, ["Approve me"], "rejected: not delivered");
    let c = e.state.store.folder_by_role(carol.id, ex_store::FolderRole::Inbox).await.unwrap();
    let notices: Vec<String> = e.state.store.items(carol.id, c.id).await.unwrap().into_iter().filter(|i| i.item_class == "IPM.Note.Microsoft.Approval.Reply.Reject").map(|i| i.subject).collect();
    assert_eq!(notices.len(), 1, "the sender is told");
    // A second decision on a decided request: the recall moved the request, the id is gone.
    let r = service(&e, &cookies, &canary, "CreateItem", &vote("RejectRequestItem", approve, None)).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!((m["ResponseCode"].clone(), m["ResponseClass"].clone()), (json!("ErrorItemNotFound"), json!("Error")), "{}", r.body);
}

/// The page of a pop-out window is the client directory's projection.aspx, filled by the class of the start page
/// (`Owa2.Server.Web.Default`); parameters the server does not keep go to the fragment.
#[tokio::test]
async fn pop_out_window_page_is_the_template_of_the_client_directory() {
    let client = tempfile::tempdir().unwrap();
    let prem = client.path().join("prem/15.2.1.2");
    for d in ["manifests", "resources/styles/0", "scripts"] {
        std::fs::create_dir_all(prem.join(d)).unwrap();
    }
    std::fs::write(
        prem.join("manifests/slabmanifest.standard.mouse.xml"),
        r#"<slabManifest><slab name="boot"><bindings><binding><scope>OWAFrame</scope></binding></bindings></slab></slabManifest>"#,
    )
    .unwrap();
    for (f, t) in [("controlstyles.css", ".a{}"), ("0/controlstyles.owa.mouse.css", ".b{}"), ("fabric.font.0.css", ".c{}"), ("fabric.color.theme.base.css", ".d{}")] {
        std::fs::write(prem.join("resources/styles").join(f), t).unwrap();
    }
    std::fs::write(
        client.path().join("projection.aspx"),
        "<%@ Page Language=\"c#\" %>\r\n<html dir=\"<%=IsRtl ? \"rtl\" : \"ltr\"%>\">\r\n<%=InlineStyles(\"controlstyles.css\") %><%=InlineStyles(\"controlstyles.owa.css\", true, true) %>\
         <%=InlineFontCss() %><%=InlineFabricCss() %><%=InlineStyles(\"missing.css\") %>\r\n</html>",
    )
    .unwrap();
    let e = env_with(&format!("[owa]\nclient_dir = {:?}\n", client.path())).await;
    let r = send(&e, "GET", "/owa/projection.aspx", &[("user-agent", CHROME)], "").await;
    assert_eq!(r.status, StatusCode::FOUND, "without a session the logon form");
    assert!(r.header("location").starts_with("https://mail.example.test/owa/auth/logon.aspx?url="));
    let cookies = logon(&e, "alice@example.test", "secret", "0").await;
    let auth: &[(&str, &str)] = &[("cookie", &cookies), ("user-agent", CHROME)];
    let r = send(&e, "GET", "/owa/Projection.aspx", auth, "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.header("content-type"), "text/html; charset=utf-8");
    assert_eq!((r.header("cache-control"), r.header("pragma"), r.header("expires"), r.header("x-frame-options")), ("no-cache", "no-cache", "-1", "SAMEORIGIN"));
    assert!(r.body.contains("<html dir=\"ltr\">"), "{}", r.body);
    assert!(r.body.contains("<style>.a{}</style><style>.b{}</style><style>.c{}</style><style>.d{}</style>"), "{}", r.body);
    let r = send(&e, "GET", "/owa/projection.aspx?abc=a+b%2F&bFS=1", auth, "").await;
    assert_eq!((r.status, r.header("location")), (StatusCode::FOUND, "https://mail.example.test/owa/projection.aspx?bFS=1#abc=a+b%2f"));
    // deeplink.aspx: the same class, with the boot type of a deep link in the session settings.
    std::fs::write(client.path().join("deeplink.aspx"), "<script>var s = {<%=ServerSettings%>};</script>").unwrap();
    let r = send(&e, "GET", "/owa/deeplink.aspx", auth, "").await;
    assert_eq!((r.status, r.header("cache-control")), (StatusCode::OK, "no-cache"));
    assert!(r.body.contains(",'bootType': 'StandardDeepLinkCompose',};"), "{}", r.body);
}

/// The S/MIME extension's update manifest and the control's installers are served without a session, from the client
/// directory (`SmimeCrxUpdate.ashx`, web.config `<location path="smime">`).
#[tokio::test]
async fn smime_control_downloads_need_no_session() {
    let client = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(client.path().join("smime")).unwrap();
    std::fs::write(client.path().join("smime/owasmime.msi"), "msi").unwrap();
    std::fs::write(client.path().join("smime/Microsoft.Outlook.Smime.crx"), "crx").unwrap();
    std::fs::write(client.path().join("web.msi"), "no").unwrap();
    std::fs::write(
        client.path().join("SmimeCrxUpdate.ashx"),
        "private const string smimeExtensionVersion = \"1.2.3\";\r\nprivate const string smimeExtensionId = \"abcdef\";\r\n",
    )
    .unwrap();
    let e = env_with(&format!("[owa]\nclient_dir = {:?}\n", client.path())).await;
    let r = send(&e, "GET", "/owa/smime/owasmime.msi", &[], "").await;
    assert_eq!((r.status, r.header("content-type"), r.header("cache-control")), (StatusCode::OK, "application/octet-stream", "public, max-age=2592000"));
    let r = send(&e, "GET", "/owa/smime/Microsoft.Outlook.Smime.crx", &[], "").await;
    assert_eq!((r.status, r.header("content-type")), (StatusCode::OK, "application/x-chrome-extension"));
    assert_eq!(send(&e, "GET", "/owa/smime/../web.msi", &[], "").await.status, StatusCode::NOT_FOUND);
    let r = send(&e, "GET", "/owa/SmimeCrxUpdate.ashx?os=win", &[], "").await;
    assert_eq!((r.status, r.header("content-type"), r.header("cache-control")), (StatusCode::OK, "application/xml; charset=utf-8", "no-cache"));
    assert!(r.body.contains("<app appid=\"abcdef\">"), "{}", r.body);
    assert!(r.body.contains("version=\"1.2.3\" codebase=\"https://mail.example.test/owa/smime/Microsoft.Outlook.Smime.crx\""), "{}", r.body);
    let r = send(&e, "GET", "/owa/SmimeCrxUpdate.ashx?os=mac", &[], "").await;
    assert!(r.body.contains("<app appid=\"abcdef\" />"), "{}", r.body);
}

/// The view options are the mailbox's `OWA.ViewStateConfiguration`: loading the boot data creates it, so that the client's
/// `UpdateUserConfiguration` finds it, and what was saved is in `ViewStateConfiguration` at the next load.
#[tokio::test]
async fn view_state_is_created_on_load_and_read_back() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let boot = || async { service(&e, &cookies, &canary, "GetOwaUserConfiguration", &Value::Null).await.json()["ViewStateConfiguration"].clone() };
    let v = boot().await;
    assert_eq!((v["GlobalFolderViewState"].clone(), v["CalendarViewTypeDesktop"].clone()), (Value::Null, json!(4)));
    let entry = |k: &str, ty: &str, val: &str| {
        json!({"__type": "UserConfigurationDictionaryEntry:#Exchange", "DictionaryKey": {"Type": "String", "Value": [k]}, "DictionaryValue": {"Type": ty, "Value": [val]}})
    };
    let state = r#"{"Width":375,"IsConversationView":false}"#;
    let r = service(&e, &cookies, &canary, "UpdateUserConfiguration", &json!({"__type": "UpdateUserConfigurationJsonRequest:#Exchange", "Body": {
        "__type": "UpdateUserConfigurationOwaRequest:#Exchange", "UserConfiguration": {
            "UserConfigurationName": {"__type": "UserConfigurationNameType:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "root"}, "Name": "OWA.ViewStateConfiguration"},
            "Dictionary": [entry("GlobalFolderViewState", "String", state), entry("CalendarViewTypeDesktop", "Integer32", "2"), entry("CalendarSidePanelIsExpanded", "Boolean", "false"),
                entry("SelectedCalendarsDesktop", "StringArray", "abc"), entry("SearchBitFlags", "String", "no number")]}}}))
    .await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let v = boot().await;
    assert_eq!(v["GlobalFolderViewState"], json!(state));
    assert_eq!((v["CalendarViewTypeDesktop"].clone(), v["CalendarSidePanelIsExpanded"].clone()), (json!(2), json!(false)));
    assert_eq!((v["SelectedCalendarsDesktop"].clone(), v["SearchBitFlags"].clone()), (json!(["abc"]), json!(0)));
}

/// `UserOptions`, `SafetyUserOptions`, the Archive folder and the send limit are the mailbox's, not the template's.
#[tokio::test]
async fn user_configuration_values_come_from_the_mailbox() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let boot = || async { service(&e, &cookies, &canary, "GetOwaUserConfiguration", &Value::Null).await.json() };
    let v = boot().await;
    assert_eq!(v["SessionSettings"]["MaxMessageSizeInKb"], json!(10240));
    assert_eq!(v["UserOptions"]["ArchiveFolderId"], Value::Null);
    assert_eq!((v["SafetyUserOptions"]["BlockContentFromUnknownSenders"].clone(), v["SafetyUserOptions"]["ReportToExternalSender"].clone()), (json!(false), json!(true)));

    let shell = ex_directory::shell::Env {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let line: Vec<String> = ["Set-Mailbox", "alice", "-MaxSendSize", "20MB"].iter().map(|s| (*s).to_owned()).collect();
    ex_directory::shell::run(&e.state.store, &shell, &line, &mut Vec::new(), &mut Vec::new()).await.unwrap_or_else(|x| panic!("{}", x.0));
    let call = async |action: &str, body: Value| {
        let body = json!({"__type": format!("{action}JsonRequest:#Exchange"), "Header": {"RequestServerVersion": "Exchange2013"}, "Body": body});
        service(&e, &cookies, &canary, action, &body).await.json()["Body"]["ResponseMessages"]["Items"][0].clone()
    };
    let save = async |name: &str, key: &str, value: &str| {
        let r = call("UpdateUserConfiguration", json!({"__type": "UpdateUserConfigurationOwaRequest:#Exchange", "UserConfiguration": {
            "UserConfigurationName": {"__type": "UserConfigurationNameType:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "root"}, "Name": name},
            "Dictionary": [{"__type": "UserConfigurationDictionaryEntry:#Exchange", "DictionaryKey": {"Type": "String", "Value": [key]}, "DictionaryValue": {"Type": "Boolean", "Value": [value]}}]}})).await;
        assert_eq!(r["ResponseCode"], "NoError", "{r}");
    };
    save("Safety.UserOptions", "ReportToExternalSender", "false").await;
    save("OWA.UserOptions", "CheckForReportJunkDialog", "false").await;
    let r = call("CreateFolder", json!({"__type": "CreateFolderRequest:#Exchange", "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}},
        "Folders": [{"__type": "Folder:#Exchange", "DisplayName": "Archive"}]})).await;
    assert_eq!(r["ResponseCode"], "NoError", "{r}");

    let v = boot().await;
    assert_eq!(v["SessionSettings"]["MaxMessageSizeInKb"], json!(20480));
    assert_eq!(v["UserOptions"]["ArchiveFolderId"], r["Folders"][0]["FolderId"]["Id"]);
    assert_eq!(v["SafetyUserOptions"]["ReportToExternalSender"], json!(false));
    assert_eq!(v["UserOptions"]["CheckForReportJunkDialog"], json!(false));
}

/// `/owa/<domain>` is the start page of that realm (`UrlUtilities.ValidateFederatedDomainInURL`), which is what a request
/// for `manifest.json` is too; the other files of the vdir are cached for 30 days (applicationHost.config).
#[tokio::test]
async fn a_domain_in_the_path_is_the_realm_of_the_start_page() {
    let client = tempfile::tempdir().unwrap();
    std::fs::write(client.path().join("prefetch.js"), "x").unwrap();
    let e = env_with(&format!("[owa]\nclient_dir = {:?}\n", client.path())).await;
    let r = send(&e, "GET", "/owa/contoso.com", &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND, "without a session the logon form");
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let auth: &[(&str, &str)] = &[("cookie", &cookies)];
    let r = send(&e, "GET", "/owa/Manifest.json", auth, "").await;
    assert_eq!((r.status, r.header("content-type"), r.header("cache-control")), (StatusCode::OK, "text/html; charset=utf-8", "no-cache"));
    assert!(r.body.contains(r#"window.location.replace("\x2fowa\x2f\x3frealm\x3dmanifest.json" + window.location.hash);"#), "{}", r.body);
    let r = send(&e, "GET", "/owa/a.b?x=1", auth, "").await;
    assert!(r.body.contains(r#"("\x2fowa\x2f\x3fx\x3d1\x26realm\x3da.b" + "#), "{}", r.body);
    let r = send(&e, "GET", "/owa/prefetch.js", auth, "").await;
    assert_eq!((r.status, r.header("cache-control")), (StatusCode::OK, "public, max-age=2592000"));
    assert_eq!(crate::boot::realm_in_path("/owa/15.2.2562.57"), None);
    assert_eq!(crate::boot::realm_in_path("/owa/bob@contoso.com"), None);
    assert_eq!(crate::boot::realm_in_path("/owa/default.aspx"), None);
    assert_eq!(crate::boot::realm_in_path("/owa/a..b"), None);
}

#[path = "tests_disconnected.rs"]
mod disconnected;
