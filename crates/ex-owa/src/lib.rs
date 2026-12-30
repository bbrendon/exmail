//! Outlook on the web (`/owa`), server side. See `analysis/90-owa.md`.
//!
//! Exchange splits this over the front end (`FbaModule`: forms logon, cookies) and the OWA back end
//! (`Microsoft.Exchange.Clients.Owa2.Server`: boot data and the JSON service). exmail is one process, so [`handle`]
//! does both: it authenticates (HTTP Basic, or the cookies the logon form sets), applies the anti-CSRF canary, and routes.

mod actions;
mod adfs;
mod attachments;
mod attachpreview;
mod availability;
mod calendar;
mod calevents;
mod categories;
mod navnodes;
mod calgroups;
mod taskgroups;
mod favorites;
mod calactions;
mod calsharing;
mod calshare_write;
mod calsharing_ops;
mod calsync;
mod convsync;
mod calimport;
mod calitem;
mod clientcalls;
mod boot;
mod bulkactions;
mod ewsjson;
/// The message-body HTML filter; also used by the web mail client (`ex-webmail`) to show bodies the same way.
pub use ex_directory::htmlfilter;
mod files;
mod logon;
mod logonpage;
mod icsmsg;
pub use icsmsg::{return_due_scheduled_messages, run_scheduled_folder};
pub use options_rules::rule_date_text;
pub use shell_rules::ShellInboxRules;
mod mailactions;
mod mailbulk;
mod lightning;
mod misc_actions;
mod mailtips;
mod notifications;
mod oidc;
mod options;
mod extensibility;
mod mobile_actions;
mod options_mailbox;
mod options_account;
mod options_mail;
mod options_migration;
mod owa_user_options;
mod owa_calendar_options;
pub use options_migration::{MigrationSummary, migrate_legacy_options};
mod culture_formats;
mod options_regional;
mod options_rules;
mod shell_rules;
mod people_actions;
mod persona;
mod photo;
mod peoplesync;
mod sortkey;
mod regional;
/// The culture of a mailbox and the cultures the client supports (the control panel picks its language like OWA does).
pub use regional::{Regional, find_culture, load as load_regional, supported_cultures};
pub use defaultpage::client_version;
mod service;
mod reminders;
mod search;
mod saml;
mod session;
/// The parts of the forms logon the `/ecp` front end shares (crate `ex-ecp`).
pub mod shared;
mod smime;
mod signature;
mod sharing_entity;
mod userprefs;
mod shapes;
mod defaultpage;
mod disabled;
mod slabs;
mod xmlsig;
mod template;

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::Account;
use logon::Reason;
use percent_encoding::percent_decode_str;

/// Largest request body read (the JSON service carries message bodies and attachments base64 encoded).
const MAX_BODY: usize = 64 * 1024 * 1024;

/// The parts of the request every handler needs.
pub(crate) struct Req {
    pub state: AppState,
    pub method: Method,
    /// Path as sent.
    pub path: String,
    /// Path, lower case, without a trailing slash.
    pub lpath: String,
    pub query: String,
    pub headers: HeaderMap,
    pub host: String,
    pub scheme: &'static str,
}

impl Req {
    pub fn query(&self, name: &str) -> Option<String> {
        form_urlencoded::parse(self.query.as_bytes()).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.into_owned())
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
    pub fn cookie(&self, name: &str) -> Option<String> {
        for h in self.headers.get_all(header::COOKIE) {
            for part in h.to_str().unwrap_or("").split(';') {
                if let Some((k, v)) = part.trim().split_once('=')
                    && k == name
                {
                    return Some(v.to_owned());
                }
            }
        }
        None
    }
    /// The URL the client asked for, as `FbaModule` builds it for the `url` of the logon redirect.
    pub fn full_url(&self) -> String {
        if self.query.is_empty() {
            format!("{}://{}{}", self.scheme, self.host, self.path)
        } else {
            format!("{}://{}{}?{}", self.scheme, self.host, self.path, self.query)
        }
    }
    pub fn key(&self) -> Vec<u8> {
        session::key(&self.state.config.data_dir)
    }
}

/// A redirect as ASP.NET's HttpResponse.Redirect writes it: HTML content type and the "Object moved" body, the
/// target attribute-encoded (HttpUtility.HtmlAttributeEncode: `&`, `"`, `<`, `'`). Lab: GET /owa/ unauthenticated.
pub(crate) fn redirect(code: StatusCode, to: &str) -> Response {
    let href = to.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('\'', "&#39;");
    let body = format!("<html><head><title>Object moved</title></head><body>\r\n<h2>Object moved to <a href=\"{href}\">here</a>.</h2>\r\n</body></html>\r\n");
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = code;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

pub(crate) fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Who made the request and how.
struct Authed {
    account: Account,
    /// Set when the request came with valid logon cookies (their expiry may need renewing).
    session: Option<session::Session>,
    /// The `TimeWindow` of a session from the AD FS sign-in.
    time_window: Option<adfs::TimeWindow>,
}

/// Handles every request under `/owa`.
pub async fn handle(state: AppState, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let host = parts
        .headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| state.config.hostname.clone());
    let path = percent_decode_str(parts.uri.path()).decode_utf8_lossy().into_owned();
    let lpath = path.to_ascii_lowercase();
    let r = Req {
        state,
        method: parts.method,
        lpath: lpath.trim_end_matches('/').to_owned(),
        path,
        query: parts.uri.query().unwrap_or_default().to_owned(),
        headers: parts.headers,
        host,
        // Exchange forces the external scheme to https (`FbaModule.GetExternalUrlScheme`).
        scheme: "https",
    };
    let control = r.header("x-owa-smimeinstalled") == Some("1");
    ex_ews::with_smime_control(control, Box::pin(route(&r, body))).await
}

async fn route(r: &Req, mut body: Body) -> Response {
    let is_get = matches!(r.method, Method::GET | Method::HEAD);
    // AD FS: the logoff of an ADFS session, the sign-in response and the sign-out cleanup (`AdfsFederationAuthModule`).
    if let Some(resp) = adfs::pre_route(r, &mut body).await {
        return resp;
    }
    // Anonymous pages and the logon post (`FbaModule`, `Logon`).
    match r.lpath.as_str() {
        // `[oidc] owa_no_passwords`: no logon form; the body of a post is not read, so the answer says nothing about the password.
        "/owa/auth/logon.aspx" if is_get && oidc::no_passwords(r) => return oidc::start(r, "/owa/").await,
        "/owa/auth.owa" | "/owa/owaauth.dll" if r.method == Method::POST && oidc::no_passwords(r) => {
            return oidc::refuse_password();
        }
        "/owa/auth/logon.aspx" if is_get => return logon::page(r).await,
        "/owa/auth/logoff.aspx" if is_get && logon::has_template(r, logonpage::Kind::Logoff) => return logon::logoff_page(r).await,
        // OpenID Connect sign-in (`[oidc]`): the provider sends the browser back here.
        oidc::CALLBACK_PATH if is_get && oidc::config(r).is_some() => return oidc::callback(r).await,
        "/owa/auth.owa" | "/owa/owaauth.dll" if r.method == Method::POST => {
            // `Set-OwaVirtualDirectory -FormsAuthentication $false`: the forms logon is gone.
            if adfs::closed(r).await.forms {
                return StatusCode::NOT_FOUND.into_response();
            }
            return match axum::body::to_bytes(body, 1 << 20).await {
                Ok(b) => logon::post(r, &b, oidc::config(r).is_some_and(|o| o.owa_only_oidc)).await,
                Err(_) => StatusCode::BAD_REQUEST.into_response(),
            };
        }
        "/owa/logoff.owa" => return logon::logoff(r).await,
        "/owa/auth/errorfe.aspx" if is_get => return disabled::error_page(r, adfs::error_page()),
        _ => {}
    }
    // The browser's S/MIME extension updater and the control's installers are fetched without a session.
    if r.lpath == "/owa/smimecrxupdate.ashx" && is_get {
        return smime::crx_update(r).await;
    }
    if r.lpath.starts_with("/owa/smime/") && is_get {
        return files::serve(r, true).await;
    }
    if r.lpath.starts_with("/owa/auth/") && is_get {
        // Static files of the logon page (themes, scripts) from the client directory.
        return files::serve(r, true).await;
    }
    let authed = match authenticate(r).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    if let Some(resp) = disabled::refusal(r, &authed.account).await {
        return resp;
    }
    // The page and the JSON service work on a mailbox session of ClientType OWA (a user client type), which
    // runs `MapiLogon.UpdateLastLogonTime` and, when released, `UpdateLastLogoffTime`.
    if matches!(r.lpath.as_str(), "/owa" | "/owa/default.aspx" | "/owa/projection.aspx" | "/owa/deeplink.aspx" | "/owa/sessiondata.ashx") || r.lpath.starts_with("/owa/service.svc") {
        r.state.store.record_session(authed.account.id, ex_store::activity::SessionKind::Owa).await;
    }
    let key = r.key();
    let canary_cookie = r.cookie("X-OWA-CANARY");
    let canary_ok = canary_cookie.as_deref().is_some_and(|c| session::canary_valid(&key, authed.account.id, c));
    // `OwaRequestHandler.HandleCanary`: a POST must return the canary in the header; otherwise 449 and a new cookie.
    let mut new_canary = None;
    if !canary_ok {
        new_canary = Some(session::canary(&key, authed.account.id));
    }
    let post = r.method == Method::POST && canary_required(&r.lpath);
    let header_ok = r.header("x-owa-canary").is_some_and(|h| canary_ok && Some(h) == canary_cookie.as_deref());
    // `IsRequestWithCanary`, GET of `OwaRequestType.Oeh`: the notification request too. The client sends its canary in the URL
    // (`Utils.getOwaCanaryUrlParam`), which `Canary15Cookie.ValidateCanaryInHeaders` reads when the header has none.
    let event_get = r.method == Method::GET && r.lpath == "/owa/ev.owa2";
    let url_ok = || canary_ok && canary_cookie.is_some() && r.query("X-OWA-CANARY") == canary_cookie;
    let mut resp = if (post && !header_ok) || (event_get && !header_ok && !url_ok()) {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::from_u16(449).expect("449 is a valid status code");
        resp
    } else {
        dispatch(r, &authed.account, body).await
    };
    // The client reads `X-OWA-Version` from the answers of the JSON service to learn the server's version and decides on it
    // (`GetOwaNonBootUserConfiguration` is only called from build 15.01.0429; without the header the compose form never loads).
    let h = resp.headers_mut();
    h.insert("X-OWA-Version", HeaderValue::from_static(boot::OWA_VERSION));
    if r.lpath.starts_with("/owa/service.svc") {
        h.insert("X-OWA-OWSVersion", HeaderValue::from_static("V2017_08_18"));
        h.insert("X-OWA-MinimumSupportedOWSVersion", HeaderValue::from_static("V2_6"));
    }
    if let Some(c) = new_canary {
        logon::add_cookie(&mut resp, &format!("X-OWA-CANARY={c}; path=/; secure"));
    }
    if let Some(tw) = authed.time_window
        && adfs::is_user_activity(r)
    {
        adfs::renew(&mut resp, &key, tw);
    }
    // A session of the AD FS sign-in ends with its assertion and is not renewed here (WIF's session token has a fixed lifetime).
    // Only what the user does renews a session, so a page left open ends (`FbaModule.ParseCadataCookies`).
    if let Some(s) = authed.session.as_ref().filter(|s| s.flags & session::FLAG_ADFS == 0 && adfs::is_user_activity(r)) {
        let o = &r.state.config.owa;
        let life = session::lifetime_secs(s.flags, o.private_timeout_minutes, o.public_timeout_minutes, false);
        if s.needs_reissue(life) {
            for (n, v) in session::issue(&key, authed.account.id, &s.pwtag, s.flags, life) {
                logon::add_cookie(&mut resp, &format!("{n}={v}; path=/; secure; HttpOnly"));
            }
        }
    }
    resp
}

/// `OwaRequestHandler.IsRequestWithCanary`: the POSTs that need no canary header are the page-load transfers
/// (`RequestDispatcherUtilities.IsPLTRequest`: sessiondata, preloadsessiondata, plt1, userbootsettings), the remote
/// notification handler, `ping.owa` / `keepalive.owa` and the old-style start page. (The GETs that need one are checked in
/// `route` and by the attachment download.)
fn canary_required(lpath: &str) -> bool {
    !matches!(
        lpath,
        "/owa/sessiondata.ashx"
            | "/owa/preloadsessiondata.ashx"
            | "/owa/plt1.ashx"
            | "/owa/userbootsettings.ashx"
            | "/owa/remotenotification.ashx"
            | "/owa/ping.owa"
            | "/owa/keepalive.owa"
            | "/owa/lang.owa"
            | "/owa/owa14.aspx"
    )
}

/// Routes an authenticated request.
async fn dispatch(r: &Req, acct: &Account, body: Body) -> Response {
    let p = r.lpath.as_str();
    match p {
        "/owa" | "/owa/default.aspx" => boot::default_page(r, acct).await,
        "/owa/projection.aspx" => boot::projection_page(r, acct).await,
        "/owa/deeplink.aspx" => boot::deeplink_page(r, acct).await,
        "/owa/sessiondata.ashx" => boot::session_data(r, acct).await,
        _ if r.method == Method::GET && boot::realm_in_path(p).is_some() => boot::realm_redirect(r, boot::realm_in_path(p).unwrap_or_default()),
        "/owa/userbootsettings.ashx" => boot::user_boot_settings(r, acct).await,
        "/owa/languageselection.aspx" if r.method == Method::GET => regional::language_page(r, acct).await,
        "/owa/lang.owa" if r.method == Method::POST => match axum::body::to_bytes(body, 1 << 20).await {
            Ok(b) => regional::language_post(r, acct, &b).await,
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        },
        "/owa/ping.owa" => clientcalls::ping(),
        "/owa/ev.owa2" if r.method == Method::POST && r.query("ev").as_deref() == Some("FinishNotificationRequest") => notifications::finish_notification(r, acct),
        "/owa/ev.owa2" if r.method == Method::GET && r.query("ev").as_deref() == Some("PendingNotificationRequest") => notifications::pending_get(r, acct),
        "/owa/plt1.ashx" if r.method == Method::POST => clientcalls::page_load_telemetry(),
        "/owa/service.svc/s/getpersonaphoto" if r.method == Method::GET => photo::persona_photo(r, acct).await,
        "/owa/service.svc/s/getfileattachment" if r.method == Method::GET => attachments::get_file_attachment(r, acct).await,
        "/owa/service.svc/s/getattachmentthumbnail" if r.method == Method::GET => attachments::get_attachment_thumbnail(r, acct).await,
        _ if p == "/owa/service.svc" || p.starts_with("/owa/service.svc/") => {
            let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
                Ok(b) => b,
                Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            };
            // `UploadPhotoFromForm` is a `multipart/form-data` post, not a JSON action.
            if r.method == Method::POST && r.header("content-type").is_some_and(|c| c.to_ascii_lowercase().starts_with("multipart/form-data")) {
                return photo::form_response(r, acct, &bytes).await;
            }
            service::handle(r, acct, &bytes).await
        }
        _ if r.method == Method::GET || r.method == Method::HEAD => files::serve(r, false).await,
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The authentication of `FbaModule` + the vdir: `Authorization: Basic` first, then the logon cookies. What happens
/// without them is `FbaModule.OnEndRequestInternal`: GET (or `auth.owa`) is redirected to the logon page, anything else
/// gets 440.
async fn authenticate(r: &Req) -> Result<Authed, Response> {
    let forms = r.state.config.owa.forms;
    let is_get = r.method == Method::GET;
    let no_passwords = oidc::no_passwords(r);
    // What happens without (valid) credentials: the AD FS redirect when ADFS is the way in, else the forms redirect, 440 or the
    // Basic challenge.
    let fail = |reason: Reason, try_adfs: bool| async move {
        if try_adfs && let Some(resp) = adfs::challenge(r).await {
            return resp;
        }
        // `[oidc]`: a browser without a session goes to the identity provider instead of the logon form.
        if is_get && oidc::config(r).is_some() && (no_passwords || !r.headers.contains_key(header::AUTHORIZATION)) {
            let dest = match r.query.is_empty() {
                true => r.path.clone(),
                false => format!("{}?{}", r.path, r.query),
            };
            return oidc::start(r, &dest).await;
        }
        if !forms {
            return r.state.challenge();
        }
        if is_get || r.lpath == "/owa/auth.owa" {
            logon::redirect_to_logon(r, &r.full_url(), reason)
        } else {
            logon::login_timeout(r.method == Method::POST)
        }
    };
    // `Set-OwaVirtualDirectory -BasicAuthentication $false` / `-WindowsAuthentication $false` refuse the schemes.
    let mut use_header = false;
    if !no_passwords && let Some(h) = r.headers.get(header::AUTHORIZATION) {
        let scheme = h.to_str().unwrap_or("").to_ascii_lowercase();
        let closed = adfs::closed(r).await;
        use_header = !((scheme.starts_with("basic") && closed.basic) || ((scheme.starts_with("ntlm") || scheme.starts_with("negotiate")) && closed.windows));
    }
    if use_header {
        return match r.state.authenticate(&r.headers).await {
            Ok(account) => Ok(Authed { account, session: None, time_window: None }),
            Err(resp) if resp.status() == StatusCode::UNAUTHORIZED => Err(fail(Reason::InvalidCredentials, false).await),
            Err(resp) => Err(resp),
        };
    }
    let (Some(cadata), Some(ttl), Some(sig)) = (r.cookie("cadata"), r.cookie("cadataTTL"), r.cookie("cadataSig")) else {
        return Err(fail(Reason::None, true).await);
    };
    let key = r.key();
    let s = match session::parse(&key, &cadata, &ttl, &sig) {
        Ok(s) => s,
        Err(session::Expired::Timeout) => return Err(fail(Reason::Timeout, true).await),
        Err(session::Expired::Invalid) => return Err(fail(Reason::None, true).await),
    };
    // `[oidc] owa_no_passwords`: a session from before the option was turned on must sign in again.
    if no_passwords && s.flags & (session::FLAG_OIDC | session::FLAG_ADFS) == 0 {
        return Err(fail(Reason::None, true).await);
    }
    // A session ends when its AD user is disabled or gone, as it does at a password change.
    let refused = match r.state.store.account_sign_in_refused(s.account_id).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "store error in OWA authentication");
            return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
    };
    let account = match r.state.store.account(s.account_id).await {
        Ok(a) => session::current_tag(&r.state.store, &a).await.map(|t| (a, t)),
        Err(e) => Err(e),
    };
    match account {
        Ok((a, tag)) if !refused && tag == s.pwtag => {
            // A session of the AD FS sign-in must also be inside its time window.
            let time_window = if s.flags & session::FLAG_ADFS != 0 { Some(adfs::check_session(r).await?) } else { None };
            Ok(Authed { account: a, session: Some(s), time_window })
        }
        Ok(_) | Err(ex_store::Error::NotFound) => Err(fail(Reason::InvalidCredentials, true).await),
        Err(e) => {
            tracing::error!(error = %e, "store error in OWA authentication");
            Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

/// The option storage the `/mail/` client (`ex-webmail`) shares with OWA's option pages: the same account settings,
/// defaults and checks, so both clients (and EWS, which reads the same keys) show the same values. Re-exports only;
/// OWA's own use of these items is unchanged.
pub mod shared_options {
    pub use crate::actions::time_zones;
    pub use crate::categories::{ListChange, ListError, MasterCategory, change_master_list, master_categories};
    pub use crate::clientcalls::message_defaults;
    pub use crate::ewsjson::{Dom, parse_xml};
    pub use crate::options::{html_to_text, normalize_message_html};
    pub use crate::owa_calendar_options::{calendar_options, set_calendar_options};
    pub use crate::options_mail::{CALENDAR_KEY, JUNK_KEY, MAX_BLOCKED, MAX_TRUSTED, valid_entry as valid_junk_entry};
    pub use crate::owa_user_options::{CUSTOM_ZONE_NAME, is_custom_zone, message_options, set_message_options, stored_zone_offset, work_hours_zone};
    pub use crate::options_regional::{culture_patterns, format_ok, valid_formats};
    pub use crate::regional::{CULTURE_KEY, Culture, Regional, find_culture, load as load_regional, save as save_regional, supported_cultures, valid_time_zone};
    pub use crate::userprefs::LAYOUT_KEY;
}

#[cfg(test)]
mod tests;

/// The display name of a Windows time zone as OWA lists it (`ExTimeZone.LocalizableDisplayName`), the key itself when unknown.
pub fn time_zone_display_name(key: &str) -> String {
    actions::time_zone_display_name(key)
}

/// A string entry of the mailbox's `OWA.UserOptions` (`dateformat`, `timeformat`), for the control panel's date and time controls.
pub async fn option_text(state: &ex_http::AppState, acct: &ex_store::Account, name: &str) -> Option<String> {
    ex_ews::mailbox_option(&state.store, acct.id, name).await
}

/// `MailboxCalendarConfiguration.WeekStartDay` of the mailbox (0 is Sunday), for the control panel's date picker.
pub async fn calendar_week_start(state: &ex_http::AppState, acct: &ex_store::Account) -> i64 {
    owa_calendar_options::calendar_options(state, acct).await.get("WeekStartDay").and_then(serde_json::Value::as_i64).unwrap_or(0)
}
