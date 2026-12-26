//! A mailbox that may not use the Exchange admin center (`Set-CASMailbox -ECPEnabled $false`): no page and no service,
//! the options pages included. The logoff and the static files stay.
//!
//! JSON fault (lab). The stack trace of the fault is not reproduced.

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use ex_store::Account;

const DENIED: &str = "Microsoft.Exchange.Configuration.Authorization.CmdletAccessDeniedException";

pub(crate) fn page() -> Response {
    crate::errorpage::page(Some("noroles"), true, Some(DENIED))
}

pub(crate) fn service(account: &Account) -> Response {
    let (alias, domain) = account.primary_address.split_once('@').unwrap_or((account.primary_address.as_str(), ""));
    let domain = domain.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let outer = crate::fault::js_string("Your request couldn't be completed. Please try again, and if the problem persists, contact your administrator.");
    let inner = crate::fault::js_string(&format!(
        "An administrator has explicitly denied permission for \"{domain}\\{alias}\" to use the Exchange Administration Center."
    ));
    let ty = crate::fault::js_string(DENIED);
    let mut r = Response::new(Body::from(format!(
        "{{\"__type\":\"JsonFaultDetail:ECP\",\"Message\":{outer},\"ExceptionDetail\":{{\"__type\":\"ExceptionDetail:#System.ServiceModel\",\"HelpLink\":null,\"InnerException\":null,\"Message\":{inner},\"StackTrace\":null,\"Type\":{ty}}},\"ExceptionType\":{ty},\"StackTrace\":null}}"
    )));
    *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    h.insert("jsonerror", HeaderValue::from_static("true"));
    h.insert("x-ecp-error", HeaderValue::from_static(DENIED));
    r
}
