//! JSON faults of the web services.
//!
//! Faults the control panel raises itself (`FaultException`) have the
//! `JsonFaultDetail:ECP` shape; faults of WCF itself (bad body, wrong content type) have the plain shape. The .NET stack
//! trace of the lab's answers is not sent (`StackTrace` is null): the client reads only `Message`.

use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};

/// `DataContractJsonSerializer` string escaping as the control panel's fault writer does it (`/` and control characters).
pub fn js_string(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '/' => o.push_str("\\/"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn respond(body: String, exception_type: &str, status: StatusCode) -> Response {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    h.insert("jsonerror", HeaderValue::from_static("true"));
    if let Ok(v) = HeaderValue::from_str(exception_type) {
        h.insert("X-ECP-ERROR", v);
    }
    r
}

/// A `FaultException(message)` (invalid canary, access denied, missing parameter).
pub fn fault(message: &str) -> Response {
    let m = js_string(message);
    respond(
        format!(
            "{{\"__type\":\"JsonFaultDetail:ECP\",\"Message\":{m},\"ExceptionDetail\":{{\"__type\":\"ExceptionDetail:#System.ServiceModel\",\"HelpLink\":null,\"InnerException\":null,\"Message\":{m},\"StackTrace\":null,\"Type\":\"System.ServiceModel.FaultException\"}},\"ExceptionType\":\"System.ServiceModel.FaultException\",\"StackTrace\":null}}"
        ),
        "System.ServiceModel.FaultException",
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// A fault raised by WCF's own pipeline: no `__type`.
pub fn wcf_fault(message: &str, exception_type: &str) -> Response {
    let m = js_string(message);
    respond(
        format!("{{\"Message\":{m},\"ExceptionDetail\":{{\"HelpLink\":null,\"InnerException\":null,\"Message\":{m},\"StackTrace\":null,\"Type\":{}}},\"ExceptionType\":{},\"StackTrace\":null}}", js_string(exception_type), js_string(exception_type)),
        exception_type,
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// `Strings.InvalidCanary`.
pub const INVALID_CANARY: &str = "Sorry, your request couldn't be completed. Try deleting the cookies from your browser, and then sign in again. If the problem continues, contact your email admin.";
/// `Strings.AccessDeniedMessage`.
pub const ACCESS_DENIED: &str = "You don't have permission to open this page. If you're a new user or were recently assigned credentials, please wait 15 minutes and try again.";

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn canary_fault_has_the_lab_shape() {
        let r = fault(INVALID_CANARY);
        assert_eq!((r.status().as_u16(), r.headers()["jsonerror"].to_str().unwrap()), (500, "true"));
        let b = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        // The lab's analysis/live/ecp/bodies/c-none.json, key for key (the stack trace aside).
        let lab: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../analysis/live/ecp/bodies/c-none.json")).unwrap()).unwrap();
        let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&v), keys(&lab));
        assert_eq!(keys(&v["ExceptionDetail"]), keys(&lab["ExceptionDetail"]));
        assert_eq!(v["Message"], lab["Message"]);
        assert!(v["ExceptionDetail"]["StackTrace"].is_null());
        assert_eq!(js_string("a/b\r\n\"\\"), "\"a\\/b\\u000d\\u000a\\\"\\\\\"");
    }
}
