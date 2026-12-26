//! Autodiscover, as Exchange 15.2 serves it (see analysis/10-autodiscover.md):
//!
//! - `POST /autodiscover/autodiscover.xml`: "POX" for Outlook (responseschema/2006a) and MobileSync clients
//! - `GET  /autodiscover/autodiscover.xml`: endpoint probe
//! - `POST /autodiscover/autodiscover.svc`: SOAP `GetUserSettings` / `GetDomainSettings` / `GetFederationInformation`
//! - `GET  /autodiscover/autodiscover.json[/v1.0/<smtp>]`: Autodiscover v2 (anonymous)

mod auth;
mod dir;
mod owa;
mod pox;
mod soap;
mod v2;
mod xml;

use axum::{
    body::Bytes,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::{VdirSide, VdirUrls};

/// Exchange's file version, which several responses echo.
pub(crate) const VERSION: (u32, u32, u32, u32) = (15, 2, 2562, 57);

/// Largest request body accepted.
const MAX_BODY: usize = 8 * 1024 * 1024;

/// Handles every request under `/autodiscover` (any case).
pub async fn handle(state: AppState, req: Request) -> Response {
    let path = req.uri().path().to_ascii_lowercase();
    let rest = path.trim_start_matches('/').strip_prefix("autodiscover").unwrap_or("").trim_start_matches('/');
    let method = req.method().clone();
    // IIS request filtering (double escaping): a `+` in the path is 404.11.
    if req.uri().path().contains('+') {
        return (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "private")]).into_response();
    }
    let mut discovery = false; // answer carries the endpoint discovery headers (GET of the SOAP/POX endpoints)

    // `autodiscover.xml/<path info>` reaches the same handler as `autodiscover.xml` (lab).
    let rest = if rest.starts_with("autodiscover.xml/") && method == Method::GET { "autodiscover.xml" } else { rest };
    let is_json = rest == "autodiscover.json" || rest.starts_with("autodiscover.json/");
    let is_svc = rest == "autodiscover.svc" || rest.starts_with("autodiscover.svc/");
    // Verbs and paths IIS and the handlers answer before any Autodiscover code runs (lab, Exchange SE 15.2.2562.57).
    let early: Option<Response> = if is_json {
        // The v2 handler is GET only: other verbs find no handler (404), TRACE is refused by IIS (501).
        match method {
            Method::TRACE => Some(StatusCode::NOT_IMPLEMENTED.into_response()),
            Method::HEAD | Method::PUT | Method::DELETE | Method::PATCH => Some(StatusCode::NOT_FOUND.into_response()),
            _ => None,
        }
    } else if is_svc {
        match method {
            Method::GET | Method::POST => None,
            Method::HEAD => Some(match state.authenticate(req.headers()).await {
                Ok(_) => StatusCode::BAD_REQUEST.into_response(),
                Err(r) => {
                    discovery = true;
                    r
                }
            }),
            // WCF fails to read an envelope from a body-less request: a bare 400 for a caller, the
            // exception text for an anonymous one.
            _ => Some(match state.authenticate(req.headers()).await {
                Ok(_) => StatusCode::BAD_REQUEST.into_response(),
                Err(_) => (StatusCode::BAD_REQUEST, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], "XmlException parsing Autodiscover request").into_response(),
            }),
        }
    } else if method != Method::POST {
        match state.authenticate(req.headers()).await {
            Err(r) => {
                discovery = matches!(method, Method::GET | Method::HEAD);
                Some(r)
            }
            Ok(_) => match method {
                Method::TRACE => Some(StatusCode::NOT_IMPLEMENTED.into_response()),
                // IIS serves the static files of the directory for HEAD.
                Method::HEAD if matches!(rest, "autodiscover.xml" | "services.wsdl" | "messages.xsd") => {
                    Some((StatusCode::OK, [(header::CONTENT_TYPE, "text/xml")]).into_response())
                }
                _ => None,
            },
        }
    } else {
        None
    };

    let mut resp = if let Some(r) = early {
        r
    } else {
        match (rest, &method) {
        ("" | "autodiscover.xml", &Method::POST) => match read_body(req).await {
            Ok((headers, body)) => pox::post(&state, &headers, &body).await,
            Err(r) => r,
        },
        ("autodiscover.xml", &Method::GET) => {
            discovery = true;
            pox::get_probe(&state, req.headers()).await
        }
        ("autodiscover.svc", &Method::POST) => match read_body(req).await {
            Ok((headers, body)) => soap::post(&state, &headers, &body).await,
            Err(r) => r,
        },
        (_, &Method::GET) if is_svc => {
            discovery = true;
            // ASP.NET resolves the relative redirect against the request path: `autodiscover.svc/x` stays below it.
            let wsdl = if rest == "autodiscover.svc" { "/autodiscover/Services.wsdl" } else { "/autodiscover/autodiscover.svc/Services.wsdl" };
            match state.authenticate(req.headers()).await {
                Ok(_) => (
                    StatusCode::FOUND,
                    [
                        (header::LOCATION, wsdl),
                        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                        (header::HeaderName::from_static("x-oauth-enabled"), "False"),
                        (header::HeaderName::from_static("x-soap-enabled"), "True"),
                        (header::HeaderName::from_static("x-wssecurity-enabled"), "True"),
                        (header::HeaderName::from_static("x-wssecurity-for"), "None"),
                    ],
                    format!("<html><head><title>Object moved</title></head><body>\r\n<h2>Object moved to <a href=\"{wsdl}\">here</a>.</h2>\r\n</body></html>\r\n"),
                )
                    .into_response(),
                Err(r) => r,
            }
        }
        ("services.wsdl", &Method::GET) => static_file(&state, req.headers(), include_str!("../schemas/Services.wsdl")).await,
        ("messages.xsd", &Method::GET) => static_file(&state, req.headers(), include_str!("../schemas/messages.xsd")).await,
        (_, &Method::GET) if is_json => {
            // The front end lets only `/autodiscover.json/v1.0...` and `/autodiscover.json` through
            // without credentials (RequestPathParser.IsAutodiscoverV2Request); other paths need a logon.
            let anonymous_ok = path.contains("/autodiscover.json/v1.0") || path.ends_with("/autodiscover.json");
            match anonymous_ok {
                true => v2::get(&state, req.uri()).await,
                false => match state.authenticate(req.headers()).await {
                    Ok(_) => v2::get(&state, req.uri()).await,
                    Err(r) => {
                        discovery = true;
                        r
                    }
                },
            }
        }
        (_, &Method::POST | &Method::GET) => StatusCode::NOT_FOUND.into_response(),
        // IIS: the handler mappings of the virtual directory name these verbs.
        (_, &Method::OPTIONS) => (
            StatusCode::OK,
            [(header::ALLOW, "OPTIONS, TRACE, GET, HEAD, POST"), (header::HeaderName::from_static("public"), "OPTIONS, TRACE, GET, HEAD, POST")],
        )
            .into_response(),
        _ => (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD, OPTIONS, TRACE")]).into_response(),
        }
    };
    if resp.status() == StatusCode::UNAUTHORIZED {
        if discovery {
            // The 401 of an endpoint probe says what the endpoint supports.
            let h = resp.headers_mut();
            h.insert("X-OAuth-Enabled", HeaderValue::from_static("True"));
            h.insert("X-SOAP-Enabled", HeaderValue::from_static("True"));
            h.insert("X-WSSecurity-Enabled", HeaderValue::from_static("True"));
            h.insert("X-WSSecurity-For", HeaderValue::from_static("None"));
        } else if resp.headers_mut().remove("x-ad-bare-401").is_none() {
            resp.headers_mut().insert("X-CasErrorCode", HeaderValue::from_static("UnauthenticatedRequest"));
        }
    }
    // ASP.NET marks the dynamic answers private; the challenge of a GET probe is the front end's own.
    if !(resp.status() == StatusCode::UNAUTHORIZED && matches!(method, Method::GET | Method::HEAD)) {
        resp.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("private"));
    }
    // X-BEServer, X-DiagInfo and the other IIS / front-end headers: ex_http::iis, for every virtual directory.
    resp
}

async fn read_body(req: Request) -> Result<(HeaderMap, Bytes), Response> {
    let (parts, body) = req.into_parts();
    match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => Ok((parts.headers, b)),
        Err(_) => Err(StatusCode::PAYLOAD_TOO_LARGE.into_response()),
    }
}

async fn static_file(state: &AppState, headers: &HeaderMap, body: &'static str) -> Response {
    match state.authenticate(headers).await {
        Ok(_) => ([(header::CONTENT_TYPE, "text/xml")], body).into_response(),
        Err(r) => r,
    }
}

/// Public URLs of this server's services. Single host, like a one-server Exchange org. The virtual directory URLs are
/// those of `ex_store::VdirUrls`; a `None` is an `InternalUrl`/`ExternalUrl` that was set to `$null`, which Exchange
/// leaves out (`ServiceTopology` has no service of that `ClientAccessType`).
pub(crate) struct Urls {
    pub host: String,
    vdir: VdirUrls,
}

impl Urls {
    pub async fn new(state: &AppState) -> Self {
        // A read failure leaves every URL at its never-set value.
        let vdir = state.store.vdir_urls().await.unwrap_or_default();
        Self { host: state.config.hostname.clone(), vdir }
    }
    pub fn ews(&self, side: VdirSide) -> Option<String> {
        self.vdir.url("ews", side, &self.host)
    }
    pub fn owa(&self, side: VdirSide) -> Option<String> {
        let mut url = self.vdir.url("owa", side, &self.host)?;
        if !url.ends_with('/') {
            url.push('/');
        }
        Some(url)
    }
    pub fn oab(&self, side: VdirSide, guid: impl std::fmt::Display) -> Option<String> {
        let mut url = self.vdir.url("oab", side, &self.host)?;
        if !url.ends_with('/') {
            url.push('/');
        }
        if !url.to_ascii_lowercase().ends_with("/oab/") {
            url.push_str("OAB/");
        }
        Some(format!("{url}{guid}/"))
    }
    pub fn mapi_host(&self, side: VdirSide) -> Option<String> {
        self.vdir.host("mapi", side, &self.host)
    }
    pub fn activesync(&self) -> Option<String> {
        self.vdir.url("activesync", VdirSide::External, &self.host)
    }
    pub fn v2_host(&self, key: &str) -> Option<String> {
        self.vdir.host(key, VdirSide::External, &self.host).or_else(|| self.vdir.host(key, VdirSide::Internal, &self.host))
    }
    pub fn autodiscover(&self) -> String {
        format!("https://{}/autodiscover/autodiscover.xml", self.host)
    }
}

/// `15.02.2562.057`: Exchange's `{0:d}.{1:d2}.{2:d4}.{3:d3}` version format.
pub(crate) fn version_string(minor_build: u32) -> String {
    let (a, b, c, _) = VERSION;
    format!("{a}.{b:02}.{c:04}.{minor_build:03}")
}

pub(crate) fn xml_response(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/xml; charset=utf-8")], body).into_response()
}
