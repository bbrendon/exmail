//! The authentication package names Autodiscover hands out for Outlook's RPC/HTTP-style endpoints (`AuthPackage` of the
//! EXPR and EXHTTP blocks, the `...AuthenticationMethod(s)` user settings).
//!
//! A default Exchange SE install has Outlook Anywhere with `InternalClientAuthenticationMethod = Ntlm`,
//! `ExternalClientAuthenticationMethod = Negotiate` and IIS authentication `{Basic, Ntlm, Negotiate}` (lab:
//! `analysis/live/config-server.txt`). exmail serves NTLM and Negotiate (SPNEGO around NTLM) over HTTP (ex-http ntlm.rs),
//! so those are the values it reports; the caller's capabilities then pick the text the way Exchange does.

use axum::http::{HeaderMap, header};

const NTLM: &str = "Ntlm";
const NEGOTIATE: &str = "Negotiate";
const NEGO2: &str = "Nego2";

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub negotiate: bool,
    pub negotiate_ex: bool,
}

impl Capabilities {
    /// A Windows 7 or newer Outlook of a version that knows Negotiate
    /// (CheckIfClientSupportsNegotiate), or a caller that opts in with `X-ClientCanHandle: Negotiate`.
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
        let agent = crate::owa::parse_user_agent_full(ua);
        let win7 = agent.is_some_and(|a| a.windows_major > 6 || (a.windows_major == 6 && a.windows_minor >= 1));
        let mut negotiate = false;
        let mut use_nego2 = false;
        if let (true, Some(a)) = (win7, agent) {
            // The "client version" is (office major, office minor, product build).
            if a.office_major > 14 || (a.office_major == 14 && a.build >= 5133) || (a.office_major == 12 && a.build >= 6552) {
                negotiate = true;
            } else if a.office_major == 14 {
                negotiate = true;
                use_nego2 = true;
            }
        }
        if headers.get("X-ClientCanHandle").and_then(|v| v.to_str().ok()).is_some_and(opts_in_negotiate) {
            negotiate = true;
        }
        Self { negotiate, negotiate_ex: negotiate && use_nego2 }
    }

    /// `AuthPackage` of the external endpoint.
    pub fn external_auth_package(self) -> &'static str {
        match (self.negotiate, self.negotiate_ex) {
            (false, _) => NTLM,
            (true, true) => NEGO2,
            (true, false) => NEGOTIATE,
        }
    }
}

/// `InternalClientAuthenticationMethod` is `Ntlm`, which GetClientUsableAuthMethod leaves alone.
pub(crate) const INTERNAL_AUTH_PACKAGE: &str = NTLM;

pub(crate) fn internal_mailbox_server_authentication_methods(internal: &str, external: &str) -> Option<&'static str> {
    [internal, external].iter().any(|p| p.eq_ignore_ascii_case(NEGOTIATE)).then_some("Anonymous")
}

/// `X-ClientCanHandle`: space separated, each part parsed as the flags enum OptInCapabilities (`Negotiate` = 1).
fn opts_in_negotiate(v: &str) -> bool {
    v.split(' ').filter(|t| !t.is_empty()).any(|t| crate::pox::opt_in_flags(t).is_some_and(|f| f & 1 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(ua: &str, extra: Option<&str>) -> Capabilities {
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, ua.parse().unwrap());
        if let Some(e) = extra {
            h.insert("X-ClientCanHandle", e.parse().unwrap());
        }
        Capabilities::from_headers(&h)
    }

    #[test]
    fn packages() {
        let o16 = "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.17928; Pro)";
        assert_eq!(caps(o16, None).external_auth_package(), "Negotiate");
        // Windows Vista: no Negotiate; the IIS methods hold Ntlm.
        assert_eq!(caps("Microsoft Office/16.0 (Windows NT 6.0; Microsoft Outlook 16.0.17928; Pro)", None).external_auth_package(), "Ntlm");
        assert_eq!(caps("Mozilla/5.0", None).external_auth_package(), "Ntlm");
        assert_eq!(caps("Mozilla/5.0", Some("Negotiate")).external_auth_package(), "Negotiate");
        assert_eq!(caps("Mozilla/5.0", Some("ExHttpInfo")).external_auth_package(), "Ntlm");
        // Outlook 2010 before the build that knows Negotiate: NegoEx.
        assert_eq!(caps("Microsoft Office/14.0 (Windows NT 6.1; Microsoft Outlook 14.0.4760; Pro)", None).external_auth_package(), "Nego2");
        assert_eq!(caps("Microsoft Office/14.0 (Windows NT 6.1; Microsoft Outlook 14.0.5133; Pro)", None).external_auth_package(), "Negotiate");
        assert_eq!(caps("Microsoft Office/12.0 (Windows NT 6.1; Microsoft Office Outlook 12.0.6550; Pro)", None).external_auth_package(), "Ntlm");
    }

    #[test]
    fn anonymous_follows_negotiate() {
        assert_eq!(internal_mailbox_server_authentication_methods("Ntlm", "Negotiate"), Some("Anonymous"));
        assert_eq!(internal_mailbox_server_authentication_methods("Ntlm", "Ntlm"), None);
        assert_eq!(internal_mailbox_server_authentication_methods("Ntlm", "Nego2"), None);
    }
}
