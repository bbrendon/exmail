//! POX Autodiscover (`autodiscover.xml`): Outlook and MobileSync providers.

use crate::{
    Urls, VERSION, xml_response,
    xml::{self, Writer},
};
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_core::ids;
use ex_http::AppState;
use ex_store::{Account, VdirSide, VdirSide::{External, Internal}};

const NS_RESP: &str = "http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006";
const NS_OL_REQ: &str = "http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006";
const NS_OL: &str = "http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a";
const NS_MS_REQ: &str = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/requestschema/2006";
const NS_MS: &str = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/responseschema/2006";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    Outlook,
    MobileSync,
}

struct PoxRequest {
    provider: Provider,
    email: String,
    legacy_dn: String,
}

/// Why a request could not be parsed: decides between error 600 and 601.
enum Reject {
    Invalid,
    NoProvider,
}

fn parse_request(body: &[u8]) -> Result<PoxRequest, Reject> {
    let root = xml::parse(body).map_err(|_| Reject::Invalid)?;
    // Exchange validates against both request XSDs; anything outside them is error 600.
    if root.name != "Autodiscover" || (root.ns != NS_OL_REQ && root.ns != NS_MS_REQ) {
        return Err(Reject::Invalid);
    }
    // EMailAddress and AcceptableResponseSchema, each once.
    if root.children.len() != 1 || root.children[0].name != "Request" || root.children[0].ns != root.ns {
        return Err(Reject::Invalid);
    }
    let req = &root.children[0];
    if req.children.iter().any(|c| c.ns != root.ns) {
        return Err(Reject::Invalid);
    }
    let names: Vec<&str> = req.children.iter().map(|c| c.name.as_str()).collect();
    let valid = if root.ns == NS_OL_REQ {
        matches!(
            names.as_slice(),
            ["AcceptableResponseSchema"] | ["EMailAddress", "AcceptableResponseSchema"] | ["LegacyDN", "AcceptableResponseSchema"]
                | ["EMailAddress", "LegacyDN", "AcceptableResponseSchema"]
        )
    } else {
        matches!(names.as_slice(), ["EMailAddress", "AcceptableResponseSchema"] | ["AcceptableResponseSchema", "EMailAddress"])
    };
    if !valid {
        return Err(Reject::Invalid);
    }
    // Lab: the values are xs:string and used as sent (a padded address is "not found", a padded schema "provider
    // is not available"); only a blank address counts as missing (error 600).
    let email = req.child("EMailAddress").map(|e| e.text.clone()).unwrap_or_default();
    let legacy_dn = req.child("LegacyDN").map(|e| e.text.clone()).unwrap_or_default();
    let response_schema = req.child("AcceptableResponseSchema").map(|e| e.text.clone()).ok_or(Reject::Invalid)?;
    if email.trim().is_empty() && legacy_dn.trim().is_empty() {
        return Err(Reject::Invalid);
    }
    // The reader ignores whitespace, so an empty or blank
    // AcceptableResponseSchema leaves no schema and the request is invalid (600), not "provider not available".
    if response_schema.trim().is_empty() {
        return Err(Reject::Invalid);
    }
    // Provider = (request namespace as declared on the first element, acceptable response schema).
    let request_ns = root.xmlns_attr.as_deref().unwrap_or(&root.ns);
    let provider = match (request_ns, response_schema.as_str()) {
        (NS_OL_REQ, NS_OL) => Provider::Outlook,
        (NS_MS_REQ, NS_MS) => Provider::MobileSync,
        _ => return Err(Reject::NoProvider),
    };
    Ok(PoxRequest { provider, email, legacy_dn })
}

pub async fn post(state: &AppState, headers: &HeaderMap, body: &[u8]) -> Response {
    // Unauthenticated: live capture shows a bare 401 (Content-Length 0) with `X-CasErrorCode: UnauthenticatedRequest`
    // (added in `handle`), not an error-600 document.
    let caller = match state.authenticate(headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let media = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !media.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("text/xml") {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let req = match parse_request(body) {
        Ok(r) => r,
        Err(Reject::Invalid) => return xml_response(StatusCode::OK, error_doc(&state.config.hostname, 600, "Invalid Request", "")),
        Err(Reject::NoProvider) => return xml_response(StatusCode::OK, error_doc(&state.config.hostname, 601, "Provider is not available", "")),
    };

    // Resolve the requested recipient: the caller when it matches, otherwise a directory lookup
    // (Exchange answers for any recipient the caller asks about).
    let mut target = resolve(state, &caller, &req).await;
    let mut archive_request = false;
    if matches!(target, Found::None)
        && let Some((local, _)) = req.email.split_once('@')
        && let Ok(g) = uuid::Uuid::parse_str(local.strip_prefix("ExchangeGuid+").unwrap_or(local))
        && let Ok(Some(link)) = state.store.archive_by_guid(g).await
        && link.primary_id == caller.id
    {
        target = Found::Mailbox(caller.clone());
        archive_request = true;
    }
    let urls = Urls::new(state).await;
    let host = state.config.hostname.as_str();
    let body = match (req.provider, target) {
        (Provider::Outlook, Found::Mailbox(acct)) => {
            let access = match ex_directory::casmailbox::load(&state.store, acct.id).await {
                Ok(s) => s.mapi,
                Err(e) => {
                    tracing::error!(error = %e, "protocol switches");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            };
            // The client announces MAPI/HTTP support
            // (X-MapiHttpCapability) and the organization's MapiHttpEnabled setting is on (default True).
            let org_enabled = state.store.org_mapi_http_enabled().await.unwrap_or(true);
            let mapi = org_enabled && mapi_capability(headers) > 0;
            let extras = Extras {
                delegates: crate::dir::delegates(state, acct.id).await,
                archive: crate::dir::archive(state, &acct).await,
                as_archive: if archive_request { crate::dir::archive(state, &acct).await } else { None },
                public_folder_smtp: crate::dir::public_folder_smtp(state).await,
                oab_guid: state.store.oab_guid().await.ok().map(|g| g.to_string()),
                exhttp: can_handle_exhttp(headers),
                owa: crate::owa::enabled(state),
                auth: crate::auth::Capabilities::from_headers(headers),
                caller: Some(crate::owa::Caller::from_headers(headers)),
                access,
            };
            outlook_doc(state, &urls, &acct, is_outlook_windows(headers), mapi.then(|| mapi_capability(headers)), &extras)
        }
        (Provider::Outlook, Found::None) => error_doc(host, 500, "The email address can't be found.", ""),
        // A contact or mail user with an SMTP external
        // address answers `redirectAddr`; the other recipients without a mailbox are error 501.
        (Provider::Outlook, Found::External { external, .. }) => outlook_redirect(&external),
        (Provider::Outlook, Found::Other { rtype, .. }) => error_doc(
            host,
            501,
            "Autodiscover cannot process the given e-mail address. Only mailboxes and contacts are allowed.",
            rtype,
        ),
        (Provider::MobileSync, Found::Mailbox(acct)) => mobilesync_doc(&urls, &acct),
        (Provider::MobileSync, Found::None) => mobilesync_error(&req.email, None, 2, "Cannot find the e-mail address.", ""),
        (Provider::MobileSync, Found::External { name, external }) => mobilesync_redirect(&name, &external),
        (Provider::MobileSync, Found::Other { name, primary, rtype }) => mobilesync_error(
            &primary,
            Some(&name),
            9,
            "The Autodiscover service can't process the given e-mail address. Only mailboxes and contacts can be used for Exchange ActiveSync.",
            rtype,
        ),
    };
    xml_response(StatusCode::OK, body)
}

/// What the requested address belongs to.
enum Found {
    Mailbox(Account),
    /// A mail contact or mail user: Autodiscover points the client at its external SMTP address.
    External { name: String, external: String },
    /// A recipient without a mailbox (group, public folder): `rtype` is its `RecipientType`.
    Other { name: String, primary: String, rtype: &'static str },
    None,
}

/// `GET autodiscover.xml`: clients probe the endpoint; Exchange answers 401 or the error-600 document.
pub async fn get_probe(state: &AppState, headers: &HeaderMap) -> Response {
    match state.authenticate(headers).await {
        Ok(_) => {
            let mut r = xml_response(StatusCode::OK, error_doc(&state.config.hostname, 600, "Invalid Request", ""));
            let h = r.headers_mut();
            h.insert("X-SOAP-Enabled", HeaderValue::from_static("True"));
            h.insert("X-WSSecurity-Enabled", HeaderValue::from_static("True"));
            h.insert("X-WSSecurity-For", HeaderValue::from_static("None"));
            h.insert("X-OAuth-Enabled", HeaderValue::from_static("False"));
            r
        }
        Err(r) => r,
    }
}

async fn resolve(state: &AppState, caller: &Account, req: &PoxRequest) -> Found {
    if !req.legacy_dn.is_empty() {
        if req.legacy_dn.eq_ignore_ascii_case(&ids::legacy_dn(&caller.primary_address)) {
            return Found::Mailbox(caller.clone());
        }
        // Other users by legacy DN: we would need a reverse index; walk the (small) account list.
        if let Ok(all) = state.store.accounts().await
            && let Some(a) = all.into_iter().find(|a| ids::legacy_dn(&a.primary_address).eq_ignore_ascii_case(&req.legacy_dn)) {
                return Found::Mailbox(a);
            }
    }
    // The address is used as sent: Exchange finds no recipient for a padded address or one with an `smtp:` prefix.
    let email = req.email.as_str();
    if email.trim().is_empty() || email != email.trim() {
        return Found::None;
    }
    if let Ok(Some(a)) = state.store.account_by_address(email).await {
        return Found::Mailbox(a);
    }
    if email.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("smtp:")) {
        return Found::None;
    }
    let Some(snap) = crate::dir::snapshot(state).await else { return Found::None };
    let target = match snap.resolve(email) {
        Some(ex_directory::Recipient::Group(g)) => ex_directory::Target::Group(g.id),
        Some(ex_directory::Recipient::Contact { id, .. }) => ex_directory::Target::Contact(id),
        Some(ex_directory::Recipient::PublicFolder { folder_id, .. }) => ex_directory::Target::PublicFolder(folder_id),
        _ => return Found::None,
    };
    let Some(f) = snap.facts(target) else { return Found::None };
    let rtype = ex_directory::recipient_type::recipient_type_of(f.details);
    match f.external {
        Some(external) => Found::External { name: f.name, external },
        None => Found::Other { name: f.name, primary: f.primary.unwrap_or_default(), rtype },
    }
}

fn mapi_capability(headers: &HeaderMap) -> i32 {
    headers
        .get("X-MapiHttpCapability")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(0)
}

/// Outlook for Windows: the user agent matches UserAgentHelper's `Microsoft Office/x.y (Windows NT ...)` pattern
/// (`OutlookClientVersion != null`, `IsWindowsClient`).
fn is_outlook_windows(headers: &HeaderMap) -> bool {
    crate::owa::Caller::from_headers(headers).outlook_major.is_some()
}

fn can_handle_exhttp(headers: &HeaderMap) -> bool {
    is_outlook_windows(headers)
        || headers.get("X-ClientCanHandle").and_then(|v| v.to_str().ok()).is_some_and(|v| {
            v.split(' ').filter(|t| !t.is_empty()).any(|t| opt_in_flags(t).is_some_and(|f| f & 2 != 0))
        })
}

/// `Enum.TryParse<OptInCapabilities>(text, ignoreCase: true)`.
pub(crate) fn opt_in_flags(text: &str) -> Option<i64> {
    let mut value = 0i64;
    for part in text.split(',') {
        value |= match part.trim().to_ascii_lowercase().as_str() {
            "none" => 0,
            "negotiate" => 1,
            "exhttpinfo" => 2,
            n => i64::from(n.parse::<i32>().ok()?),
        };
    }
    Some(value)
}

/// Exchange's `ServerVersion` for EXCH blocks: the AD `msExchVersion`-style encoding
/// `0x70000000 | major<<22 | minor<<16 | 0x8000 | build` (Exchange 2013 15.0.1497 shows 73C085D9).
// Live capture: the lab's EXCH block carries ServerVersion 73C28A02 for 15.2.2562, as computed here.
fn server_version_hex() -> String {
    let (major, minor, build, _) = VERSION;
    format!("{:X}", 0x7000_0000u32 | (major << 22) | (minor << 16) | 0x8000 | build)
}

/// What the Outlook document carries besides the protocol blocks.
#[derive(Default)]
struct Extras {
    /// Automapped mailboxes (`AlternativeMailbox`).
    delegates: Vec<crate::dir::Delegate>,
    /// The In-Place Archive (`AlternativeMailbox` Type Archive, first).
    archive: Option<crate::dir::ArchiveAlt>,
    /// The request names the archive itself (`<archiveGuid>@domain`): the answer describes that mailbox.
    as_archive: Option<crate::dir::ArchiveAlt>,
    /// The public folder mailbox (`PublicFolderInformation`).
    public_folder_smtp: Option<String>,
    /// `https://<host>/OAB/<guid>/` (`OABUrl` of the protocol blocks).
    oab_guid: Option<String>,
    /// The caller reads EXHTTP blocks (CallerRequestedCapabilities.CanHandleExHttpNodesInAutoDiscResponse).
    exhttp: bool,
    /// OWA is served: `OWAUrl` and the `EcpUrl*` links.
    owa: bool,
    /// What the caller can do with Negotiate: decides the external `AuthPackage`.
    auth: crate::auth::Capabilities,
    caller: Option<crate::owa::Caller>,
    /// The mailbox has client access (`MAPIEnabled`): without it there is only the `WEB` protocol, without `ASUrl`.
    access: bool,
}

/// The success document for the Outlook provider (OutlookAutoDiscoverProvider.WriteConfigXml).
fn outlook_doc(state: &AppState, urls: &Urls, acct: &Account, outlook_ua: bool, mapi: Option<i32>, extras: &Extras) -> String {
    let addr = &acct.primary_address;
    let personalized = match &extras.as_archive {
        Some(a) => a.server.clone(),
        None => ids::personalized_server(addr),
    };
    let server_dn = format!(
        "/o={}/ou={}/cn=Configuration/cn=Servers/cn={personalized}",
        ids::ORG_NAME,
        ids::ADMIN_GROUP
    );
    let mdb_dn = format!("{server_dn}/cn=Microsoft Private MDB");
    let external_auth = extras.auth.external_auth_package();

    let mut w = Writer::new();
    w.open_attrs("Autodiscover", &[("xmlns", NS_RESP)]);
    w.open_attrs("Response", &[("xmlns", NS_OL)]);
    w.open("User")
        .leaf("DisplayName", extras.as_archive.as_ref().map_or(acct.display_name.as_str(), |a| a.display_name.as_str()))
        .leaf("LegacyDN", &extras.as_archive.as_ref().map_or_else(|| ids::legacy_dn(addr), |a| a.legacy_dn.clone()))
        .leaf("AutoDiscoverSMTPAddress", addr)
        .leaf("DeploymentId", &ids::deployment_id(&state.config.hostname).to_string())
        .close();
    w.open("Account")
        .leaf("AccountType", "email")
        .leaf("Action", "settings")
        .leaf("MicrosoftOnline", "False");
    if outlook_ua {
        w.leaf("ConsumerMailbox", "False");
    }
    // Each URL only when the directory has one for that side; no mapiHttp node when it
    // has neither (the EXCH and EXPR blocks are written then).
    let mapi_hosts = mapi.filter(|_| extras.access).map(|cap| (cap, urls.mapi_host(Internal), urls.mapi_host(External))).filter(|(_, i, e)| i.is_some() || e.is_some());
    if let Some((cap, internal, external)) = &mapi_hosts {
        let id = personalized.as_str();
        w.open_attrs("Protocol", &[("Type", "mapiHttp"), ("Version", &cap.min(&1).to_string())]);
        for (element, path) in [("MailStore", "emsmdb"), ("AddressBook", "nspi")] {
            w.open(element);
            for (name, host) in [("InternalUrl", internal), ("ExternalUrl", external)] {
                if let Some(host) = host {
                    w.leaf(name, &format!("https://{host}/mapi/{path}/?MailboxId={id}"));
                }
            }
            w.close();
        }
        w.close();
    } else if extras.access {
        // EXCH (internal) then EXPR (external). We have no RPC; EWS clients (Outlook for Mac,
        // Thunderbird, Evolution) only read the URLs from these blocks.
        w.open("Protocol")
            .leaf("Type", "EXCH")
            .leaf("Server", &personalized)
            .leaf("ServerDN", &server_dn)
            .leaf("ServerVersion", &server_version_hex())
            .leaf("MdbDN", &mdb_dn)
            .leaf("PublicFolderServer", &urls.host);
        let internal_auth = crate::auth::internal_mailbox_server_authentication_methods(crate::auth::INTERNAL_AUTH_PACKAGE, external_auth);
        write_common(&mut w, &Side::of(urls, Internal, extras), addr, extras, None, internal_auth, "off");
        w.close();
        w.open("Protocol").leaf("Type", "EXPR").leaf("Server", &urls.host);
        let external = Side::of(urls, External, extras);
        write_common(&mut w, &external, addr, extras, Some("On"), Some(external_auth), "on");
        // After the common part an external block carries EwsPartnerUrl (GroupingInformation, the AD site
        // name, does not exist here).
        if let Some(ews) = &external.ews {
            w.leaf("EwsPartnerUrl", ews);
        }
        w.close();
    }
    w.open("Protocol").leaf("Type", "WEB");
    if extras.owa {
        for (side, access, kind) in [("Internal", Internal, "EXCH"), ("External", External, "EXPR")] {
            let Some(owa) = urls.owa(access) else { continue };
            w.open(side);
            w.leaf_attrs("OWAUrl", &[("AuthenticationMethod", crate::owa::OWA_AUTH)], &owa);
            if let Some(ews) = urls.ews(access).filter(|_| extras.access) {
                w.open("Protocol").leaf("Type", kind).leaf("ASUrl", &ews).close();
            }
            w.close();
        }
    }
    w.close();
    // One EXHTTP block per access mode (internal, then external), after the others; a
    // MAPI/HTTP answer has no EXCH/EXPR, so this is where Outlook finds the OAB URL.
    // The internal block carries InternalRpcHttpAuthenticationMethod, the external one ExternalMailboxServerAuthenticationMethods.
    if extras.exhttp && extras.access {
        // The internal block takes the internal URL, else the external one, which is then used
        // up; the external block gets what is left.
        let (internal, external) = (Side::of(urls, Internal, extras), Side::of(urls, External, extras));
        let inner = Side::merge(&internal, &external);
        let outer = Side::left(&internal, &external);
        for (side, auth) in [(inner, crate::auth::INTERNAL_AUTH_PACKAGE), (outer, external_auth)] {
            w.open("Protocol").leaf("Type", "EXHTTP").leaf("Server", &urls.host);
            write_common(&mut w, &side, addr, extras, Some("On"), Some(auth), "On");
            w.close();
        }
    }
    // Still inside <Account>: the archive, one AlternativeMailbox per automapped mailbox, then the public folder mailbox.
    // The archive's own answer carries no AlternativeMailbox.
    if let Some(a) = extras.archive.as_ref().filter(|_| extras.as_archive.is_none()) {
        w.open("AlternativeMailbox").leaf("Type", "Archive").leaf("DisplayName", &a.display_name);
        // SmtpAddress when the client reads MAPI/HTTP, else LegacyDN and Server (never both).
        if mapi.is_some() {
            w.leaf("SmtpAddress", &a.smtp);
        } else {
            w.leaf("LegacyDN", &a.legacy_dn).leaf("Server", &a.server);
        }
        w.leaf("OwnerSmtpAddress", &a.owner_smtp).close();
    }
    for d in &extras.delegates {
        w.open("AlternativeMailbox")
            .leaf("Type", "Delegate")
            .leaf("DisplayName", &d.display_name)
            .leaf("SmtpAddress", &d.smtp_address)
            .leaf("OwnerSmtpAddress", &d.smtp_address)
            .close();
    }
    if let Some(pf) = &extras.public_folder_smtp {
        w.open("PublicFolderInformation").leaf("SmtpAddress", pf).close();
    }
    w.finish()
}

/// There is no
/// unified messaging, so no `UMUrl`; `CertPrincipalName` is the provider's, which is unset by default.
fn write_common(w: &mut Writer, urls: &Side, address: &str, extras: &Extras, ssl: Option<&str>, auth: Option<&str>, exclusive: &str) {
    if let Some(ssl) = ssl {
        w.leaf("SSL", ssl);
    }
    if let Some(auth) = auth {
        w.leaf("AuthPackage", auth);
    }
    if let Some(ews) = &urls.ews {
        w.leaf("ASUrl", ews).leaf("EwsUrl", ews).leaf("EmwsUrl", ews);
    }
    // `ecpUrl != null` gates `EcpUrl` and every `EcpUrl-*`; the ECP links are those of the OWA directory.
    if let Some(owa) = &urls.owa {
        w.leaf("EcpUrl", owa);
        let caller = extras.caller.as_ref().unwrap_or(&crate::owa::Caller { outlook_major: None });
        for (element, value) in crate::owa::pox_elements(caller, address) {
            w.leaf(element, &value);
        }
    }
    if let Some(ews) = &urls.ews {
        w.leaf("OOFUrl", ews);
    }
    if let Some(oab) = &urls.oab {
        w.leaf("OABUrl", oab);
    }
    w.leaf("ServerExclusiveConnect", exclusive);
}

/// The URLs one protocol block carries.
#[derive(Clone)]
struct Side {
    ews: Option<String>,
    /// The OWA URL, only when OWA is served.
    owa: Option<String>,
    oab: Option<String>,
}

impl Side {
    fn of(urls: &Urls, side: VdirSide, extras: &Extras) -> Side {
        Side {
            ews: urls.ews(side),
            owa: if extras.owa { urls.owa(side) } else { None },
            oab: extras.oab_guid.as_deref().and_then(|g| urls.oab(side, g)),
        }
    }
    fn merge(internal: &Side, external: &Side) -> Side {
        let pick = |i: &Option<String>, e: &Option<String>| i.clone().or_else(|| e.clone());
        Side { ews: pick(&internal.ews, &external.ews), owa: pick(&internal.owa, &external.owa), oab: pick(&internal.oab, &external.oab) }
    }
    fn left(internal: &Side, external: &Side) -> Side {
        let pick = |i: &Option<String>, e: &Option<String>| if i.is_some() { e.clone() } else { None };
        Side { ews: pick(&internal.ews, &external.ews), owa: pick(&internal.owa, &external.owa), oab: pick(&internal.oab, &external.oab) }
    }
}

fn mobilesync_doc(urls: &Urls, acct: &Account) -> String {
    // Error 1 when no external ActiveSync URL exists.
    let Some(url) = urls.activesync() else {
        return mobilesync_error(
            &acct.primary_address,
            Some(&acct.display_name),
            1,
            "No external URL is available to access this mailbox with Exchange ActiveSync. Your Exchange server configuration needs to be changed to allow access.",
            "UserMailbox",
        );
    };
    let mut w = Writer::new();
    w.open_attrs("Autodiscover", &[("xmlns", NS_RESP)]);
    w.open_attrs("Response", &[("xmlns", NS_MS)]).leaf("Culture", "en:us");
    w.open("User");
    if !acct.display_name.is_empty() {
        w.leaf("DisplayName", &acct.display_name);
    }
    w.leaf("EMailAddress", &acct.primary_address).close();
    w.open("Action").open("Settings").open("Server");
    w.leaf("Type", "MobileSync").leaf("Url", &url).leaf("Name", &url);
    w.finish()
}

fn mobilesync_error(email: &str, name: Option<&str>, status: u32, message: &str, debug: &str) -> String {
    let mut w = Writer::new();
    w.open_attrs("Autodiscover", &[("xmlns", NS_RESP)]);
    w.open_attrs("Response", &[("xmlns", NS_MS)]).leaf("Culture", "en:us");
    w.open("User");
    if let Some(n) = name.filter(|n| !n.is_empty()) {
        w.leaf("DisplayName", n);
    }
    w.leaf("EMailAddress", email).close();
    w.open("Action").open("Error");
    w.leaf("Status", &status.to_string()).leaf("Message", message).leaf("DebugData", debug);
    w.finish()
}

fn mobilesync_redirect(name: &str, external: &str) -> String {
    let mut w = Writer::new();
    w.open_attrs("Autodiscover", &[("xmlns", NS_RESP)]);
    w.open_attrs("Response", &[("xmlns", NS_MS)]).leaf("Culture", "en:us");
    w.open("User");
    if !name.is_empty() {
        w.leaf("DisplayName", name);
    }
    w.leaf("EMailAddress", external).close();
    w.open("Action").leaf("Redirect", external);
    w.finish()
}

/// The `redirectAddr` action.
fn outlook_redirect(external: &str) -> String {
    let mut w = Writer::new();
    w.open_attrs("Autodiscover", &[("xmlns", NS_RESP)]);
    w.open_attrs("Response", &[("xmlns", NS_OL)]);
    w.open("Account").leaf("Action", "redirectAddr").leaf("RedirectAddr", external);
    w.finish()
}

/// Exchange's generic error document (Common.GenerateErrorResponseDontLog). HTTP status stays 200.
pub(crate) fn error_doc(host: &str, code: u32, message: &str, debug: &str) -> String {
    let now = chrono_time();
    let id = computer_name_hash(host).to_string();
    let mut w = Writer::new();
    w.open_attrs("Autodiscover", &[("xmlns", NS_RESP)]);
    w.open("Response");
    w.open_attrs("Error", &[("Time", now.as_str()), ("Id", id.as_str())]);
    w.leaf("ErrorCode", &code.to_string()).leaf("Message", message).leaf("DebugData", debug);
    w.finish()
}

/// Time of day as .NET `TimeSpan.ToString()`: `hh:mm:ss.fffffff`.
fn chrono_time() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() % 86_400;
    let ticks = now.subsec_nanos() / 100;
    format!("{:02}:{:02}:{:02}.{ticks:07}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// The `Id` of an error document: `(uint)Environment.MachineName.GetHashCode()` of the .NET Framework 4 x64
/// string hash over the upper-case computer name.
pub(crate) fn computer_name_hash(host: &str) -> u32 {
    let name = host.split('.').next().unwrap_or(host).to_ascii_uppercase();
    let units: Vec<u32> = name.encode_utf16().map(u32::from).collect();
    let (mut h1, mut h2) = (5381u32, 5381u32);
    for pair in units.chunks(2) {
        h1 = (h1 << 5).wrapping_add(h1) ^ pair[0];
        if let Some(c) = pair.get(1) {
            h2 = (h2 << 5).wrapping_add(h2) ^ c;
        }
    }
    h1.wrapping_add(h2.wrapping_mul(1_566_083_941))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(ns: &str, schema: &str, email: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{ns}"><Request><EMailAddress>{email}</EMailAddress><AcceptableResponseSchema>{schema}</AcceptableResponseSchema></Request></Autodiscover>"#
        )
        .into_bytes()
    }

    #[test]
    fn provider_selection() {
        assert_eq!(parse_request(&req(NS_OL_REQ, NS_OL, "a@b")).ok().unwrap().provider, Provider::Outlook);
        assert_eq!(parse_request(&req(NS_MS_REQ, NS_MS, "a@b")).ok().unwrap().provider, Provider::MobileSync);
        assert!(matches!(parse_request(&req(NS_OL_REQ, NS_MS, "a@b")), Err(Reject::NoProvider)));
        assert!(matches!(parse_request(&req("urn:other", NS_OL, "a@b")), Err(Reject::Invalid)));
        assert!(matches!(parse_request(&req(NS_OL_REQ, NS_OL, "")), Err(Reject::Invalid)));
        assert!(matches!(parse_request(b"not xml"), Err(Reject::Invalid)));
        assert!(matches!(parse_request(&req(NS_OL_REQ, "", "a@b")), Err(Reject::Invalid)));
        assert!(matches!(parse_request(&req(NS_OL_REQ, "  ", "a@b")), Err(Reject::Invalid)));
    }

    #[test]
    fn request_is_validated_against_the_request_schemas() {
        let ol = |inner: &str| format!(r#"<Autodiscover xmlns="{NS_OL_REQ}"><Request>{inner}</Request></Autodiscover>"#).into_bytes();
        let ars = format!("<AcceptableResponseSchema>{NS_OL}</AcceptableResponseSchema>");
        assert!(parse_request(&ol(&format!("<EMailAddress>a@b</EMailAddress>{ars}"))).is_ok());
        assert!(parse_request(&ol(&format!("<LegacyDN>/o=x</LegacyDN>{ars}"))).is_ok());
        // The Outlook schema is a sequence: order matters, unknown elements are refused.
        assert!(matches!(parse_request(&ol(&format!("{ars}<EMailAddress>a@b</EMailAddress>"))), Err(Reject::Invalid)));
        assert!(matches!(parse_request(&ol(&format!("<EMailAddress>a@b</EMailAddress><Foo/>{ars}"))), Err(Reject::Invalid)));
        // MobileSync is xs:all: any order.
        let ms = format!(r#"<Autodiscover xmlns="{NS_MS_REQ}"><Request><AcceptableResponseSchema>{NS_MS}</AcceptableResponseSchema><EMailAddress>a@b</EMailAddress></Request></Autodiscover>"#);
        assert!(parse_request(ms.as_bytes()).is_ok());
    }

    #[test]
    fn error_id_is_the_framework_string_hash_of_the_machine_name() {
        assert_eq!(computer_name_hash("texch.contoso.com"), 109_925_232);
    }

    #[test]
    fn server_version_encoding() {
        assert_eq!(server_version_hex(), "73C28A02");
    }
}
