//! SOAP Autodiscover (`autodiscover.svc`): GetUserSettings, GetDomainSettings, GetFederationInformation.

use crate::{
    Urls, VERSION, version_string, xml_response,
    xml::{self, Element, esc},
};
use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use ex_core::ids;
use ex_http::AppState;
use ex_store::{Account, VdirSide::{External, Internal}};
use std::fmt::Write as _;

const NS_SOAP: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const NS_AD: &str = "http://schemas.microsoft.com/exchange/2010/Autodiscover";
const ACTION_PREFIX: &str = "http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/";

/// Limits from appSettings defaults.
const MAX_USERS: usize = 90;
const MAX_DOMAINS: usize = 20;

/// Versions accepted in the `RequestedServerVersion` header (2012 and 2015 are aliases).
const VERSIONS: &[&str] = &[
    "Exchange2010",
    "Exchange2010_SP1",
    "Exchange2010_SP2",
    "Exchange2012",
    "Exchange2013",
    "Exchange2013_SP1",
    "Exchange2015",
    "Exchange2016",
];

/// Every `UserConfigurationSettingName` value (exact case: Exchange parses them case-sensitively).
const SETTING_NAMES: &[&str] = &[
    "UserDisplayName", "UserDN", "UserDeploymentId", "InternalMailboxServer", "InternalRpcClientServer",
    "InternalMailboxServerDN", "InternalEcpUrl", "InternalEcpVoicemailUrl", "InternalEcpEmailSubscriptionsUrl",
    "InternalEcpTextMessagingUrl", "InternalEcpDeliveryReportUrl", "InternalEcpRetentionPolicyTagsUrl",
    "InternalEcpPublishingUrl", "InternalEcpPhotoUrl", "InternalEcpConnectUrl", "InternalEcpTeamMailboxUrl",
    "InternalEcpTeamMailboxCreatingUrl", "InternalEcpTeamMailboxEditingUrl", "InternalEcpTeamMailboxHidingUrl",
    "InternalEcpExtensionInstallationUrl", "InternalEwsUrl", "InternalEmwsUrl", "InternalOABUrl", "InternalPhotosUrl",
    "InternalUMUrl", "InternalWebClientUrls", "MailboxDN", "PublicFolderServer", "ActiveDirectoryServer",
    "ExternalMailboxServer", "ExternalMailboxServerRequiresSSL", "ExternalMailboxServerAuthenticationMethods",
    "EcpVoicemailUrlFragment", "EcpEmailSubscriptionsUrlFragment", "EcpTextMessagingUrlFragment",
    "EcpDeliveryReportUrlFragment", "EcpRetentionPolicyTagsUrlFragment", "EcpPublishingUrlFragment",
    "EcpPhotoUrlFragment", "EcpConnectUrlFragment", "EcpTeamMailboxUrlFragment", "EcpTeamMailboxCreatingUrlFragment",
    "EcpTeamMailboxEditingUrlFragment", "EcpExtensionInstallationUrlFragment", "ExternalEcpUrl",
    "ExternalEcpVoicemailUrl", "ExternalEcpEmailSubscriptionsUrl", "ExternalEcpTextMessagingUrl",
    "ExternalEcpDeliveryReportUrl", "ExternalEcpRetentionPolicyTagsUrl", "ExternalEcpPublishingUrl",
    "ExternalEcpPhotoUrl", "ExternalEcpConnectUrl", "ExternalEcpTeamMailboxUrl", "ExternalEcpTeamMailboxCreatingUrl",
    "ExternalEcpTeamMailboxEditingUrl", "ExternalEcpTeamMailboxHidingUrl", "ExternalEcpExtensionInstallationUrl",
    "ExternalEwsUrl", "ExternalEmwsUrl", "ExternalOABUrl", "ExternalPhotosUrl", "ExternalUMUrl",
    "ExternalWebClientUrls", "CrossOrganizationSharingEnabled", "AlternateMailboxes", "CasVersion",
    "EwsSupportedSchemas", "InternalPop3Connections", "ExternalPop3Connections", "InternalImap4Connections",
    "ExternalImap4Connections", "InternalSmtpConnections", "ExternalSmtpConnections",
    "InternalServerExclusiveConnect", "ExternalEwsVersion", "MobileMailboxPolicy", "DocumentSharingLocations",
    "UserMSOnline", "InternalMailboxServerAuthenticationMethods", "MailboxVersion", "SPMySiteHostURL",
    "SiteMailboxCreationURL", "InternalRpcHttpServer", "InternalRpcHttpConnectivityRequiresSsl",
    "InternalRpcHttpAuthenticationMethod", "ExternalServerExclusiveConnect", "ExchangeRpcUrl",
    "ShowGalAsDefaultView", "AutoDiscoverSMTPAddress", "InteropExternalEwsUrl", "InteropExternalEwsVersion",
    "PublicFolderInformation", "RedirectUrl", "EwsPartnerUrl", "MapiHttpUrls", "GroupingInformation",
    "MapiHttpEnabled", "InternalOutlookServiceUrl", "ExternalOutlookServiceUrl", "ConsumerMailbox",
    "MapiHttpEnabledForUser",
];

/// The order in which Exchange adds user settings to a response (UserSettingsProvider.GetUserSettings,
/// observed on the lab for the end user options fragments).
const ORDER: &[&str] = &[
    "UserDisplayName", "UserDN", "UserDeploymentId", "UserMSOnline", "ShowGalAsDefaultView", "AutoDiscoverSMTPAddress",
    "CasVersion", "EwsSupportedSchemas", "InternalMailboxServer", "InternalOutlookServiceUrl", "ExternalOutlookServiceUrl",
    "GroupingInformation", "InternalMailboxServerDN", "CrossOrganizationSharingEnabled", "MailboxVersion",
    "InternalRpcClientServer", "ActiveDirectoryServer", "MailboxDN", "EcpDeliveryReportUrlFragment",
    "EcpTeamMailboxUrlFragment", "EcpTeamMailboxCreatingUrlFragment", "EcpTeamMailboxEditingUrlFragment",
    "EcpEmailSubscriptionsUrlFragment", "EcpRetentionPolicyTagsUrlFragment", "EcpVoicemailUrlFragment",
    "EcpTextMessagingUrlFragment", "EcpExtensionInstallationUrlFragment", "EcpPhotoUrlFragment",
    // AddEndUserOptionsSettings: the Internal then the External dictionary, each in insertion order.
    "InternalEcpUrl", "InternalEcpDeliveryReportUrl", "InternalEcpTeamMailboxUrl", "InternalEcpTeamMailboxCreatingUrl",
    "InternalEcpTeamMailboxEditingUrl", "InternalEcpEmailSubscriptionsUrl", "InternalEcpRetentionPolicyTagsUrl",
    "InternalEcpTextMessagingUrl", "InternalEcpVoicemailUrl", "InternalEcpPhotoUrl", "InternalEcpExtensionInstallationUrl",
    "ExternalEcpUrl", "ExternalEcpDeliveryReportUrl", "ExternalEcpTeamMailboxUrl", "ExternalEcpTeamMailboxCreatingUrl",
    "ExternalEcpTeamMailboxEditingUrl", "ExternalEcpEmailSubscriptionsUrl", "ExternalEcpRetentionPolicyTagsUrl",
    "ExternalEcpTextMessagingUrl", "ExternalEcpVoicemailUrl", "ExternalEcpPhotoUrl", "ExternalEcpExtensionInstallationUrl",
    "InternalPop3Connections", "ExternalPop3Connections", "InternalImap4Connections", "ExternalImap4Connections",
    "InternalSmtpConnections", "ExternalSmtpConnections", "InternalServerExclusiveConnect",
    "ExternalServerExclusiveConnect", "InternalWebClientUrls", "ExternalWebClientUrls", "InternalEwsUrl",
    "InternalEmwsUrl", "InternalUMUrl", "InternalOABUrl", "InternalRpcHttpServer", "InternalRpcHttpConnectivityRequiresSsl",
    "InternalRpcHttpAuthenticationMethod", "ExternalEwsUrl", "EwsPartnerUrl", "ExternalEmwsUrl",
    "ExternalEwsVersion", "InteropExternalEwsUrl", "InteropExternalEwsVersion", "ExternalUMUrl", "ExternalOABUrl",
    "ExternalMailboxServer", "ExternalMailboxServerRequiresSSL", "ExternalMailboxServerAuthenticationMethods",
    "ExchangeRpcUrl", "PublicFolderServer", "InternalMailboxServerAuthenticationMethods", "MapiHttpEnabled",
    "MapiHttpEnabledForUser", "MapiHttpUrls", "AlternateMailboxes", "DocumentSharingLocations", "MobileMailboxPolicy",
];

pub async fn post(state: &AppState, headers: &HeaderMap, body: &[u8]) -> Response {
    // WCF (text message encoder, SOAP 1.1): only text/xml is accepted; anything else is 415.
    let media = headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !media.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("text/xml") {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    // WCF answers 400 (empty body) when the message is not a SOAP 1.1 envelope.
    let Some((env, soap_body)) = xml::parse(body).ok().and_then(|e| {
        let b = e.child("Body").filter(|_| e.name == "Envelope" && e.ns == NS_SOAP).cloned();
        b.map(|b| (e, b))
    }) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Exchange (WCF addressing filter): the HTTP SOAPAction must equal the message's WS-Addressing Action.
    // A message without an Action header has the empty action (lab).
    if let Some(http) = headers.get("SOAPAction").and_then(|v| v.to_str().ok()).map(|v| v.trim().trim_matches('"').to_owned()) {
        let msg = env.path(&["Header", "Action"]).map(|a| a.trimmed().to_owned()).unwrap_or_default();
        if http != msg {
            return action_mismatch(&msg, &http);
        }
    }
    let Some(op) = soap_body.children.first() else {
        return internal_service_fault();
    };
    // WS-Addressing: the response relates to the request's MessageID.
    let relates_to = env.path(&["Header", "MessageID"]).map(|m| m.trimmed().to_owned()).filter(|m| !m.is_empty());
    let version = env
        .path(&["Header", "RequestedServerVersion"])
        .map(|e| e.trimmed().to_owned())
        .filter(|v| VERSIONS.contains(&v.as_str()));

    let resp = dispatch(state, headers, op, version).await;
    match relates_to {
        Some(id) if resp.status() == StatusCode::OK => add_relates_to(resp, &id).await,
        _ => resp,
    }
}

/// Inserts `<a:RelatesTo>` after the `ServerVersionInfo` header of a response envelope.
async fn add_relates_to(resp: Response, id: &str) -> Response {
    let (parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 8 * 1024 * 1024).await else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let text = String::from_utf8_lossy(&bytes).replace("</h:ServerVersionInfo>", &format!("</h:ServerVersionInfo><a:RelatesTo>{}</a:RelatesTo>", esc(id)));
    let mut r = Response::from_parts(parts, axum::body::Body::from(text));
    r.headers_mut().remove(axum::http::header::CONTENT_LENGTH);
    r
}

async fn dispatch(state: &AppState, headers: &HeaderMap, op: &Element, version: Option<String>) -> Response {
    match op.name.as_str() {
        // GetFederationInformation is allowed anonymously (front-end exemption); we are not federated.
        "GetFederationInformationRequestMessage" => {
            let domain = op.path(&["Request", "Domain"]).map(|d| d.text.clone()).unwrap_or_default();
            let (code, text) = if domain.trim().is_empty() {
                ("InvalidRequest", "Invalid Request")
            } else {
                ("NotFederated", "The organization is not federated.")
            };
            let body = response_wrapper(
                "GetFederationInformationResponseMessage",
                &format!("<ErrorCode>{code}</ErrorCode><ErrorMessage>{text}</ErrorMessage><ApplicationUri i:nil=\"true\"/><Domains i:nil=\"true\"/><TokenIssuers i:nil=\"true\"/>"),
            );
            envelope("GetFederationInformationResponse", &body)
        }
        "GetUserSettingsRequestMessage" | "GetDomainSettingsRequestMessage" => {
            if let Err(r) = state.authenticate(headers).await {
                return r;
            }
            let urls = Urls::new(state).await;
            if op.name == "GetUserSettingsRequestMessage" {
                envelope("GetUserSettingsResponse", &get_user_settings(state, headers, &urls, op, version.is_some()).await)
            } else {
                envelope("GetDomainSettingsResponse", &get_domain_settings(&urls, op, version.is_some()))
            }
        }
        "GetOrganizationRelationshipSettingsRequestMessage" => {
            if let Err(r) = state.authenticate(headers).await {
                return r;
            }
            // Lab: the operation is for federation partners; a caller who logged on with a password gets a bare
            // 401 challenge (without X-CasErrorCode).
            match state.authenticate(&HeaderMap::new()).await {
                Err(mut r) => {
                    r.headers_mut().insert("x-ad-bare-401", axum::http::HeaderValue::from_static("1"));
                    r
                }
                Ok(_) => StatusCode::UNAUTHORIZED.into_response(),
            }
        }
        _ => fault("a:ActionNotSupported", "The requested operation is not supported."),
    }
}

/// Request-level error inside a normal response message (`AutodiscoverResponse.ErrorCode`).
fn request_error(message_name: &str, inner_after_error: &str, code: &str, text: &str) -> String {
    response_wrapper(
        message_name,
        &format!("<ErrorCode>{code}</ErrorCode><ErrorMessage>{}</ErrorMessage>{inner_after_error}", esc(text)),
    )
}

fn response_wrapper(message_name: &str, inner: &str) -> String {
    format!(
        "<{message_name} xmlns=\"{NS_AD}\"><Response xmlns:i=\"http://www.w3.org/2001/XMLSchema-instance\">{inner}</Response></{message_name}>"
    )
}

async fn get_user_settings(state: &AppState, headers: &HeaderMap, urls: &Urls, op: &Element, version_ok: bool) -> String {
    const MSG: &str = "GetUserSettingsResponseMessage";
    const EMPTY: &str = "<UserResponses/>";
    if !version_ok {
        return request_error(MSG, EMPTY, "InvalidRequest", "The RequestedServerVersion header is missing or invalid.");
    }
    let Some(req) = op.child("Request") else {
        return request_error(MSG, EMPTY, "InvalidRequest", "Invalid Request");
    };
    let users: Vec<String> = req
        .path(&["Users"])
        .map(|u| u.children("User").filter_map(|u| u.child("Mailbox")).map(|m| m.text.clone()).collect())
        .unwrap_or_default();
    let settings: Vec<String> = req
        .child("RequestedSettings")
        .map(|s| s.children("Setting").map(|s| s.trimmed().to_owned()).collect())
        .unwrap_or_default();
    if users.is_empty() {
        return request_error(MSG, EMPTY, "InvalidRequest", "No users have been requested.");
    }
    if settings.is_empty() {
        return request_error(MSG, EMPTY, "InvalidRequest", "No user settings have been requested.");
    }
    if users.len() > MAX_USERS {
        let text = format!("GetUserSettings only allowed up to {MAX_USERS} users to be specified per request.");
        return request_error(MSG, EMPTY, "InvalidRequest", &text);
    }
    let (valid, invalid): (Vec<&String>, Vec<&String>) = settings.iter().partition(|s| SETTING_NAMES.contains(&s.as_str()));
    if valid.is_empty() {
        return request_error(MSG, EMPTY, "InvalidRequest", "There are no user settings to return.");
    }
    // The request's settings are a set: a name asked for twice is answered once.
    let mut seen = std::collections::HashSet::new();
    let valid: Vec<&String> = valid.into_iter().filter(|s| seen.insert(s.as_str())).collect();

    // Live capture: the outer message is `<ErrorMessage/>`; only each UserResponse says "No error.".
    let mut out = String::from("<ErrorCode>NoError</ErrorCode><ErrorMessage/><UserResponses>");
    for mailbox in &users {
        out.push_str("<UserResponse>");
        // Used as sent: the lab finds no user for an address with blanks around it.
        let account = if mailbox.contains('@') && mailbox.trim() == mailbox.as_str() {
            state.store.account_by_address(mailbox).await.ok().flatten()
        } else {
            None
        };
        let Some(acct) = account else {
            // A contact or mail user with an SMTP external address answers `RedirectAddress`.
            if mailbox.contains('@')
                && mailbox.trim() == mailbox.as_str()
                && let Some(snap) = crate::dir::snapshot(state).await
                && let Some(ex_directory::Recipient::Contact { address, .. }) = snap.resolve(mailbox)
            {
                let _ = write!(
                    out,
                    "<ErrorCode>RedirectAddress</ErrorCode><ErrorMessage>Redirection address.</ErrorMessage><RedirectTarget>{}</RedirectTarget><UserSettingErrors/><UserSettings/></UserResponse>",
                    esc(&address)
                );
                continue;
            }
            let _ = write!(
                out,
                "<ErrorCode>InvalidUser</ErrorCode><ErrorMessage>Invalid user '{}' specified. </ErrorMessage>\
                 <RedirectTarget i:nil=\"true\"/><UserSettingErrors/><UserSettings/>",
                esc(mailbox)
            );
            out.push_str("</UserResponse>");
            continue;
        };
        // A failed read fails the user.
        let access = match ex_directory::casmailbox::load(&state.store, acct.id).await {
            Ok(s) => s.mapi,
            Err(e) => {
                tracing::error!(error = %e, "protocol switches");
                out.push_str("<ErrorCode>InternalServerError</ErrorCode><ErrorMessage/><RedirectTarget i:nil=\"true\"/><UserSettingErrors/><UserSettings/></UserResponse>");
                continue;
            }
        };
        out.push_str("<ErrorCode>NoError</ErrorCode><ErrorMessage>No error.</ErrorMessage><RedirectTarget i:nil=\"true\"/>");
        if invalid.is_empty() {
            out.push_str("<UserSettingErrors/>");
        } else {
            out.push_str("<UserSettingErrors>");
            for name in &invalid {
                let _ = write!(
                    out,
                    "<UserSettingError><ErrorCode>InvalidSetting</ErrorCode><ErrorMessage>{0} is an invalid user setting.</ErrorMessage><SettingName>{0}</SettingName></UserSettingError>",
                    esc(name)
                );
            }
            out.push_str("</UserSettingErrors>");
        }
        let ctx = Ctx {
            mapi_http: state.store.org_mapi_http_enabled().await.unwrap_or(true),
            delegates: crate::dir::delegates(state, acct.id).await,
            archive: crate::dir::archive(state, &acct).await,
            public_folder_smtp: crate::dir::public_folder_smtp(state).await,
            oab_guid: state.store.oab_guid().await.ok().map(|g| g.to_string()),
            owa: crate::owa::enabled(state).then(|| crate::owa::Caller::from_headers(headers)),
            auth: crate::auth::Capabilities::from_headers(headers),
            access,
        };
        let mut found: Vec<(usize, String)> = valid
            .iter()
            .filter_map(|name| user_setting(state, urls, &acct, &ctx, name).map(|x| (ORDER.iter().position(|o| o == name).unwrap_or(ORDER.len()), x)))
            .collect();
        found.sort_by_key(|(i, _)| *i);
        if found.is_empty() {
            out.push_str("<UserSettings/>");
        } else {
            out.push_str("<UserSettings>");
            for (_, x) in &found {
                out.push_str(x);
            }
            out.push_str("</UserSettings>");
        }
        out.push_str("</UserResponse>");
    }
    out.push_str("</UserResponses>");
    response_wrapper(MSG, &out)
}

fn string_setting(name: &str, value: &str) -> String {
    format!("<UserSetting i:type=\"StringSetting\"><Name>{name}</Name><Value>{}</Value></UserSetting>", esc(value))
}

fn connections_setting(name: &str, conns: &[(String, u16, &str)]) -> String {
    let mut s = format!("<UserSetting i:type=\"ProtocolConnectionCollectionSetting\"><Name>{name}</Name><ProtocolConnections>");
    for (host, port, enc) in conns {
        let _ = write!(
            s,
            "<ProtocolConnection><Hostname>{}</Hostname><Port>{port}</Port><EncryptionMethod>{enc}</EncryptionMethod></ProtocolConnection>",
            esc(host)
        );
    }
    s.push_str("</ProtocolConnections></UserSetting>");
    s
}

/// Value of one setting for an account, or `None` when this server has no value (Exchange then simply
/// omits it from `UserSettings`).
/// What the directory contributes to a user's settings.
struct Ctx {
    /// The mailbox has client access (`MAPIEnabled`).
    access: bool,
    /// The organization's `MapiHttpEnabled`.
    mapi_http: bool,
    delegates: Vec<crate::dir::Delegate>,
    archive: Option<crate::dir::ArchiveAlt>,
    public_folder_smtp: Option<String>,
    /// The default offline address book.
    oab_guid: Option<String>,
    /// OWA is served (`[owa] client_dir`): the caller's capabilities decide which option links exist.
    owa: Option<crate::owa::Caller>,
    /// Decides the external authentication package (CallerRequestedCapabilities).
    auth: crate::auth::Capabilities,
}

fn alternate_mailboxes(d: &[crate::dir::Delegate], archive: Option<&crate::dir::ArchiveAlt>) -> String {
    let mut s = String::from("<UserSetting i:type=\"AlternateMailboxCollectionSetting\"><Name>AlternateMailboxes</Name><AlternateMailboxes>");
    // The archive entry comes first; the SOAP DTO has all six members (Type, DisplayName, LegacyDN, Server,
    // SmtpAddress, OwnerSmtpAddress), the unused SmtpAddress is nil.
    if let Some(a) = archive {
        let _ = write!(
            s,
            "<AlternateMailbox><Type>Archive</Type><DisplayName>{}</DisplayName><LegacyDN>{}</LegacyDN><Server>{}</Server><SmtpAddress i:nil=\"true\"/><OwnerSmtpAddress>{}</OwnerSmtpAddress></AlternateMailbox>",
            esc(&a.display_name),
            esc(&a.legacy_dn),
            esc(&a.server),
            esc(&a.owner_smtp)
        );
    }
    for m in d {
        let _ = write!(
            s,
            "<AlternateMailbox><Type>Delegate</Type><DisplayName>{}</DisplayName><LegacyDN>{}</LegacyDN><Server>{}</Server><SmtpAddress>{3}</SmtpAddress><OwnerSmtpAddress>{3}</OwnerSmtpAddress></AlternateMailbox>",
            esc(&m.display_name),
            esc(&ids::legacy_dn(&m.smtp_address)),
            esc(&ids::personalized_server(&m.smtp_address)),
            esc(&m.smtp_address)
        );
    }
    s.push_str("</AlternateMailboxes></UserSetting>");
    s
}

fn user_setting(state: &AppState, urls: &Urls, acct: &Account, ctx: &Ctx, name: &str) -> Option<String> {
    let addr = &acct.primary_address;
    let host = &state.config.hostname;
    let l = &state.config.listen;
    let port = |a: Option<std::net::SocketAddr>| a.map(|a| a.port());
    let conns = |plain: Option<u16>, tls: Option<u16>| {
        let mut v = Vec::new();
        if let Some(p) = tls {
            v.push((host.clone(), p, "SSL"));
        }
        if let Some(p) = plain {
            v.push((host.clone(), p, "TLS"));
        }
        v
    };
    let server_dn = || {
        format!("/o={}/ou={}/cn=Configuration/cn=Servers/cn={}", ids::ORG_NAME, ids::ADMIN_GROUP, ids::personalized_server(addr))
    };
    // What only the internal or the external access mode adds (the SOAP
    // service keeps `InternalEwsUrl` without them; lab: `InternalRpcHttpServer` goes, the web client and ECP URLs stay).
    const BY_ACCESS: [&str; 15] = [
        "InternalEmwsUrl", "InternalUMUrl", "InternalOABUrl", "InternalRpcHttpServer", "InternalRpcHttpConnectivityRequiresSsl",
        "InternalRpcHttpAuthenticationMethod", "ExternalEwsUrl", "EwsPartnerUrl", "ExternalEmwsUrl", "ExternalEwsVersion",
        "ExternalOABUrl", "ExternalMailboxServer", "ExternalMailboxServerRequiresSSL", "ExternalMailboxServerAuthenticationMethods",
        "PublicFolderServer",
    ];
    if !ctx.access && (BY_ACCESS.contains(&name) || name == "InternalMailboxServerAuthenticationMethods") {
        return None;
    }
    Some(match name {
        "UserDisplayName" => string_setting(name, &acct.display_name),
        "UserDN" => string_setting(name, &ids::legacy_dn(addr)),
        "UserDeploymentId" => string_setting(name, &ids::deployment_id(host).to_string()),
        "AutoDiscoverSMTPAddress" => string_setting(name, addr),
        "InternalMailboxServer" => string_setting(name, host),
        "InternalRpcClientServer" => string_setting(name, &ids::personalized_server(addr)),
        "InternalMailboxServerDN" => string_setting(name, &server_dn()),
        "MailboxDN" => string_setting(name, &format!("{}/cn=Microsoft Private MDB", server_dn())),
        "InternalEwsUrl" | "InternalEmwsUrl" => string_setting(name, &urls.ews(Internal)?),
        "ExternalEwsUrl" | "ExternalEmwsUrl" | "EwsPartnerUrl" => string_setting(name, &urls.ews(External)?),
        // only with an external EWS service
        "ExternalEwsVersion" if urls.ews(External).is_none() => return None,
        "ExternalEwsVersion" | "MailboxVersion" => string_setting(name, &version_string(0)),
        "CasVersion" => string_setting(name, &version_string(VERSION.3)),
        "EwsSupportedSchemas" => string_setting(
            name,
            "Exchange2007, Exchange2007_SP1, Exchange2010, Exchange2010_SP1, Exchange2010_SP2, Exchange2013, Exchange2013_SP1, Exchange2015",
        ),
        // RPC/HTTP virtual directory's host, SSL and the client authentication method after GetClientUsableAuthMethod
        // (default install: internal Ntlm, external Negotiate). `ExchangeRpcUrl` only exists with an XROP URL, which a
        // default Outlook Anywhere does not have. The host is also the public folder server.
        "InternalRpcHttpServer" | "ExternalMailboxServer" | "PublicFolderServer" => string_setting(name, host),
        "InternalRpcHttpConnectivityRequiresSsl" | "ExternalMailboxServerRequiresSSL" => string_setting(name, "On"),
        "InternalRpcHttpAuthenticationMethod" => string_setting(name, crate::auth::INTERNAL_AUTH_PACKAGE),
        "ExternalMailboxServerAuthenticationMethods" => string_setting(name, ctx.auth.external_auth_package()),
        "InternalMailboxServerAuthenticationMethods" => string_setting(
            name,
            crate::auth::internal_mailbox_server_authentication_methods(crate::auth::INTERNAL_AUTH_PACKAGE, ctx.auth.external_auth_package())?,
        ),
        "InternalServerExclusiveConnect" => string_setting(name, "off"),
        "ExternalServerExclusiveConnect" => string_setting(name, "on"),
        "CrossOrganizationSharingEnabled" | "UserMSOnline" | "ConsumerMailbox" => string_setting(name, "False"),
        // The organization's MapiHttpEnabled; the per-user value is unset unless an admin sets it.
        "MapiHttpEnabled" => string_setting(name, if ctx.mapi_http { "True" } else { "False" }),
        // Exchange adds the collection only when the user has alternate mailboxes.
        "AlternateMailboxes" if ctx.delegates.is_empty() && ctx.archive.is_none() => return None,
        "AlternateMailboxes" => alternate_mailboxes(&ctx.delegates, ctx.archive.as_ref()),
        "PublicFolderInformation" => string_setting(name, ctx.public_folder_smtp.as_deref()?),
        "ShowGalAsDefaultView" => string_setting(name, "True"),
        "InternalImap4Connections" | "ExternalImap4Connections" => {
            connections_setting(name, &conns(port(l.imap), port(l.imaps))).to_owned()
        }
        "InternalPop3Connections" | "ExternalPop3Connections" => {
            connections_setting(name, &conns(port(l.pop3), port(l.pop3s)))
        }
        "InternalSmtpConnections" | "ExternalSmtpConnections" => {
            connections_setting(name, &conns(port(l.submission), port(l.submissions)))
        }
        "InternalOABUrl" => string_setting(name, &urls.oab(Internal, ctx.oab_guid.as_deref()?)?),
        "ExternalOABUrl" => string_setting(name, &urls.oab(External, ctx.oab_guid.as_deref()?)?),
        // Served by OWA, so only present with `[owa] client_dir`.
        "InternalWebClientUrls" | "ExternalWebClientUrls" => {
            ctx.owa.as_ref()?;
            let owa = urls.owa(if name.starts_with("Internal") { Internal } else { External })?;
            format!(
                "<UserSetting i:type=\"WebClientUrlCollectionSetting\"><Name>{name}</Name><WebClientUrls><WebClientUrl><AuthenticationMethods>{}</AuthenticationMethods><Url>{}</Url></WebClientUrl></WebClientUrls></UserSetting>",
                crate::owa::OWA_AUTH,
                esc(&owa)
            )
        }
        // the ECP links are those of the OWA directory (`GetUserSettingsBaseUrls`)
        "InternalEcpUrl" => {
            ctx.owa.as_ref()?;
            string_setting(name, &urls.owa(Internal)?)
        }
        "ExternalEcpUrl" => {
            ctx.owa.as_ref()?;
            string_setting(name, &urls.owa(External)?)
        }
        // No unified messaging, no Active Directory, no XROP URL: omitted, as Exchange omits settings without a value.
        _ => {
            let caller = ctx.owa.as_ref()?;
            let realm = crate::owa::realm(addr);
            let f = crate::owa::fragments_for(caller).find(|f| [f.fragment, f.internal, f.external].contains(&name))?;
            let value = f.value(realm.as_deref());
            if name == f.fragment {
                string_setting(name, &value)
            } else {
                let owa = urls.owa(if name == f.internal { Internal } else { External })?;
                string_setting(name, &format!("{owa}{value}"))
            }
        }
    })
}

fn get_domain_settings(urls: &Urls, op: &Element, version_ok: bool) -> String {
    const MSG: &str = "GetDomainSettingsResponseMessage";
    const EMPTY: &str = "<DomainResponses/>";
    if !version_ok {
        return request_error(MSG, EMPTY, "InvalidRequest", "The RequestedServerVersion header is missing or invalid.");
    }
    let Some(req) = op.child("Request") else {
        return request_error(MSG, EMPTY, "InvalidRequest", "Invalid Request");
    };
    let domains: Vec<String> = req
        .child("Domains")
        .map(|d| d.children("Domain").map(|d| d.trimmed().to_owned()).collect())
        .unwrap_or_default();
    let settings: Vec<String> = req
        .child("RequestedSettings")
        .map(|s| s.children("Setting").map(|s| s.trimmed().to_owned()).collect())
        .unwrap_or_default();
    if domains.is_empty() {
        return request_error(MSG, EMPTY, "InvalidRequest", "No users have been requested.");
    }
    if settings.is_empty() {
        return request_error(MSG, EMPTY, "InvalidRequest", "No user settings have been requested.");
    }
    if domains.len() > MAX_DOMAINS {
        let text = format!("GetDomainSettings only allows up to {MAX_DOMAINS} domains to be specified per request.");
        return request_error(MSG, EMPTY, "InvalidRequest", &text);
    }
    // Names that are not DomainConfigurationSettingName values are dropped; none left is an error.
    let wanted: Vec<&String> = settings.iter().filter(|s| matches!(s.as_str(), "ExternalEwsUrl" | "ExternalEwsVersion")).collect();
    if wanted.is_empty() {
        return request_error(MSG, EMPTY, "InvalidRequest", "There are no user settings to return.");
    }
    if !wanted.iter().any(|s| s.as_str() == "ExternalEwsUrl") {
        return request_error(MSG, EMPTY, "InvalidRequest", "Invalid Request");
    }
    let mut out = String::from("<ErrorCode>NoError</ErrorCode><ErrorMessage/><DomainResponses>");
    for _ in &domains {
        out.push_str("<DomainResponse><ErrorCode>NoError</ErrorCode><ErrorMessage>No error.</ErrorMessage>");
        if urls.ews(External).is_none() {
            out.push_str("<DomainSettingErrors><DomainSettingError><ErrorCode>SettingIsNotAvailable</ErrorCode><ErrorMessage>User setting 'ExternalEwsUrl' is not available. </ErrorMessage><SettingName>ExternalEwsUrl</SettingName></DomainSettingError></DomainSettingErrors><DomainSettings>");
        } else {
            out.push_str("<DomainSettingErrors/><DomainSettings>");
        }
        // The settings come in the code's order (EwsUrl, then EwsVersion), once each, whatever the request's.
        for s in ["ExternalEwsUrl", "ExternalEwsVersion"].into_iter().filter(|n| wanted.iter().any(|w| w.as_str() == *n)) {
            let value = match (s, urls.ews(External)) {
                ("ExternalEwsUrl", Some(u)) => u,
                ("ExternalEwsUrl", None) => continue,
                _ => version_string(0),
            };
            let _ = write!(
                out,
                "<DomainSetting i:type=\"DomainStringSetting\"><Name>{s}</Name><Value>{}</Value></DomainSetting>",
                esc(&value)
            );
        }
        out.push_str("</DomainSettings><RedirectTarget i:nil=\"true\"/></DomainResponse>");
    }
    out.push_str("</DomainResponses>");
    response_wrapper(MSG, &out)
}

/// SOAP envelope with WS-Addressing `Action` and Exchange's `ServerVersionInfo` header.
fn envelope(action: &str, body: &str) -> Response {
    let (major, minor, build, rev) = VERSION;
    let doc = format!(
        "\
<s:Envelope xmlns:s=\"{NS_SOAP}\" xmlns:a=\"http://www.w3.org/2005/08/addressing\">\
<s:Header><a:Action s:mustUnderstand=\"1\">{ACTION_PREFIX}{action}</a:Action>\
<h:ServerVersionInfo xmlns:h=\"{NS_AD}\" xmlns:i=\"http://www.w3.org/2001/XMLSchema-instance\">\
<h:MajorVersion>{major}</h:MajorVersion><h:MinorVersion>{minor}</h:MinorVersion>\
<h:MajorBuildNumber>{build}</h:MajorBuildNumber><h:MinorBuildNumber>{rev}</h:MinorBuildNumber>\
<h:Version>Exchange2015</h:Version></h:ServerVersionInfo></s:Header>\
<s:Body>{body}</s:Body></s:Envelope>"
    );
    xml_response(StatusCode::OK, doc)
}

/// The WCF fault for a SOAPAction that differs from the message's Action (HTTP 500).
fn action_mismatch(message: &str, http: &str) -> Response {
    let doc = format!(
        "<s:Envelope xmlns:s=\"{NS_SOAP}\" xmlns:a=\"http://www.w3.org/2005/08/addressing\"><s:Header>\
<a:Action s:mustUnderstand=\"1\">http://www.w3.org/2005/08/addressing/fault</a:Action>\
<a:FaultDetail><a:ProblemHeaderQName>a:Action</a:ProblemHeaderQName></a:FaultDetail></s:Header>\
<s:Body><s:Fault><faultcode>a:ActionMismatch</faultcode><faultstring xml:lang=\"en-US\">The SOAP action specified on the message, '{}', does not match the HTTP SOAP Action, '{}'. </faultstring></s:Fault></s:Body></s:Envelope>",
        esc(message),
        esc(http)
    );
    xml_response(StatusCode::INTERNAL_SERVER_ERROR, doc)
}

/// WCF-style SOAP fault (HTTP 500).
fn fault(code: &str, text: &str) -> Response {
    let doc = format!(
        "\
<s:Envelope xmlns:s=\"{NS_SOAP}\"><s:Body><s:Fault>\
<faultcode xmlns:a=\"http://schemas.microsoft.com/net/2005/12/windowscommunicationfoundation/dispatcher\">{code}</faultcode>\
<faultstring xml:lang=\"en-US\">{}</faultstring></s:Fault></s:Body></s:Envelope>",
        esc(text)
    );
    xml_response(StatusCode::INTERNAL_SERVER_ERROR, doc)
}

/// WCF's answer to a request its dispatcher cannot run (an empty SOAP body).
fn internal_service_fault() -> Response {
    let doc = format!(
        "<s:Envelope xmlns:s=\"{NS_SOAP}\" xmlns:a=\"http://www.w3.org/2005/08/addressing\"><s:Header>\
<a:Action s:mustUnderstand=\"1\">http://schemas.microsoft.com/net/2005/12/windowscommunicationfoundation/dispatcher/fault</a:Action></s:Header>\
<s:Body><s:Fault><faultcode xmlns:a=\"http://schemas.microsoft.com/net/2005/12/windowscommunicationfoundation/dispatcher\">a:InternalServiceFault</faultcode>\
<faultstring xml:lang=\"en-US\">The server was unable to process the request due to an internal error.  For more information about the error, either turn on IncludeExceptionDetailInFaults (either from ServiceBehaviorAttribute or from the &lt;serviceDebug&gt; configuration behavior) on the server in order to send the exception information back to the client, or turn on tracing as per the Microsoft .NET Framework SDK documentation and inspect the server trace logs.</faultstring></s:Fault></s:Body></s:Envelope>"
    );
    xml_response(StatusCode::INTERNAL_SERVER_ERROR, doc)
}
