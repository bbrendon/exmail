//! A mailbox whose Outlook on the web is turned off (`Set-CASMailbox -OWAEnabled $false`) and one whose OWA for Devices
//! is (`-OWAforDevicesEnabled $false`).
//!
//! `OWAMessageInspector.CheckMowaDisabled` refuses the
//! service requests of the OWA for Devices protocol with `OwaMowaDisabledException`. The answers are the lab's.
//!
//! Not ported: Exchange lets a request that calls itself OWA for Devices (a `User-Agent` with `MOWA`, a `PALEnabled`
//! cookie, ...) past `OWAEnabled`. exmail serves no OWA for Devices client, so that would only be a way around the switch.

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use ex_directory::casmailbox::Switches;
use ex_store::Account;

use crate::Req;

const ERROR: &str = "Microsoft.Exchange.Data.Storage.AccountDisabledException";
/// `Strings.ErrorAccountDisabled` as the redirect's `msg` (its `LocalizedString` hash).
const MSG: &str = "531497785";

/// The answer that replaces `r` for this mailbox; `None` lets it through. A failed read of the switches is a 500.
pub(crate) async fn refusal(r: &Req, account: &Account) -> Option<Response> {
    let s = match ex_directory::casmailbox::load(&r.state.store, account.id).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "protocol switches");
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            return Some(resp);
        }
    };
    answer(r, account, &s)
}

fn answer(r: &Req, account: &Account, s: &Switches) -> Option<Response> {
    let p = r.lpath.as_str();
    // Static files never reach the dispatcher.
    let service = p == "/owa/service.svc" || p.starts_with("/owa/service.svc/");
    let dynamic = service || matches!(p, "/owa" | "/owa/default.aspx" | "/owa/languageselection.aspx") || [".ashx", ".owa", ".owa2"].iter().any(|e| p.ends_with(e));
    if !s.owa && dynamic {
        return Some(account_disabled(r, service));
    }
    if service && !s.owa_for_devices && r.header("x-owa-protocol") == Some("MOWA") {
        return Some(mowa_disabled(account));
    }
    None
}

fn set(resp: &mut Response, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        resp.headers_mut().insert(name, v);
    }
}

fn no_cache(resp: &mut Response) {
    set(resp, "cache-control", "no-cache, no-store");
    set(resp, "pragma", "no-cache");
    set(resp, "expires", "-1");
}

fn moved(to: &str) -> Response {
    let html = to.replace('&', "&amp;");
    let mut resp = Response::new(Body::from(format!(
        "<html><head><title>Object moved</title></head><body>\r\n<h2>Object moved to <a href=\"{html}\">here</a>.</h2>\r\n</body></html>\r\n"
    )));
    *resp.status_mut() = StatusCode::FOUND;
    set(&mut resp, "content-type", "text/html; charset=utf-8");
    set(&mut resp, "location", to);
    resp
}

fn account_disabled(r: &Req, service: bool) -> Response {
    let p = r.lpath.as_str();
    let mut resp = if p.starts_with("/owa/service.svc/s/") {
        let mut resp = moved("/owa/auth/errorFE.aspx?httpCode=500");
        set(&mut resp, "cache-control", "private");
        resp
    } else if service || matches!(p, "/owa/sessiondata.ashx" | "/owa/preloadsessiondata.ashx") {
        let mut resp = Response::new(Body::from("Your account has been disabled."));
        *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        set(&mut resp, "content-type", "text/html; charset=utf-8");
        set(&mut resp, "x-owaerrormessageid", "ErrorAccountDisabled");
        no_cache(&mut resp);
        resp
    } else {
        // Ticks of 100 ns since 1601 (`DateTime.ToFileTimeUtc`).
        let ts = (chrono::Utc::now().timestamp() + 11_644_473_600) * 10_000_000;
        let page = if matches!(p, "/owa" | "/owa/default.aspx") { "&rt=Form15&et=DefaultPage" } else { "" };
        let be = r.state.config.hostname.split('.').next().unwrap_or_default().to_ascii_uppercase();
        let mut resp = moved(&format!(
            "/owa/auth/errorfe.aspx?httpCode=500&msg={MSG}&owaError={ERROR}&owaVer={}&be={be}&ts={ts}{page}",
            crate::boot::OWA_VERSION
        ));
        set(&mut resp, "x-owasupplevel", "TenantAdmin");
        no_cache(&mut resp);
        resp
    };
    set(&mut resp, "x-owa-error", ERROR);
    resp
}

/// The error page the redirect leads to answers with the status it was sent there with.
// Lab: `errorfe.aspx` of a disabled account is a 500 with `X-OWA-Error`.
pub(crate) fn error_page(r: &Req, mut page: Response) -> Response {
    if r.query("httpCode").as_deref() == Some("500") && r.query("msg").as_deref() == Some(MSG) {
        *page.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        set(&mut page, "x-owa-error", ERROR);
    }
    page
}

fn mowa_disabled(account: &Account) -> Response {
    let mut resp = Response::new(Body::from(
        r#"{"Body":{"ErrorCode":500,"ExceptionName":"OwaMowaDisabledException","FaultMessage":"Mowa is disabled for this mailbox","IsTransient":false,"ResponseCode":"ErrorInternalServerError"}}"#,
    ));
    *resp.status_mut() = StatusCode::PRECONDITION_FAILED;
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    set(&mut resp, "x-owa-extendederrorcode", "3");
    set(&mut resp, "x-owa-extendederrormessage", "Mowa is disabled for this mailbox");
    set(&mut resp, "x-owa-extendederroruser", &account.primary_address);
    set(&mut resp, "x-owa-extendederrordata", "");
    set(&mut resp, "x-owa-error", "Microsoft.Exchange.Clients.Owa2.Server.Core.OwaMowaDisabledException");
    no_cache(&mut resp);
    resp
}
