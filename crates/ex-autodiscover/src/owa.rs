//! The Outlook on the web and ECP pointers Autodiscover hands out (OWA URL, `EcpUrl*` fragments), shared by the
//! POX and SOAP writers.
//!
//! exmail serves OWA (and its options pages, the ECP replacement) at `/owa/` only when `[owa] client_dir` is set;
//! without it nothing here is advertised, like an Exchange whose OWA virtual directory does not exist.

use axum::http::{HeaderMap, header};
use ex_http::AppState;

/// `OwaUrl.AuthenticationMethods` of the lab's OWA virtual directory (forms plus basic).
pub(crate) const OWA_AUTH: &str = "Basic, Fba";

pub(crate) fn enabled(state: &AppState) -> bool {
    state.config.owa.client_dir.is_some()
}

pub(crate) fn owa_url(host: &str) -> String {
    format!("https://{host}/owa/")
}

/// One end user option link (the `Ecp*UrlFragment` and `Internal/ExternalEcp*Url` settings).
pub(crate) struct Fragment {
    /// `Ecp...UrlFragment` setting name.
    pub fragment: &'static str,
    /// `InternalEcp...Url` setting name.
    pub internal: &'static str,
    /// `ExternalEcp...Url` setting name.
    pub external: &'static str,
    /// Element of the Outlook document (`EcpUrl-xx`).
    pub element: &'static str,
    pub template: &'static str,
    /// Exchange's `ecpForcedSettings`: the user's domain is appended as `&realm=`.
    pub realm: bool,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Always,
    /// Not for Outlook 14 and older (UserSettingsProvider.IsTeamMailboxEnabledConnection).
    TeamMailbox,
}

const DR: &str = "options/ecp/PersonalSettings/DeliveryReport.aspx?rfr=olk&exsvurl=1&IsOWA=<IsOWA>&MsgID=<MsgID>&Mbx=<Mbx>";
const TM: &str = "options/ecp/?rfr=olk&ftr=TeamMailbox&exsvurl=1";
const TMC: &str = "options/ecp/?rfr=olk&ftr=TeamMailboxCreating&SPUrl=<SPUrl>&Title=<Title>&SPTMAppUrl=<SPTMAppUrl>&exsvurl=1";
const TME: &str = "options/ecp/?rfr=olk&ftr=TeamMailboxEditing&Id=<Id>&exsvurl=1";

const fn frag(
    fragment: &'static str,
    internal: &'static str,
    external: &'static str,
    element: &'static str,
    template: &'static str,
    realm: bool,
    kind: Kind,
) -> Fragment {
    Fragment { fragment, internal, external, element, template, realm, kind }
}

/// In the order of `AddEndUserOptionsSettings`. Calendar publishing (needs a sharing policy that allows anonymous
/// calendar sharing) and the social network link (datacenter only) are not offered, as in the lab.
pub(crate) const FRAGMENTS: &[Fragment] = &[
    frag("EcpDeliveryReportUrlFragment", "InternalEcpDeliveryReportUrl", "ExternalEcpDeliveryReportUrl", "EcpUrl-mt", DR, true, Kind::Always),
    frag("EcpTeamMailboxUrlFragment", "InternalEcpTeamMailboxUrl", "ExternalEcpTeamMailboxUrl", "EcpUrl-tm", TM, true, Kind::TeamMailbox),
    frag("EcpTeamMailboxCreatingUrlFragment", "InternalEcpTeamMailboxCreatingUrl", "ExternalEcpTeamMailboxCreatingUrl", "EcpUrl-tmCreating", TMC, true, Kind::TeamMailbox),
    frag("EcpTeamMailboxEditingUrlFragment", "InternalEcpTeamMailboxEditingUrl", "ExternalEcpTeamMailboxEditingUrl", "EcpUrl-tmEditing", TME, true, Kind::TeamMailbox),
    frag("EcpEmailSubscriptionsUrlFragment", "InternalEcpEmailSubscriptionsUrl", "ExternalEcpEmailSubscriptionsUrl", "EcpUrl-aggr", "?path=/options/connectedaccounts", false, Kind::Always),
    frag("EcpRetentionPolicyTagsUrlFragment", "InternalEcpRetentionPolicyTagsUrl", "ExternalEcpRetentionPolicyTagsUrl", "EcpUrl-ret", "?path=/options/retentionpolicies", false, Kind::Always),
    frag("EcpVoicemailUrlFragment", "InternalEcpVoicemailUrl", "ExternalEcpVoicemailUrl", "EcpUrl-um", "?path=/options/callanswering", false, Kind::Always),
    frag("EcpTextMessagingUrlFragment", "InternalEcpTextMessagingUrl", "ExternalEcpTextMessagingUrl", "EcpUrl-sms", "?path=/options/textmessaging", false, Kind::Always),
    frag("EcpExtensionInstallationUrlFragment", "InternalEcpExtensionInstallationUrl", "ExternalEcpExtensionInstallationUrl", "EcpUrl-extinstall", "?path=/options/manageapps", false, Kind::Always),
    frag("EcpPhotoUrlFragment", "InternalEcpPhotoUrl", "ExternalEcpPhotoUrl", "EcpUrl-photo", "?path=/options/myaccount/action/photo", false, Kind::Always),
];

/// Order of the `EcpUrl-*` elements in `WriteCommonProtocolXml`.
const POX_ORDER: &[&str] = &["EcpUrl-um", "EcpUrl-aggr", "EcpUrl-mt", "EcpUrl-ret", "EcpUrl-sms", "EcpUrl-photo", "EcpUrl-tm", "EcpUrl-tmCreating", "EcpUrl-tmEditing", "EcpUrl-extinstall"];

/// What a request says about the caller that decides which links exist.
pub(crate) struct Caller {
    /// Major version of Outlook, from the `Microsoft Office/x.y (Windows NT ...)` user agent.
    pub outlook_major: Option<i32>,
}

impl Caller {
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
        Self { outlook_major: parse_user_agent(ua) }
    }
    fn wants(&self, k: Kind) -> bool {
        match k {
            Kind::TeamMailbox => !self.outlook_major.is_some_and(|m| m < 15),
            Kind::Always => true,
        }
    }
}

/// `UrlEncode(domain)` of the user's address, appended to the realm-forced links.
pub(crate) fn realm(address: &str) -> Option<String> {
    let (local, domain) = address.rsplit_once('@')?;
    (!local.is_empty() && !domain.is_empty()).then(|| crate::v2::url_encode(domain))
}

impl Fragment {
    /// The link text: the template with `&realm=` for the forced ones.
    pub fn value(&self, realm: Option<&str>) -> String {
        match (self.realm, realm) {
            (true, Some(r)) => format!("{}&realm={r}", self.template),
            _ => self.template.to_owned(),
        }
    }
}

/// `(element, value)` of the `EcpUrl-*` elements for a user, in the order Outlook documents carry them.
pub(crate) fn pox_elements(caller: &Caller, address: &str) -> Vec<(&'static str, String)> {
    let realm = realm(address);
    let mut v: Vec<(&'static str, String)> = fragments_for(caller).map(|f| (f.element, f.value(realm.as_deref()))).collect();
    v.sort_by_key(|(e, _)| POX_ORDER.iter().position(|o| o == e).unwrap_or(usize::MAX));
    v
}

pub(crate) fn fragments_for(caller: &Caller) -> impl Iterator<Item = &'static Fragment> + '_ {
    FRAGMENTS.iter().filter(|f| caller.wants(f.kind))
}

/// The Office major version of Outlook's user agent (UserAgentHelper.TryParseUserAgent):
/// `Microsoft Office/(\d+)\.(\d+) \(Windows NT (\d+)\.(\d+)\D*\d+\.\d+\.(\d+).*\)`, found anywhere in the string.
/// This is what `CallerRequestedCapabilities.OutlookClientVersion` and `IsWindowsClient` rest on.
pub(crate) fn parse_user_agent(ua: &str) -> Option<i32> {
    parse_user_agent_full(ua).map(|u| u.office_major)
}

/// What UserAgentHelper.TryParseUserAgent reads from `Microsoft Office/x.y (Windows NT a.b; ... c.d.e ...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OfficeAgent {
    pub office_major: i32,
    pub office_minor: i32,
    pub windows_major: i32,
    pub windows_minor: i32,
    /// The third number of the product version (`16.0.17928`).
    pub build: i32,
}

pub(crate) fn parse_user_agent_full(ua: &str) -> Option<OfficeAgent> {
    const PREFIX: &str = "Microsoft Office/";
    let mut from = 0;
    while let Some(i) = ua[from..].find(PREFIX) {
        let start = from + i + PREFIX.len();
        if let Some(a) = parse_at(&ua[start..]) {
            return Some(a);
        }
        from = start;
    }
    None
}

fn parse_at(s: &str) -> Option<OfficeAgent> {
    fn int(s: &str) -> Option<(i32, &str)> {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        // .NET int.Parse overflow fails the whole match.
        Some((s[..n].parse().ok()?, &s[n..]))
    }
    let (office_major, r) = int(s)?;
    let (office_minor, r) = int(r.strip_prefix('.')?)?;
    let r = r.strip_prefix(" (Windows NT ")?;
    let (windows_major, r) = int(r)?;
    let (windows_minor, r) = int(r.strip_prefix('.')?)?;
    // `\D*` then `\d+\.\d+\.(\d+)`, then anything and a closing parenthesis (on the same line).
    let r = r.trim_start_matches(|c: char| !c.is_ascii_digit());
    let (_, r) = int(r)?;
    let (_, r) = int(r.strip_prefix('.')?)?;
    let (build, r) = int(r.strip_prefix('.')?)?;
    r.lines().next()?.contains(')').then_some(OfficeAgent { office_major, office_minor, windows_major, windows_minor, build })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agents() {
        let ok = "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.17928; Pro)";
        assert_eq!(parse_user_agent(ok), Some(16));
        assert!(parse_user_agent("Microsoft Office/16.0 (Windows NT 10.0; Pipe)").is_none());
        assert!(parse_user_agent("Mozilla/5.0").is_none());
        assert_eq!(parse_user_agent(&format!("x {ok}")), Some(16));
        assert!(parse_user_agent("Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.17928; Pro").is_none());
    }
}
