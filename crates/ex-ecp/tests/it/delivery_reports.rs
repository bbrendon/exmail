//! Delivery reports of the control panel (`MessageTrackingSearch.svc`, `MessageTrackingReport.svc`,
//! `RecipientTrackingDetails.svc`, `SearchMailboxPicker.svc`) over real submissions. The shapes follow the lab captures of the
//! same calls (analysis/118-ecp-delivery-reports-trace.md). Texts come from the operator's control panel files, so the test
//! needs them and is skipped without.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
};
use ex_core::Config;
use ex_http::AppState;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use ex_store::{Flags, FolderRole, Store};
use serde_json::{Value, json};
use std::sync::Arc;

const HOST: &str = "mail.example.test";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json; charset=utf-8";
const OPERATOR: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp";
const SEARCH: &str = "/ecp/PersonalSettings/MessageTrackingSearch.svc";
const REPORT: &str = "/ecp/PersonalSettings/MessageTrackingReport.svc";
const DETAILS: &str = "/ecp/PersonalSettings/RecipientTrackingDetails.svc";
const PICKER: &str = "/ecp/Pickers/SearchMailboxPicker.svc";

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
    for (a, n) in [("alice@example.test", "Alice"), ("bob@example.test", "Bob"), ("carol@example.test", "Carol")] {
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



async fn call(s: &Site, u: &User, path: &str, method: &str, body: Value) -> Value {
    let r = svc(s, u, path, method, &body.to_string()).await;
    r.json()["d"].clone()
}

fn identity(raw: &str) -> Value {
    json!({"__type": "Identity:ECP", "RawIdentity": raw, "DisplayName": "x"})
}

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().unwrap().keys().map(String::as_str).collect()
}

fn errors(v: &Value) -> Vec<&str> {
    v["ErrorRecords"].as_array().unwrap().iter().map(|e| e["Message"].as_str().unwrap()).collect()
}

async fn send(s: &Site, to: &str, bcc: &str, subject: &str) {
    let alice = s.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let raw = format!("From: alice@example.test\r\nTo: {to}\r\n{bcc}Subject: {subject}\r\nMessage-ID: <{}@example.test>\r\n\r\nx\r\n", subject.replace(' ', "."));
    ex_smtp::submit(&s.state, &alice, raw.as_bytes(), &[]).await.unwrap();
}

const DENIED_SEARCH: &str = "You aren't authorized to perform the search. You need to have permissions to search for the sender of the message or for every recipient specified.";

#[tokio::test]
async fn the_services_answer_as_the_lab_does_and_only_for_the_callers_own_messages() {
    if !std::path::Path::new(OPERATOR).is_dir() {
        eprintln!("skipped: no operator files");
        return;
    }
    let s = site(Some(OPERATOR.into())).await;
    send(&s, "bob@example.test", "Bcc: carol@example.test\r\n", "report one").await;
    let alice = login(&s, "alice").await;
    let bob = login(&s, "bob").await;

    // The sender's search and report.
    let d = call(&s, &alice, SEARCH, "GetList", json!({"filter": {"Subject": "report", "Sender": "", "Recipients": ""}, "sort": {"Direction": 1, "PropertyName": "SubmittedUTCDateTime"}})).await;
    assert_eq!(d["__type"], "MessageTrackingSearchResultRowResults:ECP");
    assert_eq!(d["Cmdlets"], json!(["Search-MessageTrackingReport"]));
    assert_eq!(errors(&d), Vec::<&str>::new(), "{d}");
    let row = &d["Output"][0];
    assert_eq!(keys(row), ["FromDisplayName", "Identity", "RecipientDisplayNames", "Subject", "SubmittedDateTime", "__type"]);
    assert_eq!((row["FromDisplayName"].as_str(), row["Subject"].as_str(), row["Identity"]["DisplayName"].as_str()), (Some("Alice"), Some("report one"), Some("report one")));
    let id = row["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    assert!(id.contains(",Internal-Id=0,Sender="), "{id}");

    let d = call(&s, &alice, REPORT, "GetObject", json!({"identity": identity(&id)})).await;
    assert_eq!(errors(&d), Vec::<&str>::new(), "{d}");
    let row = &d["Output"][0];
    assert_eq!(row["__type"], "MessageTrackingReportRow:ECP");
    assert_eq!(keys(row), ["FromDisplayName", "Identity", "RecipientCounts", "RecipientDisplayNames", "RecipientStatuses", "Subject", "SubmittedDateTime", "__type"]);
    assert_eq!(row["Identity"]["DisplayName"], "Delivery Report");
    assert_eq!(row["RecipientCounts"], json!({"__type": "RecipientCounts:ECP", "Delivered": 2, "MaxRecipientsInList": 30, "Pending": 0, "Total": 2, "Transferred": 0, "Unsuccessful": 0}));
    let status = &row["RecipientStatuses"][0];
    assert_eq!(keys(status), ["Date", "DeliveryStatus", "Identity", "RecipientDisplayName", "RecipientEmail", "__type"]);
    assert_eq!(status["DeliveryStatus"], "Delivered");
    let recip = status["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    assert!(recip.starts_with(&id) && recip.contains(",Recip="), "{recip}");

    let d = call(&s, &alice, REPORT, "GetList", json!({"filter": {"Identity": id, "RecipientStatus": 99, "SearchText": "bob@example.test"}, "sort": null})).await;
    assert_eq!(d["__type"], "RecipientStatusRowResults:ECP");
    assert_eq!(d["Output"].as_array().unwrap().len(), 1, "{d}");

    let bob_line = format!("{id},Recip=bob@example.test");
    let d = call(&s, &alice, DETAILS, "GetObject", json!({"identity": identity(&bob_line)})).await;
    let row = &d["Output"][0];
    assert_eq!(keys(row), ["Events", "RecipientDisplayNameAndEmail", "__type"]);
    assert_eq!(row["RecipientDisplayNameAndEmail"], "Bob \u{200e}(bob@example.test)\u{200e}");
    let events: Vec<(i64, &str, &str, bool)> = row["Events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["TrackingEvent"].as_i64().unwrap(), e["EventTypeDescription"].as_str().unwrap(), e["EventDescription"].as_str().unwrap(), e["EventData"].is_null()))
        .collect();
    // A mailbox user has no `DetailLevel`: no event data.
    assert_eq!(events, [(7, "Submitted", "The message was submitted.", true), (3, "Delivered", "The message was successfully delivered.", true)]);
    let r = svc(&s, &alice, DETAILS, "GetObject", &json!({"identity": identity(&id)}).to_string()).await;
    assert_eq!((r.status, r.json()["Message"].as_str()), (StatusCode::INTERNAL_SERVER_ERROR, Some("Identity")));
    let d = call(&s, &alice, REPORT, "GetObject", json!({"identity": identity("garbage")})).await;
    assert_eq!(errors(&d), ["Cannot bind argument to parameter 'Identity' because it is null."]);
    assert_eq!(d["ErrorRecords"][0]["Property"], "Identity");

    // Bob, another mailbox user.
    let d = call(&s, &bob, SEARCH, "GetList", json!({"filter": {"Identity": identity("alice@example.test"), "Subject": "report"}, "sort": null})).await;
    assert_eq!((errors(&d), d["Output"].as_array().unwrap().len()), (vec![DENIED_SEARCH], 0), "{d}");
    for (path, method, body) in [
        (REPORT, "GetObject", json!({"identity": identity(&id)})),
        (REPORT, "GetList", json!({"filter": {"Identity": id}, "sort": null})),
        (DETAILS, "GetObject", json!({"identity": identity(&format!("{id},Recip=carol@example.test"))})),
    ] {
        let d = call(&s, &bob, path, method, body).await;
        assert_eq!((errors(&d), d["Output"].as_array().unwrap().len()), (vec![DENIED_SEARCH], 0), "{path} {d}");
    }
    // What Bob received from Alice shows himself only.
    let d = call(&s, &bob, SEARCH, "GetList", json!({"filter": {"Sender": "alice@example.test"}, "sort": null})).await;
    assert_eq!(d["Output"][0]["RecipientDisplayNames"], "Bob", "{d}");
    let mine = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let d = call(&s, &bob, REPORT, "GetObject", json!({"identity": identity(&mine)})).await;
    assert!(!d.to_string().to_lowercase().contains("carol"), "{d}");
    let d = call(&s, &bob, DETAILS, "GetObject", json!({"identity": identity(&format!("{mine},Recip=carol@example.test"))})).await;
    assert_eq!(errors(&d), ["Only user 'bob@example.test' is authorized to be a recipient for the RecipientPath parameter."], "{d}");

    // The mailbox picker of the administrators' page is not for a mailbox user (lab).
    let r = svc(&s, &bob, PICKER, "GetList", "{\"filter\":{},\"sort\":null}").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body());
}

async fn page(s: &Site, u: &User, id: &str) -> (StatusCode, String) {
    let query: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
    let r = run(ex_ecp::handle(s.state.clone(), request("GET", &format!("/ecp/PersonalSettings/DeliveryReportDetail.aspx?id={query}"), &[("cookie", &u.cookies)], Vec::new()))).await;
    (r.status, r.body())
}

const SUBMITTED: &str = "<span>The message was submitted.</span>";

#[tokio::test]
async fn the_report_detail_page_has_the_access_checks_of_the_service_and_encodes_what_was_logged() {
    if !std::path::Path::new(OPERATOR).is_dir() {
        eprintln!("skipped: no operator files");
        return;
    }
    let s = site(Some(OPERATOR.into())).await;
    let hash = ex_auth::hash_password("secret");
    s.state.store.create_account("mallory@example.test", "<img src=x onerror=alert(1)></script>", Some(&hash)).await.unwrap();
    send(&s, "bob@example.test, mallory@example.test", "", "paged").await;
    let (alice, bob) = (login(&s, "alice").await, login(&s, "bob").await);
    let d = call(&s, &alice, SEARCH, "GetList", json!({"filter": {"Subject": "paged"}, "sort": null})).await;
    let id = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();

    let (status, body) = page(&s, &alice, &format!("{id},Recip=bob@example.test")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("deliveryReptDetailsView") && body.contains(SUBMITTED) && body.contains("<span>Delivered</span>"), "{body}");

    // A logged display name is never markup, in the page or in its script.
    let (_, body) = page(&s, &alice, &format!("{id},Recip=mallory@example.test")).await;
    assert!(body.contains(SUBMITTED), "{body}");
    assert!(!body.contains("<img src=x") && !body.contains("alert(1)></script>"), "{body}");

    // Another user's report id, and forged ones: no events, and nothing of the message.
    let carol_guid = {
        let carol = login(&s, "carol").await;
        send(&s, "carol@example.test", "", "for carol").await;
        let d = call(&s, &carol, SEARCH, "GetList", json!({"filter": {"Sender": "alice@example.test"}, "sort": null})).await;
        let mine = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
        mine.split("Recipient=").nth(1).unwrap().split(',').next().unwrap().to_owned()
    };
    let guid = id.split("Sender=").nth(1).unwrap().split(',').next().unwrap();
    for (user, forged) in [
        (&bob, format!("{id},Recip=mallory@example.test")),
        (&alice, format!("{},Recip=bob@example.test", id.replace(guid, &carol_guid))),
        (&alice, format!("{},Recip=bob@example.test", id.replace("paged", "other"))),
        (&alice, "</script><script>alert(2)</script>,Recip=bob@example.test".to_owned()),
    ] {
        let (status, body) = page(&s, user, &forged).await;
        assert_eq!(status, StatusCode::OK, "{forged}: {body}");
        assert!(!body.contains(SUBMITTED) && !body.contains("deliveryReptDetailsView") && !body.contains("</script><script>alert"), "{forged}: {body}");
    }
}

async fn get(s: &Site, u: &User, path: &str) -> (StatusCode, String) {
    let r = run(ex_ecp::handle(s.state.clone(), request("GET", path, &[("cookie", &u.cookies)], Vec::new()))).await;
    (r.status, r.body())
}

fn encoded(v: &str) -> String {
    form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// The text between `start` and `end` after it.
fn between<'a>(body: &'a str, start: &str, end: &str) -> &'a str {
    body.split_once(start).unwrap_or_else(|| panic!("no {start}: {body}")).1.split_once(end).unwrap().0
}

/// The page without its script elements: the markup (a script string cannot end its element, `</` being escaped).
fn markup_of(body: &str) -> String {
    let mut parts = body.split("<script");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for p in parts {
        out.push_str(p.split_once("</script>").map_or("", |(_, rest)| rest));
    }
    out
}

/// The `GetObject` answer the report page carries in its `PropertyPage` descriptor.
fn json_results(body: &str) -> Value {
    let at = body.find("\"JsonResults\":").unwrap_or_else(|| panic!("no results: {body}")) + "\"JsonResults\":".len();
    let text: String = serde_json::Deserializer::from_str(&body[at..]).into_iter().next().unwrap().unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn the_pages_send_search_report_and_detail_for_a_user_and_an_administrator() {
    if !std::path::Path::new(OPERATOR).is_dir() {
        eprintln!("skipped: no operator files");
        return;
    }
    let s = site(Some(OPERATOR.into())).await;
    let hash = ex_auth::hash_password("secret");
    s.state.store.create_account("admin@example.test", "Admin", Some(&hash)).await.unwrap();
    s.state.store.create_account("mallory@example.test", "<img src=x onerror=alert(1)></script>", Some(&hash)).await.unwrap();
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
    let args: Vec<String> = ["Add-RoleGroupMember", "Organization Management", "-Member", "admin@example.test"].iter().map(|s| (*s).to_owned()).collect();
    ex_directory::shell::run(&s.state.store, &env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    send(&s, "bob@example.test, mallory@example.test", "", "walk <b>").await;
    let (alice, bob, admin) = (login(&s, "alice").await, login(&s, "bob").await, login(&s, "admin").await);

    // The user's search page and its service call.
    let (status, slab) = get(&s, &alice, "/ecp/Organize/DeliveryReports.slab").await;
    assert_eq!(status, StatusCode::OK, "{slab}");
    assert!(slab.contains("$create(DeliveryReportsSlab, ") && slab.contains("../PersonalSettings/DeliveryReport.aspx") && !slab.contains("pickerMailboxToSearch"), "{slab}");
    let d = call(&s, &alice, SEARCH, "GetList", json!({"filter": {"Sender": "", "Recipients": "", "Subject": "walk"}, "sort": {"Direction": 1, "PropertyName": "SubmittedUTCDateTime"}})).await;
    let id = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();

    // The report the search opens, its recipient list and the detail.
    let (status, page) = get(&s, &alice, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?id={}", encoded(&id))).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page.contains("$create(DeliveryReportSummary, ") && page.contains("\"IsOWA\":true") && page.contains(&format!("\"DeliveryReportUrl\":\"https://{HOST}/ecp/PersonalSettings/DeliveryReport.aspx\"")), "{page}");
    assert!(page.contains("$create(ToolBar, ") && !page.contains("<img src=x") && !page.contains("alert(1)></script>") && !page.contains("walk <b></"), "{page}");
    assert_eq!(json_results(&page)["Output"][0]["RecipientCounts"]["Total"], 2, "{page}");
    let report: String = serde_json::from_str(between(&page, "\"Identity\":new StaticBinding(", "),\"RecipientStatus\"")).unwrap();
    assert_eq!(report, id);
    let d = call(&s, &alice, REPORT, "GetList", json!({"filter": {"Identity": report, "RecipientStatus": 99, "Recipients": ""}, "sort": {"Direction": 0, "PropertyName": "RecipientDeliveryStatus"}})).await;
    let line = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let (status, detail) = get(&s, &alice, &format!("/ecp/PersonalSettings/DeliveryReportDetail.aspx?id={}", encoded(&line))).await;
    assert!(status == StatusCode::OK && detail.contains(SUBMITTED) && !detail.contains("<img src=x"), "{detail}");

    // `isowa=n`: a `mailto:` command and the URL carries it on.
    let (_, page) = get(&s, &alice, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?id={}&isowa=n", encoded(&id))).await;
    assert!(page.contains("mailto:?subject={0}") && page.contains("DeliveryReport.aspx?isowa=n") && !page.contains("\"IsOWA\""), "{page}");

    // Query values are never markup.
    let evil = encoded("\"><script>alert(3)</script>");
    let (_, page) = get(&s, &alice, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?id={}&HelpId={evil}&isowa={evil}", encoded(&id))).await;
    assert!(!page.contains("alert(3)</script>") && !markup_of(&page).contains("<script>alert(3)"), "{page}");
    let (_, page) = get(&s, &alice, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?id={evil}&HelpId={evil}")).await;
    assert!(!page.contains("alert(3)</script>") && !markup_of(&page).contains("<script>alert(3)") && !page.contains("walk"), "{page}");

    // Another user's report id: an error answer, nothing of the message.
    let (status, page) = get(&s, &bob, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?id={}", encoded(&id))).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let results = json_results(&page);
    assert_eq!((errors(&results), results["Output"].as_array().unwrap().len()), (vec![DENIED_SEARCH], 0), "{results}");
    assert!(!page.contains("walk &lt;") && !page.contains("Alice"), "{page}");

    // The administrator's search of another mailbox (the picker's answer), and the report with its help id.
    let (status, slab) = get(&s, &admin, "/ecp/Reporting/DeliveryReports.slab").await;
    assert_eq!(status, StatusCode::OK, "{slab}");
    assert!(slab.contains("\"MailboxPicker\":") && slab.contains("DeliveryReport.aspx?HelpId=AdminDeliveryStatus"), "{slab}");
    let d = call(&s, &admin, PICKER, "GetList", json!({"filter": {"SearchText": "Alice"}, "sort": null})).await;
    let mailbox = d["Output"][0].clone();
    // the fields of the lab's picker answer (`dr-admin-picker.body`)
    assert_eq!(keys(&mailbox), ["Alias", "DisplayName", "DistinguishedName", "IconAltText", "Identity", "PrimarySmtpAddress", "RecipientType", "SpriteId", "__type"]);
    let d = call(&s, &admin, SEARCH, "GetList", json!({"filter": {"Identity": mailbox["Identity"], "Sender": "", "Recipients": "", "Subject": "walk"}, "sort": null})).await;
    assert_eq!(errors(&d), Vec::<&str>::new(), "{d}");
    let id = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let (status, page) = get(&s, &admin, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?HelpId=AdminDeliveryStatus&id={}", encoded(&id))).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(errors(&json_results(&page)), Vec::<&str>::new(), "{page}");
    // an administrator's events carry the event data (lab: `dr-admin-details.body`); a mailbox that does not exist is named
    let d = call(&s, &admin, DETAILS, "GetObject", json!({"identity": identity(&format!("{id},Recip=bob@example.test"))})).await;
    assert_eq!(d["Output"][0]["Events"][0]["EventData"], json!([HOST]), "{d}");
    let d = call(&s, &admin, SEARCH, "GetList", json!({"filter": {"Identity": identity("fd86d63d-2cc2-4ea1-9707-8f89dbb031fd")}, "sort": null})).await;
    assert_eq!(errors(&d), ["The operation couldn't be performed because 'fd86d63d-2cc2-4ea1-9707-8f89dbb031fd' couldn't be found."], "{d}");
    assert!(d["ErrorRecords"][0]["HelpUrl"].as_str().is_some_and(|u| u.ends_with("e=ms.exch.err.Ex43C0AC&l=0")), "{d}");

    // The navigation: the user's options and the administrator's mail flow have the node, each its own page.
    let (_, start) = get(&s, &alice, "/ecp/?rfr=owa&topnav=0").await;
    assert!(start.contains("Organize\\/DeliveryReports.slab") && !start.contains("Reporting\\/DeliveryReports.slab"), "{start}");
    let (_, start) = get(&s, &admin, "/ecp/?topnav=0").await;
    assert!(start.contains("Reporting\\/DeliveryReports.slab"), "{start}");

    // The administrators' page is not for a mailbox user.
    let (_, slab) = get(&s, &bob, "/ecp/Reporting/DeliveryReports.slab").await;
    assert!(!slab.contains("$create(DeliveryReportsSlab"), "{slab}");
}

/// The member names of a JSON answer in the order they are first written.
fn member_order(body: &str) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    let mut parts = body.split('"');
    parts.next();
    // every string: a member name when a colon follows it (no escaped quote occurs in these answers)
    while let (Some(text), Some(after)) = (parts.next(), parts.next()) {
        if after.starts_with(':') && !names.contains(&text) {
            names.push(text);
        }
    }
    names
}

/// The administrator's service calls and the mailbox picker write the members of the lab's answers, in their order
/// (`dr-admin-*.body`: values are the lab's own messages and are not compared).
#[tokio::test]
async fn the_administrators_answers_have_the_members_of_the_lab_answers() {
    let lab = |name: &str| std::fs::read_to_string(format!("/srv/exchange/analysis/raw/ecp-captures/dr-admin-{name}.body")).ok();
    if lab("search").is_none() {
        eprintln!("skipped: no lab captures");
        return;
    }
    let s = site(None).await;
    let hash = ex_auth::hash_password("secret");
    s.state.store.create_account("admin@example.test", "Admin", Some(&hash)).await.unwrap();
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
    let args: Vec<String> = ["Add-RoleGroupMember", "Organization Management", "-Member", "admin@example.test"].iter().map(|s| (*s).to_owned()).collect();
    ex_directory::shell::run(&s.state.store, &env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    send(&s, "bob@example.test", "", "members").await;
    let admin = login(&s, "admin").await;
    let raw = |path: &'static str, method: &'static str, body: Value| {
        let (s, admin) = (&s, &admin);
        async move { svc(s, admin, path, method, &body.to_string()).await.body() }
    };

    let picker = raw(PICKER, "GetList", json!({"filter": {"SearchText": "Alice"}, "sort": null})).await;
    assert_eq!(member_order(&picker), member_order(&lab("picker").unwrap()), "{picker}");
    let mailbox = serde_json::from_str::<Value>(&picker).unwrap()["d"]["Output"][0]["Identity"].clone();
    let search = raw(SEARCH, "GetList", json!({"filter": {"Identity": mailbox, "Sender": "", "Recipients": "", "Subject": ""}, "sort": null})).await;
    assert_eq!(member_order(&search), member_order(&lab("search").unwrap()), "{search}");
    let id = serde_json::from_str::<Value>(&search).unwrap()["d"]["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
    let none = raw(SEARCH, "GetList", json!({"filter": {"Identity": identity("fd86d63d-2cc2-4ea1-9707-8f89dbb031fd")}, "sort": null})).await;
    assert_eq!(member_order(&none), member_order(&lab("searchnomailbox").unwrap()), "{none}");
    let list = raw(REPORT, "GetList", json!({"filter": {"Identity": id, "RecipientStatus": 99}, "sort": null})).await;
    assert_eq!(member_order(&list), member_order(&lab("list").unwrap()), "{list}");
    let object = raw(REPORT, "GetObject", json!({"identity": identity(&id)})).await;
    assert_eq!(member_order(&object), member_order(&lab("object").unwrap()), "{object}");
    let details = raw(DETAILS, "GetObject", json!({"identity": identity(&format!("{id},Recip=bob@example.test"))})).await;
    assert_eq!(member_order(&details), member_order(&lab("details").unwrap()), "{details}");
}

const MAIL: &str = "/ecp/PersonalSettings/MailMessage.svc";

#[tokio::test]
async fn email_this_report_creates_a_draft_in_the_callers_own_drafts_only() {
    let s = site(None).await;
    let store = &s.state.store;
    let (alice, bob) = (login(&s, "alice").await, login(&s, "bob").await);
    let drafts = |a: &str| {
        let (store, a) = (store.clone(), a.to_owned());
        async move {
            let account = store.account_by_address(&a).await.unwrap().unwrap();
            let folder = store.folder_by_role(account.id, FolderRole::Drafts).await.unwrap();
            store.items(account.id, folder.id).await.unwrap()
        }
    };
    let html = "<p>See <a href=\"x\">&lt;report&gt;</a></p>";
    let d = call(&s, &alice, MAIL, "NewObject", json!({"properties": {"Subject": "Delivery Report for bob\r\nBcc: x@evil.test", "Body": html, "BodyFormat": 2, "Mailbox": "bob@example.test", "Identity": "bob@example.test"}})).await;
    assert_eq!(errors(&d), Vec::<&str>::new(), "{d}");
    assert_eq!(keys(&d["Output"][0]), ["Body", "BodyFormat", "Identity", "Subject", "__type"], "{d}");
    assert_eq!(d["Output"][0]["BodyFormat"], 2, "{d}");
    let (mine, theirs) = (drafts("alice@example.test").await, drafts("bob@example.test").await);
    assert_eq!((mine.len(), theirs.len()), (1, 0), "{d}");
    assert!(mine[0].flags.contains(Flags::DRAFT));
    let raw = store.blobs().get(mine[0].blob.as_deref().unwrap()).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(text.to_ascii_lowercase().contains("content-type: text/html") && !text.contains("\r\nBcc:"), "{text}");

    // The identity is a store id: base64 of the length, the entry id and `StoreObjectType.Message`.
    let id = BASE64.decode(d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap()).unwrap();
    assert_eq!((id.len(), id[0], id[47]), (48, 46, 9));

    // The subject's limit, empty values and a request without properties.
    let d = call(&s, &bob, MAIL, "NewObject", json!({"properties": {"Subject": "s".repeat(256)}})).await;
    assert_eq!(errors(&d), ["The length of the property is too long. The maximum length is 255 and the length of the value provided is 256."], "{d}");
    let d = call(&s, &bob, MAIL, "NewObject", json!({"properties": {"Body": ""}})).await;
    assert!(errors(&d)[0].contains("parameter 'Body'"), "{d}");
    let d = call(&s, &bob, MAIL, "NewObject", json!({"properties": {}})).await;
    assert_eq!(d["Warnings"], json!(["An empty message will be created in the Drafts folder as no subject or message body was specified."]), "{d}");
    assert_eq!(drafts("bob@example.test").await.len(), 1);
    assert_eq!(drafts("alice@example.test").await.len(), 1);
}

/// The environment of the cmdlet shell of this server.
async fn shell(s: &Site, args: &[&str]) {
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
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut err = Vec::new();
    ex_directory::shell::run(&s.state.store, &env, &args, &mut Vec::new(), &mut err).await.unwrap();
}

/// `AddEditGroupLink`: under the expansion of a group, a link to edit it, for its owner (the roles the method asks for are read scopes,
/// which the default role assignment policy's reach).
#[tokio::test]
async fn the_detail_of_an_expanded_group_links_to_its_editing_for_its_owner_only() {
    if !std::path::Path::new(OPERATOR).is_dir() {
        eprintln!("skipped: no operator files");
        return;
    }
    let s = site(Some(OPERATOR.into())).await;
    shell(&s, &["New-DistributionGroup", "-Name", "ZZdrMine", "-ManagedBy", "alice", "-Members", "bob"]).await;
    shell(&s, &["New-DistributionGroup", "-Name", "ZZdrOther", "-ManagedBy", "bob", "-Members", "bob"]).await;
    send(&s, "zzdrmine@example.test", "", "mine").await;
    send(&s, "zzdrother@example.test", "", "other").await;
    let alice = login(&s, "alice").await;
    let page = |subject: &'static str| {
        let (s, alice) = (&s, &alice);
        async move {
            let d = call(s, alice, SEARCH, "GetList", json!({"filter": {"Subject": subject}, "sort": null})).await;
            let id = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
            let d = call(s, alice, REPORT, "GetList", json!({"filter": {"Identity": id, "RecipientStatus": 99}, "sort": null})).await;
            let line = d["Output"][0]["Identity"]["RawIdentity"].as_str().unwrap().to_owned();
            let (status, body) = get(s, alice, &format!("/ecp/PersonalSettings/DeliveryReportDetail.aspx?id={}", encoded(&line))).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }
    };
    let link = "../MyGroups/EditDistributionGroup.aspx?id=";
    let (mine, other) = (page("mine").await, page("other").await);
    assert!(mine.contains("was expanded") && markup_of(&mine).contains(link), "{mine}");
    assert!(other.contains("was expanded") && !other.contains(link), "{other}");
}

/// `Properties.OnPreRender` without an `id` (`UrlRequiresId`), and `DeliveryReportProperties.OnLoad`'s search by `MsgId`
/// and `Mbx`: a search that gives nothing leaves the page with the panel hidden and nothing of anybody's message on it.
#[tokio::test]
async fn the_report_page_without_an_id_needs_the_message_and_mailbox() {
    if !std::path::Path::new(OPERATOR).is_dir() {
        eprintln!("skipped: no operator files");
        return;
    }
    let s = site(Some(OPERATOR.into())).await;
    send(&s, "bob@example.test", "", "zzsecretsubject").await;
    let alice = login(&s, "alice").await;
    for page in ["DeliveryReport.aspx", "DeliveryReport.aspx?MsgId=abc", "DeliveryReport.aspx?Mbx=alice%40example.test", "DeliveryReportDetail.aspx"] {
        let (status, body) = get(&s, &alice, &format!("/ecp/PersonalSettings/{page}")).await;
        assert!(status == StatusCode::BAD_REQUEST || body.contains("badqueryparameter"), "{page} {status}");
    }
    for mailbox in ["alice%40example.test", "bob%40example.test"] {
        let (status, body) = get(&s, &alice, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?MsgId=%3Cmine%40example.test%3E&Mbx={mailbox}&recip=%3Cscript%3E")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let markup = markup_of(&body);
        assert!(body.contains("MessageTrackingSearchResultRowResults") && !markup.contains("wrapperPanel") && !body.contains("zzsecretsubject"), "{body}");
        assert!(!body.contains("ObjectIdentity") && !body.contains("<script>\""), "{body}");
    }
}

/// The `MsgId` Outlook puts in the jump-off address: the item's MAPI entry id in base64.
async fn entry_id(s: &Site, address: &str, item: &ex_store::Item) -> String {
    let account = s.state.store.account_by_address(address).await.unwrap().unwrap();
    let identity = ex_rules::ids::MailboxIdentity::new(account.id, &account.primary_address, "", HOST);
    BASE64.encode(identity.message_entry_id(ex_rules::ids::fid_for_folder_row(item.folder_id), ex_rules::ids::mid_for_item_row(item.id)))
}

async fn file(s: &Site, address: &str, role: FolderRole, raw: &str) -> ex_store::Item {
    let account = s.state.store.account_by_address(address).await.unwrap().unwrap();
    let folder = s.state.store.folder_by_role(account.id, role).await.unwrap();
    s.state.store.append_message(account.id, folder.id, raw.as_bytes(), Flags::default(), &[], None).await.unwrap()
}

/// `SearchMessageTrackingReport.SetSenderAndMessageId`: the jump-off from a sent or received item, and no other
/// mailbox's item through it.
#[tokio::test]
async fn the_jump_off_reads_only_an_item_of_the_searched_mailbox() {
    if !std::path::Path::new(OPERATOR).is_dir() {
        eprintln!("skipped: no operator files");
        return;
    }
    let s = site(Some(OPERATOR.into())).await;
    send(&s, "bob@example.test", "", "jumped").await;
    let raw = "From: alice@example.test\r\nTo: bob@example.test\r\nSubject: jumped\r\nMessage-ID: <jumped@example.test>\r\n\r\nx\r\n";
    let sent = file(&s, "alice@example.test", FolderRole::SentItems, raw).await;
    let got = file(&s, "bob@example.test", FolderRole::Inbox, raw).await;
    let (sent_id, got_id) = (entry_id(&s, "alice@example.test", &sent).await, entry_id(&s, "bob@example.test", &got).await);
    let (alice, bob) = (login(&s, "alice").await, login(&s, "bob").await);
    let search = |mailbox: &str, entry: &str| json!({"filter": {"Identity": identity(mailbox), "MessageEntryId": entry}, "sort": null});

    for (user, mailbox, entry) in [(&alice, "alice@example.test", &sent_id), (&bob, "bob@example.test", &got_id)] {
        let d = call(&s, user, SEARCH, "GetList", search(mailbox, entry)).await;
        assert_eq!(errors(&d), Vec::<&str>::new(), "{d}");
        assert_eq!((d["Output"].as_array().unwrap().len(), d["Output"][0]["Subject"].as_str()), (1, Some("jumped")), "{d}");
    }

    const BROKEN: &str = "Can't track this message because of an error. Please contact your email admin for assistance.";
    for (user, mailbox, entry, error) in [
        (&bob, "alice@example.test", &sent_id, DENIED_SEARCH),
        (&bob, "bob@example.test", &sent_id, BROKEN),
        (&alice, "alice@example.test", &got_id, BROKEN),
        (&alice, "alice@example.test", &"not base64!".to_owned(), "The specified message identity is invalid."),
        (&alice, "alice@example.test", &BASE64.encode([0u8; 70]), "The specified message identity is invalid."),
    ] {
        let d = call(&s, user, SEARCH, "GetList", search(mailbox, entry)).await;
        assert_eq!((errors(&d), d["Output"].as_array().unwrap().len()), (vec![error], 0), "{mailbox} {d}");
    }
    // Another mailbox's row under the searched mailbox's own identity finds nothing either.
    let forged = file(&s, "bob@example.test", FolderRole::Inbox, raw).await;
    let entry = entry_id(&s, "alice@example.test", &forged).await;
    let d = call(&s, &alice, SEARCH, "GetList", search("alice@example.test", &entry)).await;
    assert_eq!(errors(&d), [BROKEN], "{d}");

    // `HandleZeroResultsFromJumpOffPoint`: an item the log has nothing of.
    let unlogged = file(&s, "alice@example.test", FolderRole::SentItems, &raw.replace("<jumped@", "<unlogged@")).await;
    let entry = entry_id(&s, "alice@example.test", &unlogged).await;
    let d = call(&s, &alice, SEARCH, "GetList", search("alice@example.test", &entry)).await;
    assert_eq!(errors(&d), ["Delivery report information for this message isn't available."], "{d}");

    // The page Outlook opens (`Properties.OnPreRender` without an `id`).
    let query: String = form_urlencoded::byte_serialize(sent_id.as_bytes()).collect();
    let (status, body) = get(&s, &alice, &format!("/ecp/PersonalSettings/DeliveryReport.aspx?rfr=olk&exsvurl=1&IsOWA=0&MsgID={query}&Mbx=alice%40example.test")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("ObjectIdentity") && markup_of(&body).contains("wrapperPanel"), "{body}");
}
