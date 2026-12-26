//! The anti-CSRF canary of the control panel (`msExchEcpCanary`).
//!
//! The value is exmail's own signed token bound to the account (nothing outside the server reads it); Exchange's is a
//! 56 byte HMAC token bound to the user's SID.

use axum::http::{HeaderMap, Method};
use ex_http::AppState;

/// `Canary15Profile.Name`.
pub const NAME: &str = "msExchEcpCanary";
const DOMAIN: &str = "ecp-canary";
/// `Canary15.TimeStampLifetime`; the default of `CanarySettings.LifeTime` is not in the decompiled code.
// TODO(live): confirm the lifetime (the lab's cookie is a session cookie; the token carries its own timestamp).
const LIFETIME_SECS: u64 = 10 * 3600;
/// `Canary15.TimeStampRefreshTime` = lifetime / 10.
const REFRESH_SECS: u64 = LIFETIME_SECS / 10;

/// A new canary for the account.
pub fn issue(key: &[u8], account_id: i64) -> String {
    let mut b = [0u8; 12];
    let _ = getrandom::fill(&mut b);
    let rand: String = b.iter().map(|x| format!("{x:02x}")).collect();
    ex_owa::shared::seal(key, DOMAIN, &format!("{account_id}|{}|{rand}", ex_owa::shared::now()))
}

/// `Canary15.RestoreCanary15`: the age in seconds of a canary that belongs to the account and has not expired.
fn age(key: &[u8], account_id: i64, value: &str) -> Option<u64> {
    let p = ex_owa::shared::open(key, DOMAIN, value)?;
    let mut it = p.split('|');
    let id: i64 = it.next()?.parse().ok()?;
    let issued: u64 = it.next()?.parse().ok()?;
    let age = ex_owa::shared::now().saturating_sub(issued);
    (id == account_id && age <= LIFETIME_SECS).then_some(age)
}

pub fn valid(key: &[u8], account_id: i64, value: &str) -> bool {
    age(key, account_id, value).is_some()
}

/// `Canary15Cookie.TryCreateFromHttpContext` + `IsAboutToExpire`: the cookie of the request is missing, invalid or
/// older than the refresh time.
pub fn needs_renewal(key: &[u8], account_id: i64, cookie: Option<&str>) -> bool {
    !cookie.and_then(|c| age(key, account_id, c)).is_some_and(|a| a < LIFETIME_SECS - REFRESH_SECS)
}

/// `Canary15Cookie`: path is the ECP virtual directory, `Secure`, not `HttpOnly` (the page script reads it). The
/// `;SameSite=None` is appended to the path as ASP.NET does (lab: `path=/ecp;SameSite=None; secure`).
pub fn set_cookie(value: &str) -> String {
    format!("{NAME}={value}; path=/ecp;SameSite=None; secure")
}

/// `CanaryExtensions.IsWebServiceRequest`: a POST to a path containing `.svc`.
pub fn is_web_service_request(method: &Method, path: &str) -> bool {
    method == Method::POST && path.contains(".svc")
}

/// Where the canary of a request was found.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    Header,
    Url,
    Form,
    None,
}

/// `Canary15Cookie.ValidateCanaryInHeaders`: the header `msExchEcpCanary`; if it does not restore, the URL parameter of
/// that name when present (even empty: no form fallback then); the form field only when the URL has no such parameter.
/// `form` is the decoded body of a form post (empty for anything else).
pub fn check(key: &[u8], account_id: i64, headers: &HeaderMap, query: &str, form: &str) -> Found {
    if headers.get(NAME).and_then(|v| v.to_str().ok()).is_some_and(|v| valid(key, account_id, v)) {
        return Found::Header;
    }
    let param = |s: &str| form_urlencoded::parse(s.as_bytes()).find(|(k, _)| k == NAME).map(|(_, v)| v.into_owned());
    if let Some(v) = param(query) {
        return if valid(key, account_id, &v) { Found::Url } else { Found::None };
    }
    if param(form).is_some_and(|v| valid(key, account_id, &v)) {
        return Found::Form;
    }
    Found::None
}

/// The signing key shared with the logon cookies.
pub fn key(state: &AppState) -> Vec<u8> {
    ex_owa::shared::key(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canary_is_bound_to_the_account_and_found_in_order() {
        let key = vec![3u8; 32];
        let c = issue(&key, 7);
        assert!(valid(&key, 7, &c) && !valid(&key, 8, &c) && !valid(&key, 7, "x") && !valid(&[4u8; 32], 7, &c));
        let mut h = HeaderMap::new();
        assert_eq!(check(&key, 7, &h, &format!("a=b&{NAME}={c}"), ""), Found::Url);
        assert_eq!(check(&key, 7, &h, "", &format!("{NAME}={c}")), Found::Form);
        // An invalid URL value ends the search (no form fallback), also when empty.
        assert_eq!(check(&key, 7, &h, &format!("{NAME}=bad"), &format!("{NAME}={c}")), Found::None);
        assert_eq!(check(&key, 7, &h, &format!("{NAME}="), &format!("{NAME}={c}")), Found::None);
        // A bad header with a good URL value is fine (lab pair c-bad-hdr-good-url).
        h.insert(NAME, "bad".parse().unwrap());
        assert_eq!(check(&key, 7, &h, &format!("{NAME}={c}"), ""), Found::Url);
        h.insert(NAME, c.parse().unwrap());
        assert_eq!(check(&key, 7, &h, &format!("{NAME}=bad"), ""), Found::Header);
        assert_eq!(check(&key, 7, &HeaderMap::new(), "", ""), Found::None);
    }

    #[test]
    fn renewal_when_missing_or_invalid() {
        let key = vec![3u8; 32];
        let c = issue(&key, 7);
        assert!(needs_renewal(&key, 7, None) && needs_renewal(&key, 7, Some("bad")) && needs_renewal(&key, 8, Some(&c)));
        assert!(!needs_renewal(&key, 7, Some(&c)));
        assert!(set_cookie("v").ends_with("path=/ecp;SameSite=None; secure") && !set_cookie("v").contains("HttpOnly"));
    }
}
