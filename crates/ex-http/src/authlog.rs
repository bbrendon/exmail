//! Diagnostic labels for the per-request log line: which authentication a client sent and which the server offered.
//! Never returns token bytes, passwords or user names; only a short fixed label.

use axum::http::{HeaderMap, header};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_auth::{
    kerberos as krb,
    ntlm,
    spnego::{self, Token},
};

/// Longest base64 token decoded for classification (same bound as a Kerberos `Authorization` value).
const MAX_TOKEN_B64: usize = 96 * 1024;

fn ntlm_type(msg: &[u8]) -> Option<u32> {
    if msg.get(..8)? != ntlm::SIGNATURE {
        return None;
    }
    Some(u32::from_le_bytes(msg.get(8..12)?.try_into().ok()?))
}

fn decode(b64: &str) -> Option<Vec<u8>> {
    if b64.len() > MAX_TOKEN_B64 {
        return None;
    }
    B64.decode(b64.trim()).ok()
}

fn ntlm_label(prefix: &str, msg: &[u8]) -> Option<String> {
    match ntlm_type(msg)? {
        n @ 1..=3 => Some(format!("{prefix}{n}")),
        _ => None,
    }
}

/// Classifies one `Authorization` header value, e.g. "-", "basic", "ntlm3", "neg-spnego-krb".
pub fn classify_authorization(value: Option<&str>) -> String {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else { return "-".into() };
    let (scheme, token) = value.split_once(' ').map_or((value, ""), |(s, t)| (s, t.trim()));
    let lower = scheme.to_ascii_lowercase();
    match lower.as_str() {
        "basic" => "basic".into(),
        "bearer" => "bearer".into(),
        "ntlm" => decode(token).and_then(|m| ntlm_label("ntlm", &m)).unwrap_or_else(|| "ntlm?".into()),
        "negotiate" => negotiate_label(token),
        _ => lower.chars().filter(|c| c.is_ascii_graphic()).take(20).collect(),
    }
}

fn negotiate_label(token: &str) -> String {
    let unknown = || "neg-?".to_owned();
    let Some(data) = decode(token) else { return unknown() };
    if ntlm_type(&data).is_some() {
        return ntlm_label("neg-ntlm", &data).unwrap_or_else(unknown);
    }
    match spnego::parse(&data) {
        Some(Token::Init { mech_types, .. }) => match mech_types.first() {
            Some(m) if krb::is_krb5_oid(m) => "neg-spnego-krb".into(),
            Some(m) if m.as_slice() == spnego::OID_NTLMSSP => "neg-spnego-ntlm".into(),
            _ => "neg-spnego-other".into(),
        },
        Some(Token::Resp { .. }) => "neg-resp".into(),
        None if krb::unwrap_gss(&data).is_some() => "neg-krb".into(),
        None => unknown(),
    }
}

/// Scheme words of a 401's `WWW-Authenticate` headers joined by ",", with "*" when the header carries a token.
pub fn challenge_schemes(headers: &HeaderMap) -> String {
    let words: Vec<String> = headers
        .get_all(header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|v| {
            let v = v.trim();
            match v.split_once(' ') {
                Some((s, t)) if !t.trim().is_empty() && s.eq_ignore_ascii_case("ntlm") => "NTLM*".to_owned(),
                Some((s, t)) if !t.trim().is_empty() && s.eq_ignore_ascii_case("negotiate") => "Negotiate*".to_owned(),
                _ => v.split([' ', ',']).next().unwrap_or("").chars().take(20).collect(),
            }
        })
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() { "-".into() } else { words.join(",") }
}

/// Truncates a header value to `max` chars for logging; "-" when absent or empty.
pub fn clip(value: Option<&str>, max: usize) -> String {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.chars().filter(|c| !c.is_control()).take(max).collect(),
        None => "-".into(),
    }
}

/// The query string for the access log (IIS `cs-uri-query`), "-" when there is none. Values of parameters that
/// can carry a secret (OWA's `X-OWA-CANARY`, OAuth `access_token` / `code`, passwords) are replaced by `***`;
/// control characters are dropped and the result is cut at `max` chars.
pub fn query(value: Option<&str>, max: usize) -> String {
    let Some(q) = value.filter(|q| !q.is_empty()) else { return "-".into() };
    let secret = |k: &str| {
        let k = k.to_ascii_lowercase();
        ["canary", "token", "password", "passwd", "pwd", "secret", "code", "key"].iter().any(|s| k.contains(s))
    };
    let masked: Vec<String> = q
        .split('&')
        .map(|kv| match kv.split_once('=') {
            Some((k, _)) if secret(k) => format!("{k}=***"),
            _ => kv.to_owned(),
        })
        .collect();
    clip(Some(&masked.join("&")), max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn ntlm_msg(t: u32) -> Vec<u8> {
        let mut m = b"NTLMSSP\0".to_vec();
        m.extend_from_slice(&t.to_le_bytes());
        m.extend_from_slice(&[0; 20]);
        m
    }
    fn der(tag: u8, c: &[u8]) -> Vec<u8> {
        let mut v = vec![tag];
        assert!(c.len() < 0x80);
        v.push(c.len() as u8);
        v.extend_from_slice(c);
        v
    }
    fn b64(d: &[u8]) -> String {
        B64.encode(d)
    }
    const KRB: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x12, 0x01, 0x02, 0x02];
    const MSKRB: &[u8] = &[0x2A, 0x86, 0x48, 0x82, 0xF7, 0x12, 0x01, 0x02, 0x02];

    #[test]
    fn simple_schemes() {
        assert_eq!(classify_authorization(None), "-");
        assert_eq!(classify_authorization(Some("Basic dTpw")), "basic");
        assert_eq!(classify_authorization(Some("Bearer abc")), "bearer");
        assert_eq!(classify_authorization(Some("Digest x=y")), "digest");
        assert_eq!(classify_authorization(Some(&format!("{} z", "A".repeat(50)))).len(), 20);
    }

    #[test]
    fn ntlm_types() {
        for t in 1..=3 {
            assert_eq!(classify_authorization(Some(&format!("NTLM {}", b64(&ntlm_msg(t))))), format!("ntlm{t}"));
            assert_eq!(classify_authorization(Some(&format!("Negotiate {}", b64(&ntlm_msg(t))))), format!("neg-ntlm{t}"));
        }
        assert_eq!(classify_authorization(Some("NTLM !!!")), "ntlm?");
    }

    #[test]
    fn spnego_and_krb() {
        let oidk = der(0x06, KRB);
        let list = der(0x30, &oidk);
        let init = der(0xA0, &der(0x30, &der(0xA0, &list)));
        assert_eq!(classify_authorization(Some(&format!("Negotiate {}", b64(&init)))), "neg-spnego-krb");
        let list = der(0x30, &der(0x06, MSKRB));
        let init = der(0xA0, &der(0x30, &der(0xA0, &list)));
        assert_eq!(classify_authorization(Some(&format!("Negotiate {}", b64(&init)))), "neg-spnego-krb");
        let init = spnego::init(&[spnego::OID_NTLMSSP], Some(&ntlm_msg(1)));
        assert_eq!(classify_authorization(Some(&format!("Negotiate {}", b64(&init)))), "neg-spnego-ntlm");
        let resp = spnego::resp(spnego::NegState::AcceptIncomplete, None, Some(&ntlm_msg(3)), None);
        assert_eq!(classify_authorization(Some(&format!("Negotiate {}", b64(&resp)))), "neg-resp");
        let mut inner = der(0x06, KRB);
        inner.extend_from_slice(&[1, 0, 0xAA]);
        let raw = der(0x60, &inner);
        assert_eq!(classify_authorization(Some(&format!("Negotiate {}", b64(&raw)))), "neg-krb");
    }

    #[test]
    fn undecodable_and_hostile() {
        assert_eq!(classify_authorization(Some("Negotiate")), "neg-?");
        assert_eq!(classify_authorization(Some("Negotiate ???")), "neg-?");
        assert_eq!(classify_authorization(Some(&format!("Negotiate {}", b64(&[0x60, 0x84, 0xFF])))), "neg-?");
        assert_eq!(classify_authorization(Some(&format!("Negotiate {}", "A".repeat(200_000)))), "neg-?");
    }

    #[test]
    fn challenges_and_clip() {
        let mut h = HeaderMap::new();
        assert_eq!(challenge_schemes(&h), "-");
        h.append(header::WWW_AUTHENTICATE, HeaderValue::from_static("Negotiate"));
        h.append(header::WWW_AUTHENTICATE, HeaderValue::from_static("NTLM"));
        h.append(header::WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"x\""));
        assert_eq!(challenge_schemes(&h), "Negotiate,NTLM,Basic");
        let mut h = HeaderMap::new();
        h.append(header::WWW_AUTHENTICATE, HeaderValue::from_static("NTLM TlRMTVNTUAAC"));
        assert_eq!(challenge_schemes(&h), "NTLM*");
        assert_eq!(clip(None, 10), "-");
        assert_eq!(clip(Some("abcdef"), 3), "abc");
    }

    #[test]
    fn query_masks_secrets() {
        assert_eq!(query(None, 100), "-");
        assert_eq!(query(Some(""), 100), "-");
        assert_eq!(query(Some("@evil.com/mapi/nspi?&Email=autodiscover"), 100), "@evil.com/mapi/nspi?&Email=autodiscover");
        assert_eq!(query(Some("id=AAMk&X-OWA-CANARY=abc123&access_token=eyJ&Code=9"), 100), "id=AAMk&X-OWA-CANARY=***&access_token=***&Code=***");
        assert_eq!(query(Some("a=1\r\nb"), 100), "a=1b");
        assert_eq!(query(Some("x=0123456789"), 5), "x=012");
    }
}
