//! Autodiscover v2 (`autodiscover.json`): anonymous `{Protocol, Url}` lookup.

use crate::Urls;
use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_http::AppState;

pub async fn get(state: &AppState, uri: &axum::http::Uri) -> Response {
    let query: Vec<(String, String)> = uri
        .query()
        .map(url_decode_pairs)
        .unwrap_or_default();
    // ASP.NET `Request.Params`: a name given twice has its values joined with a comma.
    let param = |name: &str| -> Option<String> {
        let all: Vec<&str> = query.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect();
        (!all.is_empty()).then(|| all.join(","))
    };

    // A path ending in `v1.0` has no Id segment; otherwise the address is
    // the text after the last `/` (empty for `v1.0/`). Without the version segment it comes from `Email`.
    let path = uri.path();
    let lower = path.to_ascii_lowercase();
    let email: Option<String> = if lower.contains("autodiscover.json/v1.0") {
        if lower.ends_with("v1.0") {
            return error(StatusCode::BAD_REQUEST, "BadRequest", "Id segment is missing in the URL");
        }
        Some(percent_decode(path.rsplit('/').next().unwrap_or("")))
    } else {
        param("Email")
    };

    let Some(protocol) = param("Protocol").filter(|p| !p.trim().is_empty()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "MandatoryParameterMissing",
            "A valid value must be provided for the query parameter 'Protocol'",
        );
    };
    let protocol = protocol.as_str();
    let Some(email) = email.filter(|e| !e.trim().is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "MandatoryParameterMissing", "A valid smtp address must be provided");
    };
    if !is_smtp(&email) {
        return error(StatusCode::BAD_REQUEST, "InvalidUserId", &format!("The given SMTP address is invalid '{email}'"));
    }
    if redirect_count(param("RedirectCount")) >= 10 {
        return error(StatusCode::NOT_FOUND, "UserNotFound", "The given user is not found");
    }
    // A mail user (a recipient with an SMTP external address) is
    // sent on to the cloud service with its external address.
    if let Some(external) = mail_user_external(state, &email).await {
        let count = redirect_count(param("RedirectCount")) + 1;
        let url = format!(
            "https://outlook.office365.com/autodiscover/autodiscover.json?Email={}&Protocol={}&RedirectCount={count}",
            url_encode(&external),
            url_encode(protocol)
        );
        let body = format!(
            "<html><head><title>Object moved</title></head><body>\r\n<h2>Object moved to <a href=\"{}\">here</a>.</h2>\r\n</body></html>\r\n",
            url.replace('&', "&amp;")
        );
        if let Ok(loc) = HeaderValue::from_str(&url) {
            return (StatusCode::FOUND, [(header::LOCATION, loc), (header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"))], body).into_response();
        }
    }
    // Anti-farming (on by default on-prem): unknown users get the same answer as real ones. (The lab picks "the
    // next user in the sorted list" for an unknown address and may redirect like that user: it depends on the
    // directory's own ordering, which is not reproduced.) Every user lives on this one server anyway.
    let urls = Urls::new(state).await;
    if protocol.eq_ignore_ascii_case("Substratesearchservice") {
        return error(StatusCode::NOT_FOUND, "NotAvailable", "Substratesearchservice is not available on OnPrem deployments.");
    }
    let value = parse_protocol(protocol);
    // AutoDiscoverV2.GetResourceUrlResponse.
    let host = match value {
        1 => urls.v2_host("activesync"),
        0 | 2 | 3 => urls.v2_host("ews"),
        _ => Some(urls.host.clone()),
    };
    let Some(host) = host else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "No ExternalUrl set for autodiscover");
    };
    let url = match value {
        // ResourceUrlBuilder: no suffix for a Microsoft Graph host
        0 if host.starts_with("graph") => format!("https://{host}"),
        0 => format!("https://{host}/api"),
        1 => format!("https://{host}/Microsoft-Server-ActiveSync"),
        2 => format!("https://{host}/EWS/Exchange.asmx"),
        5 => urls.autodiscover(),
        _ => format!("https://{host}"),
    };
    let body = serde_json::json!({ "Protocol": protocol, "Url": url });
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json; charset=utf-8")], js_escape(&body.to_string())).into_response()
}

/// `uint.TryParse` (NumberStyles.Integer: surrounding blanks and a leading sign allowed, `-0` only); a failure is 0.
fn redirect_count(value: Option<String>) -> u32 {
    let v = value.unwrap_or_default();
    let v = v.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    let digits = v.strip_prefix('+').or_else(|| v.strip_prefix('-').filter(|d| !d.is_empty() && d.bytes().all(|b| b == b'0'))).unwrap_or(v);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    digits.parse::<u32>().unwrap_or(0)
}

/// `Enum.TryParse<SupportedProtocol>(protocol, ignoreCase: true)`: Rest 0, ActiveSync 1, Ews 2, Substrate 3,
/// Substratesearchservice 4, AutodiscoverV1 5; comma separated parts are or-ed; a failure gives 0.
fn parse_protocol(protocol: &str) -> u64 {
    const NAMES: [&str; 6] = ["Rest", "ActiveSync", "Ews", "Substrate", "Substratesearchservice", "AutodiscoverV1"];
    let mut value = 0u64;
    for part in protocol.split(',') {
        let part = part.trim();
        let v = match NAMES.iter().position(|n| n.eq_ignore_ascii_case(part)) {
            Some(i) => i as u64,
            None => match part.parse::<u64>() {
                Ok(n) if !part.is_empty() => n,
                _ => return 0,
            },
        };
        value |= v;
    }
    value
}

/// The SMTP external address of the mail user the address belongs to.
async fn mail_user_external(state: &AppState, email: &str) -> Option<String> {
    let snap = crate::dir::snapshot(state).await?;
    match snap.resolve(email)? {
        ex_directory::Recipient::Contact { id, address, .. } if snap.contact(id).is_some_and(|c| c.mail_user) => Some(address),
        _ => None,
    }
}

/// `HttpUtility.UrlEncode`.
pub(crate) fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'*' | b'(' | b')' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02x}")),
        }
    }
    out
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = serde_json::json!({ "ErrorCode": code, "ErrorMessage": message });
    let mut r = (status, [(header::CONTENT_TYPE, "application/json; charset=utf-8")], js_escape(&body.to_string())).into_response();
    r.headers_mut().insert("jsonerror", HeaderValue::from_static("true"));
    r
}

/// `JavaScriptSerializer` writes `'`, `<` and `>` as `\u` escapes (the lab answers `\u0027` in its messages).
fn js_escape(json: &str) -> String {
    json.replace('\'', "\\u0027").replace('<', "\\u003c").replace('>', "\\u003e")
}

fn is_smtp(s: &str) -> bool {
    match s.rsplit_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        }
        None => false,
    }
}

fn url_decode_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("a%40b.com"), "a@b.com");
        assert_eq!(percent_decode("bad%zz%4"), "bad%zz%4");
        assert_eq!(percent_decode("%"), "%");
        assert!(is_smtp("a@b.com"));
        assert!(!is_smtp("a@b") && !is_smtp("@b.com") && !is_smtp("a b@c.com") && !is_smtp("nope"));
    }
}
