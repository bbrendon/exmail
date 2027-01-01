//! HTTP-level tests of `/ecp` through the real handler with a temp-dir store: the logon redirect, the canary (header,
//! URL, form), the JSON faults, static files and error pages. Expected values come from the lab captures in
//! `analysis/live/ecp/` (see `analysis/95-ecp-plan.md` section 8).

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

struct Env {
    state: AppState,
    /// Keeps the store and the client files alive.
    _dir: tempfile::TempDir,
    cookies: String,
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
    fn set_cookie(&self, name: &str) -> Option<String> {
        self.set_cookies().into_iter().find(|c| c.starts_with(&format!("{name}=")))
    }
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ecp = dir.path().join("ecp");
    std::fs::create_dir_all(ecp.join("Current/scripts")).unwrap();
    std::fs::create_dir_all(ecp.join("Current/themes/default")).unwrap();
    std::fs::create_dir_all(ecp.join("15.2.2562.57/themes/default")).unwrap();
    std::fs::create_dir_all(ecp.join("DDI")).unwrap();
    std::fs::write(ecp.join("Current/scripts/common.js"), "var a = 1;\n".repeat(200)).unwrap();
    std::fs::write(ecp.join("Current/themes/default/main_default.css"), "body{}\n").unwrap();
    std::fs::write(ecp.join("Current/themes/default/o365icons.woff"), "woff").unwrap();
    std::fs::write(ecp.join("15.2.2562.57/themes/default/clear1x1.gif"), "GIF89a").unwrap();
    std::fs::write(ecp.join("Current/scripts/web.config"), "<configuration/>").unwrap();
    std::fs::create_dir_all(ecp.join("fonts/5.27.1")).unwrap();
    std::fs::write(ecp.join("fonts/5.27.1/SegoeUI-Regular.ttf"), "ttf").unwrap();
    std::fs::write(ecp.join("fonts/5.27.1/web.config"), "<configuration/>").unwrap();
    std::fs::write(ecp.join("Current/scripts/page.aspx"), "x").unwrap();
    std::fs::write(ecp.join("DDI/DDIService.svc"), "x").unwrap();
    std::fs::create_dir_all(ecp.join("Other")).unwrap();
    std::fs::write(ecp.join("Other/Other.svc"), "x").unwrap();
    std::fs::write(ecp.join("web.config"), "<configuration/>").unwrap();
    std::fs::write(ecp.join("Mailboxes.slab"), "x").unwrap();
    std::fs::write(ecp.join("secret.js"), "outside").unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n",
        dir.path(),
        ecp
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    store.create_account("alice@example.test", "Alice", Some(&hash)).await.unwrap();
    let state = AppState { config: Arc::new(config), store, tls: None };
    let mut e = Env { state, _dir: dir, cookies: String::new() };
    // The forms logon of OWA, as a browser does it before opening /ecp/.
    let body = "destination=%2Fecp%2F&flags=4&username=alice%40example.test&password=secret&forcedownlevel=0";
    let r = owa(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], body).await;
    assert_eq!(r.status, StatusCode::FOUND);
    e.cookies = r.set_cookies().iter().filter_map(|c| c.split(';').next()).filter(|c| !c.ends_with('=')).collect::<Vec<_>>().join("; ");
    e
}

async fn run(h: impl std::future::Future<Output = axum::response::Response>) -> Resp {
    let (parts, body) = h.await.into_parts();
    Resp { status: parts.status, headers: parts.headers, bytes: axum::body::to_bytes(body, 64 << 20).await.unwrap().to_vec() }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request {
    let mut b = Request::builder().method(method).uri(path).header("host", HOST);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

async fn owa(e: &Env, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    run(ex_owa::handle(e.state.clone(), request(method, path, headers, body.as_bytes().to_vec()))).await
}

/// A request to `/ecp` with the logon cookies (and `extra` cookies).
async fn ecp(e: &Env, method: &str, path: &str, extra: &[(&str, &str)], body: &[u8], cookies: &str) -> Resp {
    let mut h: Vec<(&str, &str)> = extra.to_vec();
    h.push(("cookie", cookies));
    run(ex_ecp::handle(e.state.clone(), request(method, path, &h, body.to_vec()))).await
}

async fn get(e: &Env, path: &str) -> Resp {
    ecp(e, "GET", path, &[], b"", &e.cookies).await
}

/// The canary the server hands out with the first page request.
async fn canary(e: &Env) -> String {
    let r = get(e, "/ecp/error.aspx?cause=unexpected").await;
    let c = r.set_cookie("msExchEcpCanary").expect("canary cookie on the first request");
    c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned()
}

// ----- front end: logon

#[tokio::test]
async fn without_a_logon_everything_is_the_logon_redirect() {
    let e = env().await;
    for path in ["/ecp/", "/ecp/?rfr=owa", "/ecp/Current/scripts/common.js", "/ecp/error.aspx?cause=noroles", "/ecp/0_auth.img"] {
        let r = ecp(&e, "GET", path, &[], b"", "").await;
        assert_eq!(r.status, StatusCode::FOUND, "{path}");
        let want = format!("https://{HOST}/owa/auth/logon.aspx?url=");
        assert!(r.h("location").starts_with(&want) && r.h("location").ends_with("&reason=0"), "{path}: {}", r.h("location"));
        assert!(r.set_cookie("msExchEcpCanary").is_none());
    }
    // Lab: GET /ecp/ -> url=https%3a%2f%2f<host>%2fecp%2f&reason=0 (lower-case escapes).
    let r = ecp(&e, "GET", "/ecp/", &[], b"", "").await;
    assert_eq!(r.h("location"), format!("https://{HOST}/owa/auth/logon.aspx?url=https%3a%2f%2f{HOST}%2fecp%2f&reason=0"));
    // A post without a logon is 440, not a redirect.
    let r = ecp(&e, "POST", "/ecp/DDI/DDIService.svc/GetList?schema=AcceptedDomains", &[("content-type", JSON)], b"{}", "").await;
    assert_eq!(r.status.as_u16(), 440);
    // A forged session is the same as none.
    let r = ecp(&e, "GET", "/ecp/", &[], b"", "cadata=x; cadataTTL=y; cadataSig=z").await;
    assert_eq!(r.status, StatusCode::FOUND);
}

// ----- canary cookie

#[tokio::test]
async fn canary_cookie_is_issued_once_with_the_lab_attributes() {
    let e = env().await;
    let r = get(&e, "/ecp/error.aspx?cause=badrequest").await;
    let c = r.set_cookie("msExchEcpCanary").unwrap();
    assert!(c.ends_with("; path=/ecp;SameSite=None; secure"), "{c}");
    assert!(!c.to_ascii_lowercase().contains("httponly"));
    let value = c.split(';').next().unwrap().trim_start_matches("msExchEcpCanary=").to_owned();
    // A valid cookie is not sent again; an invalid or foreign one is replaced.
    let again = ecp(&e, "GET", "/ecp/error.aspx?cause=badrequest", &[], b"", &format!("{}; msExchEcpCanary={value}", e.cookies)).await;
    assert!(again.set_cookie("msExchEcpCanary").is_none());
    let bad = ecp(&e, "GET", "/ecp/error.aspx?cause=badrequest", &[], b"", &format!("{}; msExchEcpCanary=garbage", e.cookies)).await;
    assert!(bad.set_cookie("msExchEcpCanary").is_some());
    // Static files and logoff: static files renew too, logoff skips it.
    assert!(get(&e, "/ecp/Current/scripts/common.js").await.set_cookie("msExchEcpCanary").is_some());
    assert!(get(&e, "/ecp/logoff.aspx").await.set_cookie("msExchEcpCanary").is_none());
}

// ----- canary on web service posts

const WATSON: &str = "/ecp/Performance/ClientPerformance.svc/ReportWatson";

async fn post(e: &Env, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Resp {
    ecp(e, "POST", path, headers, body, &e.cookies).await
}

#[tokio::test]
async fn canary_is_found_in_header_then_url_then_form() {
    let e = env().await;
    let c = canary(&e).await;
    let j = ("content-type", JSON);
    let ok = |r: &Resp| assert!(r.status == StatusCode::OK && r.body() == "{\"d\":\"OK\"}", "{} {}", r.status, r.body());
    // Header.
    ok(&post(&e, WATSON, &[j, ("msExchEcpCanary", &c)], b"{}").await);
    // URL.
    ok(&post(&e, &format!("{WATSON}?msExchEcpCanary={c}"), &[j], b"{}").await);
    // A bad header with a good URL value is accepted, and the other way round (lab pairs c-bad-hdr-good-url, c-good-hdr-bad-url).
    ok(&post(&e, &format!("{WATSON}?msExchEcpCanary={c}"), &[j, ("msExchEcpCanary", "bad")], b"{}").await);
    ok(&post(&e, &format!("{WATSON}?msExchEcpCanary=bad"), &[j, ("msExchEcpCanary", &c)], b"{}").await);
    // Form: the canary passes, then WCF refuses the content type (not the canary fault).
    let r = post(&e, WATSON, &[("content-type", FORM)], format!("msExchEcpCanary={c}").as_bytes()).await;
    assert_eq!(r.status.as_u16(), 500);
    assert!(r.body().contains("unexpected message format 'Raw'") && !r.body().contains("JsonFaultDetail"), "{}", r.body());
    assert_eq!(r.h("x-ecp-error"), "System.InvalidOperationException");
    // A missing, empty, bad or foreign canary is the fault; an empty URL value ends the search (no form fallback).
    for path in [WATSON.to_owned(), format!("{WATSON}?msExchEcpCanary="), format!("{WATSON}?msExchEcpCanary={}", &c[..20]), format!("{WATSON}?msExchEcpCanary=bad")] {
        let r = post(&e, &path, &[j], b"{}").await;
        assert_eq!(r.status.as_u16(), 500, "{path}");
        assert!(r.body().contains("\"JsonFaultDetail:ECP\"") || r.body().contains("JsonFaultDetail:ECP"), "{path}: {}", r.body());
    }
    let r = post(&e, &format!("{WATSON}?msExchEcpCanary="), &[("content-type", FORM)], format!("msExchEcpCanary={c}").as_bytes()).await;
    assert!(r.body().contains("JsonFaultDetail:ECP"));
}

#[tokio::test]
async fn bad_canary_fault_has_the_lab_shape() {
    let e = env().await;
    let r = post(&e, "/ecp/DDI/DDIService.svc/GetList?schema=AcceptedDomains&msExchEcpCanary=bad", &[("content-type", JSON)], b"{}").await;
    // Lab c-none: 500, jsonerror, X-ECP-ERROR, application/json, no cookies besides the proxy's.
    assert_eq!(r.status.as_u16(), 500);
    assert_eq!(r.h("jsonerror"), "true");
    assert_eq!(r.h("x-ecp-error"), "System.ServiceModel.FaultException");
    assert_eq!(r.h("content-type"), "application/json; charset=utf-8");
    assert_eq!(r.h("x-ua-compatible"), "IE=10");
    let lab: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../analysis/live/ecp/bodies/c-none.json")).unwrap()).unwrap();
    let got: serde_json::Value = serde_json::from_slice(&r.bytes).unwrap();
    assert_eq!(got["__type"], lab["__type"]);
    assert_eq!(got["Message"], lab["Message"]);
    assert_eq!(got["ExceptionType"], lab["ExceptionType"]);
    assert_eq!(got["ExceptionDetail"]["__type"], lab["ExceptionDetail"]["__type"]);
    assert_eq!(got["ExceptionDetail"]["Type"], lab["ExceptionDetail"]["Type"]);
    // The canary is checked before the body is parsed (lab `c-bad-badcan-nojson`): bad JSON with a bad canary is the canary fault.
    let r = post(&e, "/ecp/DDI/DDIService.svc/GetList?msExchEcpCanary=bad", &[("content-type", JSON)], b"{bad").await;
    assert!(r.body().contains("Try deleting the cookies"));
}

#[tokio::test]
async fn services_default_deny_and_unknown_services() {
    let e = env().await;
    let c = canary(&e).await;
    let u = |p: &str| format!("{p}?schema=AcceptedDomains&msExchEcpCanary={c}");
    // A service the client files have but exmail does not implement: access-denied fault, never data.
    let r = post(&e, &u("/ecp/Other/Other.svc/GetList"), &[("content-type", JSON)], b"{}").await;
    assert_eq!(r.status.as_u16(), 500);
    assert!(r.body().contains("You don't have permission to open this page."), "{}", r.body());
    // The DDI service is implemented: a schema the operator's files do not have is the lab's SchemaNotExistException.
    let r = post(&e, &u("/ecp/DDI/DDIService.svc/GetList"), &[("content-type", JSON)], b"{}").await;
    assert_eq!(r.status.as_u16(), 500);
    assert_eq!(r.h("x-ecp-error"), "servicenotexist");
    // Not a service at all: IIS's empty 404 (lab `v-nosuch-svc`).
    let r = post(&e, &u("/ecp/Nope/Nope.svc/GetList"), &[("content-type", JSON)], b"{}").await;
    assert_eq!((r.status.as_u16(), r.bytes.len()), (404, 0));
    // A GET of a service is a 404 whatever the canary (lab `c-get-svc`).
    assert_eq!(get(&e, &u("/ecp/DDI/DDIService.svc/GetList")).await.status.as_u16(), 404);
    // ReportWatson: a report that is not an object is a WCF fault; no content type is the 'Raw' fault.
    let r = post(&e, &format!("{WATSON}?msExchEcpCanary={c}"), &[("content-type", JSON)], br#"{"report":"x"}"#).await;
    assert_eq!(r.status.as_u16(), 500);
    let r = post(&e, &format!("{WATSON}?msExchEcpCanary={c}"), &[], b"{}").await;
    assert!(r.body().contains("'Raw'"));
}

#[tokio::test]
async fn bodies_over_2_mb_are_413() {
    let e = env().await;
    let c = canary(&e).await;
    let big = vec![b'a'; 2_097_153];
    let r = post(&e, &format!("{WATSON}?msExchEcpCanary={c}"), &[("content-type", JSON)], &big).await;
    assert_eq!((r.status.as_u16(), r.bytes.len()), (413, 0));
    // Exactly at the limit is read (then it is not JSON: a WCF fault, not 413).
    let r = post(&e, &format!("{WATSON}?msExchEcpCanary={c}"), &[("content-type", JSON)], &vec![b'a'; 2_097_152]).await;
    assert_eq!(r.status.as_u16(), 500);
    // A declared length over the limit is refused without reading.
    let r = post(&e, &format!("{WATSON}?msExchEcpCanary={c}"), &[("content-type", JSON), ("content-length", "9999999")], b"{}").await;
    assert_eq!(r.status.as_u16(), 413);
}

// ----- static files

#[tokio::test]
async fn static_files_carry_the_lab_headers() {
    let e = env().await;
    let r = get(&e, "/ecp/Current/scripts/common.js").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.h("content-type"), "application/x-javascript");
    assert_eq!(r.h("cache-control"), "public, max-age=31536000");
    assert_eq!(r.h("accept-ranges"), "bytes");
    assert_eq!(r.h("x-ua-compatible"), "IE=10");
    assert_eq!(r.h("x-content-type-options"), "nosniff");
    assert!(r.h("last-modified").ends_with(" GMT") && !r.h("etag").is_empty());
    assert!(r.h("etag").starts_with('"') && r.h("etag").ends_with(":0\""));
    assert_eq!(r.bytes.len(), 2200);
    let etag = r.h("etag").to_owned();
    let lm = r.h("last-modified").to_owned();
    // Conditional requests.
    let r = ecp(&e, "GET", "/ecp/Current/scripts/common.js", &[("if-none-match", &etag)], b"", &e.cookies).await;
    assert_eq!((r.status.as_u16(), r.bytes.len(), r.h("etag")), (304, 0, etag.as_str()));
    let r = ecp(&e, "GET", "/ecp/Current/scripts/common.js", &[("if-modified-since", &lm)], b"", &e.cookies).await;
    assert_eq!(r.status.as_u16(), 304);
    let r = ecp(&e, "GET", "/ecp/Current/scripts/common.js", &[("if-none-match", "\"other\"")], b"", &e.cookies).await;
    assert_eq!(r.status.as_u16(), 200);
    // Range.
    let r = ecp(&e, "GET", "/ecp/Current/scripts/common.js", &[("range", "bytes=0-99")], b"", &e.cookies).await;
    assert_eq!((r.status.as_u16(), r.bytes.len(), r.h("content-range")), (206, 100, "bytes 0-99/2200"));
    assert_eq!(ecp(&e, "GET", "/ecp/Current/scripts/common.js", &[("range", "bytes=9999-")], b"", &e.cookies).await.status.as_u16(), 416);
    // gzip for scripts when accepted.
    let r = ecp(&e, "GET", "/ecp/Current/scripts/common.js", &[("accept-encoding", "gzip, deflate")], b"", &e.cookies).await;
    assert_eq!((r.h("content-encoding"), r.h("vary")), ("gzip", "Accept-Encoding"));
    assert!(r.bytes.len() < 400 && r.bytes.starts_with(&[0x1f, 0x8b]));
    // Other types and the versioned folder.
    assert_eq!(get(&e, "/ecp/Current/themes/default/main_default.css").await.h("content-type"), "text/css");
    assert_eq!(get(&e, "/ecp/Current/themes/default/o365icons.woff").await.h("content-type"), "application/octet-stream");
    assert_eq!(get(&e, "/ecp/15.2.2562.57/themes/default/clear1x1.gif").await.h("content-type"), "image/gif");
    // Case-insensitive like IIS.
    assert_eq!(get(&e, "/ECP/current/SCRIPTS/common.js").await.status, StatusCode::OK);
}

#[tokio::test]
async fn fonts_are_served_case_insensitively() {
    let e = env().await;
    for path in ["/ecp/fonts/5.27.1/SegoeUI-Regular.ttf", "/ecp/fonts/5.27.1/segoeui-regular.ttf", "/ecp/FONTS/5.27.1/SEGOEUI-REGULAR.TTF"] {
        let r = get(&e, path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert_eq!(r.h("content-type"), "application/octet-stream", "{path}");
        assert_eq!(r.h("cache-control"), "public, max-age=31536000", "{path}");
        assert_eq!(r.h("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(r.bytes, b"ttf", "{path}");
    }
    for path in ["/ecp/fonts/5.27.1/web.config", "/ecp/fonts/../secret.js", "/ecp/fonts/5.27.1/..%2f..%2fsecret.js", "/ecp/fonts/%2e%2e/secret.js", "/ecp/fonts/5.27.1/nosuch.ttf"] {
        assert_eq!(get(&e, path).await.status.as_u16(), 404, "{path}");
    }
}

#[tokio::test]
async fn static_files_that_must_not_be_served() {
    let e = env().await;
    // `web.config` has no MIME type; unknown files and other versions are 404; traversal never leaves the folder.
    for path in [
        "/ecp/Current/scripts/web.config",
        "/ecp/web.config",
        "/ecp/Current/scripts/nosuch.js",
        "/ecp/15.2.2562.99/themes/default/clear1x1.gif",
        "/ecp/secret.js",
        "/ecp/Current/../secret.js",
        "/ecp/Current/scripts/..%2f..%2fsecret.js",
        "/ecp/Current%5Cscripts%5Ccommon.js",
        "/ecp/Current/scripts/",
    ] {
        let r = get(&e, path).await;
        assert_eq!(r.status.as_u16(), 404, "{path}");
        assert!(!r.body().contains("outside") && !r.body().contains("configuration"), "{path}");
    }
    // HEAD is 404 (lab `s-js-head`).
    assert_eq!(ecp(&e, "HEAD", "/ecp/Current/scripts/common.js", &[], b"", &e.cookies).await.status.as_u16(), 404);
    // No client files configured: 404.
    let mut state = e.state.clone();
    let mut cfg = (*state.config).clone();
    cfg.ecp.client_dir = None;
    state.config = Arc::new(cfg);
    let r = run(ex_ecp::handle(state, request("GET", "/ecp/Current/scripts/common.js", &[("cookie", &e.cookies)], vec![]))).await;
    assert_eq!(r.status.as_u16(), 404);
}

// ----- pages and error pages

#[tokio::test]
async fn error_pages_answer_the_lab_status_and_headers() {
    let e = env().await;
    for (cause, status) in [("noroles", 403), ("urlnotfound", 404), ("badrequest", 400), ("nocookies", 412), ("overbudget", 503), ("unexpected", 500), ("nope", 500), ("NoRoles", 403)] {
        let r = get(&e, &format!("/ecp/error.aspx?cause={cause}")).await;
        assert_eq!(r.status.as_u16(), status, "{cause}");
        assert_eq!(r.h("content-type"), "text/html; charset=utf-8");
        assert_eq!(r.h("cache-control"), "private");
        // A direct error.aspx has neither X-Frame-Options nor X-ECP-ERROR (lab e-*).
        assert!(r.headers.get("x-frame-options").is_none() && r.headers.get("x-ecp-error").is_none(), "{cause}");
        assert!(!r.body().contains("Copyright"));
    }
    let r = get(&e, "/ecp/error.aspx").await;
    assert_eq!(r.status.as_u16(), 500);
    assert_eq!(r.bytes, std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../analysis/live/ecp/bodies/e-none.html")).unwrap());
    // Request validation (lab e-xss) and the query length limit (lab e-long).
    let r = get(&e, "/ecp/error.aspx?cause=%3Cb%3Ex%3C%2Fb%3E").await;
    assert_eq!((r.status.as_u16(), r.h("x-ecp-error")), (500, "System.Web.HttpRequestValidationException"));
    let r = get(&e, &format!("/ecp/error.aspx?cause={}", "a".repeat(3000))).await;
    assert_eq!(r.status.as_u16(), 400);
    assert!(r.headers.get("x-ua-compatible").is_none());
}

#[tokio::test]
async fn pages_without_an_engine_are_refused_not_faked() {
    let e = env().await;
    // The start page and any page that exists in the client files: the "no access" page, transferred (X-Frame-Options,
    // X-ECP-ERROR), 403 (lab p-rfr-owa).
    for path in ["/ecp/", "/ecp/?rfr=owa", "/ecp/default.aspx", "/ecp/@contoso.com/default.aspx", "/ecp/Current/scripts/page.aspx"] {
        let r = get(&e, path).await;
        assert_eq!(r.status.as_u16(), 403, "{path}");
        assert_eq!(r.h("x-frame-options"), "SameOrigin", "{path}");
        assert!(r.h("x-ecp-error").ends_with("UrlNotFoundOrNoAccessException"), "{path}");
        assert!(r.body().contains("cause:{10D85825-CE48-47f9-9DD2-34DE9992DB8E}"));
    }
    // A page that does not exist is ASP.NET's 404 (no stack trace, no physical path).
    let r = get(&e, "/ecp/nosuchpage.aspx").await;
    assert_eq!(r.status.as_u16(), 404);
    assert!(r.body().contains("The resource cannot be found.") && r.body().contains("/ecp/nosuchpage.aspx") && !r.body().contains("   at "));
    // A slab is its user control (SlabHandler: `.slab` -> `.ascx`): it exists when the `.ascx` does.
    let ecp = e.state.config.ecp.client_dir.clone().unwrap();
    std::fs::create_dir_all(ecp.join("UsersGroups")).unwrap();
    std::fs::write(ecp.join("UsersGroups/Mailboxes.ascx"), "x").unwrap();
    assert_eq!(get(&e, "/ecp/UsersGroups/Mailboxes.slab?showhelp=false").await.status.as_u16(), 403);
    assert_eq!(get(&e, "/ecp/UsersGroups/NoSuch.slab").await.status.as_u16(), 404);
    // Handlers are GET only: a POST to a page is 404 (lab p-aspx-post).
    assert_eq!(post(&e, "/ecp/default.aspx", &[("content-type", FORM)], b"a=b").await.status.as_u16(), 404);
    // `/ecp` is a relative redirect from the back end.
    let r = get(&e, "/ecp").await;
    assert_eq!((r.status.as_u16(), r.h("location")), (302, "/ecp/"));
    // The heartbeat image.
    let r = get(&e, "/ecp/0_auth.img").await;
    assert_eq!((r.status.as_u16(), r.h("content-type"), r.bytes.len()), (200, "image/gif", 43));
    assert_eq!(r.h("cache-control"), "no-cache, no-store");
    assert_eq!(r.h("x-frame-options"), "SameOrigin");
    // Logoff goes to the front end's logoff and drops the logon cookies.
    let r = get(&e, "/ecp/logoff.aspx?x=1").await;
    assert_eq!((r.status.as_u16(), r.h("location")), (302, "/owa/logoff.owa"));
    assert!(r.set_cookies().iter().any(|c| c.starts_with("cadata=;")));
}

#[tokio::test]
async fn the_shell_page_is_rendered_from_the_operators_files_for_an_administrator() {
    let e = env().await;
    let ecp = e.state.config.ecp.client_dir.clone().unwrap();
    std::fs::write(ecp.join("web.config"), "<configuration><system.web><authorization><allow roles=\"Admin\"/><deny users=\"*\"/></authorization></system.web></configuration>").unwrap();
    std::fs::write(ecp.join("Web.sitemap"), "<siteMap><siteMapNode url=\"\" id=\"root\" title=\"r\"><siteMapNode url=\"Org/Default.aspx\" id=\"myorg\" title=\"Org\"><siteMapNode url=\"Org/A.slab\" id=\"A\" title=\"a\" contentPage=\"true\"/></siteMapNode></siteMapNode></siteMap>").unwrap();
    std::fs::write(ecp.join("default.aspx"), "<%@ Page Inherits=\"Microsoft.Exchange.Management.ControlPanel._Default\" %>\r\n<html><body><form runat=\"server\"><ajaxToolkit:ToolkitScriptManager ID=\"sm\" runat=\"server\" /><ecp:Navigation ID=\"navigation\" runat=\"server\" /></form></body></html>").unwrap();
    // not an administrator: the refusal page
    let r = get(&e, "/ecp/?topnav=0").await;
    assert_eq!(r.status.as_u16(), 403);
    // an Organization Management member
    let shell_env = ex_directory::shell::Env {
        hostname: "dc1.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: e._dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = ["Add-RoleGroupMember", "Organization Management", "-Member", "alice@example.test"].iter().map(|s| (*s).to_owned()).collect();
    ex_directory::shell::run(&e.state.store, &shell_env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    let r = get(&e, "/ecp/?topnav=0").await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.body());
    assert_eq!(r.h("cache-control"), "private");
    assert!(r.h("content-type").starts_with("text/html"));
    assert!(r.body().contains("$create(Navigation, ") && r.body().contains("\"ID\":\"myorg\""), "{}", r.body());
    let canary = r.set_cookie("msExchEcpCanary");
    assert!(canary.is_some(), "the first request gets the canary cookie");
}

#[tokio::test]
async fn pages_follow_the_browser() {
    let e = env().await;
    let page = "<%@ Page Language=\"C#\" %>\r\n<html><head runat=\"server\"><title></title></head><body>\r\n<form id=\"f\" runat=\"server\"></form></body></html>";
    std::fs::write(e._dir.path().join("ecp/p.aspx"), page).unwrap();
    let get = async |ua: &str, encoding: &str| ecp(&e, "GET", "/ecp/p.aspx", &[("user-agent", ua), ("accept-encoding", encoding)], b"", &e.cookies).await;
    let down = get("curl/8.5.0", "").await;
    assert_eq!(down.status, StatusCode::OK, "{}", down.body());
    assert!(!down.body().contains("aspNetHidden") && down.h("content-encoding").is_empty());
    let up = get("Mozilla/5.0 (X11; Linux x86_64; rv:143.0) Gecko/20100101 Firefox/143.0", "").await;
    assert!(up.body().contains("<div class=\"aspNetHidden\">"), "{}", up.body());
    let packed = get("curl/8.5.0", "deflate, gzip;q=0").await;
    assert_eq!((packed.h("content-encoding"), packed.h("vary")), ("gzip", "Accept-Encoding"));
    let mut plain = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&packed.bytes[..]), &mut plain).unwrap();
    assert!(plain.contains("<form "), "{plain}");
    let old = get("Mozilla/4.0 (compatible; MSIE 6.0; Windows NT 5.1)", "").await;
    assert_eq!((old.status.as_u16(), old.h("x-frame-options")), (412, "SameOrigin"));
    assert!(old.body().contains("aria-hidden=\"false\""), "{}", old.body());
    // the module runs for every managed handler: services answer a JSON error, images and the script handler the page (lab)
    let ie6 = ("user-agent", "Mozilla/4.0 (compatible; MSIE 6.0; Windows NT 5.1; SV1)");
    let token = canary(&e).await;
    let svc = ecp(&e, "POST", &format!("/ecp/DDI/DDIService.svc/GetList?msExchEcpCanary={token}&schema=AcceptedDomains&workflow=GetList"), &[ie6, ("content-type", JSON)], b"{}", &e.cookies).await;
    assert_eq!((svc.status.as_u16(), svc.h("jsonerror"), svc.h("x-ecp-error"), svc.body().as_str()), (500, "true", "browsernotsupported", "browsernotsupported"));
    let img = ecp(&e, "GET", "/ecp/0_auth.img", &[ie6], b"", &e.cookies).await;
    assert_eq!((img.status.as_u16(), img.h("x-frame-options")), (412, "SameOrigin"));
    let error = ecp(&e, "GET", "/ecp/error.aspx?cause=noroles", &[ie6], b"", &e.cookies).await;
    assert_eq!((error.status.as_u16(), error.h("x-frame-options")), (412, ""));
    // a static file is not a managed handler
    assert_eq!(ecp(&e, "GET", "/ecp/Current/scripts/common.js", &[ie6], b"", &e.cookies).await.status, StatusCode::OK);
}
