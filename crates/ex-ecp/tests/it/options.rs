//! The user options pages and their services through the real `/ecp` handler with a temp-dir store: an ordinary mailbox user
//! reaches only her own mailbox (`MyBaseOptions` role, scope `Self`). Expected shapes come from the lab captures of a ZZ test
//! mailbox (`tests/data/opt-*.json`); see `analysis/112-ecp-options-trace.md`.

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
const JUNK: &str = "/ecp/Security/JunkEmailConfiguration.svc";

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
    dir: tempfile::TempDir,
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
    Site { state: AppState { config: Arc::new(config), store, tls: None }, dir }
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

async fn get(s: &Site, u: &User, path: &str) -> Resp {
    run(ex_ecp::handle(s.state.clone(), request("GET", path, &[("cookie", &u.cookies)], Vec::new()))).await
}

async fn svc(s: &Site, u: &User, path: &str, method: &str, body: &str) -> Resp {
    let h = [("cookie", u.cookies.as_str()), ("content-type", JSON), ("msExchEcpCanary", u.canary.as_str())];
    run(ex_ecp::handle(s.state.clone(), request("POST", &format!("{path}/{method}"), &h, body.as_bytes().to_vec()))).await
}

/// The configuration of a mailbox as the shell (the operator) reads it.
async fn junk_of(s: &Site, who: &str) -> (Vec<String>, bool) {
    let env = ex_directory::shell::Env {
        hostname: "dc1.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: s.dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let r = ex_directory::shell::invoke::invoke(&s.state.store, &env, "Get-MailboxJunkEmailConfiguration", &[("Identity", ex_directory::shell::Value::Str(format!("{who}@example.test")))]).await.unwrap();
    let o = &r.objects[0];
    let list = match o.get("TrustedSendersAndDomains") {
        Some(ex_directory::shell::invoke::Typed::List(l)) => l.clone(),
        _ => Vec::new(),
    };
    (list, matches!(o.get("ContactsTrusted"), Some(ex_directory::shell::invoke::Typed::Bool(true))))
}

// ----- the junk e-mail service (Block or allow)

/// The lab's answers of a ZZ mailbox (`tests/data/opt-junk-*.json`), byte for byte apart from the user's own
/// object GUID (`Identity.RawIdentity`).
#[tokio::test]
async fn junk_service_answers_match_the_lab_bodies() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let lab = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap_or_else(|e| panic!("{n}: {e}"));
    let norm = |b: &str| {
        // "RawIdentity":"<guid>"
        let i = b.find("\"RawIdentity\":\"").map(|i| i + 15).unwrap();
        format!("{}<guid>{}", &b[..i], &b[i + 36..])
    };
    let s = site(None).await;
    s.state.store.create_account("zzecp12a@example.test", "ZZecp12a", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let a = login(&s, "zzecp12a").await;
    let got = svc(&s, &a, JUNK, "GetObject", "{\"identity\":null}").await.body();
    // the lab's mailbox had nothing configured and the same defaults
    assert_eq!(norm(&got), norm(&lab("opt-junk-get.json")));
    let set = "{\"identity\":null,\"properties\":{\"__type\":\"SetJunkEmailConfiguration:ECP\",\"TrustedSendersAndDomains\":[\"zz1@example.com\",\"example.org\"],\"BlockedSendersAndDomains\":[\"bad@example.net\"],\"ContactsTrusted\":true,\"TrustedListsOnly\":false,\"Enabled\":\"true\"}}";
    let got = svc(&s, &a, JUNK, "SetObject", set).await.body();
    assert_eq!(norm(&got), norm(&lab("opt-junk-set.json")));
}

#[tokio::test]
async fn junk_service_reads_and_writes_the_callers_own_configuration() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let r = svc(&s, &a, JUNK, "GetObject", "{\"identity\":null}").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    let d = r.json()["d"].clone();
    // the lab's shape (opt-junk-get.json)
    assert_eq!(d["__type"], "JunkEmailConfigurationResults:ECP");
    assert_eq!(d["Cmdlets"], serde_json::json!(["Get-MailboxJunkEmailConfiguration"]));
    assert_eq!(d["IsDDIEnabled"], false);
    let o = &d["Output"][0];
    assert_eq!(o["__type"], "JunkEmailConfiguration:ECP");
    assert_eq!(o["Identity"]["__type"], "Identity:ECP");
    assert_eq!(o["Identity"]["DisplayName"], "Alice");
    assert_eq!((o["Enabled"].clone(), o["ContactsTrusted"].clone(), o["TrustedListsOnly"].clone()), ("true".into(), false.into(), false.into()));
    assert_eq!(o["TrustedSendersAndDomains"], serde_json::json!([]));
    // members come in the order of the lab's answer: Identity first, the rest alphabetical
    let body = r.body();
    let pos: Vec<usize> = ["\"Identity\"", "\"BlockedSendersAndDomains\"", "\"ContactsTrusted\"", "\"Enabled\"", "\"TrustedListsOnly\"", "\"TrustedSendersAndDomains\""].iter().map(|k| body.find(k).unwrap()).collect();
    assert!(pos.windows(2).all(|w| w[0] < w[1]), "{body}");

    // SetObject runs the Set cmdlet, then the Get cmdlet
    let set = "{\"identity\":null,\"properties\":{\"__type\":\"SetJunkEmailConfiguration:ECP\",\"TrustedSendersAndDomains\":[\"friend@example.com\",\"example.org\"],\"BlockedSendersAndDomains\":[\"spam@example.net\"],\"ContactsTrusted\":true,\"Enabled\":\"true\"}}";
    let d = svc(&s, &a, JUNK, "SetObject", set).await.json()["d"].clone();
    assert_eq!(d["Cmdlets"], serde_json::json!(["Set-MailboxJunkEmailConfiguration", "Get-MailboxJunkEmailConfiguration"]), "{d}");
    assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{d}");
    assert_eq!(d["Output"][0]["TrustedSendersAndDomains"], serde_json::json!(["friend@example.com", "example.org"]));
    assert_eq!(d["Output"][0]["BlockedSendersAndDomains"], serde_json::json!(["spam@example.net"]));
    assert_eq!(junk_of(&s, "alice").await, (vec!["friend@example.com".to_owned(), "example.org".to_owned()], true), "OWA's and the shell's store is the one the page writes");

    // nothing sent: no Set cmdlet (lab: opt-junk-set-empty)
    let d = svc(&s, &a, JUNK, "SetObject", "{\"identity\":null,\"properties\":{}}").await.json()["d"].clone();
    assert_eq!(d["Cmdlets"], serde_json::json!(["Get-MailboxJunkEmailConfiguration"]));
    // a bad entry is an error record of the Set cmdlet and no output (lab: opt-junk-set-bad)
    let d = svc(&s, &a, JUNK, "SetObject", "{\"identity\":null,\"properties\":{\"TrustedSendersAndDomains\":[\"not valid\"]}}").await.json()["d"].clone();
    assert_eq!(d["Cmdlets"], serde_json::json!(["Set-MailboxJunkEmailConfiguration"]));
    assert_eq!(d["Output"], serde_json::json!([]));
    assert!(d["ErrorRecords"][0]["Message"].as_str().unwrap().contains("not valid"), "{d}");
    // properties null: FaultException (lab: opt-junk-set-noprops)
    let r = svc(&s, &a, JUNK, "SetObject", "{\"identity\":null}").await;
    assert_eq!(r.status.as_u16(), 500);
    assert!(r.json()["Message"].as_str().unwrap().contains("Parameter name: properties"));
}

#[tokio::test]
async fn a_user_cannot_read_or_change_another_users_junk_configuration() {
    let s = site(None).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    // bob configures his own
    let set = "{\"identity\":null,\"properties\":{\"TrustedSendersAndDomains\":[\"bobs-friend@example.com\"],\"ContactsTrusted\":true}}";
    assert_eq!(svc(&s, &b, JUNK, "SetObject", set).await.status, StatusCode::OK);
    let bobs = junk_of(&s, "bob").await;
    assert_eq!(bobs, (vec!["bobs-friend@example.com".to_owned()], true));
    // alice names bob by address, display name, guid-like text: every request is answered for alice herself
    for ident in ["bob@example.test", "Bob", "00000000-0000-0000-0000-000000000001", ""] {
        let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"Bob\",\"RawIdentity\":\"{ident}\"}}");
        let d = svc(&s, &a, JUNK, "GetObject", &format!("{{\"identity\":{id}}}")).await.json()["d"].clone();
        assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{ident}");
        assert!(!d["Output"][0].to_string().contains("bobs-friend"), "{ident}: bob's list leaked: {d}");
        let evil = format!("{{\"identity\":{id},\"properties\":{{\"TrustedSendersAndDomains\":[\"attacker@example.com\"],\"ContactsTrusted\":false,\"BlockedSendersAndDomains\":[\"other@example.org\"]}}}}");
        let d = svc(&s, &a, JUNK, "SetObject", &evil).await.json()["d"].clone();
        assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{ident}");
        assert_eq!(junk_of(&s, "bob").await, bobs, "{ident}: alice changed bob's configuration");
    }
    assert_eq!(junk_of(&s, "alice").await.0, vec!["attacker@example.com".to_owned()], "her own was written");
}

#[tokio::test]
async fn typed_services_need_the_canary_and_json() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let no_canary = run(ex_ecp::handle(s.state.clone(), request("POST", &format!("{JUNK}/GetObject"), &[("cookie", &a.cookies), ("content-type", JSON)], b"{}".to_vec()))).await;
    assert_eq!(no_canary.status.as_u16(), 500);
    assert!(no_canary.body().contains("JsonFaultDetail:ECP"));
    let raw = run(ex_ecp::handle(s.state.clone(), request("POST", &format!("{JUNK}/GetObject?msExchEcpCanary={}", a.canary), &[("cookie", &a.cookies), ("content-type", "text/plain")], b"{}".to_vec()))).await;
    assert!(raw.body().contains("unexpected message format 'Raw'"), "{}", raw.body());
    // an unknown method of the service
    assert_eq!(svc(&s, &a, JUNK, "Nope", "{}").await.status.as_u16(), 404);
    // not logged on: the logon redirect, never the service
    let r = run(ex_ecp::handle(s.state.clone(), request("POST", &format!("{JUNK}/GetObject"), &[("content-type", JSON)], b"{}".to_vec()))).await;
    assert_ne!(r.status, StatusCode::OK);
}

// ----- the start page

#[tokio::test]
async fn an_ordinary_user_gets_the_options_start_page_and_never_the_admin_one() {
    let Some(dir) = operator_dir() else {
        eprintln!("skipped: no operator files");
        return;
    };
    let s = site(Some(dir)).await;
    let a = login(&s, "alice").await;
    for path in ["/ecp/?rfr=owa", "/ecp/default.aspx?rfr=owa", "/ecp/"] {
        let r = get(&s, &a, path).await;
        assert_eq!(r.status.as_u16(), 200, "{path}: {}", r.body().chars().take(300).collect::<String>());
        let b = r.body();
        assert!(b.contains("/themes/options/main_default.css") && b.contains("\"ID\":\"MyGroups\"") && b.contains("My mail"), "{path}");
        assert!(!b.contains("\"ID\":\"myorg\"") && !b.contains("id='enterprise'"), "{path}: no administrator navigation for a mailbox user");
    }
    // the administrator start page is refused (no accessible page), also when asked for
    for path in ["/ecp/?rfr=admin", "/ecp/?p=UsersGroups/Mailboxes.slab"] {
        let r = get(&s, &a, path).await;
        assert_eq!(r.status.as_u16(), 403, "{path}");
    }
}

// ----- automatic replies (Organize)

const OOF: &str = "/ecp/Organize/AutomaticReplies.svc";

/// The lab's answers (`opt-oof-*.json`; the ZZ mailbox's time zone was Pacific): byte equal but the user's GUID and the default
/// window (now, rounded to the hour, and a day) of a mailbox whose replies are not scheduled.
#[tokio::test]
async fn automatic_replies_service_answers_match_the_lab_bodies() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    // The recorded window (December 2026) is moved to 2099: an end time in the past is refused.
    let lab = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap_or_else(|e| panic!("{n}: {e}")).replace("2026\\/12\\/2", "2099\\/12\\/2");
    let norm = |b: &str, window: bool| {
        let Some(i) = b.find("\"RawIdentity\":\"").map(|i| i + 15) else { return b.to_owned() };
        let mut s = format!("{}<guid>{}", &b[..i], &b[i + 36..]);
        if window {
            for k in ["\"EndTime\":\"", "\"StartTime\":\""] {
                let j = s.find(k).unwrap() + k.len();
                s = format!("{}<time>{}", &s[..j], &s[j + 19..]);
            }
        }
        s
    };
    let s = site(None).await;
    s.state.store.create_account("zzecp12a@example.test", "ZZecp12a", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let acct = s.state.store.account_by_address("zzecp12a@example.test").await.unwrap().unwrap();
    ex_owa::shared_options::save_regional(&s.state, &acct, "en-US", "Pacific Standard Time", false).await.unwrap();
    let a = login(&s, "zzecp12a").await;
    let ask = |m: &'static str, body: &'static str| {
        let (s, a) = (&s, &a);
        async move { svc(s, a, OOF, m, body).await.body() }
    };
    assert_eq!(norm(&ask("GetObject", "{\"identity\":null}").await, true), norm(&lab("opt-oof-get1.json"), true));
    let set1 = "{\"identity\":null,\"properties\":{\"__type\":\"SetAutoReplyConfiguration:ECP\",\"AutoReplyStateDisabled\":\"false\",\"AutoReplyStateScheduled\":false,\"InternalMessage\":\"<p>I am away</p>\",\"ExternalAudience\":true,\"ExternalAudienceKnownOnly\":\"false\",\"ExternalMessage\":\"<b>external</b> text\"}}";
    assert_eq!(norm(&ask("SetObject", set1).await, true), norm(&lab("opt-oof-set1.json"), true));
    let set2 = "{\"identity\":null,\"properties\":{\"AutoReplyStateDisabled\":\"false\",\"AutoReplyStateScheduled\":true,\"StartTime\":\"2099/12/24 08:00:00\",\"EndTime\":\"2099/12/26 17:00:00\"}}";
    assert_eq!(norm(&ask("SetObject", set2).await, false), norm(&lab("opt-oof-set2.json"), false));
    assert_eq!(norm(&ask("SetObject", "{\"identity\":null,\"properties\":{\"AutoReplyStateDisabled\":\"true\"}}").await, true), norm(&lab("opt-oof-set3.json"), true));
    let bad = "{\"identity\":null,\"properties\":{\"AutoReplyStateDisabled\":\"false\",\"AutoReplyStateScheduled\":true,\"StartTime\":\"2099/12/26 08:00:00\",\"EndTime\":\"2099/12/24 17:00:00\"}}";
    let got = ask("SetObject", bad).await;
    let want = lab("opt-oof-set-bad.json");
    // the lab's error record also carries the help link of the exception (`e=ms.exch.err.ExAF7A27`)
    let strip = |b: &str| b.split("\"HelpUrl\":\"").map(|p| p.split_once("\",").map_or(p.to_owned(), |x| x.1.to_owned())).collect::<Vec<_>>().join("");
    assert_eq!(strip(&norm(&got, false)), strip(&norm(&want, false)), "{got}");
}

#[tokio::test]
async fn a_user_cannot_read_or_change_another_users_automatic_replies() {
    let s = site(None).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let set = "{\"identity\":null,\"properties\":{\"AutoReplyStateDisabled\":\"false\",\"AutoReplyStateScheduled\":false,\"InternalMessage\":\"bob is on holiday\"}}";
    assert_eq!(svc(&s, &b, OOF, "SetObject", set).await.status, StatusCode::OK);
    for ident in ["bob@example.test", "Bob", "00000000-0000-0000-0000-000000000001"] {
        let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"Bob\",\"RawIdentity\":\"{ident}\"}}");
        let d = svc(&s, &a, OOF, "GetObject", &format!("{{\"identity\":{id}}}")).await.json()["d"].clone();
        assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{ident}");
        assert!(!d.to_string().contains("on holiday") && d["Output"][0]["AutoReplyStateDisabled"] == "true", "{ident}: bob's replies leaked: {d}");
        let evil = format!("{{\"identity\":{id},\"properties\":{{\"AutoReplyStateDisabled\":\"true\",\"InternalMessage\":\"owned\"}}}}");
        assert_eq!(svc(&s, &a, OOF, "SetObject", &evil).await.status, StatusCode::OK);
        let bobs = svc(&s, &b, OOF, "GetObject", "{\"identity\":null}").await.json()["d"].clone();
        assert!(bobs["Output"][0]["InternalMessage"].as_str().unwrap().contains("on holiday") && bobs["Output"][0]["AutoReplyStateDisabled"] == "false", "{ident}: {bobs}");
    }
}

// ----- groups: MemberOfGroups.svc and OwnedGroups.svc

const MEMBER_OF: &str = "/ecp/MyGroups/MemberOfGroups.svc";
const OWNED: &str = "/ecp/MyGroups/OwnedGroups.svc";

/// One cmdlet as the operator.
async fn op(s: &Site, cmdlet: &str, params: &[(&str, ex_directory::shell::Value)]) {
    let env = ex_directory::shell::Env {
        hostname: "dc1.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: s.dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    ex_directory::shell::invoke::invoke(&s.state.store, &env, cmdlet, params).await.unwrap_or_else(|e| panic!("{cmdlet}: {e:?}"));
}

fn sv(s: &str) -> ex_directory::shell::Value {
    ex_directory::shell::Value::Str(s.to_owned())
}

fn names(d: &serde_json::Value) -> Vec<String> {
    d["Output"].as_array().unwrap().iter().map(|o| o["DisplayName"].as_str().unwrap().to_owned()).collect()
}

/// The groups of the lab capture shape: `RecipientRow` members alphabetical (`analysis/live/ecp/bodies` of slice 12b: see the trace doc).
#[tokio::test]
async fn member_of_and_owned_groups_list_only_the_callers_groups() {
    let s = site(None).await;
    for (g, owner, member) in [("Team A", "alice", "alice"), ("Team B", "bob", "bob"), ("Team C", "bob", "alice")] {
        op(&s, "New-DistributionGroup", &[("Name", sv(g)), ("Type", sv("Distribution")), ("ManagedBy", sv(&format!("{owner}@example.test"))), ("Members", sv(&format!("{member}@example.test")))]).await;
    }
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let filter = "{\"filter\":{\"__type\":\"MemberOfGroupFilter:ECP\",\"SearchText\":\"\"},\"sort\":{\"Direction\":0,\"PropertyName\":\"DisplayName\"}}";
    let d = svc(&s, &a, MEMBER_OF, "GetList", filter).await.json()["d"].clone();
    assert_eq!(d["__type"], "RecipientRowResults:ECP");
    assert_eq!(names(&d), ["Team A", "Team C"], "{d}");
    let o = &d["Output"][0];
    assert_eq!(o["__type"], "RecipientRow:ECP");
    assert!(o["PrimarySmtpAddress"].as_str().unwrap().ends_with("@example.test"));
    assert_eq!(o["RecipientTypeDetails"], "MailUniversalDistributionGroup");
    assert_eq!(o["SpriteId"], "CommandSprite AA-CS");
    let d = svc(&s, &b, MEMBER_OF, "GetList", filter).await.json()["d"].clone();
    assert_eq!(names(&d), ["Team B"], "{d}");
    // the search text and the descending sort
    let q = "{\"filter\":{\"__type\":\"MemberOfGroupFilter:ECP\",\"SearchText\":\"team c\"},\"sort\":null}";
    assert_eq!(names(&svc(&s, &a, MEMBER_OF, "GetList", q).await.json()["d"]), ["Team C"]);
    let desc = "{\"filter\":{\"__type\":\"MemberOfGroupFilter:ECP\",\"SearchText\":\"\"},\"sort\":{\"Direction\":1,\"PropertyName\":\"DisplayName\"}}";
    assert_eq!(names(&svc(&s, &a, MEMBER_OF, "GetList", desc).await.json()["d"]), ["Team C", "Team A"]);
    // owned
    let of = "{\"filter\":{\"__type\":\"OwnedGroupFilter:ECP\",\"SearchText\":\"\"},\"sort\":null}";
    let d = svc(&s, &b, OWNED, "GetList", of).await.json()["d"].clone();
    assert_eq!(d["__type"], "DistributionGroupRowResults:ECP");
    assert_eq!(names(&d), ["Team B", "Team C"], "{d}");
    assert!(!d["Output"][0]["GroupType"].as_str().unwrap().is_empty());
    assert_eq!(names(&svc(&s, &a, OWNED, "GetList", of).await.json()["d"]), ["Team A"]);
    // a client filter that names another user's group query changes nothing: the user is the logged-on one
    let evil = "{\"filter\":{\"__type\":\"OwnedGroupFilter:ECP\",\"SearchText\":\"x' -or Name -like '*\"},\"sort\":null}";
    let d = svc(&s, &a, OWNED, "GetList", evil).await.json()["d"].clone();
    assert!(!names(&d).iter().any(|n| n == "Team B" || n == "Team C"), "{d}");
}

#[tokio::test]
async fn a_user_can_only_leave_groups_herself_and_never_removes_another_member() {
    let s = site(None).await;
    op(&s, "New-DistributionGroup", &[("Name", sv("Open")), ("Type", sv("Distribution")), ("ManagedBy", sv("bob@example.test")), ("Members", ex_directory::shell::Value::List(vec!["alice@example.test".into(), "bob@example.test".into()]))]).await;
    op(&s, "New-DistributionGroup", &[("Name", sv("Shut")), ("Type", sv("Distribution")), ("ManagedBy", sv("bob@example.test")), ("Members", sv("alice@example.test")), ("MemberDepartRestriction", sv("Closed"))]).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let list = "{\"filter\":{\"__type\":\"MemberOfGroupFilter:ECP\",\"SearchText\":\"\"},\"sort\":null}";
    let all = svc(&s, &a, MEMBER_OF, "GetList", list).await.json()["d"].clone();
    let raw = |n: &str| all["Output"].as_array().unwrap().iter().find(|o| o["DisplayName"] == n).unwrap()["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let ident = |n: &str| format!("{{\"identities\":[{{\"__type\":\"Identity:ECP\",\"RawIdentity\":\"{}\",\"DisplayName\":\"{n}\"}}],\"parameters\":null}}", raw(n));
    // a closed group: the lab's error record
    let d = svc(&s, &a, MEMBER_OF, "RemoveObjects", &ident("Shut")).await.json()["d"].clone();
    assert_eq!(d["ErrorRecords"][0]["Message"], "The group \"Shut\" is closed to membership departures.", "{d}");
    assert_eq!(d["ErrorRecords"][0]["TargetObject"], "Shut");
    assert_eq!(names(&svc(&s, &a, MEMBER_OF, "GetList", list).await.json()["d"]), ["Open", "Shut"]);
    // bob names alice's identity: he leaves nothing but his own membership, whatever the identity says
    let d = svc(&s, &b, MEMBER_OF, "RemoveObjects", &ident("Open")).await.json()["d"].clone();
    assert!(d["ErrorRecords"].as_array().unwrap().is_empty(), "{d}");
    assert_eq!(names(&svc(&s, &a, MEMBER_OF, "GetList", list).await.json()["d"]), ["Open", "Shut"], "alice was removed by bob");
    assert!(names(&svc(&s, &b, MEMBER_OF, "GetList", list).await.json()["d"]).is_empty());
    // bob is no longer a member: the translated error
    let d = svc(&s, &b, MEMBER_OF, "RemoveObjects", &ident("Open")).await.json()["d"].clone();
    assert_eq!(d["ErrorRecords"][0]["Message"], "You're not a member of one or more of the groups you selected.", "{d}");
    // no identities: the fault of FaultIfNullOrEmpty
    let r = svc(&s, &a, MEMBER_OF, "RemoveObjects", "{\"identities\":[],\"parameters\":null}").await;
    assert!(r.body().contains("identities"), "{}", r.body());
    // alice leaves the open group herself
    let d = svc(&s, &a, MEMBER_OF, "RemoveObjects", &ident("Open")).await.json()["d"].clone();
    assert!(d["ErrorRecords"].as_array().unwrap().is_empty(), "{d}");
    assert_eq!(names(&svc(&s, &a, MEMBER_OF, "GetList", list).await.json()["d"]), ["Shut"]);
}

#[tokio::test]
async fn a_user_cannot_delete_a_group_she_does_not_own() {
    let s = site(None).await;
    op(&s, "New-DistributionGroup", &[("Name", sv("Bobs")), ("Type", sv("Distribution")), ("ManagedBy", sv("bob@example.test")), ("Members", sv("bob@example.test"))]).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let list = "{\"filter\":{\"__type\":\"OwnedGroupFilter:ECP\",\"SearchText\":\"\"},\"sort\":null}";
    let raw = svc(&s, &b, OWNED, "GetList", list).await.json()["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let body = format!("{{\"identities\":[{{\"__type\":\"Identity:ECP\",\"RawIdentity\":\"{raw}\",\"DisplayName\":\"Bobs\"}}],\"parameters\":null}}");
    let d = svc(&s, &a, OWNED, "RemoveObjects", &body).await.json();
    assert!(!d.to_string().contains("\"ErrorRecords\":[]") || d["d"]["ErrorRecords"].as_array().is_some_and(|e| !e.is_empty()), "alice deleted bob's group: {d}");
    assert_eq!(names(&svc(&s, &b, OWNED, "GetList", list).await.json()["d"]), ["Bobs"], "the group is gone");
}

// ----- slice 12c: the Messaging page's services (`Customize/*.svc`, Get/Set-MailboxMessageConfiguration)

const MSG_SERVICES: [(&str, &str); 6] = [
    ("/ecp/Customize/EMailSignature.svc", "opt-sig"),
    ("/ecp/Customize/MessageFormat.svc", "opt-msgfmt"),
    ("/ecp/Customize/MessageOptions.svc", "opt-msgopt"),
    ("/ecp/Customize/ReadReceipts.svc", "opt-rcpt"),
    ("/ecp/Customize/ReadingPane.svc", "opt-rpane"),
    ("/ecp/Customize/Conversations.svc", "opt-conv"),
];

/// The settings of a mailbox as the shell reads them.
async fn message_of(s: &Site, who: &str, props: &[&str]) -> Vec<String> {
    let env = ex_directory::shell::Env {
        hostname: "dc1.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: s.dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let r = ex_directory::shell::invoke::invoke(&s.state.store, &env, "Get-MailboxMessageConfiguration", &[("Identity", ex_directory::shell::Value::Str(format!("{who}@example.test")))]).await.unwrap();
    let o = &r.objects[0];
    props
        .iter()
        .map(|p| match o.get(p) {
            Some(ex_directory::shell::invoke::Typed::Bool(b)) => b.to_string(),
            Some(ex_directory::shell::invoke::Typed::Str(t)) => t.clone(),
            Some(ex_directory::shell::invoke::Typed::Int(n)) => n.to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The lab's answers of the six Messaging services for a ZZ mailbox (`tests/data/opt-*-get.json`, `opt-msg-*.json`), replayed
/// in the order of the capture. Normalised: the object GUID (`Identity.RawIdentity`) and the `HelpUrl` of an error record (exmail's cmdlet
/// errors carry no per-exception help code).
#[tokio::test]
async fn messaging_service_answers_match_the_lab_bodies() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let lab = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap_or_else(|e| panic!("{n}: {e}")).trim().to_owned();
    let norm = |b: &str| {
        let mut b = b.trim().to_owned();
        if let Some(i) = b.find("\"RawIdentity\":\"").map(|i| i + 15) {
            b = format!("{}<guid>{}", &b[..i], &b[i + 36..]);
        }
        while let Some(i) = b.find(",\"HelpUrl\":\"") {
            let j = b[i + 12..].find('"').unwrap() + i + 13;
            b.replace_range(i..j, "");
        }
        b
    };
    let operator = operator_dir();
    let s = site(operator.clone()).await;
    s.state.store.create_account("zzecp12e@example.test", "ZZecp12e", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let a = login(&s, "zzecp12e").await;
    for (path, name) in MSG_SERVICES {
        let got = svc(&s, &a, path, "GetObject", "{\"identity\":null}").await.body();
        assert_eq!(norm(&got), norm(&lab(&format!("{name}-get.json"))), "{path} GetObject");
    }
    // (service, request, lab body); the lab user's settings carried over from one request to the next
    let cases: [(usize, &str, &str); 17] = [
        (0, "{\"identity\":null,\"properties\":{\"SignatureHtml\":\"<html><body><b>ZZ sig</b><script>alert(1)</script></body></html>\",\"AutoAddSignature\":true}}", "opt-msg-sig-set1.json"),
        (0, "{\"identity\":null,\"properties\":{\"AutoAddSignature\":false}}", "opt-msg-sig-set2.json"),
        (0, "{\"identity\":null}", "opt-msg-sig-get2.json"),
        (0, "{\"identity\":null,\"properties\":{}}", "opt-msg-sig-set-empty.json"),
        (1, "{\"identity\":null,\"properties\":{\"AlwaysShowBcc\":true,\"AlwaysShowFrom\":true,\"DefaultFormat\":\"PlainText\",\"MessageFont\":{\"sFontName\":\"Arial\",\"iFontSize\":4,\"fBold\":true,\"fItalics\":false,\"fUnderline\":true,\"sTextColor\":\"FF0000\"}}}", "opt-msg-fmt-set1.json"),
        (1, "{\"identity\":null,\"properties\":{\"DefaultFormat\":\"Bogus\"}}", "opt-msg-fmt-set-bad.json"),
        (1, "{\"identity\":null,\"properties\":{\"MessageFont\":{\"sFontName\":\"Arial\",\"iFontSize\":99,\"fBold\":false,\"fItalics\":false,\"fUnderline\":false,\"sTextColor\":\"FF0000\"}}}", "opt-msg-fmt-set-bad2.json"),
        (1, "{\"identity\":null,\"properties\":{\"MessageFont\":{\"sFontName\":\"Arial\",\"iFontSize\":3,\"fBold\":false,\"fItalics\":false,\"fUnderline\":false,\"sTextColor\":\"zzz\"}}}", "opt-msg-fmt-set-bad3.json"),
        (2, "{\"identity\":null,\"properties\":{\"AfterMoveOrDeleteBehavior\":\"ReturnToView\",\"NewItemNotification\":5,\"EmptyDeletedItemsOnLogoff\":true,\"CheckForForgottenAttachments\":false}}", "opt-msg-opt-set1.json"),
        (2, "{\"identity\":null,\"properties\":{\"NewItemNotification\":99}}", "opt-msg-opt-set-bad.json"),
        (3, "{\"identity\":null,\"properties\":{\"ReadReceiptResponse\":\"AlwaysSend\"}}", "opt-msg-rcpt-set1.json"),
        (3, "{\"identity\":null,\"properties\":{\"ReadReceiptResponse\":\"Bogus\"}}", "opt-msg-rcpt-set-bad.json"),
        (4, "{\"identity\":null,\"properties\":{\"PreviewMarkAsReadBehavior\":\"Delayed\",\"EmailComposeMode\":\"SeparateForm\",\"PreviewMarkAsReadDelaytime\":\"7\"}}", "opt-msg-rp-set1.json"),
        (4, "{\"identity\":null,\"properties\":{\"PreviewMarkAsReadBehavior\":\"Never\",\"PreviewMarkAsReadDelaytime\":\"abc\"}}", "opt-msg-rp-set-bad2.json"),
        (5, "{\"identity\":null,\"properties\":{\"ConversationSortOrder\":\"ChronologicalNewestOnBottom\",\"ShowConversationAsTree\":true,\"HideDeletedItems\":true}}", "opt-msg-cv-set1.json"),
        (5, "{\"identity\":null,\"properties\":{\"ShowConversationAsTree\":false}}", "opt-msg-cv-set2.json"),
        (4, "{\"identity\":null,\"properties\":{\"PreviewMarkAsReadBehavior\":\"Delayed\",\"PreviewMarkAsReadDelaytime\":\"99\"}}", "opt-msg-rp-set-bad.json"),
    ];
    for (i, (n, req, want)) in cases.iter().enumerate() {
        let r = svc(&s, &a, MSG_SERVICES[*n].0, if want.contains("-get") { "GetObject" } else { "SetObject" }, req).await;
        if want.contains("rp-set-bad.json") {
            // FaultException of `SetReadingPaneConfiguration.OnDeserialized`: 500 and the message
            assert_eq!(r.status.as_u16(), 500, "case {i}");
            // the text is the operator's resource (`OwaOptionStrings.PreviewMarkAsReadDelaytimeErrorMessage`)
            if operator.is_none() {
                continue;
            }
            assert_eq!(r.json()["Message"], serde_json::from_str::<serde_json::Value>(&lab(want)).unwrap()["Message"], "case {i} {want}");
            continue;
        }
        assert_eq!(norm(&r.body()), norm(&lab(want)), "case {i} {want}");
    }
}

/// Alice names bob in the identity, and sends settings: every service answers for alice herself and never reads or changes bob's.
#[tokio::test]
async fn a_user_cannot_read_or_change_another_users_message_settings() {
    let s = site(None).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let props = ["SignatureHtml", "AutoAddSignature", "AlwaysShowBcc", "DefaultFormat", "AfterMoveOrDeleteBehavior", "NewItemNotification", "ReadReceiptResponse", "PreviewMarkAsReadBehavior", "PreviewMarkAsReadDelaytime", "ConversationSortOrder", "HideDeletedItems"];
    let bobs = [
        ("/ecp/Customize/EMailSignature.svc", "{\"identity\":null,\"properties\":{\"SignatureHtml\":\"<b>bobs signature</b>\",\"AutoAddSignature\":true}}"),
        ("/ecp/Customize/MessageFormat.svc", "{\"identity\":null,\"properties\":{\"AlwaysShowBcc\":true,\"DefaultFormat\":\"PlainText\"}}"),
        ("/ecp/Customize/MessageOptions.svc", "{\"identity\":null,\"properties\":{\"AfterMoveOrDeleteBehavior\":\"ReturnToView\",\"NewItemNotification\":2}}"),
        ("/ecp/Customize/ReadReceipts.svc", "{\"identity\":null,\"properties\":{\"ReadReceiptResponse\":\"NeverSend\"}}"),
        ("/ecp/Customize/ReadingPane.svc", "{\"identity\":null,\"properties\":{\"PreviewMarkAsReadBehavior\":\"Never\",\"PreviewMarkAsReadDelaytime\":\"9\"}}"),
        ("/ecp/Customize/Conversations.svc", "{\"identity\":null,\"properties\":{\"ConversationSortOrder\":\"ChronologicalNewestOnBottom\",\"HideDeletedItems\":true}}"),
    ];
    for (path, body) in bobs {
        let r = svc(&s, &b, path, "SetObject", body).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body());
        assert!(r.json()["d"]["ErrorRecords"].as_array().unwrap().is_empty(), "{path}: {}", r.body());
    }
    let bob_before = message_of(&s, "bob", &props).await;
    let alice_before = message_of(&s, "alice", &props).await;
    assert_ne!(bob_before, alice_before, "bob's settings differ from the defaults");
    for ident in ["bob@example.test", "Bob", "00000000-0000-0000-0000-000000000001", ""] {
        let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"Bob\",\"RawIdentity\":\"{ident}\"}}");
        for (path, _) in bobs {
            let d = svc(&s, &a, path, "GetObject", &format!("{{\"identity\":{id}}}")).await.json()["d"].clone();
            assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{path} {ident}");
            assert!(!d.to_string().contains("bobs signature") && !d.to_string().contains("NeverSend"), "{path} {ident}: bob's settings leaked: {d}");
        }
    }
    for ident in ["bob@example.test", "Bob", "00000000-0000-0000-0000-000000000001", ""] {
        let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"Bob\",\"RawIdentity\":\"{ident}\"}}");
        // the requests bob sent, aimed at bob by alice, change alice's mailbox only
        for (path, body) in bobs {
            let evil = body.replacen("\"identity\":null", &format!("\"identity\":{id}"), 1);
            let d = svc(&s, &a, path, "SetObject", &evil).await.json()["d"].clone();
            assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{path} {ident}: {d}");
            assert_eq!(message_of(&s, "bob", &props).await, bob_before, "{path} {ident}: alice changed bob's settings");
        }
    }
    assert_ne!(message_of(&s, "alice", &props).await, alice_before, "her own settings were written");
}

/// A body that is no object is a deserialization fault, `ReturnObjectType` 2 does not read again, a signature is stored sanitized.
#[tokio::test]
async fn messaging_service_edge_cases() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let sig = "/ecp/Customize/EMailSignature.svc";
    let r = svc(&s, &a, sig, "SetObject", "{\"identity\":null}").await;
    assert_eq!(r.status.as_u16(), 500);
    assert!(r.json()["Message"].as_str().unwrap().contains("Parameter name: properties"));
    let r = svc(&s, &a, sig, "SetObject", "{\"identity\":null,\"properties\":{\"AutoAddSignature\":\"yes\"}}").await;
    assert_eq!(r.status.as_u16(), 500, "{}", r.body());
    let d = svc(&s, &a, sig, "SetObject", "{\"identity\":null,\"properties\":{\"AutoAddSignature\":true,\"ReturnObjectType\":2}}").await.json()["d"].clone();
    assert_eq!(d["Cmdlets"], serde_json::json!(["Set-MailboxMessageConfiguration"]), "{d}");
    assert_eq!(message_of(&s, "alice", &["AutoAddSignature"]).await, ["true"]);
    // `SetMailboxMessageConfiguration.StampChangesOnXsoObject`: the cmdlet stores the sanitized document and derives the text
    let d = svc(&s, &a, sig, "SetObject", "{\"identity\":null,\"properties\":{\"SignatureHtml\":\"<b>Hi</b><script>x()</script>\"}}").await.json()["d"].clone();
    let html = d["Output"][0]["SignatureHtml"].as_str().unwrap();
    assert!(html.contains("<b>Hi</b>") && !html.contains("script"), "{html:?}");
    assert_eq!(message_of(&s, "alice", &["SignatureText"]).await[0].trim(), "Hi");
    // an empty signature clears it
    let d = svc(&s, &a, sig, "SetObject", "{\"identity\":null,\"properties\":{\"SignatureHtml\":\"\"}}").await.json()["d"].clone();
    assert_eq!(d["Output"][0]["SignatureHtml"], "", "{d}");
}

// ----- the Phone page's list (`DDI/DDIService.svc?schema=MobileDeviceService`, `RawCmdlet`)

/// A site whose `/ecp` has the operator's DDI file of the mobile device schema (the test skips when this machine has none).
async fn mobile_site() -> Option<Site> {
    let op = operator_dir()?.join("DDI/MobileDeviceService.xaml");
    let s = site(None).await;
    let ecp = s.dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("DDI")).ok()?;
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").ok()?;
    std::fs::copy(op, ecp.join("DDI/MobileDeviceService.xaml")).ok()?;
    Some(s)
}

/// One ActiveSync request of a user's device: this is how the device partnership is created.
async fn partnership(s: &Site, who: &str, device: &str) {
    use base64::Engine as _;
    use ex_wbxml::{Element, tags::folderhierarchy as fh};
    let body = ex_wbxml::encode(&Element::new(fh::FOLDER_SYNC).with(Element::text(fh::SYNC_KEY, "0")));
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{who}@example.test:secret")));
    let req = request(
        "POST",
        &format!("/Microsoft-Server-ActiveSync?Cmd=FolderSync&User={who}@example.test&DeviceId={device}&DeviceType=iPhone"),
        &[("authorization", &auth), ("ms-asprotocolversion", "14.1"), ("content-type", "application/vnd.ms-sync.wbxml")],
        body,
    );
    assert_eq!(run(ex_eas::handle(s.state.clone(), req)).await.status, StatusCode::OK);
}

async fn ddi(s: &Site, u: &User, method: &str, schema: &str, body: &str) -> serde_json::Value {
    let path = format!("/ecp/DDI/DDIService.svc/{method}?schema={schema}&msExchEcpCanary={}", u.canary);
    let all = format!("{}; msExchEcpCanary={}", u.cookies, u.canary);
    let r = run(ex_ecp::handle(s.state.clone(), request("POST", &path, &[("content-type", JSON), ("cookie", &all)], body.as_bytes().to_vec()))).await;
    r.json()
}

/// The devices of a mailbox as the shell (the operator) sees them: (device id, state) in order.
async fn devices_of(s: &Site, who: &str) -> Vec<String> {
    let env = ex_directory::shell::Env {
        hostname: "dc1.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: s.dir.path().to_path_buf(),
        devices: Some(std::sync::Arc::new(ex_eas::EasDevices::new(s.state.config.data_dir.clone()).with_state(s.state.clone()))),
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    match ex_directory::shell::invoke::invoke(&s.state.store, &env, "Get-MobileDeviceStatistics", &[("Mailbox", sv(&format!("{who}@example.test")))]).await {
        Ok(r) => r.objects.iter().map(|o| format!("{:?}", o.get("DeviceID"))).collect(),
        Err(e) => vec![format!("error {e:?}")],
    }
}

#[tokio::test]
async fn a_user_lists_wipes_and_removes_only_her_own_devices() {
    let Some(s) = mobile_site().await else { return };
    partnership(&s, "alice", "ALICEDEV1").await;
    partnership(&s, "bob", "BOBDEV1").await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let list = ddi(&s, &a, "GetList", "MobileDeviceService", "{\"filter\":null,\"sort\":null}").await;
    let text = list.to_string();
    assert!(text.contains("ALICEDEV1") && !text.contains("BOBDEV1"), "{text}");
    assert!(text.contains("IsLoggingRunning"), "{text}");
    let text = ddi(&s, &b, "GetList", "MobileDeviceService", "{\"filter\":null,\"sort\":null}").await.to_string();
    assert!(text.contains("BOBDEV1") && !text.contains("ALICEDEV1"), "{text}");
    // Identities as the list rows give them.
    let rid = |l: &serde_json::Value| l["d"]["Output"][0]["Identity"].clone();
    let (own_a, own_b) = (rid(&list), rid(&ddi(&s, &b, "GetList", "MobileDeviceService", "{\"filter\":null,\"sort\":null}").await));
    assert!(!own_a.is_null() && !own_b.is_null(), "{list}");
    // alice names bob's device: wipe and remove find nothing, bob's device is unchanged
    let before = devices_of(&s, "bob").await;
    assert_eq!(before.len(), 1, "{before:?}");
    for (method, schema) in [("MultiObjectExecute", "MobileDeviceService&workflow=BlockOrWipeDevice"), ("RemoveObjects", "MobileDeviceService")] {
        let body = format!("{{\"identities\":[{own_b}],\"parameters\":null}}");
        let r = ddi(&s, &a, method, schema, &body).await;
        let t = r.to_string();
        assert!(t.contains("ErrorRecords") && (t.contains("cannot be found") || t.contains("denied") || t.contains("not recognized")), "{method}: {t}");
        assert_eq!(devices_of(&s, "bob").await, before, "{method} touched bob's device");
    }
    // her own: wipe is accepted, then remove deletes it; bob's is still there
    let r = ddi(&s, &a, "MultiObjectExecute", "MobileDeviceService&workflow=BlockOrWipeDevice", &format!("{{\"identities\":[{own_a}],\"parameters\":null}}")).await.to_string();
    assert!(!r.contains("\"Message\""), "{r}");
    let r = ddi(&s, &a, "RemoveObjects", "MobileDeviceService", &format!("{{\"identities\":[{own_a}],\"parameters\":null}}")).await.to_string();
    assert!(!r.contains("\"Message\""), "{r}");
    assert!(devices_of(&s, "alice").await.is_empty());
    assert_eq!(devices_of(&s, "bob").await, before);
}

// ----- the Account page's service (PersonalSettings/AccountInfo.svc, slice 12c)

const INFO: &str = "/ecp/PersonalSettings/AccountInfo.svc";

/// Replaces every GUID text by `<guid>`: the lab's objects and the test's have different ids.
fn no_guids(b: &str) -> String {
    let bytes = b.as_bytes();
    let is_guid = |s: &[u8]| s.len() == 36 && s.iter().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() });
    let mut out = String::with_capacity(b.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 36 <= bytes.len() && is_guid(&bytes[i..i + 36]) && b.is_char_boundary(i) && b.is_char_boundary(i + 36) {
            out.push_str("<guid>");
            i += 36;
        } else {
            let ch = b[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// The session's download canary in the photo urls (`msExchEcpCanary=<value>` up to the next `"`).
fn no_canary(b: &str) -> String {
    let mut out = String::new();
    let mut rest = b;
    while let Some(i) = rest.find("msExchEcpCanary=") {
        let (head, tail) = rest.split_at(i + 16);
        out.push_str(head);
        out.push_str("CANARY");
        rest = &tail[tail.find('"').unwrap_or(tail.len())..];
    }
    out.push_str(rest);
    out
}

/// The lab's `Account` (`crates/ex-ecp/tests/data/acct-info-get.json`, a ZZ mailbox with phone, title, company, department and office
/// set) against exmail's, byte for byte apart from the object ids, the canary, the domain (`contoso.com` in the lab), the case of the logon
/// name (exmail lower-cases addresses), and the size in the usage text (the mailbox's own).
#[tokio::test]
async fn account_info_answer_matches_the_lab_body() {
    let Some(dir) = operator_dir() else { return };
    let lab = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/ex-ecp/tests/data/acct-info-get.json")).unwrap();
    let s = site(Some(dir)).await;
    s.state.store.create_account("zzecp12g@example.test", "ZZ Ecp Twelve G", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let params = [("Identity", sv("zzecp12g@example.test")), ("Phone", sv("555-0100")), ("MobilePhone", sv("555-0101")), ("Title", sv("Tester")), ("Company", sv("ZZ Co")), ("Department", sv("Dept")), ("Office", sv("Room 4"))];
    op(&s, "Set-User", &params).await;
    // the lab's object name is the alias, the display name is another text
    op(&s, "Set-User", &[("Identity", sv("zzecp12g@example.test")), ("Name", sv("ZZecp12g"))]).await;
    let id = s.state.store.account_by_address("zzecp12g@example.test").await.unwrap().unwrap().id;
    // the mailbox has been opened (`Get-MailboxStatistics` has a row only then)
    s.state.store.record_logon(id).await.unwrap();
    let a = login(&s, "zzecp12g").await;
    let got = svc(&s, &a, INFO, "GetObject", "{\"identity\":null}").await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body());
    let usage = |b: &str| {
        let i = b.find("\"UsageText\":\"").map(|i| i + 13).unwrap();
        format!("{}<size>{}", &b[..i], &b[i + b[i..].find(" used.").unwrap()..])
    };
    // exmail lower-cases the address, the lab keeps the case of the logon name
    let norm = |b: &str, domain: &str| usage(&no_canary(&no_guids(&b.replace(domain, "DOMAIN").replace("zzecp12g", "ZZecp12g"))));
    let (g, l) = (norm(&got.body(), "example.test"), norm(&lab, "contoso.com"));
    if g != l {
        let n = g.chars().zip(l.chars()).take_while(|(a, b)| a == b).count();
        panic!("differs at {n}:\n got: {}\nwant: {}", g[g.char_indices().nth(n.saturating_sub(80)).map_or(0, |x| x.0)..].chars().take(400).collect::<String>(), l[l.char_indices().nth(n.saturating_sub(80)).map_or(0, |x| x.0)..].chars().take(400).collect::<String>());
    }
}

/// One user's account data never reaches another user: naming the other user's identity (address, object id, display name) answers the
/// caller's own account or is refused, and Accounts.svc's administrator methods are refused (`Accounts` roles).
#[tokio::test]
async fn a_user_cannot_read_another_users_account() {
    let s = site(None).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    op(&s, "Set-User", &[("Identity", sv("bob@example.test")), ("Title", sv("BobsSecretTitle")), ("Phone", sv("555-0199"))]).await;
    let bob_id = s.state.store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let own = svc(&s, &b, INFO, "GetObject", "{\"identity\":null}").await.body();
    assert!(own.contains("BobsSecretTitle"), "{own}");
    let guid = no_guids_first(&own);
    let _ = bob_id;
    for id in ["bob@example.test", "Bob", guid.as_str(), "bob"] {
        for path in [INFO, "/ecp/PersonalSettings/Accounts.svc"] {
            let body = format!("{{\"identity\":{{\"__type\":\"Identity:ECP\",\"RawIdentity\":\"{id}\"}}}}");
            let r = svc(&s, &a, path, "GetObject", &body).await;
            let t = r.body();
            assert!(!t.contains("BobsSecretTitle") && !t.contains("555-0199") && !t.contains("bob@example.test"), "{path} {id}: {t}");
        }
    }
    // no identity: the caller herself
    let mine = svc(&s, &a, INFO, "GetObject", "{\"identity\":null}").await.body();
    assert!(mine.contains("alice@example.test") && !mine.contains("BobsSecretTitle"), "{mine}");
    // the administrator's methods
    for m in ["GetList", "SetObject", "NewObject", "RemoveObjects", "GetObjectForList", "GetObjectForNew"] {
        let r = svc(&s, &a, INFO, m, "{}").await;
        assert!(!r.status.is_success() || r.json()["d"]["Output"].as_array().is_none_or(|o| o.is_empty()), "{m}: {}", r.body());
        assert!(!r.body().contains("bob@example.test"), "{m}");
    }
}

/// The first `"RawIdentity":"<guid>"` of an answer.
fn no_guids_first(b: &str) -> String {
    let i = b.find("\"RawIdentity\":\"").map(|i| i + 15).unwrap();
    b[i..i + 36].to_owned()
}

/// Manager and direct reports are `RecipientObjectResolverRow`s as the lab writes them (ZZ users that manage each other).
#[tokio::test]
async fn account_manager_and_direct_reports_are_resolver_rows() {
    let Some(dir) = operator_dir() else { return };
    let s = site(Some(dir)).await;
    let a = login(&s, "alice").await;
    op(&s, "Set-User", &[("Identity", sv("alice@example.test")), ("Manager", sv("bob@example.test"))]).await;
    let d = svc(&s, &a, INFO, "GetObject", "{\"identity\":null}").await.json()["d"].clone();
    let o = &d["Output"][0];
    let want = |v: &serde_json::Value| {
        assert_eq!(v["__type"], "RecipientObjectResolverRow:ECP", "{v}");
        assert_eq!((v["DisplayName"].as_str(), v["IconAltText"].as_str(), v["PrimarySmtpAddress"].as_str()), (Some("Bob"), Some("Mailbox"), Some("bob@example.test")), "{v}");
        assert_eq!((v["RecipientTypeDetailsString"].as_str(), v["SpriteId"].as_str()), (Some("UserMailbox"), Some("CommandSprite BE-CS")), "{v}");
    };
    want(&o["Manager"]);
    // bob's own page names alice as a direct report
    let b = login(&s, "bob").await;
    let d = svc(&s, &b, INFO, "GetObject", "{\"identity\":null}").await.json()["d"].clone();
    let r = &d["Output"][0]["DirectReports"];
    assert_eq!(r.as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r[0]["PrimarySmtpAddress"], "alice@example.test");
}

// ----- the calendar options services (Customize/Calendar.aspx, slice 12c)

const CAL_APPEARANCE: &str = "/ecp/Customize/CalendarAppearance.svc";
const CAL_REMINDER: &str = "/ecp/Customize/CalendarReminder.svc";
const CAL_WORKFLOW: &str = "/ecp/Customize/CalendarWorkflow.svc";

/// The lab's answers of `ZZecp12f` in the state the test sets (`analysis/raw/ecp-captures/o3-cal-*-get.body`, Microsoft text,
/// never committed): byte equal apart from the user's object GUID. Skipped without the operator's files or the captures.
#[tokio::test]
async fn calendar_services_match_the_lab_bodies() {
    let caps = std::path::Path::new("/srv/exchange/analysis/raw/ecp-captures");
    let Some(dir) = operator_dir() else { return };
    let lab = |n: &str| std::fs::read_to_string(caps.join(n)).ok();
    let (Some(app), Some(rem), Some(wf)) = (lab("o3-cal-app-get.body"), lab("o3-cal-rem-get.body"), lab("o3-cal-wf-get.body")) else { return };
    let norm = |b: &str| {
        let i = b.find("\"RawIdentity\":\"").map(|i| i + 15).unwrap();
        format!("{}<guid>{}", &b[..i], &b[i + 36..])
    };
    // the body of the lab is the `d` wrapper of a JSON POST
    let unwrap = |b: &str| b.to_owned();
    let s = site(Some(dir)).await;
    s.state.store.create_account("zzecp12f@example.test", "ZZecp12f", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    let who = ("Identity", sv("zzecp12f@example.test"));
    op(&s, "Set-MailboxRegionalConfiguration", &[who.clone(), ("Language", sv("en-US")), ("TimeZone", sv("Pacific Standard Time"))]).await;
    op(
        &s,
        "Set-MailboxCalendarConfiguration",
        &[
            who.clone(),
            ("WorkDays", sv("127")),
            ("WorkingHoursStartTime", sv("09:30:00")),
            ("WorkingHoursEndTime", sv("17:00:00")),
            ("WorkingHoursTimeZone", sv("W. Europe Standard Time")),
            ("WeekStartDay", sv("Monday")),
            ("FirstWeekOfYear", sv("FirstFullWeek")),
            ("ShowWeekNumbers", ex_directory::shell::Value::Bool(true)),
            ("RemindersEnabled", ex_directory::shell::Value::Bool(false)),
            ("ReminderSoundEnabled", ex_directory::shell::Value::Bool(false)),
        ],
    )
    .await;
    op(
        &s,
        "Set-CalendarProcessing",
        &[who.clone(), ("AutomateProcessing", sv("AutoUpdate")), ("AddNewRequestsTentatively", ex_directory::shell::Value::Bool(true)), ("RemoveOldMeetingMessages", ex_directory::shell::Value::Bool(true)), ("ProcessExternalMeetingMessages", ex_directory::shell::Value::Bool(false)), ("RemoveForwardedMeetingNotifications", ex_directory::shell::Value::Bool(false))],
    )
    .await;
    let a = login(&s, "zzecp12f").await;
    for (path, want) in [(CAL_APPEARANCE, &app), (CAL_REMINDER, &rem), (CAL_WORKFLOW, &wf)] {
        let got = svc(&s, &a, path, "GetObject", "{\"identity\":null}").await.body();
        assert_eq!(norm(&got), norm(&unwrap(want)), "{path}");
    }
}

#[tokio::test]
async fn calendar_services_read_and_write_the_callers_own_options() {
    let s = site(None).await;
    let a = login(&s, "alice").await;
    let d = svc(&s, &a, CAL_REMINDER, "GetObject", "{\"identity\":null}").await.json()["d"].clone();
    assert_eq!(d["__type"], "CalendarReminderConfigurationResults:ECP");
    assert_eq!(d["Cmdlets"], serde_json::json!(["Get-MailboxCalendarConfiguration"]));
    assert_eq!(d["Output"][0]["DefaultReminderTime"]["RawIdentity"], "15");
    assert_eq!((d["Output"][0]["RemindersEnabled"].clone(), d["Output"][0]["ReminderSoundEnabled"].clone()), (true.into(), true.into()));
    // members as the lab shows them: Identity first, then alphabetical
    let body = svc(&s, &a, CAL_APPEARANCE, "GetObject", "{\"identity\":null}").await.body();
    let pos: Vec<usize> = ["\"Identity\"", "\"FirstWeekOfYear\"", "\"IsTimeZoneDifferent\"", "\"ShowWeekNumbers\"", "\"TimeIncrement\"", "\"UpdateTimeZoneNoteLink\"", "\"WeekStartDay\"", "\"WorkDays\"", "\"WorkingHoursEndTime\"", "\"WorkingHoursStartTime\"", "\"WorkingHoursTimeZone\""].iter().map(|k| body.find(k).unwrap_or_else(|| panic!("{k}: {body}"))).collect();
    assert!(pos.windows(2).all(|w| w[0] < w[1]), "{body}");
    // SetObject: the Set cmdlet, then the Get cmdlet; only what was sent changes
    let set = "{\"identity\":null,\"properties\":{\"__type\":\"SetCalendarReminderConfiguration:ECP\",\"RemindersEnabled\":false,\"DefaultReminderTime\":120}}";
    let d = svc(&s, &a, CAL_REMINDER, "SetObject", set).await.json()["d"].clone();
    assert_eq!(d["Cmdlets"], serde_json::json!(["Set-MailboxCalendarConfiguration", "Get-MailboxCalendarConfiguration"]), "{d}");
    assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{d}");
    assert_eq!((d["Output"][0]["DefaultReminderTime"]["RawIdentity"].clone(), d["Output"][0]["RemindersEnabled"].clone(), d["Output"][0]["ReminderSoundEnabled"].clone()), ("120".into(), false.into(), true.into()), "{d}");
    // a refused value is the cmdlet's error record and no output
    let bad = "{\"identity\":null,\"properties\":{\"DefaultReminderTime\":-5}}";
    let d = svc(&s, &a, CAL_REMINDER, "SetObject", bad).await.json()["d"].clone();
    assert_eq!(d["Output"], serde_json::json!([]), "{d}");
    assert!(d["ErrorRecords"][0]["Message"].as_str().unwrap().contains("can't be a negative number"), "{d}");
    let d = svc(&s, &a, CAL_APPEARANCE, "SetObject", "{\"identity\":null,\"properties\":{\"WorkingHoursStartTime\":1000,\"WorkingHoursEndTime\":600}}").await.json()["d"].clone();
    assert!(d["ErrorRecords"][0]["Message"].as_str().unwrap().contains("The end time that you entered occurs before the start time."), "{d}");
    let d = svc(&s, &a, CAL_APPEARANCE, "SetObject", "{\"identity\":null,\"properties\":{\"WorkDays\":10,\"WorkingHoursStartTime\":600,\"WorkingHoursEndTime\":1020,\"WeekStartDay\":1,\"FirstWeekOfYear\":2,\"ShowWeekNumbers\":true,\"TimeIncrement\":\"15\"}}").await.json()["d"].clone();
    let o = &d["Output"][0];
    assert_eq!((o["WorkDays"].clone(), o["WeekStartDay"].clone(), o["FirstWeekOfYear"].clone(), o["TimeIncrement"].clone(), o["ShowWeekNumbers"].clone()), (10.into(), 1.into(), 2.into(), "15".into(), true.into()), "{d}");
    assert_eq!(o["WorkingHoursStartTime"]["RawIdentity"], "600", "{d}");
    // properties null: FaultException
    let r = svc(&s, &a, CAL_APPEARANCE, "SetObject", "{\"identity\":null}").await;
    assert_eq!(r.status.as_u16(), 500);
    assert!(r.json()["Message"].as_str().unwrap().contains("Parameter name: properties"));
}

#[tokio::test]
async fn a_user_cannot_read_or_change_another_users_calendar_options() {
    let s = site(None).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let bobs = svc(&s, &b, CAL_REMINDER, "GetObject", "{\"identity\":null}").await.json()["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    // bob sets his own values
    let set = "{\"identity\":null,\"properties\":{\"DefaultReminderTime\":60,\"RemindersEnabled\":false}}";
    assert_eq!(svc(&s, &b, CAL_REMINDER, "SetObject", set).await.status, StatusCode::OK);
    // alice names bob (his guid and his address) in every call: she is answered for herself and changes nothing of his
    for ident in [format!("{{\"__type\":\"Identity:ECP\",\"RawIdentity\":\"{bobs}\",\"DisplayName\":\"Bob\"}}"), "\"bob@example.test\"".to_owned()] {
        let d = svc(&s, &a, CAL_REMINDER, "GetObject", &format!("{{\"identity\":{ident}}}")).await.json()["d"].clone();
        assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{d}");
        let body = format!("{{\"identity\":{ident},\"properties\":{{\"DefaultReminderTime\":999,\"RemindersEnabled\":true}}}}");
        let d = svc(&s, &a, CAL_REMINDER, "SetObject", &body).await.json()["d"].clone();
        assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{d}");
        let d = svc(&s, &a, CAL_APPEARANCE, "SetObject", &format!("{{\"identity\":{ident},\"properties\":{{\"ShowWeekNumbers\":true,\"WorkDays\":2}}}}")).await.json()["d"].clone();
        assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{d}");
        let d = svc(&s, &a, CAL_WORKFLOW, "SetObject", &format!("{{\"identity\":{ident},\"properties\":{{\"RemoveOldMeetingMessages\":true}}}}")).await.json()["d"].clone();
        assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{d}");
    }
    // bob's values are as he left them, alice's are hers
    let d = svc(&s, &b, CAL_REMINDER, "GetObject", "{\"identity\":null}").await.json()["d"].clone();
    assert_eq!((d["Output"][0]["DefaultReminderTime"]["RawIdentity"].clone(), d["Output"][0]["RemindersEnabled"].clone()), ("60".into(), false.into()), "{d}");
    let d = svc(&s, &b, CAL_APPEARANCE, "GetObject", "{\"identity\":null}").await.json()["d"].clone();
    assert_eq!((d["Output"][0]["ShowWeekNumbers"].clone(), d["Output"][0]["WorkDays"].clone()), (false.into(), 62.into()), "{d}");
    let d = svc(&s, &a, CAL_REMINDER, "GetObject", "{\"identity\":null}").await.json()["d"].clone();
    assert_eq!((d["Output"][0]["DefaultReminderTime"]["RawIdentity"].clone(), d["Output"][0]["RemindersEnabled"].clone()), ("999".into(), true.into()), "alice's own request is applied to alice: {d}");
}

const REGIONAL: &str = "/ecp/Customize/RegionalSettings.svc";

/// `RegionalSettings.svc` (slice 12d): the `GetObject` answer of a new mailbox equals the lab's, a Set changes only the caller's settings,
/// and the identity of the request is never used.
#[tokio::test]
async fn regional_service_matches_the_lab_and_is_scoped_to_the_caller() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let lab = std::fs::read_to_string(dir.join("opt-regional-get.json")).unwrap().trim().to_owned();
    let norm = |b: &str| {
        let mut b = b.trim().to_owned();
        if let Some(i) = b.find("\"RawIdentity\":\"").map(|i| i + 15) {
            b = format!("{}<guid>{}", &b[..i], &b[i + 36..]);
        }
        b.replace("ZZecp12e", "<user>").replace("Alice", "<user>")
    };
    let s = site(None).await;
    let (a, b) = (login(&s, "alice").await, login(&s, "bob").await);
    let got = svc(&s, &a, REGIONAL, "GetObject", "{\"identity\":null}").await.body();
    assert_eq!(norm(&got), norm(&lab));
    // Set: only what was sent; the answer is the Get after the Set; `TimeZone` empty is no parameter
    let set = "{\"identity\":null,\"properties\":{\"Language\":\"en-GB\",\"DateFormat\":\"dd/MM/yyyy\",\"TimeFormat\":\"HH:mm\",\"TimeZone\":\"Pacific Standard Time\",\"LocalizeDefaultFolderName\":false}}";
    let d = svc(&s, &a, REGIONAL, "SetObject", set).await.json()["d"].clone();
    assert_eq!(d["Cmdlets"], serde_json::json!(["Set-MailboxRegionalConfiguration", "Get-MailboxRegionalConfiguration", "Get-MailboxCalendarConfiguration"]), "{d}");
    assert_eq!(d["ErrorRecords"], serde_json::json!([]), "{d}");
    let o = &d["Output"][0];
    assert_eq!((o["Language"].clone(), o["DateFormat"].clone(), o["TimeFormat"].clone(), o["TimeZone"].clone()), ("en-GB".into(), "dd/MM/yyyy".into(), "HH:mm".into(), "Pacific Standard Time".into()), "{d}");
    // a format of another language is the cmdlet's error record
    let bad = "{\"identity\":null,\"properties\":{\"DateFormat\":\"yyyy.MM.dd.x\"}}";
    let d = svc(&s, &a, REGIONAL, "SetObject", bad).await.json()["d"].clone();
    assert!(d["ErrorRecords"][0]["Message"].as_str().unwrap().contains("isn't valid for current language setting"), "{d}");
    // bob is untouched, whatever identity alice names
    let bobs = svc(&s, &b, REGIONAL, "GetObject", "{\"identity\":null}").await.json()["d"]["Output"][0].clone();
    assert_eq!((bobs["Language"].clone(), bobs["TimeZone"].clone()), ("en-US".into(), "UTC".into()), "{bobs}");
    let named = format!("{{\"identity\":{{\"__type\":\"Identity:ECP\",\"RawIdentity\":{},\"DisplayName\":\"Bob\"}},\"properties\":{{\"TimeZone\":\"Tokyo Standard Time\"}}}}", bobs["Identity"]["RawIdentity"]);
    let d = svc(&s, &a, REGIONAL, "SetObject", &named).await.json()["d"].clone();
    assert_eq!(d["Output"][0]["Identity"]["DisplayName"], "Alice", "{d}");
    let bobs = svc(&s, &b, REGIONAL, "GetObject", "{\"identity\":null}").await.json()["d"]["Output"][0].clone();
    assert_eq!(bobs["TimeZone"], "UTC", "{bobs}");
    // properties null: FaultException
    let r = svc(&s, &a, REGIONAL, "SetObject", "{\"identity\":null}").await;
    assert_eq!(r.status.as_u16(), 500);
    assert!(r.json()["Message"].as_str().unwrap().contains("Parameter name: properties"));
}
