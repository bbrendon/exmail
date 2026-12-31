//! Exchange Web Services (SOAP 1.1) front end: `POST /EWS/Exchange.asmx`, the WSDL/XSD downloads, and the
//! operations in `ops`. Behaviour follows `analysis/12-ews.md`.

mod access;
mod tzdef;
pub mod distlist;
mod error;
mod extprops;
mod htmltext;
mod impersonation;
mod ids;
mod kql;
mod mime;
mod ops;
mod version;
pub use version::Ver;
pub use ops::attach_inline::Outcome as ConvertAttachmentOutcome;
mod propcheck;
mod props;
mod uricaps;
mod render;
mod send;
mod taskrec;
pub use taskrec::complete as complete_task;
pub use props::signal_time as reminder_signal_time;
mod xml;

pub use ops::userconfig::{folder_config_entries, inbox_dictionary_bool, mailbox_option, mailbox_option_entries, remove_mailbox_options, set_folder_config_entries, set_inbox_dictionary_bool, set_mailbox_options};
pub use ops::mailtips::tip_size;
pub use ops::misc::{PolicyTagRow, retention_policy_tags};
pub use ops::rules::{delete_outlook_blob, outlook_blob_exists, set_rule_enabled};

/// The id of the recurring master that the occurrence id `id` names (`None` when `id` is no occurrence id): what OWA's
/// `GetReminders` answers as `RecurringMasterItemId` for each occurrence.
pub fn occurrence_master_id(id: &str, address: &str) -> Option<String> {
    let d = ids::decode_item(id).ok()?;
    d.occurrence?;
    let ctx = ids::IdCtx { guid: d.guid, address: address.to_owned(), smtp_based: false };
    Some(ids::encode_stamped(&ctx, ids::Kind::Item, d.id, d.stamp, &[]))
}
pub use ops::query::{QueryTerms, SEARCH_INDEX_VERSION, enable_search_index, index_terms_of, index_text as search_index_text};

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use error::EwsError;
use ex_http::AppState;
use ex_store::{Account, Store};
use xml::{NS_M, NS_SOAP, NS_T, Node, Out};

/// `maxReceivedMessageSize` of the EWS binding (64 MiB).
const MAX_BODY: usize = 64 * 1024 * 1024;

const WSDL: &str = include_str!("../schemas/Services.wsdl");
const MESSAGES_XSD: &str = include_str!("../schemas/Messages.xsd");
const TYPES_XSD: &str = include_str!("../schemas/Types.xsd");

/// Everything an operation needs about the current request.
#[derive(Clone)]
pub struct Ctx {
    pub state: AppState,
    /// The mailbox the operation works in: the caller's own, or (see `Ctx::at`) the one an id names.
    pub acct: Account,
    /// The authenticated user.
    pub caller: Account,
    pub dir: ex_directory::Directory,
    pub ids: ids::IdCtx,
    pub ver: Ver,
    /// The operation came in through Outlook on the web's JSON service rather than as EWS. Exchange's JSON adapter
    /// runs the same command classes but in the mailbox's session time zone (see `props::completion_time`).
    pub owa: bool,
    /// The time zone the date-time properties of the answer are written in.
    pub tz: RequestZone,
    /// The culture of the request: the `MailboxCulture` header (`CallContext.ClientCulture`).
    pub culture: Option<String>,
}

tokio::task_local! {
    static SMIME_CONTROL: bool;
}

/// Runs `f` for a browser that has (or lacks) the S/MIME control.
pub async fn with_smime_control<F: std::future::Future>(installed: bool, f: F) -> F::Output {
    SMIME_CONTROL.scope(installed, f).await
}

impl Ctx {
    /// Signed messages are shown opened: Outlook on the web without the S/MIME control (only inside [`with_smime_control`]).
    pub(crate) fn opens_signed(&self) -> bool {
        self.owa && SMIME_CONTROL.try_with(|v| !*v).unwrap_or(false)
    }
}

/// `CallContext.RequestTimeZone` as the date-time properties of an answer use it: the zone of the request's `TimeZoneContext`
/// (SOAP header, or OWA's JSON `Header`), `ExTimeZone.UtcTimeZone` without one.
#[derive(Clone, Debug, Default)]
pub struct RequestZone(Option<ex_cal::Zone>);

impl RequestZone {
    /// `ExTimeZone.UtcTimeZone`.
    pub fn utc() -> Self {
        Self(None)
    }

    pub fn new(zone: ex_cal::Zone) -> Self {
        Self((!zone.is_utc()).then_some(zone))
    }

    pub fn zone(&self) -> ex_cal::Zone {
        self.0.clone().unwrap_or_else(ex_cal::Zone::utc)
    }

    /// The zone the properties of a request of `ver` are written in.
    /// UTC for a request of a version before Exchange2010 (`ExchangeVersion.Current.Supports(ExchangeVersion.Exchange2010)`).
    fn for_version(self, ver: Ver) -> Self {
        if ver >= Ver::EXCHANGE2010 { self } else { Self(None) }
    }

    /// `ExDateTimeConverter.ToSoapHeaderTimeZoneRelatedXsdDateTime`: the time in the request's zone with its offset
    /// (`ToOffsetXsdDateTime`: `yyyy-MM-ddTHH:mm:ss` and `+hh:mm`/`-hh:mm`, `Z` when the offset at that time is zero).
    pub fn xsd(&self, t: chrono::DateTime<chrono::Utc>) -> String {
        let Some(z) = &self.0 else { return props::fmt_dt(t) };
        let off = z.offset_at(t);
        let local = z.to_local(t).format("%Y-%m-%dT%H:%M:%S");
        if off == 0 {
            return format!("{local}Z");
        }
        let m = off.unsigned_abs() / 60;
        format!("{local}{}{:02}:{:02}", if off < 0 { '-' } else { '+' }, m / 60, m % 60)
    }

    /// A stored date-time (`props::fmt_dt`, UTC) as [`RequestZone::xsd`] writes it; text that is no date-time is kept.
    pub fn xsd_text(&self, s: &str) -> String {
        match (&self.0, props::parse_dt(s)) {
            (Some(_), Some(t)) => self.xsd(t),
            _ => s.to_owned(),
        }
    }
}

impl Ctx {
    pub fn store(&self) -> &Store {
        &self.state.store
    }
    pub fn aid(&self) -> i64 {
        self.acct.id
    }
}

/// Handles every request under `/EWS` (the path has not been rewritten).
pub async fn handle(state: AppState, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let acct = match state.authenticate(&parts.headers).await {
        Ok(a) => a,
        Err(r) => return common_headers(&state, r),
    };
    let path = parts.uri.path().to_ascii_lowercase();
    let path = path.trim_end_matches('/');
    let query = parts.uri.query().unwrap_or_default().to_ascii_lowercase();
    let host = state.config.hostname.clone();
    let resp = match (&parts.method, path) {
        (&Method::GET, "/ews/exchange.asmx") if query == "wsdl" => redirect(StatusCode::TEMPORARY_REDIRECT, &format!("https://{host}/EWS/Services.wsdl")),
        (&Method::GET, "/ews/exchange.asmx") if query == "disco" => disco(&host),
        // Live capture: a plain GET returns the stock ASMX "You have created a service" page, HEAD redirects to the WSDL.
        (&Method::GET, "/ews/exchange.asmx") => service_page(&host),
        (&Method::HEAD, "/ews/exchange.asmx") => {
            // X-OAuth-Enabled is whether `OAuthAuthModule` is in the back end's module list, which the lab's is not
            // (CallContext.IsOAuthEndpointEnabled), whatever Auth Servers exist.
            let mut r = redirect(StatusCode::FOUND, "/ews/Services.wsdl");
            let h = r.headers_mut();
            h.insert("X-WSSecurity-Enabled", HeaderValue::from_static("True"));
            h.insert("X-WSSecurity-For", HeaderValue::from_static("None"));
            h.insert("X-OAuth-Enabled", HeaderValue::from_static("False"));
            r
        }
        (&Method::GET | &Method::HEAD, "/ews/services.wsdl") => xml_static(WSDL),
        (&Method::GET | &Method::HEAD, "/ews/messages.xsd") => xml_static(MESSAGES_XSD),
        (&Method::GET | &Method::HEAD, "/ews/types.xsd") => xml_static(TYPES_XSD),
        (&Method::OPTIONS, "/ews/exchange.asmx") => {
            let mut r = Response::new(Body::empty());
            r.headers_mut().insert(header::ALLOW, HeaderValue::from_static("OPTIONS, TRACE, GET, HEAD, POST"));
            r.headers_mut().insert("Public", HeaderValue::from_static("OPTIONS, TRACE, GET, HEAD, POST"));
            r
        }
        (&Method::POST, "/ews/exchange.asmx") => {
            // A SOAP request opens a mailbox session (ClientType WebServices, a user client type), whose logon
            // runs `MapiLogon.UpdateLastLogonTime` and whose release runs `UpdateLastLogoffTime`.
            state.store.record_session(acct.id, ex_store::activity::SessionKind::Ews).await;
            let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
                Ok(b) => b,
                Err(_) => {
                    tracing::debug!(status = 413, "EWS request refused: body too large or unreadable");
                    return common_headers(&state, StatusCode::PAYLOAD_TOO_LARGE.into_response());
                }
            };
            // Lab: ASMX serves SOAP 1.1 only. Any other media type (application/soap+xml, text/plain, none) is a bare 415.
            let media = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).and_then(|v| v.split(';').next()).map(str::trim);
            if !media.is_some_and(|m| m.eq_ignore_ascii_case("text/xml")) {
                tracing::debug!(status = 415, content_type = %clip(media.unwrap_or("-"), 80), "EWS request refused: not SOAP 1.1 (text/xml)");
                let mut r = Response::new(Body::empty());
                *r.status_mut() = StatusCode::UNSUPPORTED_MEDIA_TYPE;
                return common_headers(&state, r);
            }
            if bytes.is_empty() {
                // Live capture: an authenticated empty POST is a bare 400 (anonymous ones are challenged first).
                tracing::debug!(status = 400, "EWS request refused: empty body");
                return common_headers(&state, bad_request());
            }
            soap(state.clone(), acct, &parts.headers, &bytes).await
        }
        // Lab: the REST-style photo endpoint (`UriTemplate` `s/GetUserPhoto`); any authenticated user may ask for any mailbox.
        (&Method::GET, "/ews/exchange.asmx/s/getuserphoto") => {
            let inm = parts.headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok());
            match refuse_caller(&state, acct.id, &parts.headers).await {
                Some(r) => r,
                None => ops::photo::rest(&state.store, parts.uri.query().unwrap_or_default(), inm).await,
            }
        }
        (_, "/ews/exchange.asmx") => {
            let mut r = StatusCode::METHOD_NOT_ALLOWED.into_response();
            r.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD, OPTIONS, TRACE"));
            r
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    };
    common_headers(&state, resp)
}

fn redirect(code: StatusCode, to: &str) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

fn disco(host: &str) -> Response {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><discovery xmlns=\"http://schemas.xmlsoap.org/disco/\"><contractRef ref=\"https://{host}/EWS/Exchange.asmx?wsdl\" docRef=\"https://{host}/EWS/Exchange.asmx\" xmlns=\"http://schemas.xmlsoap.org/disco/scl/\"/></discovery>"
    );
    let mut r = Response::new(Body::from(body));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/xml; charset=UTF-8"));
    r
}

/// The ASMX help page Exchange returns for `GET /EWS/Exchange.asmx` (trimmed of its CSS).
fn service_page(host: &str) -> Response {
    let body = format!(
        "<HTML lang=\"en\">\n<HEAD>\n<link rel=\"alternate\" type=\"text/xml\" href=\"https://{host}/EWS/Exchange.asmx?disco\"/>\n<TITLE>Service</TITLE>\n</HEAD>\n<BODY>\n<DIV id=\"content\" role=\"main\">\n<h1 class=\"heading1\">Service</h1>\n<BR/>\n<P class=\"intro\">You have created a service.<P class='intro'>To test this service, you will need to create a client and use it to call the service. You can do this using the svcutil.exe tool from the command line with the following syntax:</P> <BR/>\n<PRE>svcutil.exe <A HREF=\"https://{host}/EWS/Services.wsdl\">https://{host}/EWS/Services.wsdl</A>\n</PRE>\n</P>\n</DIV>\n</BODY>\n</HTML>"
    );
    let mut r = Response::new(Body::from(body));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=UTF-8"));
    r
}

fn xml_static(text: &'static str) -> Response {
    let mut r = Response::new(Body::from(text));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/xml; charset=utf-8"));
    r
}

/// Answers are `Cache-Control: private` (ASP.NET; lab: the SOAP replies and the GET help page). The IIS and
/// front-end headers (`X-FEServer`, `request-id`, ...) are added for every virtual directory by `ex_http::iis`.
fn common_headers(_state: &AppState, mut r: Response) -> Response {
    // Lab: every answer of the ASMX handler is `private`: the 200 replies, the 500 faults and the bare 400/415 refusals.
    // The IIS-level answers (401 challenge, 404, 405, 413) are not.
    if matches!(r.status(), StatusCode::OK | StatusCode::INTERNAL_SERVER_ERROR | StatusCode::BAD_REQUEST | StatusCode::UNSUPPORTED_MEDIA_TYPE) {
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    }
    r
}

/// The refusal of a caller whose mailbox may not use Exchange Web Services (`EwsEnabled`, `EwsAllow*`,
/// `EwsApplicationAccessPolicy`); `None` lets the request through. A failed read of the settings is a 500.
async fn refuse_caller(state: &AppState, account: i64, headers: &axum::http::HeaderMap) -> Option<Response> {
    let status = match ex_directory::casmailbox::load(&state.store, account).await {
        Ok(s) => {
            let agent = headers.get(header::USER_AGENT).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
            if s.ews_allowed(agent.as_deref().unwrap_or_default()) {
                return None;
            }
            StatusCode::FORBIDDEN
        }
        Err(e) => {
            tracing::error!(error = %e, "protocol switches");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    let mut r = Response::new(Body::empty());
    *r.status_mut() = status;
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    Some(r)
}

fn server_version_header(ver: Ver) -> String {
    let mut o = Out::new();
    let mut attrs = vec![
        ("MajorVersion", "15"),
        ("MinorVersion", "2"),
        ("MajorBuildNumber", "2562"),
        ("MinorBuildNumber", "57"),
    ];
    if ver >= Ver::EXCHANGE2007_SP1 {
        attrs.push(("Version", ver.server_version_info()));
    }
    attrs.push(("xmlns:h", NS_T));
    // Live capture: the default namespace is declared as well.
    attrs.push(("xmlns", NS_T));
    attrs.push(("xmlns:xsd", "http://www.w3.org/2001/XMLSchema"));
    attrs.push(("xmlns:xsi", "http://www.w3.org/2001/XMLSchema-instance"));
    o.empty("h:ServerVersionInfo", &attrs);
    o.finish()
}

pub(crate) fn envelope(ver: Ver, body: &str) -> Vec<u8> {
    let mut out = String::with_capacity(body.len() + 512);
    out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>");
    out.push_str(&format!("<s:Envelope xmlns:s=\"{NS_SOAP}\"><s:Header>"));
    out.push_str(&server_version_header(ver));
    // Live capture: the body element carries the xsi/xsd declarations.
    out.push_str("</s:Header><s:Body xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">");
    out.push_str(body);
    out.push_str("</s:Body></s:Envelope>");
    out.into_bytes()
}

fn soap_response(status: StatusCode, ver: Ver, body: &str) -> Response {
    let mut r = Response::new(Body::from(envelope(ver, body)));
    *r.status_mut() = status;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/xml; charset=utf-8"));
    r
}

/// Request-level fault: HTTP 500, and (live capture) no `ServerVersionInfo` header at all.
fn fault(_ver: Ver, e: &EwsError) -> Response {
    let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"{NS_SOAP}\"><s:Body>{}</s:Body></s:Envelope>", error::fault_body(e));
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/xml; charset=utf-8"));
    r
}

/// The web methods of `WebMethodMetadata` registered with `isPublic: false`.
const NON_PUBLIC_METHODS: &[&str] = &[
    "CompleteFindInGALSpeechRecognition", "CreateConnectedAccount", "CreateUMCallDataRecord", "CreateUMPrompt", "DeleteConnectedAccount",
    "DeleteUMPrompts", "GetClientExtension", "GetClientIntent", "GetOMEConfiguration", "GetUMCallDataRecords", "GetUMCallSummary", "GetUMPin",
    "GetUMPrompt", "GetUMPromptNames", "GetUMSubscriberCallAnsweringData", "InitUMMailbox", "PostModernGroupItem", "ResetUMMailbox", "SaveUMPin",
    "SetClientExtension", "SetOMEConfiguration", "StartFindInGALSpeechRecognition", "UpdateGroupMailbox", "UpdateMailboxAssociation", "ValidateUMPin",
];

/// Exchange answers a body that is not a SOAP 1.1 envelope (or has no operation) with a bare 400.
fn bad_request() -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::BAD_REQUEST;
    r
}

/// Parsed SOAP headers we act on.
struct SoapHeaders {
    ver: Ver,
    /// The `ConnectingSID` of an `ExchangeImpersonation` header.
    impersonate: Option<impersonation::ConnectingSid>,
    /// The zone of the `TimeZoneContext` header.
    tz: RequestZone,
    /// The culture of the `MailboxCulture` header.
    culture: Option<String>,
}

/// The SOAP headers EWS understands (`Types.xsd` `SOAPHeaders`); another header with `mustUnderstand` is a
/// `MustUnderstand` fault (lab).
const UNDERSTOOD_HEADERS: &[&str] = &[
    "RequestServerVersion",
    "ExchangeImpersonation",
    "MailboxCulture",
    "TimeZoneContext",
    "DateTimePrecision",
    "ManagementRole",
    "SerializedSecurityContext",
    "ServerVersionInfo",
    "SupportedCapabilities",
    "OpenAsAdminOrSystemService",
    "ConnectingSID",
    "RecipientAddress",
];

/// The `s:MustUnderstand` fault of the WCF stack (lab text, trailing blank included).
fn must_understand_fault(name: &str, ns: &str) -> Response {
    let text = format!(
        "The header '{name}' from the namespace '{ns}' was not understood by the recipient of this message, causing the message to not be processed.  This error typically indicates that the sender of this message has enabled a communication protocol that the receiver cannot process.  Please ensure that the configuration of the client's binding is consistent with the service's binding. "
    );
    let mut o = Out::new();
    o.start("s:Fault", &[]);
    o.el("faultcode", "s:MustUnderstand");
    o.el_attrs("faultstring", &[("xml:lang", "en-US")], &text);
    o.end("s:Fault");
    let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"{NS_SOAP}\"><s:Body>{}</s:Body></s:Envelope>", o.finish());
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/xml; charset=utf-8"));
    r
}

/// Either an EWS fault or the WCF `MustUnderstand` one.
enum HeaderFault {
    Ews(EwsError),
    Understand(String, String),
}

impl From<EwsError> for HeaderFault {
    fn from(e: EwsError) -> Self {
        HeaderFault::Ews(e)
    }
}

fn read_headers(env: &Node) -> Result<SoapHeaders, HeaderFault> {
    let mut ver = Ver::EXCHANGE2007;
    let mut impersonate = None;
    let mut tz = RequestZone::utc();
    let mut culture = None;
    let Some(h) = env.child(NS_SOAP, "Header") else { return Ok(SoapHeaders { ver, impersonate, tz, culture }) };
    let mut seen = false;
    for c in h.children.iter() {
        if c.ns != NS_T {
            continue;
        }
        if !UNDERSTOOD_HEADERS.contains(&c.name.as_str()) {
            // The WCF dispatcher rejects a header marked mustUnderstand that no behavior claims.
            if c.attr("mustUnderstand").and_then(xml::parse_bool).unwrap_or(false) {
                return Err(HeaderFault::Understand(c.name.clone(), c.ns.clone()));
            }
            continue;
        }
        match c.name.as_str() {
            "RequestServerVersion" => {
                if seen {
                    return Err(EwsError::new("ErrorDuplicateSOAPHeader").into());
                }
                seen = true;
                // Live capture: a name `ExchangeVersionType` does not define (or mis-cased) fails schema validation, a plain
                // ErrorInvalidRequest fault; every member passes, the internal ones (V2_6, V2016_11_07, ...) included.
                ver = c.attr("Version").and_then(Ver::from_soap_header).ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
            }
            "ExchangeImpersonation" => {
                // A header without a ConnectingSID is as empty as one without a value: ErrorInvalidExchangeImpersonationHeaderData.
                let form = |s: &xml::Node, n: &str| s.child(NS_T, n).map(|e| e.text.clone()).unwrap_or_default();
                let sid = c.t("ConnectingSID");
                impersonate = Some(match sid {
                    Some(s) => impersonation::ConnectingSid {
                        principal_name: form(s, "PrincipalName"),
                        sid: form(s, "SID"),
                        primary_smtp: form(s, "PrimarySmtpAddress"),
                        smtp: form(s, "SmtpAddress"),
                    },
                    None => impersonation::ConnectingSid::default(),
                });
            }
            "TimeZoneContext" => {
                if let Some(id) = c.t("TimeZoneDefinition").and_then(|d| d.attr("Id")) {
                    let known = tzdef::ZONES.iter().any(|(z, ..)| z.eq_ignore_ascii_case(id)) || ex_cal::mapi_recur::zone_display_name(id).is_some();
                    if !known {
                        let mut e = EwsError::msg("ErrorTimeZone", "A time zone with the specified ID could not be found.");
                        let mut o = Out::new();
                        o.el_attrs("t:Value", &[("Name", "Id")], id);
                        e.message_xml = Some(o.finish());
                        return Err(e.into());
                    }
                }
                if let Some(def) = c.t("TimeZoneDefinition") {
                    tz = match tzdef::parse_definition(def) {
                        Some((_, Some(rules))) => RequestZone::new(ex_cal::Zone::from_rules_matched(&rules)),
                        Some((id, None)) if id.eq_ignore_ascii_case("tzone://Microsoft/Utc") => RequestZone::utc(),
                        Some((id, None)) => match ex_cal::Zone::resolve(&id) {
                            Some(z) => RequestZone::new(z),
                            None => {
                                tracing::warn!(zone = %id, "EWS: TimeZoneContext names a zone without rules here, the answer is in UTC");
                                RequestZone::utc()
                            }
                        },
                        None => RequestZone::utc(),
                    };
                }
            }
            "ManagementRole" => {
                let roles = |name: &str| c.t(name).map(|r| r.children.iter().filter(|x| x.ns == NS_T && x.name == "Role").count()).unwrap_or(0);
                if roles("UserRoles") == 0 || roles("ApplicationRoles") > 0 {
                    return Err(EwsError::msg("ErrorInvalidManagementRoleHeader", "The ManagementRole header in this request must contain at least one user role and no application role.").into());
                }
            }
            // A serialized security context is a token only another Exchange server can issue.
            "SerializedSecurityContext" => {
                return Err(EwsError::msg("ErrorInvalidSerializedAccessToken", "Invalid serialized access token.").into());
            }
            "MailboxCulture" => {
                let t = c.text.trim();
                culture = (!t.is_empty()).then(|| t.to_owned());
            }
            // DateTimePrecision, ...: accepted and ignored.
            _ => {}
        }
    }
    Ok(SoapHeaders { ver, impersonate, tz, culture })
}

/// Names of the server's `DistinguishedFolderIdName` enumeration (`Services.Core.Types`; case-sensitive). Both the SOAP
/// endpoint (lab: `clutter`, `relevantcontacts`, `allitems` are accepted over SOAP although the published schema lacks them)
/// and OWA's JSON service validate against it.
const DISTINGUISHED_SERVER: &str = include_str!("distinguished_owa.txt");

/// `UnindexedFieldURIType`: the server's `PropertyUriEnum` (829 members; the published `Types.xsd` lists 372 of them).
/// Lab: the `activity:`, `booking:`, `abchperson:`, `persona:` ... paths the published schema lacks are accepted too.
const FIELD_URIS: &str = include_str!("field_uris.txt");

/// Does a request name a `FieldURI` outside the enumeration? (Lab: an ErrorInvalidRequest fault, in every operation.)
fn has_unknown_field_uri(n: &Node) -> bool {
    static SET: std::sync::OnceLock<std::collections::HashSet<&'static str>> = std::sync::OnceLock::new();
    if n.name == "FieldURI"
        && n.ns == NS_T
        && let Some(u) = n.attr("FieldURI")
        && !SET.get_or_init(|| FIELD_URIS.lines().collect()).contains(u)
    {
        return true;
    }
    // `IndexedFieldURI` names a member of `DictionaryURIType` (lab: any other value is the same fault).
    if n.name == "IndexedFieldURI" && n.ns == NS_T && !n.attr("FieldURI").is_some_and(uricaps::is_dictionary_uri) {
        return true;
    }
    // The `Key` of a contact dictionary entry is an enumeration (lab: another key fails deserialization).
    if n.ns == NS_T
        && matches!(n.name.as_str(), "EmailAddresses" | "ImAddresses" | "PhoneNumbers" | "PhysicalAddresses")
        && n.children.iter().any(|e| e.name == "Entry" && e.attr("Key").is_some_and(|k| !uricaps::entry_key_valid(&n.name, k)))
    {
        return true;
    }
    n.children.iter().any(has_unknown_field_uri)
}

/// Does a `CreateItem` carry one of the response objects that exist only in OWA's JSON contracts?
fn has_json_only_create_item(op: &Node) -> bool {
    op.name == "CreateItem"
        && op.ns == NS_M
        && op.children.iter().filter(|c| c.name == "Items").any(|items| items.children.iter().any(|i| matches!(i.name.as_str(), "ApproveRequestItem" | "RejectRequestItem" | "VotingResponseItem")))
}

fn has_unknown_distinguished_id(n: &Node, names: &str) -> bool {
    if n.name == "DistinguishedFolderId"
        && let Some(id) = n.attr("Id")
        && !names.split_whitespace().any(|d| d == id)
    {
        return true;
    }
    n.children.iter().any(|c| has_unknown_distinguished_id(c, names))
}

/// What one SOAP request tells the log: operation, requested version and (for a fault) its code and text.
#[derive(Default)]
struct Trace {
    op: String,
    version: Option<String>,
    code: Option<String>,
    message: String,
    /// Extra reason where the answer's own text does not say (bare 400s, validation faults with a stock message).
    reason: &'static str,
    internal: bool,
}

impl Trace {
    fn note(&mut self, reason: &'static str) {
        self.reason = reason;
    }
    /// Records a request-level fault (HTTP 500) and builds the answer.
    fn fault(&mut self, ver: Ver, e: &EwsError) -> Response {
        self.code = Some(e.code.to_owned());
        self.message = clip(&e.message, 300);
        self.internal = matches!(e.code, "ErrorInternalServerError" | "ErrorInternalServerTransientError");
        fault(ver, e)
    }
}

/// At most `max` characters, on one line.
fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

async fn soap(state: AppState, acct: Account, headers: &axum::http::HeaderMap, bytes: &[u8]) -> Response {
    let mut tr = Trace::default();
    let address = acct.primary_address.clone();
    let r = soap_inner(state, acct, headers, bytes, &mut tr).await;
    let status = r.status().as_u16();
    // Diagnostics: the per-message ResponseCodes of the answer (an HTTP 200 can carry errors for single items), and
    // an optional dump of one mailbox's requests and answers (EXMAIL_EWS_DUMP=<dir>, EXMAIL_EWS_DUMP_USER=<address>).
    // GetStreamingEvents answers with a long-lived stream: never buffer it.
    let (r, errors) = if tr.op == "GetStreamingEvents" {
        (r, String::new())
    } else {
        let (parts, body) = r.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
        let errors = response_errors(&body);
        dump(&address, bytes, &body);
        (Response::from_parts(parts, Body::from(body)), errors)
    };
    let (op, ver) = (tr.op.as_str(), tr.version.as_deref().unwrap_or("-"));
    if !errors.is_empty() {
        tracing::debug!(operation = op, version = ver, status, errors = %errors, "EWS response messages with errors");
    }
    if let Some(code) = &tr.code {
        if tr.internal {
            tracing::warn!(operation = op, version = ver, status, code = %code, message = %tr.message, reason = tr.reason, "EWS fault");
        } else {
            tracing::debug!(operation = op, version = ver, status, code = %code, message = %tr.message, reason = tr.reason, "EWS fault");
        }
    } else if !tr.reason.is_empty() {
        tracing::debug!(operation = op, version = ver, status, reason = tr.reason, "EWS request refused");
    } else {
        tracing::debug!(operation = op, version = ver, status, "EWS request");
    }
    r
}

/// The ResponseCode values other than NoError in an answer, as `code*count` pairs.
fn response_errors(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let mut counts: Vec<(String, usize)> = Vec::new();
    for part in text.split("ResponseCode>").skip(1).step_by(2) {
        let code = part.split('<').next().unwrap_or("").trim();
        if code.is_empty() || code == "NoError" {
            continue;
        }
        match counts.iter_mut().find(|(c, _)| c == code) {
            Some((_, n)) => *n += 1,
            None => counts.push((clip(code, 60), 1)),
        }
    }
    counts.iter().map(|(c, n)| format!("{c}*{n}")).collect::<Vec<_>>().join(",")
}

fn dump(address: &str, req: &[u8], resp: &[u8]) {
    let (Ok(dir), Ok(user)) = (std::env::var("EXMAIL_EWS_DUMP"), std::env::var("EXMAIL_EWS_DUMP_USER")) else {
        return;
    };
    if !user.eq_ignore_ascii_case(address) {
        return;
    }
    use std::io::Write;
    let path = std::path::Path::new(&dir).join(format!("ews-{}.log", chrono::Utc::now().format("%Y%m%d-%H")));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "=== {} REQUEST\n{}\n=== RESPONSE\n{}\n", chrono::Utc::now().format("%H:%M:%S%.3f"), String::from_utf8_lossy(req), String::from_utf8_lossy(resp));
    }
}

async fn soap_inner(state: AppState, acct: Account, headers: &axum::http::HeaderMap, bytes: &[u8], tr: &mut Trace) -> Response {
    // Live capture: malformed XML, a non-SOAP root and an empty SOAP body all give an empty HTTP 400.
    let Ok(doc) = xml::parse(bytes) else {
        tr.note("bad request: body is not well-formed XML");
        return bad_request();
    };
    if doc.ns != NS_SOAP || doc.name != "Envelope" {
        tr.note("bad request: root element is not a SOAP 1.1 Envelope");
        return bad_request();
    }
    tr.op = doc.child(NS_SOAP, "Body").and_then(|b| b.children.first()).map(|o| clip(&o.name, 80)).unwrap_or_default();
    tr.version = doc
        .child(NS_SOAP, "Header")
        .and_then(|h| h.children.iter().find(|c| c.ns == NS_T && c.name == "RequestServerVersion"))
        .and_then(|c| c.attr("Version"))
        .map(|v| clip(v, 40));
    let hdr = match read_headers(&doc) {
        Ok(h) => h,
        Err(HeaderFault::Ews(e)) => return tr.fault(Ver::EXCHANGE2007, &e),
        Err(HeaderFault::Understand(n, ns)) => {
            tr.code = Some("s:MustUnderstand".into());
            tr.message = clip(&format!("header '{n}' from namespace '{ns}' not understood"), 300);
            return must_understand_fault(&n, &ns);
        }
    };
    let Some(op) = doc.child(NS_SOAP, "Body").and_then(|b| b.children.first()) else {
        tr.note("bad request: SOAP body has no operation element");
        return bad_request();
    };
    let mut ctx = Ctx {
        dir: access::directory_for(&state),
        caller: acct.clone(),
        ids: ids::IdCtx {
            guid: ex_core::ids::mailbox_guid(&acct.primary_address),
            address: acct.primary_address.clone(),
            smtp_based: hdr.ver < Ver::EXCHANGE2007_SP1,
        },
        state,
        acct,
        ver: hdr.ver,
        owa: false,
        tz: hdr.tz.clone().for_version(hdr.ver),
        culture: hdr.culture.clone(),
    };
    if let Some(c) = hdr.impersonate.as_ref() {
        // The request runs as the impersonated mailbox.
        match impersonation::apply(&ctx, c).await {
            Ok(t) => ctx = t,
            Err(e) => return tr.fault(hdr.ver, &e),
        }
    }
    // True for an impersonating request, else the caller's EWS access settings.
    if !ctx.owa
        && hdr.impersonate.is_none()
        && let Some(r) = refuse_caller(&ctx.state, ctx.caller.id, headers).await
    {
        return r;
    }
    // A web method that is not public (`WebMethodMetadata`, `isPublic: false`) is
    // for callers with the call-as-system right; every other caller gets the fault before the request is read (lab: a mailbox
    // user's GetClientExtension / SetClientExtension / GetClientIntent / GetOMEConfiguration answer it).
    if NON_PUBLIC_METHODS.contains(&op.name.as_str()) {
        let e = EwsError::new("ErrorTokenSerializationDenied");
        return tr.fault(hdr.ver, &e);
    }
    if has_unknown_distinguished_id(op, DISTINGUISHED_SERVER) {
        // Live capture: an id outside the server's DistinguishedFolderIdName enumeration (a superset of the published
        // schema's: `clutter`, `archive`, `relevantcontacts`, `allitems`, ...) is a plain ErrorInvalidRequest fault.
        tr.note("unknown DistinguishedFolderId");
        return tr.fault(hdr.ver, &EwsError::new("ErrorInvalidRequest"));
    }
    if has_unknown_field_uri(op) {
        tr.note("unknown FieldURI, IndexedFieldURI or dictionary entry key");
        return tr.fault(hdr.ver, &EwsError::new("ErrorInvalidRequest"));
    }
    if !ctx.owa && has_json_only_create_item(op) {
        tr.note("CreateItem names a type that only OWA's JSON service has");
        return tr.fault(hdr.ver, &EwsError::msg("ErrorInvalidRequest", "Id must be non-empty."));
    }
    if op.ns != NS_M {
        tr.note("operation element is not in the EWS messages namespace");
        return tr.fault(hdr.ver, &EwsError::new("ErrorInvalidRequest"));
    }
    if op.name == "GetUserPhoto" {
        // Lab: the answer carries its own HTTP status (404 without a photo) and the photo's `ETag` and `Expires`.
        let inm = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok());
        return match ops::photo::soap(&ctx.state.store, op, inm).await {
            Ok((status, extra, xml)) => {
                let mut r = soap_response(status, hdr.ver, &xml);
                for (k, v) in extra {
                    if let Ok(v) = HeaderValue::from_str(&v) {
                        r.headers_mut().insert(k, v);
                    }
                }
                r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
                r
            }
            Err(e) => {
                tr.fault(hdr.ver, &e)
            }
        };
    }
    if op.name == "GetStreamingEvents" {
        return match ops::notify::get_streaming_events(ctx, op).await {
            Ok(r) => r,
            Err(e) => {
                tr.fault(hdr.ver, &e)
            }
        };
    }
    match ops::dispatch(&ctx, op).await {
        Ok(xml) => soap_response(StatusCode::OK, hdr.ver, &xml),
        Err(e) => {
            tr.fault(hdr.ver, &e)
        }
    }
}

/// Outcome of [`run_operation`] when the operation fails as a whole (a SOAP fault in EWS).
#[derive(Debug, Clone)]
pub struct OperationFault {
    /// The `ResponseCode` (`ErrorInvalidRequest`, ...).
    pub code: String,
    pub message: String,
}

/// Runs one EWS operation for `acct` without the HTTP/SOAP envelope: `request` is the operation element
/// (`<m:FindItem xmlns:m=... xmlns:t=...>...`), the result its response element (`<m:FindItemResponse>...`).
/// Outlook on the web's JSON service calls the same command classes as EWS; its adapter converts JSON to this
/// XML and back (see `ex-owa`). `version` is the `RequestServerVersion` name (`Exchange2016`, ...).
pub async fn run_operation(state: AppState, acct: Account, version: &str, request: &[u8]) -> Result<String, OperationFault> {
    run_operation_in(state, acct, version, RequestZone::utc(), request).await
}

/// [`run_operation`] for a request whose `TimeZoneContext` names `tz` (`CallContext.RequestTimeZone`).
pub async fn run_operation_in(state: AppState, acct: Account, version: &str, tz: RequestZone, request: &[u8]) -> Result<String, OperationFault> {
    let fault = |e: &EwsError| OperationFault { code: e.code.to_owned(), message: e.message.clone() };
    let ver = Ver::parse(version).unwrap_or(Ver::EXCHANGE2016);
    let doc = xml::parse(request).map_err(|m| OperationFault { code: "ErrorInvalidRequest".into(), message: m })?;
    let ctx = Ctx {
        dir: access::directory_for(&state),
        caller: acct.clone(),
        ids: ids::IdCtx { guid: ex_core::ids::mailbox_guid(&acct.primary_address), address: acct.primary_address.clone(), smtp_based: ver < Ver::EXCHANGE2007_SP1 },
        state,
        acct,
        ver,
        owa: true,
        tz: tz.for_version(ver),
        culture: None,
    };
    if doc.ns != NS_M || has_unknown_distinguished_id(&doc, DISTINGUISHED_SERVER) {
        return Err(fault(&EwsError::new("ErrorInvalidRequest")));
    }
    ops::dispatch(&ctx, &doc).await.map_err(|e| fault(&e))
}

/// OWA's `ConvertAttachmentToInline` (`attachment_id` is an EWS AttachmentId): see `ops::attach_inline`.
pub async fn convert_attachment_to_inline(state: AppState, acct: Account, attachment_id: &str) -> ConvertAttachmentOutcome {
    let ctx = Ctx {
        dir: access::directory_for(&state),
        caller: acct.clone(),
        ids: ids::IdCtx { guid: ex_core::ids::mailbox_guid(&acct.primary_address), address: acct.primary_address.clone(), smtp_based: false },
        state,
        acct,
        ver: Ver::EXCHANGE2016,
        owa: true,
        tz: RequestZone::utc(),
        culture: None,
    };
    ops::attach_inline::convert(&ctx, attachment_id).await
}

/// `GetInboxRules` over every rule of the Inbox, hidden ones included (`Get-InboxRule -IncludeHidden`).
pub async fn all_inbox_rules(state: AppState, acct: Account) -> Result<String, OperationFault> {
    let fault = |e: &EwsError| OperationFault { code: e.code.to_owned(), message: e.message.clone() };
    let doc = xml::parse(format!("<m:GetInboxRules xmlns:m=\"{NS_M}\" xmlns:t=\"{NS_T}\"/>").as_bytes()).map_err(|m| OperationFault { code: "ErrorInvalidRequest".into(), message: m })?;
    let ctx = Ctx {
        dir: access::directory_for(&state),
        caller: acct.clone(),
        ids: ids::IdCtx { guid: ex_core::ids::mailbox_guid(&acct.primary_address), address: acct.primary_address.clone(), smtp_based: false },
        state,
        acct,
        ver: Ver::EXCHANGE2016,
        owa: true,
        tz: RequestZone::utc(),
        culture: None,
    };
    ops::rules::all_inbox_rules(&ctx, &doc).await.map_err(|e| fault(&e))
}

/// The EWS ids of a mailbox's objects for callers that build their own payloads (OWA's notifications): the ids of requests of
/// Exchange2007_SP1 or later (the mailbox GUID is the moniker).
pub struct EwsIds(ids::IdCtx);

impl EwsIds {
    pub fn new(acct: &Account) -> Self {
        Self(ids::IdCtx { guid: ex_core::ids::mailbox_guid(&acct.primary_address), address: acct.primary_address.clone(), smtp_based: false })
    }
    pub fn folder(&self, id: i64) -> String {
        ids::encode_folder(&self.0, id)
    }
    /// An id without the item's generation: it resolves, but its string differs from the one EWS answers for the item
    /// (a moved item gets a new id in Exchange). Use [`EwsIds::item_of`] where the item is at hand.
    pub fn item(&self, id: i64) -> String {
        ids::encode_item(&self.0, id)
    }
    /// The id EWS answers for this item (identical across FindItem, GetItem, sync and notifications).
    pub fn item_of(&self, item: &ex_store::Item) -> String {
        ids::item_id(&self.0, item)
    }
    /// The id of the conversation a message with this subject belongs to (`ex_store::conversation::id`).
    pub fn conversation(&self, subject: &str) -> String {
        ids::encode_conversation(&self.0, &ex_store::conversation::id(subject))
    }
    /// The store id of a folder id of this mailbox, `None` when it is malformed or names another mailbox.
    pub fn folder_store_id(&self, s: &str) -> Option<i64> {
        ids::decode_folder(s).ok().filter(|d| d.guid == self.0.guid).map(|d| d.id)
    }
    /// The store id of an item id of this mailbox, `None` when it is malformed or names another mailbox.
    pub fn item_store_id(&self, s: &str) -> Option<i64> {
        ids::decode_item(s).ok().filter(|d| d.guid == self.0.guid).map(|d| d.id)
    }
    /// The store id of an item id of this mailbox and, when it names one occurrence of a series, the start of that occurrence
    /// (unix seconds, as the series generates it).
    pub fn item_and_occurrence(&self, s: &str) -> Option<(i64, Option<i64>)> {
        ids::decode_item(s).ok().filter(|d| d.guid == self.0.guid).map(|d| (d.id, d.occurrence))
    }
    /// `ChangeKey` of a folder / item last changed at `modseq`.
    pub fn folder_change_key(&self, modseq: i64) -> String {
        ids::change_key(&self.0.guid, ids::Kind::Folder, modseq)
    }
    pub fn item_change_key(&self, modseq: i64) -> String {
        ids::change_key(&self.0.guid, ids::Kind::Item, modseq)
    }
    /// The `ChangeKey` EWS answers for this item (its type comes from the item class).
    pub fn change_key_of(&self, item: &ex_store::Item) -> String {
        ids::item_change_key(&self.0.guid, item)
    }
    /// The id of a persona (`PersonaIdConverter.PersonIdToEwsId`): `00 | 04 | i16 length | mailbox GUID text | i16 16 | PersonId`,
    /// the layout of the conversation id (recorded on the lab server).
    pub fn persona(&self, person: &[u8; 16]) -> String {
        ids::encode_conversation(&self.0, person)
    }
    /// The 16 `PersonId` bytes of a persona id (`PersonaIdConverter.EwsIdToPersonId`: the mailbox in the id is not looked at).
    /// `Err` is the EWS error code.
    pub fn person_of_persona(s: &str) -> Result<[u8; 16], &'static str> {
        ids::decode_conversation(s).map(|(_, b)| b).map_err(|e| e.code)
    }
    /// The `PersonId` of a contact item: exmail derives it from the item id, which survives every update and move
    /// (Exchange keeps a `PersonId` property on the contact; its value is not observable except through the persona id).
    pub fn person_of_item(&self, item_id: i64) -> [u8; 16] {
        ids::person_of_item(&self.0.guid, item_id)
    }
    /// The item a `PersonId` derived by [`EwsIds::person_of_item`] names, `None` for any other value.
    pub fn item_of_person(&self, person: &[u8; 16]) -> Option<i64> {
        ids::item_of_person(&self.0.guid, person)
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_impersonation;
#[cfg(test)]
mod tests_search_index;
#[cfg(test)]
mod tests_execute_search;
#[cfg(test)]
mod tests_conv_index;
#[cfg(test)]
mod tests_archive;
#[cfg(test)]
mod tests_photo;
#[cfg(test)]
mod tests_bench;
#[cfg(test)]
mod tests_find_item_index;
#[cfg(test)]
mod tests_modified_time;
#[cfg(test)]
mod tests_flag;
#[cfg(test)]
mod tests_msg_size;
#[cfg(test)]
mod tests_lab_shapes;
#[cfg(test)]
mod tests_collab;
#[cfg(test)]
mod tests_calwindow;
#[cfg(test)]
mod tests_meeting;
#[cfg(test)]
mod tests_meeting_times;
#[cfg(test)]
mod tests_ops;
#[cfg(test)]
mod tests_mailtips;
#[cfg(test)]
mod tests_rules;
#[cfg(test)]
mod tests_smime;
#[cfg(test)]
mod tests_list_rules;
#[cfg(test)]
mod tests_deferred;
#[cfg(test)]
mod tests_gone_items;
#[cfg(test)]
mod tests_move_events;
#[cfg(test)]
mod tests_events;
#[cfg(test)]
mod tests_sync_order;
#[cfg(test)]
mod tests_extprops;
#[cfg(test)]
mod tests_fielduris;
#[cfg(test)]
mod tests_reminders;
#[cfg(test)]
mod tests_transfer;
#[cfg(test)]
mod tests_specific_config;
#[cfg(test)]
mod tests_people;
#[cfg(test)]
mod tests_addins;
#[cfg(test)]
mod tests_lab_recheck;
#[cfg(test)]
mod tests_request_zone;
#[cfg(test)]
mod tests_respond;
#[cfg(test)]
mod tests_public_folders;
#[cfg(test)]
mod tests_moderation_votes;
#[cfg(test)]
mod tests_hold;
#[cfg(test)]
mod tests_retention_tag;
