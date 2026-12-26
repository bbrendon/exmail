//! The culture of a control panel request.
//! Not ported: `RoleBasedStringMapping.GetRoleBasedCultureInfo` (role specific culture substitutions; none for the roles exmail has).

use axum::http::{HeaderMap, header};
use ex_http::AppState;

/// `Culture.IsSupportedCulture`: the cultures of the installed OWA client; without an OWA client directory every well-formed tag counts.
fn supported(state: &AppState, tag: &str) -> Option<String> {
    match &state.config.owa.client_dir {
        Some(dir) => ex_owa::find_culture(dir, tag).map(|c| c.name),
        None => Some(tag.to_owned()),
    }
}

/// `Culture.ValidateLanguageTag`: at most 44 characters, up to three groups of at most 8 letters after any leading blanks,
/// then `;q=...` or the end. Returns the tag without the quality value.
fn valid_tag(raw: &str) -> Option<String> {
    let t = raw.split(';').next().unwrap_or("").trim();
    if t.is_empty() || raw.len() > 44 {
        return None;
    }
    let parts: Vec<&str> = t.split('-').collect();
    if parts.len() > 4 || parts.iter().any(|p| p.is_empty() || p.len() > 8 || !p.bytes().all(|c| c.is_ascii_alphanumeric())) {
        return None;
    }
    Some(t.to_owned())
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

/// The culture name (`en-US`, `de-DE`, ...) the request runs in.
pub async fn request_culture(state: &AppState, account: &ex_store::Account, headers: &HeaderMap, query: &str) -> String {
    // The market chosen with `?mkt=` / `?mkt2=` (also kept in the `mkt` cookie) wins over the mailbox.
    let q = |n: &str| form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == n).map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty());
    for tag in [q("mkt"), q("mkt2"), cookie(headers, "mkt")].into_iter().flatten() {
        if let Some(t) = valid_tag(&tag).and_then(|t| supported(state, &t)) {
            return t;
        }
    }
    // The mailbox's own language (`msExchUserCulture`), when its language pack is installed.
    if let Some(c) = ex_owa::load_regional(state, account).await.culture
        && let Some(t) = supported(state, &c)
    {
        return t;
    }
    // `Culture.GetDefaultCulture`: the first five `Accept-Language` entries.
    let accept = headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()).unwrap_or("");
    for entry in accept.split(',').take(5) {
        if let Some(t) = valid_tag(entry).and_then(|t| supported(state, &t)) {
            return t;
        }
    }
    "en-US".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_tags() {
        assert_eq!(valid_tag(" de-DE;q=0.8").as_deref(), Some("de-DE"));
        assert_eq!(valid_tag("en").as_deref(), Some("en"));
        assert_eq!(valid_tag("*"), None);
        assert_eq!(valid_tag(""), None);
        assert_eq!(valid_tag("../../x"), None);
        assert_eq!(valid_tag("abcdefghi"), None);
        assert_eq!(valid_tag(&"a".repeat(45)), None);
    }

    #[test]
    fn cookies() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=b; mkt=fr-FR".parse().unwrap());
        assert_eq!(cookie(&h, "mkt").as_deref(), Some("fr-FR"));
        assert_eq!(cookie(&h, "x"), None);
    }
}
