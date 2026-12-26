//! The Exchange admin center and the user's options pages (`/ecp`). See `analysis/95-ecp-plan.md` (sections 1 and 8).
//!
//! Slice 1: transport, session, canary, static files and error pages. The pages themselves (a WebForms engine) and the
//! JSON services (a DDI engine) come with later slices; until then every page answers the control panel's "no access" page
//! and every service its access-denied fault, never a stubbed success.
//!
//! Exchange splits this over the front end (`FbaModule`: forms logon, redirect) and the ECP application (`RbacModule`,
//! `CanaryExtensions`, `ErrorHandlingModule`, the handlers of `ecp/Web.config`). exmail is one process, so [`handle`]
//! does both, in that order.

mod canary;
mod culture;
mod ddi;
mod dss;
mod mobsvc;
mod rptsvc;
mod disabled;
mod errorpage;
mod fault;
mod files;
mod jsaxd;
pub use ex_core::managed_resources as resources;
mod services;
mod userfmt;
mod webforms;

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use percent_encoding::percent_decode_str;

/// `maxReceivedMessageSize` / `maxStringContentLength` of `ecp/Web.config` (`webHttpBinding`); IIS answers 413 above it.
const MAX_BODY: usize = 2_097_152;
/// ASP.NET `maxQueryStringLength` (`httpRuntime` default).
const MAX_QUERY: usize = 2048;

/// Handles every request under `/ecp`.
pub async fn handle(state: AppState, req: Request) -> Response {
    ex_auth::install_password_changer();
    let (parts, body) = req.into_parts();
    let host = parts.headers.get(header::HOST).and_then(|v| v.to_str().ok()).map(str::to_owned).unwrap_or_else(|| state.config.hostname.clone());
    let path = percent_decode_str(parts.uri.path()).decode_utf8_lossy().into_owned();
    let query = parts.uri.query().unwrap_or_default().to_owned();
    let method = parts.method;

    // Front end: `FbaModule`. Without a logon every request is the redirect to the logon page (GET) or 440 (anything
    // else), static files included (lab: analysis/live/ecp/headers/a-*.hdr).
    let authed = match ex_owa::shared::authenticate(&state, &method, &path, &query, &host, &parts.headers).await {
        Ok(a) => a,
        Err(mut resp) => {
            // Lab: the front end's redirect and 440 carry `Cache-Control: private` and, for a request without logon cookies,
            // no cookie deletions.
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
            if cookie(&parts.headers, "cadata").is_none() {
                resp.headers_mut().remove(header::SET_COOKIE);
            }
            return resp;
        }
    };

    // Back end. `RequestFilterModule`: an on-premises organization has no tenant, the `/@domain` segment is ignored.
    let logical = strip_tenant(&path);
    let lpath = logical.to_ascii_lowercase();
    let key = canary::key(&state);
    let have = cookie(&parts.headers, canary::NAME);
    let renew = !lpath.ends_with("/logoff.aspx") && canary::needs_renewal(&key, authed.account.id, have.as_deref());
    let new_canary = renew.then(|| canary::issue(&key, authed.account.id));
    let canary_value = new_canary.clone().or(have).unwrap_or_default();
    let ctx = Ctx { state: &state, method: &method, path: &logical, lpath: &lpath, query: &query, headers: &parts.headers, canary: canary_value, new_canary };
    let mut resp = backend(&ctx, &authed, body).await;

    // `Canary15Cookie.TryCreateFromHttpContext` (CanaryExtensions.CheckCanary15, shouldRenew): a request without a valid
    // canary cookie gets a new one; a logoff request skips it.
    if let Some(n) = &ctx.new_canary
        && let Ok(v) = HeaderValue::from_str(&canary::set_cookie(n))
    {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    // The front end re-issues the logon cookies once half of their lifetime has passed.
    for c in ex_owa::shared::renewal_cookies(&state, &authed) {
        if let Ok(v) = HeaderValue::from_str(&c) {
            resp.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    resp
}

struct Ctx<'a> {
    state: &'a AppState,
    method: &'a Method,
    /// Decoded path without a tenant segment.
    path: &'a str,
    lpath: &'a str,
    query: &'a str,
    headers: &'a HeaderMap,
    /// The canary of this request: the cookie's, or the one issued for the response (`ecpCanary` of the pages).
    canary: String,
    /// The canary cookie to set, when the request needs a new one.
    new_canary: Option<String>,
}

/// `RequestFilterModule`: `/ecp/@tenant/rest` is `/ecp/rest` (lab: `p-tenant` is the normal page).
fn strip_tenant(path: &str) -> String {
    let mut segs = path.splitn(4, '/');
    // "" / "ecp" / "@x" / rest
    if let (Some(a), Some(b), Some(c)) = (segs.next(), segs.next(), segs.next())
        && a.is_empty()
        && b.eq_ignore_ascii_case("ecp")
        && c.starts_with('@')
    {
        return format!("/{b}/{}", segs.next().unwrap_or(""));
    }
    path.to_owned()
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for h in headers.get_all(header::COOKIE) {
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

/// Which header set an answer of the ECP application gets (lab: `analysis/live/ecp/headers`, in the lab's order).
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Pages, services, redirects: `X-Content-Type-Options`, `jsonerror`, `X-Frame-Options`, `X-ECP-ERROR`, `X-UA-Compatible`.
    Page,
    /// IIS's static file handler: `X-UA-Compatible` first, then `X-Content-Type-Options`.
    Static,
    /// ASP.NET's own error page: `X-UA-Compatible` only.
    AspNet,
}

/// What every answer of the ECP application carries: `X-UA-Compatible` (web.config `customHeaders`) and, from IIS,
/// `X-Content-Type-Options`. `framing` adds `X-Frame-Options: SameOrigin` (`RbacModule`, pages that may not be framed).
fn with_back_end_headers(mut r: Response, framing: bool) -> Response {
    stamp(&mut r, framing, Kind::Page);
    r
}

fn stamp(r: &mut Response, framing: bool, kind: Kind) {
    let h = r.headers_mut();
    let (json, xfo, err) = (h.remove("jsonerror"), h.remove("x-frame-options"), h.remove("x-ecp-error"));
    h.remove("x-content-type-options");
    h.remove("x-ua-compatible");
    let ua = HeaderValue::from_static("IE=10");
    let nosniff = HeaderValue::from_static("nosniff");
    match kind {
        Kind::Static => {
            h.insert("X-UA-Compatible", ua);
            h.insert("X-Content-Type-Options", nosniff);
        }
        Kind::AspNet => {
            h.insert("X-UA-Compatible", ua);
        }
        Kind::Page => {
            h.insert("X-Content-Type-Options", nosniff);
            if let Some(j) = json {
                h.insert("jsonerror", j);
            }
            if let Some(x) = xfo.or_else(|| framing.then(|| HeaderValue::from_static("SameOrigin"))) {
                h.insert("X-Frame-Options", x);
            }
            if let Some(e) = err {
                h.insert("X-ECP-ERROR", e);
            }
            h.insert("X-UA-Compatible", ua);
        }
    }
}

/// An empty answer (IIS: `Cache-Control: private` on every error).
fn empty(status: StatusCode) -> Response {
    let mut r = status.into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    with_back_end_headers(r, false)
}

/// IIS's 404 for a file that is not there (the original's detailed error page names the physical path; this one does not).
fn iis_404(kind: Kind) -> Response {
    let body = "<!DOCTYPE html>\r\n<html>\r\n<head><title>404 - File or directory not found.</title></head>\r\n<body>\r\n<h2>404 - File or directory not found.</h2>\r\n<h3>The resource you are looking for might have been removed, had its name changed, or is temporarily unavailable.</h3>\r\n</body>\r\n</html>\r\n";
    let mut r = html_error_plain(StatusCode::NOT_FOUND, body.to_owned());
    stamp(&mut r, false, kind);
    r
}

async fn backend(c: &Ctx<'_>, authed: &ex_owa::shared::Authed, body: Body) -> Response {
    // ASP.NET `maxQueryStringLength`: a long query is a 400 "Runtime Error" page (lab: `e-long`).
    if c.query.len() > MAX_QUERY {
        return runtime_error_400();
    }
    if c.lpath == "/ecp" {
        // `/ecp` -> `/ecp/` (IIS), relative, from the back end; the front end adds the build header.
        let mut r = ex_owa::shared::redirect("/ecp/");
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        r.headers_mut().insert("X-OWA-Version", HeaderValue::from_static(ex_http::iis::OWA_VERSION));
        return with_back_end_headers(r, false);
    }
    let ecp = match ex_directory::casmailbox::load(&c.state.store, authed.account.id).await {
        Ok(s) => s.ecp,
        Err(e) => {
            tracing::error!(error = %e, "protocol switches");
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            return r;
        }
    };
    if !ecp {
        let name = c.lpath.rsplit('/').next().unwrap_or("");
        if canary::is_web_service_request(c.method, c.lpath) {
            return with_back_end_headers(disabled::service(&authed.account), false);
        }
        if c.lpath == "/ecp/" || (name.ends_with(".aspx") && name != "logoff.aspx") || name.ends_with(".slab") {
            return with_back_end_headers(disabled::page(), true);
        }
    }
    // `.svc`: the web services (WCF). The canary is checked by `RbacModule` before the service runs.
    if canary::is_web_service_request(c.method, c.lpath) {
        return service(c, authed, body).await;
    }
    let name = c.lpath.rsplit('/').next().unwrap_or("");
    let is_page = name.ends_with(".aspx") || name.ends_with(".slab");
    // Handlers are GET only (`ecp/Web.config`): HEAD, POST and the like are 404 (lab: `p-head`, `p-aspx-post`, `s-js-head`).
    if c.method != Method::GET {
        return iis_404(Kind::Page);
    }
    if c.lpath.ends_with("/logoff.aspx") {
        // The control panel's logoff goes to the front end's (`/owa/logoff.owa`) and drops the logon cookies.
        let mut r = ex_owa::shared::redirect("/owa/logoff.owa");
        for ck in ex_owa::shared::logoff_cookies() {
            if let Ok(v) = HeaderValue::from_str(&ck) {
                r.headers_mut().append(header::SET_COOKIE, v);
            }
        }
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        r.headers_mut().insert("X-OWA-Version", HeaderValue::from_static(ex_http::iis::OWA_VERSION));
        return with_back_end_headers(r, true);
    }
    // `ecp/<build>/scripts/web.config`: `js.axd` is the `CombineScriptsHandler` (client string resources, slice 5).
    if jsaxd::is_handler_path(c.lpath)
        && let Some(dir) = client_dir(c)
    {
        if browser_of(c.headers).unsupported() {
            let mut r = old_browser_page(true, c.headers);
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public"));
            return r;
        }
        return jsaxd::handle(c, dir).await;
    }
    if c.lpath == "/ecp/error.aspx" {
        // `ErrorPage.OnPreRender`: `cause` from the query string, case-insensitive key. Request validation applies first.
        if let Some(r) = request_validation(c.query) {
            return r;
        }
        if browser_of(c.headers).unsupported() {
            // `Server.Transfer` to the page itself: no framing header (lab)
            return old_browser_page(false, c.headers);
        }
        let cause = query_value(c.query, "cause");
        return with_back_end_headers(errorpage::page_for(cause.as_deref(), false, None, browser_of(c.headers)), false);
    }
    // `*.img` (`AuthenticationImageHandler`): the heartbeat image the client loads to keep the session alive.
    if name.ends_with("_auth.img") {
        if browser_of(c.headers).unsupported() {
            return old_browser_page(true, c.headers);
        }
        return auth_image();
    }
    if is_page {
        // `PersonalSettings/Web.config`: `validateRequest="false"` for the report pages, whose ids hold `<..>`
        let unvalidated = matches!(c.lpath, "/ecp/personalsettings/deliveryreport.aspx" | "/ecp/personalsettings/deliveryreportdetail.aspx");
        if let Some(r) = request_validation(c.query).filter(|_| !unvalidated) {
            return r;
        }
        if name.ends_with("download.aspx") && query_value(c.query, "handlerClass").as_deref() == Some("UserPhotoDownloadHandler") {
            return user_photo_download(c, authed).await;
        }
        // No page engine yet (plan slice 6): a page that exists is refused like one the user may not open, a page that
        // does not exist is ASP.NET's 404.
        let exists = match client_dir(c) {
            Some(dir) => {
                let mut rel = c.path.get(5..).unwrap_or("").to_owned();
                if name.ends_with(".slab") {
                    rel = format!("{}.ascx", &rel[..rel.len() - 5]);
                }
                tokio::task::spawn_blocking(move || files::resolve(&dir, &rel).is_some_and(|p| p.is_file())).await.unwrap_or(false)
            }
            None => false,
        };
        if c.lpath == "/ecp/default.aspx" || exists {
            if let Some(r) = webform_page(c, authed).await {
                return r;
            }
            tracing::warn!(path = %c.path, "ECP page not supported yet");
            return with_back_end_headers(errorpage::page(Some("urlnotfoundornoaccess"), true, Some("Microsoft.Exchange.Management.ControlPanel.UrlNotFoundOrNoAccessException")), true);
        }
        return aspnet_404(c.path);
    }
    if c.lpath == "/ecp" || c.lpath == "/ecp/" {
        if let Some(r) = webform_page(c, authed).await {
            return r;
        }
        tracing::warn!("ECP start page not supported yet");
        return with_back_end_headers(errorpage::page(Some("urlnotfoundornoaccess"), true, Some("Microsoft.Exchange.Management.ControlPanel.UrlNotFoundOrNoAccessException")), true);
    }
    // Static files: `/ecp/Current/...`, `/ecp/<build>/...` and `/ecp/fonts/...` (the web fonts of the themes; IIS serves a file of the
    // site by its extension, the same headers as the build folders, lab 2026-12-23) from the operator's copy. Names match case-insensitively
    // (IIS on NTFS): `files::resolve`.
    if let Some(dir) = client_dir(c) {
        let rel = c.path.get(5..).unwrap_or("").to_owned();
        let first = rel.split('/').next().unwrap_or("").to_ascii_lowercase();
        if (first == "current" || first == "fonts" || first == errorpage::BUILD || first == "15.2.2562.17")
            && let Some(mut r) = files::serve(dir, rel, c.method, c.headers).await
        {
            stamp(&mut r, false, Kind::Static);
            return r;
        }
    }
    iis_404(Kind::Static)
}

/// IIS dynamic compression of a page: gzip when `Accept-Encoding` names it, whatever its `q`; `deflate` alone is not used
/// (lab: `ReceiveConnectors.slab`, `default.aspx` with `gzip`, `deflate`, `br`, `gzip;q=0`, `identity`).
fn compressed(mut r: Response, html: String, headers: &HeaderMap) -> Response {
    if files::accepts_gzip(headers)
        && let Some(z) = files::gzip(html.as_bytes())
    {
        r.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        r.headers_mut().insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        *r.body_mut() = Body::from(z);
    } else {
        *r.body_mut() = Body::from(html);
    }
    r
}

/// `Request.Browser` of the request's `User-Agent`.
fn browser_of(headers: &HeaderMap) -> webforms::browser::Browser {
    // ASP.NET: `IIS7WorkerRequest.GetUserAgentInternal` reads the bytes with `Marshal.PtrToStringAnsi` (one character per
    // byte; where code page 1252 and Latin-1 differ, no pattern of the browser definitions looks). IIS caps a request's
    // headers at 16 KB.
    let ua: String = headers.get(header::USER_AGENT).map_or_else(String::new, |v| v.as_bytes().iter().take(16384).map(|&b| char::from(b)).collect());
    webforms::browser::Browser::from_user_agent(&ua)
}

/// The answer of `ErrorHandlingModule.Application_PostAcquireRequestState` to Internet Explorer before 7 for a request that
/// is no web service: the transfer to `error.aspx?cause=browsernotsupported`. The module runs for every managed handler
/// (pages, `js.axd`, `*_auth.img`, the services), not for static files (lab).
fn old_browser_page(framing: bool, headers: &HeaderMap) -> Response {
    with_back_end_headers(errorpage::page_for(Some("browsernotsupported"), framing, None, browser_of(headers)), framing)
}

/// The same for a web service: `TransferToErrorPage` answers `SendJsonError` with the cause (lab: DDI and `.svc` calls).
fn old_browser_fault() -> Response {
    let mut r = Response::new(Body::from("browsernotsupported"));
    *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    h.insert("jsonerror", HeaderValue::from_static("true"));
    h.insert("x-ecp-error", HeaderValue::from_static("browsernotsupported"));
    with_back_end_headers(r, false)
}

/// The refusal of `webform_page` that is the `browsernotsupported` page.
const OLD_BROWSER: &str = "browser not supported";

/// The refusal of `webform_page` that is the `noroles` page, not "not supported".
const NO_ROLES: &str = "url authorization: no role";

/// The `RetentionPolicy` word.
async fn has_retention_policy(store: &ex_store::Store, account_id: i64) -> ex_store::Result<bool> {
    Ok(store.attrs(account_id).await?.iter().any(|a| a.name == ex_directory::retention::POLICY_ATTR))
}

/// A page of the operator's files through the WebForms engine. `None`: the engine cannot render it (logged); the caller
/// answers the control panel's "not found or no access" page.
async fn webform_page(c: &Ctx<'_>, authed: &ex_owa::shared::Authed) -> Option<Response> {
    let dir = client_dir(c)?;
    let store = c.state.store.clone();
    let rbac = ex_directory::rbac_model::Rbac::load(&store).await.ok()?;
    // True without `Get-CasMailbox`, else when neither POP nor IMAP is enabled for the user
    // (`ExecutingUserIsPopEnabled`, `ExecutingUserIsImapEnabled`: the mailbox's `CASMailbox` switches)
    let both = ex_directory::popimap::UserSettings::load_both(&store, authed.account.id).await.ok()?;
    let pop_imap_off = !both.pop.enabled && !both.imap.enabled;
    let snap = ex_directory::Directory::new(store).snapshot().await.ok()?;
    let mut ctx = ex_directory::rbac_query::RbacContext::load(&rbac, &snap, authed.account.id);
    ctx.facts.apply_switches(&ex_directory::casmailbox::load(&c.state.store, authed.account.id).await.ok()?);
    ctx.facts.has_retention_policy = has_retention_policy(&c.state.store, authed.account.id).await.ok()?;
    let ctx = ctx
        .with_named("PopImapDisabled", move |c| Some(!c.allows("Get-CasMailbox") || pop_imap_off));
    let (path, query, user, canary) = (c.path.to_owned(), c.query.to_owned(), if authed.account.display_name.is_empty() { authed.account.primary_address.clone() } else { authed.account.display_name.clone() }, c.canary.clone());
    let (state, authed2, handle, dir2) = (c.state.clone(), authed.account.clone(), tokio::runtime::Handle::current(), dir.clone());
    let canary2 = canary.clone();
    let authority = c.headers.get(header::HOST).and_then(|v| v.to_str().ok()).filter(|h| h.len() <= 255 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))).map(str::to_owned);
    let browser = browser_of(c.headers);
    let out = tokio::task::spawn_blocking(move || {
        // `PropertyPageSheet.OnPreRender` / `WebServiceDropDown.OnPreRender`: the page asks the DDI service while it renders
        let preload = |kind: &str, q: &str, a: &str, b: &str| -> Option<String> {
            let (method, query, body) = match kind {
                "GetObjectOnDemand" => {
                    let id = serde_json::to_string(b).ok()?;
                    ("GetObject", format!("{q}&workflow={a}"), format!("{{\"identity\":{{\"RawIdentity\":{id},\"DisplayName\":{id}}}}}"))
                }
                "GetObject" => {
                    let id = serde_json::to_string(b).ok()?;
                    let identity = if b.is_empty() { "null".to_owned() } else { format!("{{\"RawIdentity\":{id},\"DisplayName\":{id}}}") };
                    ("GetObject", q.to_owned(), format!("{{\"identity\":{identity}}}"))
                }
                "GetObjectForNew" => ("GetObjectForNew", q.to_owned(), "{\"identity\":null}".to_owned()),
                // `Properties.OnPreRender`: `ServiceUrl.GetObject(null)` of a typed service (`q` is the service path)
                "GetObjectService" => {
                    let path = q.to_ascii_lowercase();
                    // `PhoneVoice/ActiveSyncSettings.svc` of the device access page is one of the hand-written services
                    if let Some(svc) = mobsvc::SERVICES.iter().find(|s| path.strip_prefix("/ecp/") == Some(**s)) {
                        return handle.block_on(mobsvc::serve(&state, &authed2, Some(&dir2), "en-US", svc, "GetObject", b"{\"identity\":null}")).and_then(Result::ok);
                    }
                    return handle.block_on(async {
                        let host = ddi::LiveHost::new(&state, &authed2).await.ok()?;
                        let res = resources::Resources::for_dir(&dir2);
                        let host = host.with_strings(std::sync::Arc::new(move |table, key| res.strings("en-US", table, key))).with_canary(&canary2);
                        services::call(&host, &path, "GetObject", b"{\"identity\":null}").await.ok().flatten()
                    });
                }
                // `DeliveryReportDetailProperties`: `RecipientTrackingDetails.GetObject` of the page's `id`, with its servers
                "DeliveryReportDetail" => {
                    return handle.block_on(async {
                        let host = ddi::LiveHost::new(&state, &authed2).await.ok()?;
                        let res = resources::Resources::for_dir(&dir2);
                        let host = host.with_strings(std::sync::Arc::new(move |table, key| res.strings("en-US", table, key))).with_canary(&canary2);
                        services::tracking_detail_page(&host, b).await
                    });
                }
                // A mailbox user gets the front end's `ecp` URL
                // (`FrontEndLocator.GetFrontEndEcpUrl`: external, else internal) with the request's path, else the request's URL
                "DeliveryReportUrl" => {
                    let urls = handle.block_on(state.store.vdir_urls()).unwrap_or_default();
                    let host = &state.config.hostname;
                    let front = urls.url("ecp", ex_store::VdirSide::External, host).or_else(|| urls.url("ecp", ex_store::VdirSide::Internal, host));
                    // `new Uri(externalUrl, path)`: the URL's scheme and authority with the request's path
                    let base = front.and_then(|u| u.split_once("://").map(|(s, r)| format!("{s}://{}{b}", r.split('/').next().unwrap_or(""))));
                    return base.or_else(|| Some(format!("https://{}{b}", authority.as_deref().unwrap_or(host))));
                }
                // `RuleDetails.GetRuleObject`: the rule of the page's `id`
                "InboxRuleDetails" => {
                    return handle.block_on(async {
                        let host = ddi::LiveHost::new(&state, &authed2).await.ok()?;
                        services::inbox_rule_details(&host, b).await
                    });
                }
                // `RuleDetails.GetRuleObject` of the mail flow rules page: the values of the rule of the page's `id`
                "TransportRuleDetails" => {
                    return handle.block_on(async {
                        let host = ddi::LiveHost::new(&state, &authed2).await.ok()?;
                        services::transport_rule_details(&host, b).await
                    });
                }
                // `RegionalSettingsSlab.Page_Load`: the cultures and time zones of the lists, the date and time sample sets
                "RegionalData" => return Some(webforms::regional_ui::encode(&webforms::regional_ui::page_data(state.config.owa.client_dir.as_deref()))),
                // `ViewAccountProperties.OnPreRender`: `Identity.FromExecutingUserId()`
                "ExecutingUserId" => return handle.block_on(async { ddi::LiveHost::new(&state, &authed2).await.ok()?.executing_guid().await }),
                // `DateTimePicker`: the user's time format, date format, week start and the time in his zone
                "UserPreferences" => return handle.block_on(services::prefs::user_preferences(&state, &authed2)),
                // a typed service (`q` is its path, `a` the method, `b` the JSON body): the same roles as the web route
                "DssCall" => {
                    let svc = q.to_ascii_lowercase();
                    // the hand-written mobile services (`PhoneVoice/*.svc`)
                    if mobsvc::SERVICES.contains(&svc.as_str()) {
                        return handle.block_on(mobsvc::serve(&state, &authed2, Some(&dir2), "en-US", mobsvc::SERVICES.iter().find(|s| **s == svc)?, a, b.as_bytes())).and_then(Result::ok);
                    }
                    if let Some(svc) = rptsvc::SERVICES.iter().find(|s| **s == svc) {
                        return handle.block_on(rptsvc::serve(&state, &authed2, Some(&dir2), "en-US", svc, a, b.as_bytes())).and_then(Result::ok);
                    }
                    // a typed service of the rules pages (`services::rules`)
                    let typed = format!("/ecp/{svc}");
                    if services::is_service(&typed) {
                        return handle.block_on(async {
                            let host = ddi::LiveHost::new(&state, &authed2).await.ok()?;
                            let res = resources::Resources::for_dir(&dir2);
                            let host = host.with_strings(std::sync::Arc::new(move |table, key| res.strings("en-US", table, key))).with_canary(&canary2);
                            if services::transportrules::is_path(&typed) && a == "GetObjectForNew" {
                                return services::transportrules::get_object_for_new(&host, b.as_bytes()).await.ok().flatten();
                            }
                            services::call(&host, &typed, a, b.as_bytes()).await.ok().flatten()
                        });
                    }
                    return handle.block_on(dss::serve_page(&state, &authed2, Some(&dir2), "en-US", &svc, a, b.as_bytes())).and_then(Result::ok);
                }
                "GetList" => {
                    let sort = if a.is_empty() { "null".to_owned() } else { format!("{{\"Direction\":{},\"PropertyName\":{}}}", if b == "1" { 1 } else { 0 }, serde_json::to_string(a).ok()?) };
                    ("GetList", q.to_owned(), format!("{{\"filter\":null,\"sort\":{sort}}}"))
                }
                _ => return None,
            };
            handle.block_on(ddi_call(&state, &authed2, Some(&dir2), "en-US", method, &query, body.as_bytes())).ok()
        };
        let roles = webforms::EcpRoles { ctx: &ctx, client_dir: &dir };
        let strings = webforms::ResourceStrings { client_dir: &dir, culture: "en-US" };
        let random = |n: usize| {
            let mut b = vec![0u8; n];
            let _ = getrandom::fill(&mut b);
            b
        };
        let env = webforms::Env { client_dir: &dir, strings: &strings, roles: &roles, build: errorpage::BUILD, culture: "en-US", path: &path, query: &query, user_name: &user, canary: &canary, random: &random, preload: &preload };
        if let Some(rel) = path.strip_prefix("/ecp/") {
            let rel = match rel.strip_suffix(".slab").or_else(|| rel.strip_suffix(".SLAB")) {
                Some(r) => format!("{r}.slab"),
                None => rel.to_owned(),
            };
            if !rel.is_empty() && !webforms::url_allowed(&dir, &roles, &rel) {
                return Err(webforms::Unsupported(NO_ROLES.to_owned()));
            }
        }
        if browser.unsupported() {
            return Err(webforms::Unsupported(OLD_BROWSER.to_owned()));
        }
        webforms::render_page_for(&env, browser)
    })
    .await
    .ok()?;
    match out {
        Ok(p) => {
            let mut r = Response::new(Body::empty());
            let h = r.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
            if p.no_cache {
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
                h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
                h.insert(header::EXPIRES, HeaderValue::from_static("-1"));
            } else {
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
            }
            Some(with_back_end_headers(compressed(r, p.html, c.headers), !p.drop_frame_options))
        }
        Err(e) if e.0 == webforms::BAD_REQUEST => Some(with_back_end_headers(errorpage::page(Some("badrequest"), true, Some("Microsoft.Exchange.Management.ControlPanel.BadRequestException")), true)),
        Err(e) if e.0 == webforms::BAD_QUERY => Some(with_back_end_headers(errorpage::page_for(Some("badqueryparameter"), true, Some("Microsoft.Exchange.Management.ControlPanel.BadQueryParameterException"), browser_of(c.headers)), true)),
        Err(e) if e.0 == OLD_BROWSER => Some(old_browser_page(true, c.headers)),
        Err(e) if e.0 == NO_ROLES => Some(with_back_end_headers(errorpage::page_for(Some("noroles"), true, None, browser_of(c.headers)), true)),
        Err(e) => {
            tracing::warn!(path = %c.path, reason = %e.0, "ECP page not rendered");
            None
        }
    }
}

fn client_dir(c: &Ctx<'_>) -> Option<std::path::PathBuf> {
    c.state.config.ecp.client_dir.clone()
}

fn query_value(query: &str, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.into_owned())
}

/// `Download.aspx?handlerClass=UserPhotoDownloadHandler`: the saved (with `preview=true` the uploaded, not yet saved) picture as
/// `image/jpeg`; empty when there is none or the caller may not read it.
// UserPhotoDownloadHandler.ProcessRequest (`BadQueryParameterException` for `Identity` and `preview`); lab: 200 and
// Content-Length 0 for a mailbox without a photo, 400 without the canary.
async fn user_photo_download(c: &Ctx<'_>, authed: &ex_owa::shared::Authed) -> Response {
    let key = canary::key(c.state);
    if canary::check(&key, authed.account.id, c.headers, c.query, "") == canary::Found::None {
        return with_back_end_headers(errorpage::page(Some("badrequest"), true, Some("Microsoft.Exchange.Management.ControlPanel.BadRequestException")), true);
    }
    let bad_query = || with_back_end_headers(errorpage::page_for(Some("badqueryparameter"), true, Some("Microsoft.Exchange.Management.ControlPanel.BadQueryParameterException"), browser_of(c.headers)), true);
    let Some(identity) = query_value(c.query, "Identity").filter(|v| !v.is_empty()) else { return bad_query() };
    let preview = match query_value(c.query, "preview").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => return bad_query(),
    };
    let mut picture = Vec::new();
    if let Ok(host) = ddi::LiveHost::new(c.state, &authed.account).await
        && ddi::workflow::Host::run(&host, "Get-UserPhoto", vec![("Identity".to_owned(), ex_directory::shell::Value::Str(identity.clone())), ("Preview".to_owned(), ex_directory::shell::Value::Bool(preview))]).await.is_ok()
        && let Ok(Some(account)) = c.state.store.account_by_address(&identity).await
        && let Ok(Some((_, data))) = c.state.store.photo_for_management(account.id, ex_store::photo::PhotoSize::Hr240, preview).await
    {
        picture = data;
    }
    let mut r = Response::new(Body::from(picture));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    if let Ok(v) = HeaderValue::from_str(&(chrono::Utc::now() - chrono::Duration::days(1)).format("%a, %d %b %Y %H:%M:%S GMT").to_string()) {
        h.insert(header::EXPIRES, v);
    }
    with_back_end_headers(r, false)
}

/// ASP.NET request validation (`HttpRequestValidationException`): a query value with `<` followed by a letter, `/`, `!`
/// or `?` is refused; the control panel answers its `unexpected` page (lab: `e-xss`).
fn request_validation(query: &str) -> Option<Response> {
    let bad = form_urlencoded::parse(query.as_bytes()).any(|(_, v)| {
        let b = v.as_bytes();
        b.windows(2).any(|w| w[0] == b'<' && (w[1].is_ascii_alphabetic() || matches!(w[1], b'/' | b'!' | b'?')))
    });
    bad.then(|| with_back_end_headers(errorpage::page(Some("unexpected"), false, Some("System.Web.HttpRequestValidationException")), false))
}

/// ASP.NET's 404 for a page that does not exist (without the stack trace comment the original adds).
fn aspnet_404(path: &str) -> Response {
    let url = path.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let body = format!(
        "<!DOCTYPE html>\r\n<html>\r\n    <head>\r\n        <title>The resource cannot be found.</title>\r\n    </head>\r\n    <body bgcolor=\"white\">\r\n\r\n            <span><H1>Server Error in '/ecp' Application.<hr width=100% size=1 color=silver></H1>\r\n\r\n            <h2> <i>The resource cannot be found.</i> </h2></span>\r\n\r\n            <font face=\"Arial, Helvetica, Geneva, SunSans-Regular, sans-serif \">\r\n\r\n            <b> Description: </b>HTTP 404. The resource you are looking for (or one of its dependencies) could have been removed, had its name changed, or is temporarily unavailable. &nbsp;Please review the following URL and make sure that it is spelled correctly.\r\n            <br><br>\r\n\r\n            <b> Requested URL: </b>{url}<br><br>\r\n\r\n            </font>\r\n\r\n    </body>\r\n</html>\r\n"
    );
    let mut r = html_error(StatusCode::NOT_FOUND, body);
    stamp(&mut r, false, Kind::AspNet);
    r
}

/// 400 `Runtime Error` of an over-long query string.
fn runtime_error_400() -> Response {
    let body = "<!DOCTYPE html>\r\n<html>\r\n    <head>\r\n        <title>Runtime Error</title>\r\n    </head>\r\n    <body bgcolor=\"white\">\r\n\r\n            <span><H1>Server Error in '/ecp' Application.<hr width=100% size=1 color=silver></H1>\r\n\r\n            <h2> <i>Runtime Error</i> </h2></span>\r\n\r\n    </body>\r\n</html>\r\n".to_owned();
    // The lab's answer has no ECP headers (it fails before the application's modules).
    html_error_plain(StatusCode::BAD_REQUEST, body)
}

fn html_error_plain(status: StatusCode, body: String) -> Response {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = status;
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    r
}

fn html_error(status: StatusCode, body: String) -> Response {
    with_back_end_headers(html_error_plain(status, body), false)
}

/// `AuthenticationImageHandler`: a 1x1 GIF, never cached (lab: `authimg`).
fn auth_image() -> Response {
    const GIF: [u8; 43] = [
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0xf0, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x01, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00, 0x02, 0x02, 0x4c, 0x01, 0x00, 0x3b,
    ];
    let mut r = Response::new(Body::from(GIF.to_vec()));
    let h = r.headers_mut();
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/gif"));
    h.insert(header::EXPIRES, HeaderValue::from_static("-1"));
    with_back_end_headers(r, true)
}

/// A POST to a `.svc` (web service request).
async fn service(c: &Ctx<'_>, authed: &ex_owa::shared::Authed, body: Body) -> Response {
    // IIS `maxAllowedContentLength`/WCF `maxReceivedMessageSize`: 413 before anything is read.
    let declared = c.headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > MAX_BODY) {
        return empty(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY).await else { return empty(StatusCode::PAYLOAD_TOO_LARGE) };
    let ctype = c.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    // `ValidateCanaryInHeaders` reads the form only for a form post.
    let form = if ctype.starts_with("application/x-www-form-urlencoded") { String::from_utf8_lossy(&bytes).into_owned() } else { String::new() };
    let key = canary::key(c.state);
    if canary::check(&key, authed.account.id, c.headers, c.query, &form) == canary::Found::None {
        // `CanaryExtensions.CheckCanary15`: FaultException(Strings.InvalidCanary).
        return with_back_end_headers(fault::fault(fault::INVALID_CANARY), false);
    }
    // after `RbacModule`'s canary check (lab: a call without a canary still gets the canary fault)
    if browser_of(c.headers).unsupported() {
        return old_browser_fault();
    }
    let json = ctype.starts_with("application/json");
    match c.lpath {
        "/ecp/performance/clientperformance.svc/reportwatson" => {
            if !json {
                return with_back_end_headers(wcf_raw(), false);
            }
            // The client reports script errors here; exmail has no Watson: accept a well-formed report and drop it.
            match serde_json::from_slice::<serde_json::Value>(&bytes) {
                Ok(v) if v.get("report").is_none_or(serde_json::Value::is_object) => json_ok("\"OK\""),
                _ => with_back_end_headers(fault::wcf_fault("The formatter threw an exception while trying to deserialize the message: There was an error while trying to deserialize parameter ECP:report.", "System.ServiceModel.Dispatcher.NetDispatcherFaultException"), false),
            }
        }
        p if p.strip_prefix("/ecp/ddi/ddiservice.svc/").is_some_and(ddi::service::is_method) => {
            if !json {
                return with_back_end_headers(wcf_raw(), false);
            }
            let method = c.path.rsplit('/').next().unwrap_or("");
            let dir = client_dir(c);
            let culture = culture::request_culture(c.state, &authed.account, c.headers, c.query).await;
            let resp = match ddi_call(c.state, &authed.account, dir.as_deref(), &culture, method, c.query, &bytes).await {
                Ok(v) => json_ok(&v),
                Err(f) => ddi::fault_response(&f),
            };
            with_back_end_headers(resp, false)
        }
        p if services::is_service(p.rsplit_once('/').map_or("", |x| x.0)) => {
            if !json {
                return with_back_end_headers(wcf_raw(), false);
            }
            let (svc, method) = p.rsplit_once('/').unwrap_or((p, ""));
            let method = c.path.rsplit('/').next().filter(|m| m.eq_ignore_ascii_case(method)).unwrap_or(method);
            let resp = typed_service(c, authed, svc, method, &bytes).await;
            with_back_end_headers(resp, false)
        }
        p if dss::route(p).is_some() => {
            let Some((svc, method)) = dss::route(c.lpath) else { return empty(StatusCode::NOT_FOUND) };
            if !json {
                return with_back_end_headers(wcf_raw(), false);
            }
            let culture = culture::request_culture(c.state, &authed.account, c.headers, c.query).await;
            match dss::serve(c.state, &authed.account, client_dir(c).as_deref(), &culture, svc, method, &bytes).await {
                Some(Ok(v)) => json_ok(&v),
                Some(Err(f)) => with_back_end_headers(ddi::fault_response(&f), false),
                None => empty(StatusCode::NOT_FOUND),
            }
        }
        p if rptsvc::route(p).is_some() => {
            let Some((svc, method)) = rptsvc::route(c.lpath) else { return empty(StatusCode::NOT_FOUND) };
            if !json {
                return with_back_end_headers(wcf_raw(), false);
            }
            let culture = culture::request_culture(c.state, &authed.account, c.headers, c.query).await;
            // boxed, as the service future below is
            match Box::pin(rptsvc::serve(c.state, &authed.account, client_dir(c).as_deref(), &culture, svc, method, &bytes)).await {
                Some(Ok(v)) => json_ok(&v),
                Some(Err(f)) => with_back_end_headers(ddi::fault_response(&f), false),
                None => empty(StatusCode::NOT_FOUND),
            }
        }
        p if mobsvc::route(p).is_some() => {
            let Some((svc, method)) = mobsvc::route(c.lpath) else { return empty(StatusCode::NOT_FOUND) };
            if !json {
                return with_back_end_headers(wcf_raw(), false);
            }
            let culture = culture::request_culture(c.state, &authed.account, c.headers, c.query).await;
            // boxed: the service future is large (a 2 MB test thread overflows when it sits inline in the request future)
            match Box::pin(mobsvc::serve(c.state, &authed.account, client_dir(c).as_deref(), &culture, svc, method, &bytes)).await {
                Some(Ok(v)) => json_ok(&v),
                Some(Err(f)) => with_back_end_headers(ddi::fault_response(&f), false),
                None => empty(StatusCode::NOT_FOUND),
            }
        }
        _ => {
            // A service the control panel has but exmail does not implement yet is refused like a role failure; a name
            // that is not a service at all is IIS's empty 404 (lab: `v-nosuch-svc`).
            let rel = c.path.get(5..).unwrap_or("");
            let svc = rel.to_ascii_lowercase().find(".svc").map(|i| rel[..i + 4].to_owned());
            let known = match (client_dir(c), svc) {
                (Some(dir), Some(svc)) => tokio::task::spawn_blocking(move || files::resolve(&dir, &svc).is_some_and(|p| p.is_file())).await.unwrap_or(false),
                _ => false,
            };
            if known {
                tracing::warn!(path = %c.path, "ECP service not supported yet");
                with_back_end_headers(fault::fault(fault::ACCESS_DENIED), false)
            } else {
                empty(StatusCode::NOT_FOUND)
            }
        }
    }
}

/// A typed service (`services`): the call runs as the logged-on account.
async fn typed_service(c: &Ctx<'_>, authed: &ex_owa::shared::Authed, svc: &str, method: &str, body: &[u8]) -> Response {
    let host = match ddi::LiveHost::new(c.state, &authed.account).await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "ECP service: runspace could not be built");
            return ddi::fault_response(&ddi::workflow::Fault::denied());
        }
    };
    // the texts of the answer (`Strings`, `OwaOptionStrings`) in the request's culture; the canary of the request for download urls
    let host = match client_dir(c) {
        Some(dir) => {
            let culture = culture::request_culture(c.state, &authed.account, c.headers, c.query).await;
            let res = resources::Resources::for_dir(&dir);
            host.with_strings(std::sync::Arc::new(move |table, key| res.strings(&culture, table, key)))
        }
        None => host,
    }
    .with_canary(&c.canary);
    match services::call(&host, svc, method, body).await {
        Ok(Some(v)) => json_ok(&v),
        // a method the service does not have: WCF's endpoint-not-found answer is an empty 404
        Ok(None) => empty(StatusCode::NOT_FOUND),
        Err(f) => ddi::fault_response(&f),
    }
}

/// `DDIService.svc`: runs the call as the logged-on account (default deny: the cmdlets check the caller's roles).
async fn ddi_call(state: &AppState, account: &ex_store::Account, dir: Option<&std::path::Path>, culture: &str, method: &str, query: &str, body: &[u8]) -> Result<String, ddi::workflow::Fault> {
    let Some(dir) = dir else { return Err(ddi::service::schema_missing()) };
    let host = ddi::LiveHost::new(state, account).await.map_err(|e| {
        tracing::warn!(error = %e, "ECP DDI: runspace could not be built");
        ddi::workflow::Fault::denied()
    })?;
    // `Strings.<Name>` and `EnumToLocalizedString` read the control panel's resources in the request culture (`CurrentUICulture`).
    let res = resources::Resources::for_dir(dir);
    let culture = culture.to_owned();
    let host = host.with_strings(std::sync::Arc::new(move |table, key| res.strings(&culture, table, key)));
    ddi::service::call(&ddi::service::Ddi { client_dir: dir, host: &host }, method, query, body).await
}

/// WCF's answer to a post whose content type is not JSON or XML (lab: `v-noct`).
fn wcf_raw() -> Response {
    fault::wcf_fault(
        "The incoming message has an unexpected message format 'Raw'. The expected message formats for the operation are 'Xml', 'Json'. This can be because a WebContentTypeMapper has not been configured on the binding. See the documentation of WebContentTypeMapper for more details.",
        "System.InvalidOperationException",
    )
}

/// `WebScriptEnablingBehavior`: `{"d": <result>}`.
fn json_ok(value: &str) -> Response {
    let mut r = Response::new(Body::from(format!("{{\"d\":{value}}}")));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    r.headers_mut().insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    r.headers_mut().insert(header::EXPIRES, HeaderValue::from_static("-1"));
    with_back_end_headers(r, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_segment_is_ignored() {
        assert_eq!(strip_tenant("/ecp/@contoso.com/default.aspx"), "/ecp/default.aspx");
        assert_eq!(strip_tenant("/ECP/@x/"), "/ECP/");
        assert_eq!(strip_tenant("/ecp/default.aspx"), "/ecp/default.aspx");
        assert_eq!(strip_tenant("/ecp/a@b/x"), "/ecp/a@b/x");
    }

    #[test]
    fn request_validation_matches_asp_net() {
        assert!(request_validation("cause=%3Cb%3Ex").is_some());
        assert!(request_validation("cause=a%3C%2Fb").is_some());
        assert!(request_validation("cause=1%3C2").is_none());
        assert!(request_validation("cause=noroles").is_none());
    }
}
