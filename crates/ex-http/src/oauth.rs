//! Bearer-token authentication of the HTTP front end: the part of Exchange's `OAuthHttpModule` that decides what
//! a request with `Authorization: Bearer` gets, on the virtual directories where the module is registered, and the
//! `BlockLegacyAuth` check of `ProxyModule`. The token and policy logic is in `ex_auth::oauth`.
//!
//! Without an Auth Server nothing here changes an answer: the request is treated as before (a Bearer header is
//! an unreadable Basic credential and gets the plain challenge).

use crate::AppState;
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_auth::oauth::{self, BearerRequest, OAuthError};
use ex_core::{Config, Protocol};
use ex_store::Account;

/// The virtual directories that register `OAuthHttpModule` (EWS, Autodiscover, ActiveSync, MAPI, OAB). RPC over
/// HTTP and OWA's front end do not.
pub fn module_registered(p: Protocol) -> bool {
    matches!(p, Protocol::Autodiscover | Protocol::ActiveSync | Protocol::Ews | Protocol::MapiEmsmdb | Protocol::MapiNspi | Protocol::Oab)
}

/// The key of the virtual directory's OAuth setting in the store (`Store::vdir_oauth`), for a directory that registers
/// the module.
pub fn vdir_key(p: Protocol) -> Option<&'static str> {
    Some(match p {
        Protocol::Autodiscover => "autodiscover",
        Protocol::ActiveSync => "activesync",
        Protocol::Ews => "ews",
        Protocol::MapiEmsmdb | Protocol::MapiNspi => "mapi",
        Protocol::Oab => "oab",
        _ => return None,
    })
}

/// The scheme and authority the audience of a token is compared with (`Request.Url.GetLeftPart(Authority)`).
/// Exchange takes the URL from the Host header; a client must not choose an audience that is not one of this
/// server's names (a token issued for another service would otherwise be replayable here), so a Host header that
/// is not the configured host name (or `autodiscover.<accepted domain>`) is replaced by the configured name. The
/// scheme is always `https`: these directories require TLS, and a plain-HTTP hop is a trusted TLS terminator.
pub fn trusted_base(config: &Config, accepted_domains: &[String], host_header: Option<&str>) -> String {
    let own = |name: &str| {
        name.eq_ignore_ascii_case(&config.hostname)
            || accepted_domains.iter().any(|d| name.eq_ignore_ascii_case(&format!("autodiscover.{d}")))
    };
    if let Some(h) = host_header {
        let h = h.trim();
        // `host`, `host:port`; an IPv6 literal is never one of our names.
        let (name, port) = match h.rsplit_once(':') {
            Some((n, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (n, Some(p)),
            _ => (h, None),
        };
        if own(name) {
            let name = name.to_ascii_lowercase();
            return match port {
                Some(p) if p != "443" => format!("https://{name}:{p}"),
                _ => format!("https://{name}"),
            };
        }
    }
    format!("https://{}", config.hostname.to_ascii_lowercase())
}

/// `OAuthHelper.TryParseTokenAndAuthSchemeFromAuthorizationHeaderValue`, Bearer case: the header starts with
/// "Bearer" (any case) and the token is the rest, trimmed (empty = the client asks for the challenge).
pub fn bearer_token(value: &str) -> Option<&str> {
    let v = value.trim();
    (v.len() >= 6 && v.is_char_boundary(6) && v[..6].eq_ignore_ascii_case("bearer")).then(|| v[6..].trim())
}

/// `OAuthHttpModule.GetChallengeUserIdentity`: `X-User-Identity` when it is a valid SMTP address.
fn challenge_user(headers: &HeaderMap) -> Option<String> {
    let v = headers.get("x-user-identity")?.to_str().ok()?.trim();
    let (local, domain) = v.split_once('@')?;
    let ok = !local.is_empty() && domain.contains('.') && !domain.contains('@') && !v.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then(|| v.to_owned())
}

fn header_safe(s: &str) -> String {
    s.chars().map(|c| if (' '..='~').contains(&c) { c } else { '?' }).collect()
}

impl AppState {
    /// What the OAuth module answers for an `Authorization: Bearer` request: `None` when it does not apply (not a
    /// registered virtual directory, or no Auth Server, so the request is handled as before), else the account or
    /// the response to send.
    pub(crate) async fn bearer(&self, token: &str, headers: &HeaderMap) -> Option<Result<Account, Response>> {
        let (protocol, url) = crate::ntlm::request_url()?;
        if !module_registered(protocol) {
            return None;
        }
        // Without
        // the module there is no Bearer processing or challenge: the header reaches IIS's own providers, which do not
        // know the scheme, so the request is anonymous and gets the plain challenge. A store error counts as off.
        match vdir_key(protocol) {
            Some(k) => match self.store.vdir_oauth_enabled(k).await {
                Ok(true) => {}
                Ok(false) => return None,
                Err(e) => {
                    tracing::error!(error = %e, "reading the virtual directory OAuth setting");
                    return None;
                }
            },
            None => return None,
        }
        let state = oauth::state();
        // `GetChallengeResponseValue`; no enabled Auth Server: no OAuth to offer.
        let challenge = state.challenge(&self.store, true).await?;
        if token.is_empty() {
            let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default();
            let user = challenge_user(headers);
            return match oauth::triage_without_token(&self.store, state, user.as_deref(), host, protocol, &self.accepted_domains().names()).await {
                Ok(Some(c)) => Some(Err(self.module_response(StatusCode::UNAUTHORIZED, None, &c))),
                Ok(None) => None,
                Err(e) => Some(Err(self.oauth_error(&e, &challenge))),
            };
        }
        let req = BearerRequest { protocol, url };
        Some(match oauth::authenticate_bearer(&self.store, token, &req, self.default_domain().as_deref()).await {
            Ok(a) => Ok(a),
            Err(e) => {
                tracing::info!(error = %e, code = ?e.code, "OAuth token refused");
                Err(self.oauth_error(&e, &challenge))
            }
        })
    }

    /// `OAuthHttpModule.CompleteRequestOnError`.
    fn oauth_error(&self, e: &OAuthError, challenge: &str) -> Response {
        let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::UNAUTHORIZED);
        self.module_response(status, Some(e.diagnostics()), &oauth::error_challenge(challenge))
    }

    /// A 401 (or error) the module ends the request with: its own headers first, then, for a 401, the challenges
    /// IIS adds to every 401 (`challenge_values`). The answer is written by ASP.NET.
    fn module_response(&self, status: StatusCode, diagnostics: Option<String>, www_authenticate: &str) -> Response {
        let mut r = status.into_response();
        let h = r.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        if let Some(d) = diagnostics
            && let Ok(v) = HeaderValue::from_str(&header_safe(&d))
        {
            h.append("x-ms-diagnostics", v);
        }
        if let Ok(v) = HeaderValue::from_str(&header_safe(www_authenticate)) {
            h.append(header::WWW_AUTHENTICATE, v);
        }
        if status == StatusCode::UNAUTHORIZED {
            for v in self.challenge_values() {
                h.append(header::WWW_AUTHENTICATE, v);
            }
        }
        crate::ntlm::note_module_answer();
        r
    }

    /// `ProxyModule.OnPostAuthenticateInternal`: a user authenticated with a password (Basic, NTLM, Negotiate) whose
    /// authentication policy blocks it for this protocol gets a bare 401, which IIS completes with its challenges.
    /// OWA's forms logon is not checked here.
    pub(crate) async fn legacy_auth_response(&self, account: &Account) -> Option<Response> {
        let protocol = crate::ntlm::current_protocol()?;
        if protocol == Protocol::Owa {
            return None;
        }
        let policy = match oauth::policy_for(&self.store, account.id).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, user = %account.primary_address, "the authentication policy cannot be read");
                crate::ntlm::note_module_answer();
                return Some(StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
        };
        if oauth::is_legacy_auth_allowed(policy.as_ref(), protocol) {
            return None;
        }
        tracing::info!(user = %account.primary_address, ?protocol, "legacy authentication blocked by the authentication policy");
        let mut r = self.challenge();
        crate::ntlm::note_module_answer();
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_header_forms() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("  bearer   abc  "), Some("abc"));
        assert_eq!(bearer_token("Bearer"), Some(""));
        assert_eq!(bearer_token("Bearer "), Some(""));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("Béarer x"), None);
    }

    #[test]
    fn audience_host_is_one_of_ours() {
        let c = Config::from_toml("hostname = \"Mail.Contoso.com\"\ndomains = [\"contoso.com\"]").unwrap();
        assert_eq!(trusted_base(&c, &c.domains, Some("mail.contoso.com")), "https://mail.contoso.com");
        assert_eq!(trusted_base(&c, &c.domains, Some("MAIL.contoso.com:443")), "https://mail.contoso.com");
        assert_eq!(trusted_base(&c, &c.domains, Some("mail.contoso.com:8443")), "https://mail.contoso.com:8443");
        assert_eq!(trusted_base(&c, &c.domains, Some("autodiscover.contoso.com")), "https://autodiscover.contoso.com");
        assert_eq!(trusted_base(&c, &c.domains, Some("evil.example")), "https://mail.contoso.com");
        assert_eq!(trusted_base(&c, &c.domains, Some("[::1]:443")), "https://mail.contoso.com");
        assert_eq!(trusted_base(&c, &c.domains, None), "https://mail.contoso.com");
    }
}
