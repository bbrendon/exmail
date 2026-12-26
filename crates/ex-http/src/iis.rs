//! The response headers IIS and the Exchange front end (HttpProxy) add around what a protocol handler answers, so
//! an exmail response carries the same header set, in the same order, as the lab Exchange
//! (analysis/live/http-headers/, captured with tests/live/http_headers.sh).
//!
//! Where each header comes from in
//! * `Server: Microsoft-IIS/10.0`: IIS itself.
//! * `X-Powered-By: ASP.NET`: applicationHost.config `<httpProtocol><customHeaders>`, every site.
//! * `X-FEServer`: the front-end virtual directory's web.config customHeaders (V15/FrontEnd/HttpProxy/*/web.config).
//! * `request-id`: the front end's request correlation id (ProxyModule, AspNetHelper.GetRequestCorrelationId).
//! * `X-CalculatedBETarget`: the back end a request was proxied to (ProxyRequestHandler: `val.Host`).
//! * `X-DiagInfo`, `X-BEServer`: the back-end virtual directory's web.config customHeaders
//!   (V15/ClientAccess/*/web.config), copied to the client by ProxyRequestHandler.CopyHeadersToClientResponse.
//! * `X-AspNet-Version`: ASP.NET on the back end, except OWA (ClientAccess/Owa/web.config enableVersionHeader=false).
//! * `X-OWA-Version`: on the front end's own 401 challenges and logon redirects.
//! * `X-MS-BackOffDuration`: every ActiveSync answer of the back end (AirSyncHandler Handler, `finally`).

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use crate::backend_cookie::{self, Shape};
use ex_core::Protocol;

/// The build every front-end challenge names (`X-OWA-Version`).
pub const OWA_VERSION: &str = "15.2.2562.57";

/// `X-MS-BackOffDuration` of a user whose EAS budget is full: no back-off. exmail keeps no EAS budgets, so the balance is always full.
pub const EAS_NO_BACKOFF: &str = "L/-470";

/// Who answered, as IIS and the front end see it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Origin {
    /// The front end itself: an authentication challenge or logon redirect, before any proxying.
    FrontEndChallenge,
    /// A page the front end serves itself without proxying (OWA's /owa/auth/ forms): no back-end headers and,
    /// on the lab, no `X-FEServer`.
    FrontEndPage,
    /// The back end, proxied through the front end.
    BackEnd,
    /// An ActiveSync command answer (POST, 200). The lab sends these without `Server`, `X-Powered-By`,
    /// `X-AspNet-Version` and `Cache-Control`, unlike every other back-end answer; no setting in the IIS
    /// configuration or the decompiled code accounts for it, so the lab capture is the reference.
    ActiveSyncCommand,
}

fn origin(proto: Protocol, method: &Method, path: &str, status: StatusCode, from_back_end: bool) -> Origin {
    let owa_auth = proto == Protocol::Owa && path.to_ascii_lowercase().starts_with("/owa/auth/");
    match status.as_u16() {
        401 => Origin::FrontEndChallenge,
        // FbaModule: the logon redirect and the expired-session answer.
        302 | 440 if proto == Protocol::Owa => Origin::FrontEndChallenge,
        // `/ecp` sits behind the same FbaModule; the control panel's own redirects (`/ecp` to `/ecp/`, logoff) come from
        // the back end, which marks its answers with `X-UA-Compatible` (ecp/Web.config customHeaders).
        302 | 440 if proto == Protocol::Ecp && !from_back_end => Origin::FrontEndChallenge,
        // ASP.NET's own 400 (query string too long) is written before the application's modules run (lab: `e-long`).
        400 if proto == Protocol::Ecp && !from_back_end => Origin::FrontEndPage,
        _ if owa_auth => Origin::FrontEndPage,
        200 if proto == Protocol::ActiveSync && method == Method::POST => Origin::ActiveSyncCommand,
        _ => Origin::BackEnd,
    }
}

/// Names this module owns: a handler's own copy is dropped and the module's is put in its place.
const OWNED: [&str; 9] =
    ["server", "request-id", "x-calculatedbetarget", "x-diaginfo", "x-beserver", "x-aspnet-version", "x-powered-by", "x-feserver", "x-ms-backoffduration"];
/// Handler headers IIS writes before `Server` (in this order).
fn http_body_size(resp: &Response) -> Option<u64> {
    use axum::body::HttpBody;
    resp.body().size_hint().exact()
}

const LEADING: [HeaderName; 8] = [
    header::CACHE_CONTROL,
    header::PRAGMA,
    header::ALLOW,
    header::TRANSFER_ENCODING,
    header::CONTENT_TYPE,
    header::CONTENT_ENCODING,
    header::EXPIRES,
    header::LOCATION,
];
/// What IIS's static file handler writes after the common leading headers of a control panel answer (lab: `s-*.hdr`).
const ECP_LEADING: [HeaderName; 5] = [header::CONTENT_RANGE, header::LAST_MODIFIED, header::ACCEPT_RANGES, header::ETAG, header::VARY];
/// Handler headers IIS writes late, just before `X-Powered-By`.
const TRAILING: [&str; 3] = ["www-authenticate", "set-cookie", "persistent-auth"];

fn put(h: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        h.append(name, v);
    }
}

/// What the front end knows about the request when it finishes the answer.
pub struct Front<'a> {
    /// The server's FQDN.
    pub hostname: &'a str,
    pub method: &'a Method,
    pub path: &'a str,
    /// The request came over TLS (the back-end cookie is `secure`).
    pub secure: bool,
    /// The request's `Cookie` header values (an incoming `X-BackEndCookie` is merged into the answer's).
    pub cookies: Vec<&'a str>,
}

/// Adds the IIS / front-end headers to a protocol handler's response and puts all headers in Exchange's order.
/// `hostname` is the server's FQDN (`X-CalculatedBETarget`); its first label, upper-cased, is the machine name.
pub fn finish(front: &Front, proto: Protocol, mut resp: Response) -> Response {
    let (hostname, method, path) = (front.hostname, front.method, front.path);
    let status = resp.status();
    let origin = origin(proto, method, path, status, resp.headers().contains_key("x-ua-compatible"));
    let machine = hostname.split('.').next().unwrap_or(hostname).to_ascii_uppercase();
    let mut old = std::mem::take(resp.headers_mut());
    // `HeaderMap::remove` reorders the rest. The control panel's handlers set their own headers in the lab's order, so
    // that order is kept for them (the other protocols' captures were matched with the removal order).
    let written: Vec<(HeaderName, HeaderValue)> = if proto == Protocol::Ecp { old.iter().map(|(n, v)| (n.clone(), v.clone())).collect() } else { Vec::new() };
    old.remove(header::DATE);
    let has_body = !(status.is_informational() || status == StatusCode::NO_CONTENT || status == StatusCode::NOT_MODIFIED);
    let declared = old.remove(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok().and_then(|s| s.parse::<u64>().ok()));
    let length = match declared {
        Some(n) => Some(n),
        None if method != Method::HEAD && !old.contains_key(header::TRANSFER_ENCODING) => http_body_size(&resp),
        None => None,
    }
    .filter(|_| has_body);
    for n in OWNED {
        old.remove(n);
    }
    // The answer to an NTLM/Negotiate Type 1 (`WWW-Authenticate: NTLM <token>` first) is written by HTTP.sys's
    // authentication before ASP.NET or the application run, so the application's own 401 headers (Autodiscover's
    // Cache-Control, X-CasErrorCode, X-AspNet-Version) are absent (lab: analysis/live/http-headers/lab-ntlm.txt,
    // the first 401 of the "auth=yes" requests). The lab also puts the token header before `X-OWA-Version` and
    // the other schemes after it; a `HeaderMap` keeps the values of one name together, so they all follow it.
    let token_leg = status == StatusCode::UNAUTHORIZED
        && old.get(header::WWW_AUTHENTICATE).and_then(|v| v.to_str().ok()).and_then(|v| v.split_once(' ')).is_some_and(|(s, _)| {
            s.eq_ignore_ascii_case("ntlm") || s.eq_ignore_ascii_case("negotiate")
        });
    if token_leg {
        old.remove(header::CACHE_CONTROL);
        old.remove("x-caserrorcode");
    }
    // ActiveSync commands carry no Cache-Control of their own except the 12.0 answers (lab), which the EAS
    // handler marks itself: nothing to strip here.
    let backend = matches!(origin, Origin::BackEnd | Origin::ActiveSyncCommand);
    let iis = origin != Origin::ActiveSyncCommand;
    let proxied = origin != Origin::FrontEndPage || proto == Protocol::Ecp;
    let h = resp.headers_mut();

    for name in LEADING.iter().cloned().chain(if proto == Protocol::Ecp { ECP_LEADING.iter().cloned() } else { [].iter().cloned() }) {
        for v in old.get_all(&name) {
            h.append(name.clone(), v.clone());
        }
        old.remove(&name);
    }
    if iis {
        put(h, "Server", "Microsoft-IIS/10.0");
    }
    // Every answer passes the front end's ProxyModule, also the pages it serves itself.
    put(h, "request-id", &uuid::Uuid::new_v4().to_string());
    if backend {
        put(h, "X-CalculatedBETarget", &hostname.to_ascii_lowercase());
    }
    let mut late = HeaderMap::new();
    for name in TRAILING {
        for v in old.get_all(name) {
            late.append(HeaderName::from_static(name), v.clone());
        }
        old.remove(name);
    }
    let shape = match proto {
        Protocol::ActiveSync => Some(Shape::Plain),
        Protocol::Ews | Protocol::Autodiscover => Some(Shape::OrganizationAware),
        _ => None,
    };
    if let (true, Some(shape), Some(account)) = (backend, shape, crate::ntlm::authenticated_account()) {
        // GetCookiePath: the request path cut to the application path (first segment, as the client wrote it).
        let app = path.trim_start_matches('/').split('/').next().unwrap_or("");
        let cookie = backend_cookie::set_cookie(hostname, account, shape, &format!("/{app}"), front.secure, &front.cookies, backend_cookie::now_secs());
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            late.append(HeaderName::from_static("set-cookie"), v);
        }
    }
    let owa_version = old.remove("x-owa-version");
    if proto == Protocol::Ecp {
        for (n, v) in written {
            if old.contains_key(&n) && !n.as_str().eq_ignore_ascii_case("x-owa-version") {
                h.append(n, v);
            }
        }
        old.clear();
    }
    // `HeaderMap::drain` yields a name only with its first value.
    let mut last: Option<HeaderName> = None;
    for (name, v) in old.drain() {
        let name = name.or_else(|| last.clone());
        if let Some(n) = name {
            h.append(n.clone(), v);
            last = Some(n);
        }
    }
    if backend && proto == Protocol::ActiveSync {
        put(h, "X-MS-BackOffDuration", EAS_NO_BACKOFF);
    }
    // The control panel's web.config has no `X-DiagInfo`/`X-BEServer` custom headers (lab: analysis/live/ecp/headers).
    if backend && proto != Protocol::Ecp {
        put(h, "X-DiagInfo", &machine);
        put(h, "X-BEServer", &machine);
    }
    let aspnet = match origin {
        Origin::BackEnd => proto != Protocol::Owa,
        Origin::FrontEndPage => true,
        // Autodiscover's own 401 (LegacyHttpHandler) is written by ASP.NET.
        // The OAuth module and the legacy-auth check also answer inside ASP.NET.
        // The control panel's logon redirect and 440 carry `X-AspNet-Version` (lab), OWA's do not.
        Origin::FrontEndChallenge if proto == Protocol::Ecp => true,
        Origin::FrontEndChallenge => status == StatusCode::UNAUTHORIZED && !token_leg && (proto == Protocol::Autodiscover || crate::ntlm::module_answer()),
        Origin::ActiveSyncCommand => false,
    };
    if aspnet {
        put(h, "X-AspNet-Version", "4.0.30319");
    }
    match owa_version {
        Some(v) => {
            h.insert("X-OWA-Version", v);
        }
        // The front end's challenges and logon redirects carry the build; its expired-session 440 does not.
        None if origin == Origin::FrontEndChallenge && status.as_u16() != 440 => {
            put(h, "X-OWA-Version", OWA_VERSION)
        }
        None => {}
    }
    let mut last: Option<HeaderName> = None;
    for (name, v) in late.drain() {
        let name = name.or_else(|| last.clone());
        if let Some(n) = name {
            h.append(n.clone(), v);
            last = Some(n);
        }
    }
    if iis {
        put(h, "X-Powered-By", "ASP.NET");
    }
    if proxied {
        put(h, "X-FEServer", &machine);
    }
    // HTTP.sys writes `Date` and then `Content-Length` after everything the application and IIS added.
    put(h, "Date", &backend_cookie::http_date(backend_cookie::now_secs()));
    if let Some(len) = length {
        h.append(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    // The header names in order, without the `Date` / `Content-Length` tail every answer ends with (see `tail`).
    fn names(r: &Response) -> Vec<String> {
        let all: Vec<String> = r.headers().iter().map(|(n, _)| n.as_str().to_owned()).collect();
        assert_eq!(&all[all.len() - 2..], ["date", "content-length"], "{all:?}");
        all[..all.len() - 2].to_vec()
    }

    fn finish(host: &str, proto: Protocol, method: &Method, path: &str, r: Response) -> Response {
        super::finish(&Front { hostname: host, method, path, secure: true, cookies: vec![] }, proto, r)
    }

    fn resp(status: u16, headers: &[(&'static str, &'static str)]) -> Response {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::from_u16(status).unwrap();
        for (n, v) in headers {
            r.headers_mut().append(*n, HeaderValue::from_static(v));
        }
        r
    }

    // Lab: a 12.0 command answer keeps the handler's `Cache-Control: private`; other command answers have none.
    #[test]
    fn activesync_12_0_command_answer_keeps_cache_control() {
        let r = finish("texch.contoso.com", Protocol::ActiveSync, &Method::POST, "/Microsoft-Server-ActiveSync", resp(200, &[("cache-control", "private"), ("content-type", "application/vnd.ms-sync.wbxml")]));
        assert_eq!(r.headers()["cache-control"], "private");
        let r = finish("texch.contoso.com", Protocol::ActiveSync, &Method::POST, "/Microsoft-Server-ActiveSync", resp(200, &[("content-type", "application/vnd.ms-sync.wbxml")]));
        assert!(!r.headers().contains_key("cache-control"));
    }

    // The expected orders are the lab's (analysis/live/http-headers/lab-basic.txt, lab-ntlm.txt) minus Date,
    // Content-Length and the cookies, which the HTTP layer or no handler here writes.
    #[test]
    fn activesync_options_is_a_full_back_end_answer() {
        let r = finish(
            "texch.contoso.com",
            Protocol::ActiveSync,
            &Method::OPTIONS,
            "/Microsoft-Server-ActiveSync",
            resp(
                200,
                &[
                    ("ms-server-activesync", "15.2"),
                    ("ms-asprotocolversions", "2.0"),
                    ("ms-asprotocolcommands", "Sync"),
                    ("public", "OPTIONS,POST"),
                    ("allow", "OPTIONS,POST"),
                    ("content-type", "application/vnd.ms-sync.wbxml"),
                    ("cache-control", "private"),
                ],
            ),
        );
        assert_eq!(
            names(&r),
            [
                "cache-control", "allow", "content-type", "server", "request-id", "x-calculatedbetarget", "ms-server-activesync",
                "ms-asprotocolversions", "ms-asprotocolcommands", "public", "x-ms-backoffduration", "x-diaginfo", "x-beserver", "x-aspnet-version", "x-powered-by", "x-feserver"
            ]
        );
        assert_eq!(r.headers()["x-calculatedbetarget"], "texch.contoso.com");
        assert_eq!(r.headers()["x-feserver"], "TEXCH");
        assert_eq!(r.headers()["x-ms-backoffduration"], "L/-470");
    }

    // The lab writes Date and then Content-Length last (lab-basic.txt, every answer).
    #[test]
    fn date_and_content_length_end_the_answer() {
        let r = finish("texch.contoso.com", Protocol::Ews, &Method::GET, "/EWS/Exchange.asmx", resp(401, &[("www-authenticate", "Negotiate")]));
        let n: Vec<_> = r.headers().keys().map(|k| k.as_str()).collect();
        assert_eq!(&n[n.len() - 3..], ["x-feserver", "date", "content-length"]);
        assert_eq!(r.headers()["content-length"], "0");
        assert!(r.headers()["date"].to_str().unwrap().ends_with(" GMT"));
        // A handler's own Date is replaced; HEAD keeps what the handler declared.
        let mut h = resp(200, &[("date", "x"), ("content-length", "7")]);
        h.headers_mut().append("content-type", HeaderValue::from_static("text/plain"));
        let r = finish("texch.contoso.com", Protocol::Ews, &Method::HEAD, "/EWS/Exchange.asmx", h);
        assert_eq!(r.headers()["content-length"], "7");
        assert_ne!(r.headers()["date"], "x");
    }

    // The authenticated answers carry the front end's X-BackEndCookie between X-AspNet-Version and X-Powered-By
    // (lab-basic.txt "AS OPTIONS (auth=yes)", "Autodiscover POST (auth=yes)").
    #[tokio::test]
    async fn authenticated_answers_carry_the_back_end_cookie() {
        let run = |proto, path: &'static str, status| {
            crate::ntlm::scope(Default::default(), Some(proto), async move {
                crate::ntlm::note_account(146);
                finish("texch.contoso.com", proto, &Method::POST, path, resp(status, &[("content-type", "text/xml")]))
            })
        };
        let r = run(Protocol::Autodiscover, "/autodiscover/autodiscover.xml", 200).await;
        assert_eq!(
            names(&r),
            ["content-type", "server", "request-id", "x-calculatedbetarget", "x-diaginfo", "x-beserver", "x-aspnet-version", "set-cookie", "x-powered-by", "x-feserver"]
        );
        let c = r.headers()["set-cookie"].to_str().unwrap();
        assert!(c.starts_with("X-BackEndCookie=S-1-5-21-") && c.contains("-1146=") && c.ends_with("; path=/autodiscover; secure; HttpOnly"), "{c}");
        // A 401 is the front end's own answer: no cookie. MAPI and OWA are not covered by the captures.
        assert!(!run(Protocol::Ews, "/EWS/Exchange.asmx", 401).await.headers().contains_key("set-cookie"));
        assert!(!run(Protocol::MapiEmsmdb, "/mapi/emsmdb/", 200).await.headers().contains_key("set-cookie"));
        // Unauthenticated answers carry none.
        let r = finish("texch.contoso.com", Protocol::Ews, &Method::GET, "/EWS/Exchange.asmx", resp(200, &[]));
        assert!(!r.headers().contains_key("set-cookie"));
    }

    #[test]
    fn activesync_command_answer_has_no_iis_headers() {
        let r = finish(
            "texch.contoso.com",
            Protocol::ActiveSync,
            &Method::POST,
            "/Microsoft-Server-ActiveSync",
            resp(200, &[("content-type", "application/vnd.ms-sync.wbxml"), ("x-ms-rp", "16.1")]),
        );
        assert_eq!(
            names(&r),
            ["content-type", "request-id", "x-calculatedbetarget", "x-ms-rp", "x-ms-backoffduration", "x-diaginfo", "x-beserver", "x-feserver"]
        );
        // An error of the same command is an ordinary back-end answer.
        let r = finish("texch.contoso.com", Protocol::ActiveSync, &Method::POST, "/Microsoft-Server-ActiveSync", resp(501, &[("content-type", "text/html; charset=utf-8")]));
        assert!(r.headers().contains_key("server") && r.headers().contains_key("x-aspnet-version"));
    }

    #[test]
    fn challenge_is_the_front_end_s_own() {
        let r = finish("texch.contoso.com", Protocol::Ews, &Method::POST, "/EWS/Exchange.asmx", resp(401, &[("www-authenticate", "Basic realm=\"x\"")]));
        assert_eq!(names(&r), ["server", "request-id", "x-owa-version", "www-authenticate", "x-powered-by", "x-feserver"]);
        let r = finish(
            "texch.contoso.com",
            Protocol::Autodiscover,
            &Method::POST,
            "/autodiscover/autodiscover.xml",
            resp(401, &[("cache-control", "private"), ("x-caserrorcode", "UnauthenticatedRequest"), ("www-authenticate", "Basic realm=\"x\"")]),
        );
        assert_eq!(
            names(&r),
            ["cache-control", "server", "request-id", "x-caserrorcode", "x-aspnet-version", "x-owa-version", "www-authenticate", "x-powered-by", "x-feserver"]
        );
    }

    // The answer to an NTLM Type 1 comes from HTTP.sys's authentication: no application headers (lab-ntlm.txt,
    // Autodiscover "auth=yes"), the token first and the remaining schemes after it.
    #[test]
    fn type2_leg_has_no_application_headers() {
        let r = finish(
            "texch.contoso.com",
            Protocol::Autodiscover,
            &Method::POST,
            "/autodiscover/autodiscover.xml",
            resp(401, &[("cache-control", "private"), ("x-caserrorcode", "UnauthenticatedRequest"), ("www-authenticate", "NTLM TlRMTVNTUAAC"), ("www-authenticate", "Negotiate")]),
        );
        assert_eq!(names(&r), ["server", "request-id", "x-owa-version", "www-authenticate", "www-authenticate", "x-powered-by", "x-feserver"]);
        let all: Vec<_> = r.headers().get_all("www-authenticate").iter().collect();
        assert_eq!(all, ["NTLM TlRMTVNTUAAC", "Negotiate"]);
        // Persistent-Auth (written when a handshake completes) is a late header, before X-Powered-By.
        let r = finish("texch.contoso.com", Protocol::Ews, &Method::GET, "/EWS/Exchange.asmx", resp(200, &[("persistent-auth", "true"), ("content-type", "text/html")]));
        let n = names(&r);
        assert!(n.iter().position(|h| h == "persistent-auth") < n.iter().position(|h| h == "x-powered-by"), "{n:?}");
    }

    #[test]
    fn owa_logon_form_and_redirect() {
        let r = finish("texch.contoso.com", Protocol::Owa, &Method::GET, "/owa/", resp(302, &[("content-type", "text/html; charset=utf-8"), ("location", "/owa/auth/logon.aspx")]));
        assert_eq!(names(&r), ["content-type", "location", "server", "request-id", "x-owa-version", "x-powered-by", "x-feserver"]);
        let r = finish(
            "texch.contoso.com",
            Protocol::Owa,
            &Method::GET,
            "/owa/auth/logon.aspx",
            resp(200, &[("x-frame-options", "SAMEORIGIN"), ("expires", "-1"), ("cache-control", "no-cache, no-store"), ("pragma", "no-cache"), ("content-type", "text/html; charset=utf-8")]),
        );
        assert_eq!(names(&r), ["cache-control", "pragma", "content-type", "expires", "server", "request-id", "x-frame-options", "x-aspnet-version", "x-powered-by"]);
        let r = finish("texch.contoso.com", Protocol::Owa, &Method::POST, "/owa/service.svc", resp(440, &[("content-type", "text/html; charset=utf-8")]));
        assert_eq!(names(&r), ["content-type", "server", "request-id", "x-powered-by", "x-feserver"]);
    }

    // Lab: analysis/live/ecp/headers (a-ecp, a-svc, p-noslash, e-noroles, c-none).
    #[test]
    fn ecp_front_end_and_back_end_answers() {
        let host = "texch.contoso.com";
        let r = finish(host, Protocol::Ecp, &Method::GET, "/ecp/", resp(302, &[("content-type", "text/html; charset=utf-8"), ("cache-control", "private"), ("location", "https://x/owa/auth/logon.aspx")]));
        assert_eq!(names(&r), ["cache-control", "content-type", "location", "server", "request-id", "x-aspnet-version", "x-owa-version", "x-powered-by", "x-feserver"]);
        let r = finish(host, Protocol::Ecp, &Method::POST, "/ecp/a.svc/x", resp(440, &[("content-type", "text/html; charset=utf-8"), ("cache-control", "private")]));
        assert_eq!(names(&r), ["cache-control", "content-type", "server", "request-id", "x-aspnet-version", "x-powered-by", "x-feserver"]);
        // The back end's own redirect (it has X-UA-Compatible) and an error page: back-end headers, no X-DiagInfo/X-BEServer.
        let r = finish(host, Protocol::Ecp, &Method::GET, "/ecp", resp(302, &[("cache-control", "private"), ("x-ua-compatible", "IE=10"), ("x-owa-version", "15.2.2562.57")]));
        assert_eq!(names(&r), ["cache-control", "server", "request-id", "x-calculatedbetarget", "x-ua-compatible", "x-aspnet-version", "x-owa-version", "x-powered-by", "x-feserver"]);
        let r = finish(host, Protocol::Ecp, &Method::GET, "/ecp/error.aspx", resp(403, &[("cache-control", "private"), ("content-type", "text/html; charset=utf-8"), ("x-content-type-options", "nosniff"), ("x-ua-compatible", "IE=10")]));
        assert_eq!(
            names(&r),
            ["cache-control", "content-type", "server", "request-id", "x-calculatedbetarget", "x-content-type-options", "x-ua-compatible", "x-aspnet-version", "x-powered-by", "x-feserver"]
        );
        // Static files: IIS writes the validators before `Server` (lab s-js-gzip).
        let r = finish(host, Protocol::Ecp, &Method::GET, "/ecp/Current/scripts/common.js", resp(200, &[("cache-control", "public, max-age=31536000"), ("content-type", "application/x-javascript"), ("content-encoding", "gzip"), ("last-modified", "x"), ("accept-ranges", "bytes"), ("etag", "\"1:0\""), ("vary", "Accept-Encoding"), ("x-ua-compatible", "IE=10"), ("x-content-type-options", "nosniff")]));
        assert_eq!(
            names(&r),
            ["cache-control", "content-type", "content-encoding", "last-modified", "accept-ranges", "etag", "vary", "server", "request-id", "x-calculatedbetarget", "x-ua-compatible", "x-content-type-options", "x-aspnet-version", "x-powered-by", "x-feserver"]
        );
        // ASP.NET's 400 for a long query string is written by the front end's side (no X-CalculatedBETarget).
        let r = finish(host, Protocol::Ecp, &Method::GET, "/ecp/error.aspx", resp(400, &[("cache-control", "private"), ("content-type", "text/html; charset=utf-8")]));
        assert_eq!(names(&r), ["cache-control", "content-type", "server", "request-id", "x-aspnet-version", "x-powered-by", "x-feserver"]);
    }

    #[test]
    fn handler_copies_are_replaced_and_multi_values_kept() {
        let r = finish(
            "mail.example.org",
            Protocol::Ews,
            &Method::POST,
            "/EWS/Exchange.asmx",
            resp(401, &[("x-feserver", "OLD"), ("request-id", "x"), ("www-authenticate", "Negotiate"), ("www-authenticate", "NTLM")]),
        );
        assert_eq!(r.headers().get_all("www-authenticate").iter().count(), 2);
        assert_eq!(r.headers().get_all("x-feserver").iter().collect::<Vec<_>>(), ["MAIL"]);
        assert_ne!(r.headers()["request-id"], "x");
    }
}
