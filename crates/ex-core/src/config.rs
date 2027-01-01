use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};

/// Server configuration, loaded from TOML (see `config/exmail.example.toml`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Public host name clients use (what Autodiscover hands out), e.g. `mail.example.com`.
    pub hostname: String,
    /// Accepted email domains.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Where the mailbox database and message files live.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default)]
    pub listen: Listen,
    /// TLS certificate and key (PEM). Without them a self-signed certificate is generated in `data_dir`.
    #[serde(default)]
    pub tls: Option<Tls>,
    #[serde(default)]
    pub storage: Storage,
    /// Active Directory (LDAP) password checking. Without this section every mailbox uses its local
    /// password.
    #[serde(default)]
    pub ldap: Option<Ldap>,
    /// Running behind a reverse proxy / load balancer (HAProxy); see `docs/haproxy.md`.
    #[serde(default)]
    pub proxy: Proxy,
    /// Transport DNS settings (`Set-TransportService -ExternalDNSAdapterEnabled / -ExternalDNSServers /
    /// -ExternalDNSProtocolOption`): the name servers for MX lookups of the outbound queue and for the anti-spam
    /// agents' lookups (Sender ID, block list providers).
    #[serde(default)]
    pub dns: Dns,
    /// Exchange anti-spam agents (`Install-AntiSpamAgents.ps1`); see `docs/antispam.md`.
    #[serde(default)]
    pub antispam: Antispam,
    /// ActiveSync virtual directory (`[activesync]`).
    #[serde(default)]
    pub activesync: ActiveSync,
    /// Outlook on the web (`/owa`).
    #[serde(default)]
    pub owa: Owa,
    /// Exchange admin center and the user's options pages (`/ecp`).
    #[serde(default)]
    pub ecp: Ecp,
    /// Address book data from the administrator's own Exchange (`[address_book]`).
    #[serde(default)]
    pub address_book: AddressBook,
    /// Sign-in to OWA through an OpenID Connect identity provider such as Authentik. Not part of Exchange; absent =
    /// off, and nothing about OWA changes.
    #[serde(default)]
    pub oidc: Option<Oidc>,
    /// Kerberos (HTTP `Negotiate`) sign-in of domain-joined PCs, as IIS Windows authentication does it. Absent =
    /// off: `Negotiate` carries NTLM only.
    #[serde(default)]
    pub kerberos: Option<Kerberos>,
    /// The additional modern web mail client at `/mail/` (`[webmail]`). Not part of an owner-approved
    /// addition next to `/owa/`. Absent or disabled: `/mail/` answers exactly as without it.
    #[serde(default)]
    pub webmail: Webmail,
    /// `[logging]`: the HTTP access log, separate from the diagnostic log level (`RUST_LOG`).
    #[serde(default)]
    pub logging: Logging,
    /// ActiveSync client-certificate sign-in (`[eas_client_cert]`); see `analysis/98-eas-clientcert-trace.md`. Absent:
    /// no connection is asked for a certificate.
    #[serde(default)]
    pub eas_client_cert: EasClientCert,
}

/// `[activesync]`: what the administrator of an Exchange server changes in the ActiveSync virtual directory's
/// `web.config`. `max_request_length` is `<httpRuntime maxRequestLength>` in KB (shipped: 10240): a larger request is
/// refused with status 115, so a phone cannot send more than this whatever the mailbox's `MaxSendSize` says.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ActiveSync {
    pub max_request_length: u32,
}

impl Default for ActiveSync {
    fn default() -> Self {
        Self { max_request_length: 10_240 }
    }
}

/// `[eas_client_cert]`: the TLS names for which the HTTPS listener asks the client for a certificate, and the CA it
/// must chain to. `Set-ActiveSyncVirtualDirectory -ClientCertAuth` decides what is done with the answer.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EasClientCert {
    /// TLS server names (SNI) that get a certificate request; every other connection is as without this section.
    #[serde(default)]
    pub sni: Vec<String>,
    /// PEM file with the CA certificate(s) client certificates must chain to (never the system roots).
    #[serde(default)]
    pub ca: Option<PathBuf>,
    /// Optional PEM or DER CRL files; with any, a certificate whose revocation status is unknown is refused.
    #[serde(default)]
    pub crl: Vec<PathBuf>,
}

/// `[logging]`. `http_access` (default true) writes one line per HTTPS request at INFO, target `exmail::access`,
/// whatever `RUST_LOG` says about other targets: IIS logs every request of the Exchange sites by default
/// (applicationHost.config `<httpLogging dontLog="false" />`, `<logFile logFormat="W3C" />`), independently of
/// Exchange's diagnostic tracing. It is what fail2ban's `exmail-probe` filter reads (deploy/fail2ban).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logging {
    #[serde(default = "default_true")]
    pub http_access: bool,
}

impl Default for Logging {
    fn default() -> Self {
        Self { http_access: true }
    }
}

/// `[webmail]`: the additional web mail client (`crates/ex-webmail`), not an Exchange feature.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Webmail {
    /// Serve `/mail/`. False (the default): `/mail/` is not routed at all.
    #[serde(default)]
    pub enabled: bool,
    /// Product name the client shows (page title, header).
    #[serde(default = "default_webmail_product_name")]
    pub product_name: String,
    /// Directory of owner-provided files (fonts, icons, CSS), served read-only under `/mail/assets/`. Never
    /// committed or bundled, like `[owa] client_dir`.
    #[serde(default)]
    pub assets_dir: Option<PathBuf>,
    /// Offer sign-in through the `[oidc]` identity provider on the sign-in page of `/mail/` (callback
    /// `https://<host>/mail/auth/callback`). Needs the `[oidc]` section; the password form stays available unless
    /// `oidc_only` is on.
    #[serde(default)]
    pub oidc: bool,
    /// Refuse user name and password at `/mail/`, for every mailbox: the identity provider (and its MFA) is the only
    /// way in, and the sign-in page has no password form. Needs `oidc = true`. `/owa/` is not affected.
    #[serde(default)]
    pub oidc_only: bool,
    /// Provider name on the button ("Sign in with <name>").
    #[serde(default = "default_webmail_oidc_name")]
    pub oidc_name: String,
}

fn default_webmail_oidc_name() -> String {
    "Authentik".into()
}

fn default_webmail_product_name() -> String {
    "Mail".into()
}

impl Default for Webmail {
    fn default() -> Self {
        Self { enabled: false, product_name: default_webmail_product_name(), assets_dir: None, oidc: false, oidc_only: false, oidc_name: default_webmail_oidc_name() }
    }
}

impl Webmail {
    fn validate(&self) -> Result<(), String> {
        let n = self.product_name.trim();
        if n.is_empty() || n.chars().count() > 64 || n.chars().any(char::is_control) {
            return Err("[webmail] product_name must be 1 to 64 characters without control characters".into());
        }
        let p = self.oidc_name.trim();
        if p.is_empty() || p.chars().count() > 64 || p.chars().any(char::is_control) {
            return Err("[webmail] oidc_name must be 1 to 64 characters without control characters".into());
        }
        if self.oidc_only && !self.oidc {
            return Err("[webmail] oidc_only = true needs oidc = true, or nobody could sign in".into());
        }
        Ok(())
    }
}

/// `[kerberos]`: the acceptor side of HTTP `Negotiate`; see `docs/kerberos.md`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kerberos {
    /// MIT keytab file with the long-term keys (AES) of the service account that holds the SPNs (`ktpass`).
    pub keytab: PathBuf,
    /// The Kerberos realm (AD DNS domain name, e.g. `AD.EXAMPLE.COM`).
    pub realm: String,
    /// Accepted service principals (`HTTP/exmail.example.com`). Default: `HTTP/<hostname>` and
    /// `HTTP/autodiscover.<domain>` for each accepted domain.
    #[serde(default)]
    pub service_principals: Vec<String>,
}

/// `[oidc]`: OWA sign-in through an OpenID Connect provider (authorization code flow with PKCE). An add-on that
/// Exchange does not have; see `docs/authentik.md`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Oidc {
    /// Issuer URL; `<issuer>/.well-known/openid-configuration` is the discovery document. `https`, or `http` for
    /// a loopback address.
    pub issuer: String,
    pub client_id: String,
    /// File with the client secret (one line). Absent: a public client (PKCE only).
    #[serde(default)]
    pub client_secret_file: Option<PathBuf>,
    /// Scopes requested, space separated; must include `openid`.
    #[serde(default = "default_oidc_scopes")]
    pub scopes: String,
    /// ID token claim that names the mailbox (primary or proxy address). `preferred_username` is tried when the claim
    /// is missing or matches no mailbox.
    #[serde(default = "default_oidc_claim")]
    pub claim: String,
    /// True: the forms logon of OWA (`/owa/auth.owa`) is refused for mailboxes with the federated marker.
    #[serde(default)]
    pub owa_only_oidc: bool,
    /// True: no password opens `/owa/`, whatever the mailbox: the identity provider is the only way in (no forms logon, no
    /// `Authorization` header, no session that a password started).
    #[serde(default)]
    pub owa_no_passwords: bool,
    /// `post_logout_redirect_uri` sent to the `end_session_endpoint` at logoff.
    #[serde(default)]
    pub post_logout_redirect: Option<String>,
    /// PEM file with extra CA certificates to trust for the identity provider (besides the system roots).
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
}

fn default_oidc_scopes() -> String {
    "openid email profile".into()
}
fn default_oidc_claim() -> String {
    "email".into()
}

impl Oidc {
    fn validate(&self) -> Result<(), String> {
        let ok_url = |u: &str| {
            u.starts_with("https://")
                || u.strip_prefix("http://").is_some_and(|r| r.starts_with("127.0.0.1") || r.starts_with("[::1]"))
        };
        if !ok_url(&self.issuer) {
            return Err("[oidc] issuer must be an https URL".into());
        }
        if self.client_id.trim().is_empty() {
            return Err("[oidc] client_id is empty".into());
        }
        if !self.scopes.split_whitespace().any(|s| s == "openid") {
            return Err("[oidc] scopes must include openid".into());
        }
        if self.claim.trim().is_empty() {
            return Err("[oidc] claim is empty".into());
        }
        Ok(())
    }
}

/// `[address_book]`: Microsoft data the address book serves, copied from the administrator's own Exchange like the
/// OWA client files (never shipped).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddressBook {
    /// Directory with `templates.tsv` (the display and address templates of the Addressing container, exported
    /// with `scripts/Export-AddressTemplates.ps1`; NSPI GetTemplateInfo answers from it) and `oab-templates.tsv`
    /// (the `lng<LCID>` / `mac<LCID>` template files of an OAB generated by Exchange, published in `oab.xml`).
    /// Without it the templates are absent, as in a directory without display templates.
    #[serde(default)]
    pub template_dir: Option<PathBuf>,
}

/// `[ecp]`: the Exchange admin center (`/ecp`). Like `[owa] client_dir`, exmail ships none of Microsoft's files.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ecp {
    /// A copy of the administrator's own `<Exchange install>/V15/ClientAccess/ecp` folder (the one holding `Current/`
    /// and `15.2.2562.57/`). Without it the static files answer 404; error pages and the JSON faults still work.
    #[serde(default)]
    pub client_dir: Option<PathBuf>,
}

/// `[owa]`: Outlook on the web. Exchange's forms-based logon timeouts are the registry values
/// `PrivateTimeout` / `PublicTimeout` of `HKLM\SOFTWARE\Microsoft\ExchangeServer\v15\MSExchange OWA`
/// (minutes, default 480 and 15; allowed 1..=43200).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owa {
    /// Directory with a copy of the OWA client files from the administrator's own Exchange installation
    /// (`<install>/V15/ClientAccess/Owa`, the folder holding `prem/<version>/`). exmail does not ship them;
    /// without this setting the client files answer 404 and only logon, `sessiondata.ashx` and `service.svc` work.
    #[serde(default)]
    pub client_dir: Option<PathBuf>,
    /// Forms-based authentication (the Exchange default for `/owa`): a 401 on a page request becomes a redirect to
    /// the logon form. False keeps plain HTTP Basic.
    #[serde(default = "default_true")]
    pub forms: bool,
    /// `PrivateTimeout`: minutes of inactivity before a "private computer" session ends.
    #[serde(default = "default_private_timeout")]
    pub private_timeout_minutes: u32,
    /// `PublicTimeout`: the same for a public computer.
    #[serde(default = "default_public_timeout")]
    pub public_timeout_minutes: u32,
}

fn default_private_timeout() -> u32 {
    480
}
fn default_public_timeout() -> u32 {
    15
}

impl Default for Owa {
    fn default() -> Self {
        Self { client_dir: None, forms: true, private_timeout_minutes: 480, public_timeout_minutes: 15 }
    }
}

impl Owa {
    fn validate(&self) -> Result<(), String> {
        for (name, v) in [("private_timeout_minutes", self.private_timeout_minutes), ("public_timeout_minutes", self.public_timeout_minutes)] {
            if !(1..=43200).contains(&v) {
                return Err(format!("[owa] {name} must be between 1 and 43200"));
            }
        }
        Ok(())
    }
}

/// A DNS server address; the port defaults to 53 (`192.0.2.53`, `192.0.2.53:5353`, `[2001:db8::53]:53`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsServer(pub SocketAddr);

impl<'de> Deserialize<'de> for DnsServer {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        if let Ok(a) = s.parse::<SocketAddr>() {
            return Ok(DnsServer(a));
        }
        s.trim_matches(['[', ']']).parse::<IpAddr>().map(|ip| DnsServer(SocketAddr::new(ip, 53))).map_err(|_| {
            serde::de::Error::custom(format!("[dns] server {s:?} is not an IP address (optionally with :port)"))
        })
    }
}

/// `[dns]`: the transport DNS settings of `Set-TransportService`. While `external_dns_adapter_enabled` is true the
/// system resolver (`/etc/resolv.conf`) plays the part of the network adapter's DNS server list; when it is false
/// `external_dns_servers` are used (and the system resolver again if that list is empty).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dns {
    /// `ExternalDNSAdapterEnabled`: true (default) uses the system's DNS servers, false `external_dns_servers`.
    #[serde(default = "default_true")]
    pub external_dns_adapter_enabled: bool,
    /// `ExternalDNSServers`.
    #[serde(default)]
    pub external_dns_servers: Vec<DnsServer>,
    /// `ExternalDNSProtocolOption`: `Any` (UDP, TCP for truncated answers), `UseUdpOnly` or `UseTcpOnly`.
    #[serde(default)]
    pub external_dns_protocol_option: DnsProtocolOption,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum DnsProtocolOption {
    #[default]
    Any,
    UseUdpOnly,
    UseTcpOnly,
}

impl Default for Dns {
    fn default() -> Self {
        Self { external_dns_adapter_enabled: true, external_dns_servers: Vec::new(), external_dns_protocol_option: DnsProtocolOption::Any }
    }
}

impl Dns {
    /// The servers to query instead of the system's, if any.
    pub fn servers(&self) -> &[DnsServer] {
        if self.external_dns_adapter_enabled { &[] } else { &self.external_dns_servers }
    }
}

fn default_true() -> bool {
    true
}

/// Listener names that may appear in `[proxy] proxy_protocol` (the TCP mail listeners).
pub const PROXY_PROTOCOL_LISTENERS: &[&str] = &["smtp", "submission", "submissions", "imap", "imaps", "pop3", "pop3s"];

/// An IPv4 or IPv6 network in CIDR notation (`10.0.1.0/24`, `fd00::/8`); a bare address means one host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// True when `ip` is inside the network. IPv4-mapped IPv6 addresses (`::ffff:10.0.0.5`, as seen on
    /// dual-stack sockets) count as their IPv4 address; other mixed families never match.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(n), IpAddr::V4(a)) => mask_eq(u32::from(n).into(), u32::from(a).into(), self.prefix, 32),
            (IpAddr::V6(n), IpAddr::V6(a)) => mask_eq(u128::from(n), u128::from(a), self.prefix, 128),
            _ => false,
        }
    }
}

impl Cidr {
    /// First and last address of the network.
    pub fn bounds(&self) -> (IpAddr, IpAddr) {
        match self.addr {
            IpAddr::V4(n) => {
                let base = u32::from(n);
                let host = if self.prefix >= 32 { 0 } else { u32::MAX >> self.prefix };
                (IpAddr::V4(base.into()), IpAddr::V4((base | host).into()))
            }
            IpAddr::V6(n) => {
                let base = u128::from(n);
                let host = if self.prefix >= 128 { 0 } else { u128::MAX >> self.prefix };
                (IpAddr::V6(base.into()), IpAddr::V6((base | host).into()))
            }
        }
    }
}

fn mask_eq(net: u128, ip: u128, prefix: u8, bits: u32) -> bool {
    let prefix = u32::from(prefix);
    if prefix == 0 {
        return true;
    }
    let shift = bits - prefix;
    (net >> shift) == (ip >> shift)
}

impl std::str::FromStr for Cidr {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let (a, p) = s.split_once('/').map_or((s, None), |(a, p)| (a, Some(p)));
        let parsed: IpAddr = a.parse().map_err(|_| format!("{s:?} is not an IPv4/IPv6 address or CIDR network"))?;
        // An IPv4-mapped IPv6 network ("::ffff:10.0.0.0/104") is kept as the IPv4 network it stands for.
        let (addr, offset) = match (parsed, parsed.to_canonical()) {
            (IpAddr::V6(_), v4 @ IpAddr::V4(_)) => (v4, 96),
            (orig, _) => (orig, 0),
        };
        let max: u8 = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            None => max,
            Some(p) => {
                let n: u8 = p.parse().map_err(|_| format!("{s:?}: bad prefix length {p:?}"))?;
                n.checked_sub(offset).filter(|n| *n <= max).ok_or_else(|| format!("{s:?}: prefix length out of range"))?
            }
        };
        let host_bits = match addr {
            IpAddr::V4(a) => prefix < 32 && (u32::from(a) << prefix) != 0,
            IpAddr::V6(a) => prefix < 128 && (u128::from(a) << prefix) != 0,
        };
        if host_bits {
            return Err(format!("{s:?} has host bits set below /{prefix}; write the network address"));
        }
        Ok(Cidr { addr, prefix })
    }
}

impl std::fmt::Display for Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl<'de> Deserialize<'de> for Cidr {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// `[proxy]`: reverse proxy support.
///
/// * `trusted`: addresses of the proxies. A TCP peer in this list may tell exmail the real client address
///   (HTTP `X-Forwarded-For` / `X-Forwarded-Proto`, PROXY protocol). Everyone else's headers are ignored.
/// * `proxy_protocol`: mail listeners (`smtp`, `submission`, `submissions`, `imap`, `imaps`, `pop3`, `pop3s`)
///   that expect a HAProxy PROXY protocol v1/v2 header first, and only from a trusted peer.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proxy {
    #[serde(default)]
    pub trusted: Vec<Cidr>,
    #[serde(default)]
    pub proxy_protocol: Vec<String>,
}

impl Proxy {
    pub fn is_trusted(&self, ip: IpAddr) -> bool {
        self.trusted.iter().any(|c| c.contains(ip))
    }

    /// True when the listener called `name` (`smtp`, `imaps`, ...) must be preceded by a PROXY header.
    pub fn uses_proxy_protocol(&self, name: &str) -> bool {
        self.proxy_protocol.iter().any(|n| n == name)
    }

    pub fn validate(&self) -> Result<(), String> {
        for n in &self.proxy_protocol {
            if !PROXY_PROTOCOL_LISTENERS.contains(&n.as_str()) {
                let hint = if n == "http" || n == "https" {
                    " (HTTP listeners take X-Forwarded-For from trusted proxies instead; no PROXY header)"
                } else {
                    ""
                };
                return Err(format!(
                    "[proxy] proxy_protocol: unknown listener {n:?}{hint}; use any of {}",
                    PROXY_PROTOCOL_LISTENERS.join(", ")
                ));
            }
        }
        if !self.proxy_protocol.is_empty() && self.trusted.is_empty() {
            return Err("[proxy] proxy_protocol needs at least one address in trusted (the proxy that sends the header)".into());
        }
        Ok(())
    }
}

/// Where a mailbox password is checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthSource {
    /// Argon2 hash in the mailbox database (`user passwd`).
    #[default]
    Local,
    /// Bind against Active Directory / LDAP with the presented password.
    Ldap,
}

impl AuthSource {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthSource::Local => "local",
            AuthSource::Ldap => "ldap",
        }
    }
}

/// `[ldap]`: password checking against Active Directory. See `docs/active-directory.md`.
///
/// Exactly one way of finding the identity to bind as must be configured:
/// * direct bind: `login_template` (UPN `{user}@contoso.com` or `CONTOSO\\{user}`), or
/// * search then bind: `bind_dn` + `bind_password_file` + `base_dn` (+ optional `filter`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ldap {
    /// Domain controllers, tried in order (failover). `ldaps://host[:636]` is TLS from the first byte;
    /// `ldap://host[:389]` uses StartTLS (required) unless `allow_plaintext` is set.
    pub urls: Vec<String>,
    /// Global catalog servers, for `[ldap.sync]` to search the whole forest for a user it does not find in the
    /// user's domain. Default: the hosts of `urls` on port 3268 (`ldap://`) or 3269 (`ldaps://`). Same TLS and trust
    /// settings.
    #[serde(default)]
    pub gc_urls: Vec<String>,
    /// PEM file with the CA certificate(s) that signed the domain controllers' certificates (the domain's
    /// enterprise CA). Without it the operating system's trust store is used.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    /// LAB ONLY: do not verify the domain controller's certificate. Logged loudly at startup.
    #[serde(default)]
    pub insecure_skip_verify: bool,
    /// LAB ONLY: allow `ldap://` without StartTLS, which sends passwords unencrypted. Logged loudly at startup.
    #[serde(default)]
    pub allow_plaintext: bool,

    /// Direct bind: the name to bind as. `{user}` is the local part of the mailbox's primary address,
    /// `{address}` the whole address. Examples: `{user}@contoso.com`, `CONTOSO\\{user}`, `{address}`.
    #[serde(default)]
    pub login_template: Option<String>,
    /// Search then bind: DN of a read-only service account that may search `base_dn`.
    #[serde(default)]
    pub bind_dn: Option<String>,
    /// File holding the service account's password (first line; keep it mode 0600).
    #[serde(default)]
    pub bind_password_file: Option<PathBuf>,
    /// Search base, e.g. `DC=contoso,DC=com`.
    #[serde(default)]
    pub base_dn: Option<String>,
    /// Search filter; `{user}` and `{address}` are filled in (LDAP-escaped). Must match exactly one user.
    /// Default: mail, userPrincipalName, proxyAddresses (`smtp:`) or sAMAccountName.
    #[serde(default)]
    pub filter: Option<String>,

    /// Authentication source for mailboxes without a per-user setting (`user auth`): `local` (default)
    /// or `ldap`.
    #[serde(default)]
    pub default_auth: AuthSource,
    /// Seconds to wait for a TCP/TLS connection to a domain controller.
    #[serde(default = "default_ldap_connect_timeout")]
    pub connect_timeout_secs: u64,
    /// Seconds to wait for each LDAP operation (bind, search).
    #[serde(default = "default_ldap_op_timeout")]
    pub timeout_secs: u64,
    /// How long a verified AD login is remembered so that mail clients do not hit the domain controller
    /// on every request; 0 disables the cache. An AD password change (or disabling/locking the account)
    /// can take up to this long to affect a client that keeps presenting the old password.
    #[serde(default = "default_ldap_cache_ttl")]
    pub cache_ttl_secs: u64,
    /// Idle connections kept for the service account's searches (search then bind).
    #[serde(default = "default_ldap_pool")]
    pub search_pool_size: usize,
    /// `[ldap.sync]`: reads distribution groups, their members and user attributes from AD. See `docs/active-directory.md`.
    #[serde(default)]
    pub sync: Option<LdapSync>,
}

/// What `[ldap.sync]` may do with mailboxes AD knows and exmail does not.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CreateMailboxes {
    /// Never create a mailbox (default).
    #[default]
    Off,
    /// One mailbox per synchronised AD user whose primary address is in one of `domains`.
    All,
    /// Only for users that are (direct) members of this AD group (DN).
    Group(String),
}

impl<'de> Deserialize<'de> for CreateMailboxes {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let s = String::deserialize(d)?;
        match s.trim() {
            "off" => Ok(Self::Off),
            "all" => Ok(Self::All),
            other => match other.strip_prefix("group:") {
                Some(dn) if !dn.trim().is_empty() => Ok(Self::Group(dn.trim().to_owned())),
                _ => Err(D::Error::custom("create_mailboxes must be off, all or group:<DN>")),
            },
        }
    }
}

/// `[ldap.sync]`: periodic read of Active Directory into the directory (groups, members, user attributes).
/// Needs the search-then-bind settings of `[ldap]` (a service account that may read the directory).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LdapSync {
    /// Run the background job in the server. `exmail directory sync` works regardless.
    #[serde(default)]
    pub enabled: bool,
    /// Seconds between runs (at least 60).
    #[serde(default = "default_sync_interval")]
    pub interval_secs: u64,
    /// Search base of the synchronisation; default: `[ldap] base_dn`.
    #[serde(default)]
    pub base_dn: Option<String>,
    /// Which users to read. Default: `(&(objectCategory=person)(objectClass=user))`.
    #[serde(default)]
    pub user_filter: Option<String>,
    /// Which groups to read. Default: mail-enabled groups `(&(objectClass=group)(mail=*))`; with `sync_security_groups`
    /// every group.
    #[serde(default)]
    pub group_filter: Option<String>,
    /// `off` (default), `all` or `group:<DN>`.
    #[serde(default)]
    pub create_mailboxes: CreateMailboxes,
    /// Also synchronise security groups that have no mail address.
    #[serde(default)]
    pub sync_security_groups: bool,
    /// Take over an exmail mailbox that has the same address as an AD user (record its AD identity, then keep its
    /// display name and AD attributes current). Without it only mailboxes created by the sync are followed.
    #[serde(default = "default_true")]
    pub adopt_existing: bool,
    /// exmail attribute name -> LDAP attribute, added to (or replacing) the built-in map; an empty value drops an entry.
    #[serde(default)]
    pub attribute_map: std::collections::BTreeMap<String, String>,
    /// Entries per page of the paged search (AD's own limit is 1000).
    #[serde(default = "default_sync_page")]
    pub page_size: i32,
}

fn default_sync_interval() -> u64 {
    900
}
fn default_sync_page() -> i32 {
    500
}
impl LdapSync {
    pub fn validate(&self) -> Result<(), String> {
        if self.interval_secs < 60 {
            return Err("[ldap.sync] interval_secs must be at least 60".into());
        }
        if !(10..=1000).contains(&self.page_size) {
            return Err("[ldap.sync] page_size must be between 10 and 1000".into());
        }
        for (name, f) in [("user_filter", &self.user_filter), ("group_filter", &self.group_filter)] {
            if let Some(f) = f
                && !(f.starts_with('(') && f.ends_with(')'))
            {
                return Err(format!("[ldap.sync] {name} must be a parenthesised LDAP filter"));
            }
        }
        for (k, v) in &self.attribute_map {
            if k.is_empty() || k.len() > 64 || !k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')) {
                return Err(format!("[ldap.sync] attribute_map key {k:?}: use lower-case letters, digits, _ - ."));
            }
            if v.len() > 128 || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') {
                return Err(format!("[ldap.sync] attribute_map {k}: {v:?} is not an LDAP attribute name"));
            }
        }
        Ok(())
    }
}

fn default_ldap_connect_timeout() -> u64 {
    5
}
fn default_ldap_op_timeout() -> u64 {
    10
}
fn default_ldap_cache_ttl() -> u64 {
    600
}
fn default_ldap_pool() -> usize {
    2
}

/// Default search filter for search-then-bind.
pub const DEFAULT_LDAP_FILTER: &str = "(&(objectClass=user)(objectCategory=person)(|(mail={address})(userPrincipalName={address})(proxyAddresses=smtp:{address})(sAMAccountName={user})))";

impl Ldap {
    /// True when the identity is found by searching (service account), false for a direct bind.
    pub fn searches(&self) -> bool {
        self.login_template.is_none()
    }

    /// Checks the combination of options; the message names the offending option.
    pub fn validate(&self) -> Result<(), String> {
        if self.urls.is_empty() {
            return Err("[ldap] urls must list at least one ldaps:// or ldap:// URL".into());
        }
        for u in self.urls.iter().chain(&self.gc_urls) {
            let rest = u
                .strip_prefix("ldaps://")
                .or_else(|| u.strip_prefix("ldap://"))
                .ok_or_else(|| format!("[ldap] url {u:?} must start with ldaps:// or ldap://"))?;
            let host = rest.trim_end_matches('/');
            if host.is_empty() || host.contains(['/', '?', ' ']) {
                return Err(format!("[ldap] url {u:?} must be scheme://host[:port] only"));
            }
        }
        let search = self.bind_dn.is_some()
            || self.base_dn.is_some()
            || self.bind_password_file.is_some()
            || self.filter.is_some();
        match (&self.login_template, search) {
            (Some(_), true) => {
                return Err("[ldap] login_template (direct bind) cannot be combined with bind_dn/base_dn/filter (search then bind)".into());
            }
            (None, false) => {
                return Err("[ldap] needs login_template (direct bind) or bind_dn + bind_password_file + base_dn (search then bind)".into());
            }
            (Some(t), false) => {
                if !t.contains("{user}") && !t.contains("{address}") {
                    return Err("[ldap] login_template must contain {user} or {address}".into());
                }
            }
            (None, true) => {
                if self.bind_dn.as_deref().is_none_or(str::is_empty)
                    || self.base_dn.as_deref().is_none_or(str::is_empty)
                    || self.bind_password_file.is_none()
                {
                    return Err("[ldap] search then bind needs bind_dn, bind_password_file and base_dn".into());
                }
                if let Some(f) = &self.filter
                    && !(f.starts_with('(') && f.ends_with(')'))
                {
                    return Err("[ldap] filter must be a parenthesised LDAP filter".into());
                }
            }
        }
        if self.connect_timeout_secs == 0 || self.timeout_secs == 0 {
            return Err("[ldap] connect_timeout_secs and timeout_secs must be at least 1".into());
        }
        if let Some(sync) = &self.sync {
            sync.validate()?;
            if !self.searches() {
                return Err("[ldap.sync] needs the service account of search then bind (bind_dn, bind_password_file, base_dn), not login_template".into());
            }
        }
        Ok(())
    }
}

/// How message files are stored.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    /// Compress new message files: "none" (default; let the filesystem do it, e.g. ZFS `compression=zstd`)
    /// or "zstd". Can be changed at any time: existing files are read either way.
    #[serde(default)]
    pub compression: CompressionSetting,
    /// zstd level, 1 (fastest) to 19 (smallest). Default 3.
    #[serde(default = "default_zstd_level")]
    pub zstd_level: i32,
    /// Durability of committed mail: "full" (default) or "normal". With "full" a message the server has
    /// acknowledged (SMTP 250, a saved draft) survives a power loss: the database log and the message file
    /// are fsynced before the acknowledgement. "normal" skips the per-commit fsync of the database log (the
    /// last few transactions can be lost in a power loss, never corrupted) and message files are not
    /// fsynced; it is faster on slow disks.
    #[serde(default)]
    pub synchronous: SynchronousSetting,
    /// Turn off the periodic purge of expired Recoverable Items (the Managed Folder Assistant's
    /// `DumpsterExpirationEnforcer` and the Calendar Logging expiration). Default false: the purge runs.
    #[serde(default)]
    pub disable_recoverable_items_purge: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SynchronousSetting {
    #[default]
    Full,
    Normal,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompressionSetting {
    #[default]
    None,
    Zstd,
}

fn default_zstd_level() -> i32 {
    3
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub cert: PathBuf,
    pub key: PathBuf,
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("/var/lib/exmail")
}

/// Listener addresses. A listener set to `None` is disabled.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listen {
    /// HTTPS front end serving Autodiscover, EWS, ActiveSync, MAPI/HTTP, OAB.
    pub https: Option<SocketAddr>,
    /// Plain-HTTP front end, for running behind a TLS-terminating proxy or for testing.
    pub http: Option<SocketAddr>,
    /// SMTP for inbound mail from other servers (Exchange "Default Frontend": 25).
    pub smtp: Option<SocketAddr>,
    /// Authenticated client submission with STARTTLS (Exchange "Client Frontend": 587).
    pub submission: Option<SocketAddr>,
    /// Authenticated client submission over implicit TLS (RFC 8314: 465). Exchange uses 465 for
    /// server-to-server proxying instead; clients today expect implicit-TLS submission there.
    pub submissions: Option<SocketAddr>,
    /// IMAP4 with STARTTLS (143) and over implicit TLS (993).
    pub imap: Option<SocketAddr>,
    pub imaps: Option<SocketAddr>,
    /// POP3 with STLS (110) and over implicit TLS (995).
    pub pop3: Option<SocketAddr>,
    pub pop3s: Option<SocketAddr>,
}

impl Default for Listen {
    fn default() -> Self {
        Self {
            https: Some(([0, 0, 0, 0], 443).into()),
            http: None,
            smtp: None,
            submission: None,
            submissions: None,
            imap: None,
            imaps: None,
            pop3: None,
            pop3s: None,
        }
    }
}

// ------------------------------------------------------------------------------------------ [antispam]

/// `[antispam]`: the anti-spam transport agents of an Exchange Mailbox server. The agents are not installed
/// by default (`Install-AntiSpamAgents.ps1` was not run); `enabled = true` installs them. Every sub-table is the
/// object of the cmdlet named in its comment, with the property names in snake_case and the cmdlet's defaults.
/// Details: `docs/antispam.md`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Antispam {
    /// Install-AntiSpamAgents.ps1 was run.
    pub enabled: bool,
    /// `Set-OrganizationConfig -SCLJunkThreshold`: mail with a higher SCL goes to the Junk Email folder.
    pub scl_junk_threshold: i32,
    /// `Get/Set-IPAllowListConfig`, `Add-IPAllowListEntry`.
    pub ip_allow_list: IpAllowList,
    /// `Get/Set-IPBlockListConfig`, `Add-IPBlockListEntry`.
    pub ip_block_list: IpBlockList,
    /// `Get/Set-IPBlockListProvidersConfig`.
    pub ip_block_list_providers: IpBlockListProviders,
    /// `Add-IPBlockListProvider` (at most 25 are queried).
    pub block_list_providers: Vec<BlockListProvider>,
    /// `Get/Set-RecipientFilterConfig`.
    pub recipient_filter: RecipientFilter,
    /// `Get/Set-SenderFilterConfig`.
    pub sender_filter: SenderFilter,
    /// `Get/Set-SenderIdConfig`.
    pub sender_id: SenderId,
    /// `Get/Set-ContentFilterConfig`, `Add-ContentFilterPhrase`.
    pub content_filter: ContentFilter,
}

impl Default for Antispam {
    fn default() -> Self {
        Self {
            enabled: false,
            scl_junk_threshold: 4,
            ip_allow_list: IpAllowList::default(),
            ip_block_list: IpBlockList::default(),
            ip_block_list_providers: IpBlockListProviders::default(),
            block_list_providers: Vec::new(),
            recipient_filter: RecipientFilter::default(),
            sender_filter: SenderFilter::default(),
            sender_id: SenderId::default(),
            content_filter: ContentFilter::default(),
        }
    }
}

/// Which mail an agent looks at: `MessageHygieneAgentConfig` `AgentsFlags` (Enabled and ExternalMailEnabled on,
/// InternalMailEnabled off).
macro_rules! agent_flags {
    ($name:ident { $($(#[$m:meta])* $f:ident : $t:ty = $d:expr),* $(,)? }) => {
        #[derive(Debug, Clone, Deserialize)]
        #[serde(deny_unknown_fields, default)]
        pub struct $name {
            pub enabled: bool,
            pub external_mail_enabled: bool,
            pub internal_mail_enabled: bool,
            $($(#[$m])* pub $f: $t,)*
        }
        impl Default for $name {
            fn default() -> Self {
                Self { enabled: true, external_mail_enabled: true, internal_mail_enabled: false, $($f: $d,)* }
            }
        }
    };
}

/// `Add-IPAllowListEntry` / `Add-IPBlockListEntry`: exactly one of `ip_address` or `ip_range` (`a.b.c.d-e.f.g.h`
/// or CIDR); `expiration_time` (RFC 3339, default never) ends the entry.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpEntry {
    pub ip_address: Option<IpAddr>,
    pub ip_range: Option<String>,
    pub expiration_time: Option<String>,
    #[serde(default)]
    pub comment: String,
}

impl IpEntry {
    /// First and last address of the entry.
    pub fn range(&self) -> Result<(IpAddr, IpAddr), String> {
        match (&self.ip_address, &self.ip_range) {
            (Some(a), None) => Ok((*a, *a)),
            (None, Some(r)) => parse_ip_range(r),
            _ => Err("an IP list entry needs exactly one of ip_address and ip_range".into()),
        }
    }

    /// Expiry as Unix seconds (`None`: never expires).
    pub fn expires_at(&self) -> Result<Option<i64>, String> {
        self.expiration_time.as_deref().map(parse_rfc3339).transpose()
    }
}

fn parse_ip_range(r: &str) -> Result<(IpAddr, IpAddr), String> {
    let r = r.trim();
    if let Some((a, b)) = r.split_once('-') {
        let (a, b): (IpAddr, IpAddr) = (
            a.trim().parse().map_err(|_| format!("{r:?} is not an IP range"))?,
            b.trim().parse().map_err(|_| format!("{r:?} is not an IP range"))?,
        );
        if a.is_ipv4() != b.is_ipv4() || a > b {
            return Err(format!("{r:?} is not an ascending range of one address family"));
        }
        return Ok((a, b));
    }
    if r.contains('/') {
        let c: Cidr = r.parse()?;
        return Ok(c.bounds());
    }
    let a: IpAddr = r.parse().map_err(|_| format!("{r:?} is not an IP address, range or CIDR network"))?;
    Ok((a, a))
}

/// `YYYY-MM-DD` or `YYYY-MM-DDTHH:MM:SS[.fff](Z|+hh:mm)` to Unix seconds (UTC when no offset is given).
pub fn parse_rfc3339(s: &str) -> Result<i64, String> {
    let bad = || format!("{s:?} is not a date/time (YYYY-MM-DDTHH:MM:SSZ)");
    let s = s.trim();
    let (date, rest) = s.split_once(['T', ' ']).map_or((s, ""), |(d, r)| (d, r));
    let mut d = date.split('-').map(|x| x.parse::<i64>());
    let (Some(Ok(y)), Some(Ok(m)), Some(Ok(day)), None) = (d.next(), d.next(), d.next(), d.next()) else { return Err(bad()) };
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return Err(bad());
    }
    let (mut secs, mut offset) = (0i64, 0i64);
    if !rest.is_empty() {
        let (time, off) = match rest.find(['Z', 'z', '+', '-']) {
            Some(i) => rest.split_at(i),
            None => (rest, ""),
        };
        let mut t = time.split(':');
        let h: i64 = t.next().and_then(|x| x.parse().ok()).ok_or_else(bad)?;
        let mi: i64 = t.next().and_then(|x| x.parse().ok()).ok_or_else(bad)?;
        let se: i64 = t.next().map_or(Ok(0), |x| x.split('.').next().unwrap_or("0").parse().map_err(|_| bad()))?;
        if h > 23 || mi > 59 || se > 60 {
            return Err(bad());
        }
        secs = h * 3600 + mi * 60 + se;
        if let Some(sign) = off.chars().next().filter(|c| matches!(c, '+' | '-')) {
            let (oh, om) = off[1..].split_once(':').ok_or_else(bad)?;
            let o = oh.parse::<i64>().map_err(|_| bad())? * 3600 + om.parse::<i64>().map_err(|_| bad())? * 60;
            offset = if sign == '+' { o } else { -o };
        }
    }
    // Days from civil (Howard Hinnant).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Ok(days * 86400 + secs - offset)
}

agent_flags!(IpAllowList {
    /// `Add-IPAllowListEntry`.
    entries: Vec<IpEntry> = Vec::new(),
});

agent_flags!(IpBlockList {
    /// `MachineEntryRejectionResponse` (`{0}` is the client address).
    machine_entry_rejection_response: String =
        "External client with IP address {0} does not have permissions to submit to this server. Visit http://support.microsoft.com/kb/928123 for more information.".into(),
    /// `StaticEntryRejectionResponse` (`{0}` is the client address).
    static_entry_rejection_response: String = "External client with IP address {0} does not have permissions to submit to this server.".into(),
    /// `Add-IPBlockListEntry`.
    entries: Vec<IpEntry> = Vec::new(),
});

agent_flags!(IpBlockListProviders {
    /// `BypassedRecipients`: mail to these addresses is not checked against the providers.
    bypassed_recipients: Vec<String> = Vec::new(),
});

/// `Add-IPBlockListProvider`: a DNS block list. `lookup_domain` is queried as `<reversed IPv4>.<lookup_domain>`;
/// without any of the three match options (`any_match`, `bitmask_match`, `ip_addresses_match`) nothing matches.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockListProvider {
    pub name: String,
    pub lookup_domain: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub any_match: bool,
    /// An address such as `0.0.0.2`; matches when an answer shares a set bit with it, compared byte by byte (so a
    /// mask byte of 127 matches any answer byte of 127).
    pub bitmask_match: Option<IpAddr>,
    #[serde(default)]
    pub ip_addresses_match: Vec<IpAddr>,
    /// Smaller is queried first (default last).
    #[serde(default = "default_provider_priority")]
    pub priority: i32,
    /// Text of the 550 5.7.107 answer; `{0}` is the client address, `{1}` the provider name, `{2}` the lookup
    /// domain. Empty: "Recipient not on bypass list, your IP has been found on a block list".
    #[serde(default)]
    pub rejection_response: String,
}

fn default_provider_priority() -> i32 {
    i32::MAX
}

agent_flags!(RecipientFilter {
    /// `BlockedRecipients`.
    blocked_recipients: Vec<String> = Vec::new(),
    /// `RecipientValidationEnabled`: unknown recipients of accepted domains are refused at RCPT TO.
    recipient_validation_enabled: bool = true,
    /// `BlockListEnabled`.
    block_list_enabled: bool = true,
});

/// `BlockedSenderAction`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum BlockedSenderAction {
    #[default]
    Reject,
    StampStatus,
}

/// `RecipientBlockedSenderAction`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum RecipientBlockedSenderAction {
    #[default]
    Reject,
    Delete,
}

agent_flags!(SenderFilter {
    blocked_senders: Vec<String> = Vec::new(),
    /// `BlockedDomains`: exactly these domains.
    blocked_domains: Vec<String> = Vec::new(),
    /// `BlockedDomainAndSubdomains`.
    blocked_domain_and_subdomains: Vec<String> = Vec::new(),
    action: BlockedSenderAction = BlockedSenderAction::Reject,
    /// `BlankSenderBlockingEnabled`.
    blank_sender_blocking_enabled: bool = true,
    recipient_blocked_sender_action: RecipientBlockedSenderAction = RecipientBlockedSenderAction::Reject,
});

/// `SenderIdAction`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum SenderIdAction {
    #[default]
    StampStatus,
    Reject,
    Delete,
}

agent_flags!(SenderId {
    spoofed_domain_action: SenderIdAction = SenderIdAction::StampStatus,
    temp_error_action: SenderIdAction = SenderIdAction::StampStatus,
    bypassed_recipients: Vec<String> = Vec::new(),
    bypassed_sender_domains: Vec<String> = Vec::new(),
});

/// `Add-ContentFilterPhrase -Influence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum PhraseInfluence {
    GoodWord,
    BadWord,
}

/// A custom word or phrase (`Add-ContentFilterPhrase`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentFilterPhrase {
    pub phrase: String,
    pub influence: PhraseInfluence,
}

agent_flags!(ContentFilter {
    bypassed_recipients: Vec<String> = Vec::new(),
    bypassed_senders: Vec<String> = Vec::new(),
    /// `BypassedSenderDomains` (`contoso.com`, or `*.contoso.com` for the domain and its subdomains).
    bypassed_sender_domains: Vec<String> = Vec::new(),
    scl_delete_threshold: i32 = 9,
    scl_delete_enabled: bool = false,
    scl_reject_threshold: i32 = 7,
    scl_reject_enabled: bool = true,
    scl_quarantine_threshold: i32 = 9,
    scl_quarantine_enabled: bool = false,
    /// `QuarantineMailbox`: SMTP address of the mailbox that receives quarantined mail.
    quarantine_mailbox: Option<String> = None,
    rejection_response: String = "Message rejected as spam by Content Filtering.".into(),
    /// `Add-ContentFilterPhrase`.
    phrases: Vec<ContentFilterPhrase> = Vec::new(),
});

impl Antispam {
    fn validate(&self) -> Result<(), String> {
        if !(0..=9).contains(&self.scl_junk_threshold) {
            return Err("[antispam] scl_junk_threshold must be between 0 and 9".into());
        }
        for (list, entries) in [("ip_allow_list", &self.ip_allow_list.entries), ("ip_block_list", &self.ip_block_list.entries)] {
            for e in entries {
                e.range().map_err(|m| format!("[antispam.{list}] {m}"))?;
                e.expires_at().map_err(|m| format!("[antispam.{list}] expiration_time: {m}"))?;
            }
        }
        if self.block_list_providers.len() > 25 {
            return Err("[antispam] at most 25 block_list_providers are supported".into());
        }
        for p in &self.block_list_providers {
            if p.name.is_empty() || p.lookup_domain.is_empty() || p.lookup_domain.contains(char::is_whitespace) {
                return Err(format!("[[antispam.block_list_providers]] {:?} needs a name and a lookup_domain", p.name));
            }
        }
        let c = &self.content_filter;
        for (n, t) in [("scl_delete_threshold", c.scl_delete_threshold), ("scl_reject_threshold", c.scl_reject_threshold), ("scl_quarantine_threshold", c.scl_quarantine_threshold)] {
            if !(0..=9).contains(&t) {
                return Err(format!("[antispam.content_filter] {n} must be between 0 and 9"));
            }
        }
        if c.scl_quarantine_enabled && c.quarantine_mailbox.is_none() {
            return Err("[antispam.content_filter] scl_quarantine_enabled needs a quarantine_mailbox".into());
        }
        if c.phrases.iter().any(|p| p.phrase.trim().is_empty() || p.phrase.len() > 128) {
            return Err("[antispam.content_filter] a phrase must be 1 to 128 characters".into());
        }
        if c.rejection_response.is_empty() || c.rejection_response.len() > 240 || !c.rejection_response.is_ascii() {
            return Err("[antispam.content_filter] rejection_response must be 1 to 240 ASCII characters".into());
        }
        Ok(())
    }
}

// --------------------------------------------------------------------------------- names and URLs

/// A DNS name as it may stand in a DNS record or a certificate: ASCII letters, digits, `-` and `_` in
/// non-empty labels (an internationalized name in its `xn--` form).
pub fn is_dns_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|l| (1..=63).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// An absolute https URL with a host (a name or an address), an optional port and nothing that a URL cannot contain.
pub fn is_https_url(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("https://") else { return false };
    let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let (host, port) = match authority.rsplit_once(':') {
        // The colons of an IPv6 address stand inside the brackets.
        Some((h, p)) if !p.ends_with(']') => (h, Some(p)),
        _ => (authority, None),
    };
    let host = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => is_dns_name(host),
    };
    host && port.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|p| p > 0))
        && s.len() <= 2000
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~:/?@!$&'()*+,;=%".contains(&b))
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        use serde::de::Error;
        let c: Self = toml::from_str(text)?;
        if let Some(l) = &c.ldap {
            l.validate().map_err(toml::de::Error::custom)?;
        }
        c.proxy.validate().map_err(toml::de::Error::custom)?;
        c.antispam.validate().map_err(toml::de::Error::custom)?;
        c.owa.validate().map_err(toml::de::Error::custom)?;
        c.webmail.validate().map_err(toml::de::Error::custom)?;
        if let Some(o) = &c.oidc {
            o.validate().map_err(toml::de::Error::custom)?;
        }
        if c.webmail.oidc && c.oidc.is_none() {
            return Err(toml::de::Error::custom("[webmail] oidc = true needs the [oidc] section"));
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_defaults_and_zstd() {
        let c = Config::from_toml("hostname = \"h\"").unwrap();
        assert_eq!(c.storage.compression, CompressionSetting::None);
        let c = Config::from_toml("hostname = \"h\"\n[storage]\ncompression = \"zstd\"\nzstd_level = 9").unwrap();
        assert_eq!((c.storage.compression, c.storage.zstd_level), (CompressionSetting::Zstd, 9));
        assert!(Config::from_toml("hostname = \"h\"\n[storage]\ncompression = \"lz4\"").is_err());
        assert_eq!(c.storage.synchronous, SynchronousSetting::Full);
        let c = Config::from_toml("hostname = \"h\"\n[storage]\nsynchronous = \"normal\"").unwrap();
        assert_eq!(c.storage.synchronous, SynchronousSetting::Normal);
        let e = Config::from_toml("hostname = \"h\"\n[storage]\nsynchronous = \"off\"").unwrap_err().to_string();
        assert!(e.contains("synchronous") || e.contains("full"), "{e}");
    }

    fn parse(extra: &str) -> Result<Config, toml::de::Error> {
        Config::from_toml(&format!("hostname = \"h\"\n{extra}"))
    }

    #[test]
    fn ldap_absent_by_default() {
        assert!(parse("").unwrap().ldap.is_none());
    }

    #[test]
    fn ldap_direct_bind() {
        let c = parse("[ldap]\nurls = [\"ldaps://dc1.contoso.com\", \"ldap://dc2.contoso.com:389\"]\nlogin_template = \"{user}@contoso.com\"\nca_file = \"/etc/exmail/ca.pem\"").unwrap();
        let l = c.ldap.unwrap();
        assert!(!l.searches());
        assert_eq!(l.default_auth, AuthSource::Local);
        assert_eq!((l.connect_timeout_secs, l.timeout_secs, l.cache_ttl_secs), (5, 10, 600));
        assert!(!l.allow_plaintext && !l.insecure_skip_verify);
    }

    #[test]
    fn ldap_search_then_bind() {
        let c = parse("[ldap]\nurls = [\"ldaps://dc1\"]\nbind_dn = \"CN=svc,DC=contoso,DC=com\"\nbind_password_file = \"/etc/exmail/ldap.pw\"\nbase_dn = \"DC=contoso,DC=com\"\ndefault_auth = \"ldap\"\ncache_ttl_secs = 0").unwrap();
        let l = c.ldap.unwrap();
        assert!(l.searches());
        assert_eq!((l.default_auth, l.cache_ttl_secs), (AuthSource::Ldap, 0));
    }

    #[test]
    fn ldap_sync_section() {
        let base = "[ldap]\nurls = [\"ldaps://dc1\"]\nbind_dn = \"CN=svc,DC=c\"\nbind_password_file = \"/x\"\nbase_dn = \"DC=c\"\n";
        let c = parse(&format!("{base}[ldap.sync]\nenabled = true\ncreate_mailboxes = \"group:CN=m,DC=c\"\n")).unwrap();
        let s = c.ldap.unwrap().sync.unwrap();
        assert!(s.enabled && s.interval_secs == 900 && s.adopt_existing && !s.sync_security_groups);
        assert_eq!(s.create_mailboxes, CreateMailboxes::Group("CN=m,DC=c".into()));
        assert_eq!(parse(&format!("{base}[ldap.sync]\n")).unwrap().ldap.unwrap().sync.unwrap().create_mailboxes, CreateMailboxes::Off);
        assert!(parse(&format!("{base}[ldap.sync]\ncreate_mailboxes = \"some\"")).is_err());
        assert!(parse(&format!("{base}[ldap.sync]\ninterval_secs = 5")).is_err());
        assert!(parse(&format!("{base}[ldap.sync]\nuser_filter = \"x\"")).is_err());
        assert!(parse(&format!("{base}[ldap.sync]\nmystery = 1")).is_err());
        assert!(parse("[ldap]\nurls = [\"ldaps://dc1\"]\nlogin_template = \"{user}\"\n[ldap.sync]\n").is_err(), "needs the service account");
    }

    #[test]
    fn ldap_rejects_bad_combinations() {
        let ok = "urls = [\"ldaps://dc1\"]\nlogin_template = \"{user}@c.com\"";
        assert!(parse(&format!("[ldap]\n{ok}")).is_ok());
        assert!(parse("[ldap]\nurls = []\nlogin_template = \"{user}\"").is_err(), "no urls");
        assert!(parse("[ldap]\nurls = [\"http://dc1\"]\nlogin_template = \"{user}\"").is_err(), "scheme");
        assert!(parse("[ldap]\nurls = [\"ldaps://dc1/dc=x\"]\nlogin_template = \"{user}\"").is_err(), "url with path");
        assert!(parse("[ldap]\nurls = [\"ldaps://dc1\"]").is_err(), "no identity source");
        assert!(parse("[ldap]\nurls = [\"ldaps://dc1\"]\nlogin_template = \"bob\"").is_err(), "no placeholder");
        assert!(parse(&format!("[ldap]\n{ok}\nbase_dn = \"DC=c\"")).is_err(), "both modes");
        assert!(parse("[ldap]\nurls = [\"ldaps://dc1\"]\nbase_dn = \"DC=c\"").is_err(), "search needs service account");
        assert!(parse(&format!("[ldap]\n{ok}\ntimeout_secs = 0")).is_err());
        assert!(parse(&format!("[ldap]\n{ok}\nmode = \"x\"")).is_err(), "unknown field");
        assert!(parse(&format!("[ldap]\n{ok}\ndefault_auth = \"kerberos\"")).is_err());
    }

    fn cidr(s: &str) -> Cidr {
        s.parse().unwrap()
    }

    #[test]
    fn cidr_matching() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(cidr("10.0.1.0/24").contains(ip("10.0.1.77")));
        assert!(!cidr("10.0.1.0/24").contains(ip("10.0.2.1")));
        assert!(cidr("10.0.0.5").contains(ip("10.0.0.5")));
        assert!(!cidr("10.0.0.5").contains(ip("10.0.0.6")));
        assert!(cidr("0.0.0.0/0").contains(ip("203.0.113.9")));
        assert!(!cidr("0.0.0.0/0").contains(ip("::1")), "families do not mix");
        assert!(cidr("fd00::/8").contains(ip("fd12:3456::1")));
        assert!(!cidr("fd00::/8").contains(ip("fe80::1")));
        assert!(cidr("2001:db8::1/128").contains(ip("2001:db8::1")));
        assert!(cidr("::/0").contains(ip("2001:db8::1")));
        assert!(cidr("10.0.1.0/24").contains(ip("::ffff:10.0.1.9")), "IPv4-mapped peers match IPv4 networks");
        assert!(cidr("::ffff:10.0.0.5").contains(ip("10.0.0.5")));
        assert!(cidr("::ffff:10.0.0.0/104").contains(ip("10.9.9.9")));
        assert_eq!(cidr("192.168.1.128/25").to_string(), "192.168.1.128/25");
    }

    #[test]
    fn cidr_rejects_garbage() {
        for bad in ["", "10.0.0.0/33", "10.0.0.0/", "10.0.0.5/24", "foo", "10.0.0/24", "::1/129", "10.0.0.0/-1", "10.0.0.1/24/8", "fd00::1/8"] {
            assert!(bad.parse::<Cidr>().is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn dns_section() {
        let c = parse("").unwrap();
        assert!(c.dns.external_dns_adapter_enabled && c.dns.servers().is_empty());
        assert_eq!(c.dns.external_dns_protocol_option, DnsProtocolOption::Any);
        let c = parse("[dns]\nexternal_dns_adapter_enabled = false\nexternal_dns_servers = [\"192.0.2.53\", \"[2001:db8::53]:5353\", \"127.0.0.1:5300\"]\nexternal_dns_protocol_option = \"UseTcpOnly\"").unwrap();
        let s: Vec<String> = c.dns.servers().iter().map(|s| s.0.to_string()).collect();
        assert_eq!(s, ["192.0.2.53:53", "[2001:db8::53]:5353", "127.0.0.1:5300"]);
        assert_eq!(c.dns.external_dns_protocol_option, DnsProtocolOption::UseTcpOnly);
        let c = parse("[dns]\nexternal_dns_servers = [\"192.0.2.53\"]").unwrap();
        assert!(c.dns.servers().is_empty(), "adapter enabled (default): the system resolver");
        assert!(parse("[dns]\nexternal_dns_servers = [\"dns.example.com\"]").is_err());
        assert!(parse("[dns]\ntimeout_secs = 1").is_err());
        assert!(parse("[signing]\nenabled = true").is_err(), "outbound signing does not exist on-premises");
        assert!(parse("[inbound]\ncheck = true").is_err(), "no sender-policy evaluation beyond Sender ID on-premises");
    }

    #[test]
    fn antispam_defaults_are_the_cmdlet_defaults() {
        let a = parse("").unwrap().antispam;
        assert!(!a.enabled, "agents are not installed before Install-AntiSpamAgents.ps1");
        assert_eq!(a.scl_junk_threshold, 4);
        let c = &a.content_filter;
        assert_eq!((c.scl_reject_threshold, c.scl_reject_enabled), (7, true));
        assert_eq!((c.scl_delete_threshold, c.scl_delete_enabled, c.scl_quarantine_threshold, c.scl_quarantine_enabled), (9, false, 9, false));
        assert_eq!(c.rejection_response, "Message rejected as spam by Content Filtering.");
        assert!(c.enabled && c.external_mail_enabled && !c.internal_mail_enabled);
        assert!(a.sender_filter.blank_sender_blocking_enabled && a.sender_filter.action == BlockedSenderAction::Reject);
        assert!(a.recipient_filter.recipient_validation_enabled && a.recipient_filter.block_list_enabled);
        assert_eq!((a.sender_id.spoofed_domain_action, a.sender_id.temp_error_action), (SenderIdAction::StampStatus, SenderIdAction::StampStatus));
        assert!(a.ip_block_list.static_entry_rejection_response.contains("{0}"));
    }

    #[test]
    fn antispam_section_parses_and_validates() {
        let a = parse(
            "[antispam]\nenabled = true\nscl_junk_threshold = 5\n\
             [[antispam.ip_allow_list.entries]]\nip_range = \"10.0.0.0/24\"\n\
             [[antispam.ip_block_list.entries]]\nip_address = \"192.0.2.9\"\nexpiration_time = \"2030-01-01T00:00:00Z\"\n\
             [[antispam.block_list_providers]]\nname = \"p\"\nlookup_domain = \"bl.example\"\nbitmask_match = \"127.0.0.2\"\n\
             [antispam.content_filter]\nscl_quarantine_enabled = true\nquarantine_mailbox = \"q@example.com\"\n\
             [[antispam.content_filter.phrases]]\nphrase = \"x\"\ninfluence = \"BadWord\"",
        )
        .unwrap()
        .antispam;
        assert!(a.enabled && a.scl_junk_threshold == 5);
        let (lo, hi) = a.ip_allow_list.entries[0].range().unwrap();
        assert_eq!((lo.to_string(), hi.to_string()), ("10.0.0.0".into(), "10.0.0.255".into()));
        assert_eq!(a.ip_block_list.entries[0].expires_at().unwrap(), Some(1893456000));
        assert_eq!(a.block_list_providers[0].priority, i32::MAX);
        assert_eq!(a.content_filter.phrases[0].influence, PhraseInfluence::BadWord);
        for bad in [
            "[antispam]\nbogus = 1",
            "[antispam]\nscl_junk_threshold = 10",
            "[[antispam.ip_allow_list.entries]]\ncomment = \"nothing\"",
            "[[antispam.ip_allow_list.entries]]\nip_address = \"1.2.3.4\"\nip_range = \"1.2.3.0/24\"",
            "[[antispam.ip_block_list.entries]]\nip_range = \"10.0.0.9-10.0.0.1\"",
            "[[antispam.ip_block_list.entries]]\nip_address = \"1.2.3.4\"\nexpiration_time = \"soon\"",
            "[antispam.content_filter]\nscl_quarantine_enabled = true",
            "[antispam.content_filter]\nscl_reject_threshold = 12",
            "[antispam.sender_id]\nspoofed_domain_action = \"Quarantine\"",
            "[antispam.sender_filter]\naction = \"Delete\"",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn rfc3339_to_unix() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(parse_rfc3339("2026-12-05").unwrap(), 1796428800);
        assert_eq!(parse_rfc3339("2026-12-05T01:00:00+01:00").unwrap(), 1796428800);
        assert!(parse_rfc3339("2026-13-05").is_err());
    }

    #[test]
    fn proxy_section() {
        let c = parse("").unwrap();
        assert!(c.proxy.trusted.is_empty() && !c.proxy.is_trusted("127.0.0.1".parse().unwrap()));
        let c = parse("[proxy]\ntrusted = [\"10.0.0.5\", \"10.0.1.0/24\", \"fd00::/8\"]\nproxy_protocol = [\"smtp\", \"imaps\"]").unwrap();
        assert!(c.proxy.is_trusted("10.0.1.200".parse().unwrap()) && !c.proxy.is_trusted("10.0.2.1".parse().unwrap()));
        assert!(c.proxy.uses_proxy_protocol("imaps") && !c.proxy.uses_proxy_protocol("imap"));
        assert!(parse("[proxy]\ntrusted = [\"10.0.0.0/40\"]").is_err());
        assert!(parse("[proxy]\ntrusted = [\"10.0.0.5\"]\nproxy_protocol = [\"https\"]").is_err(), "http is not a PROXY listener");
        assert!(parse("[proxy]\ntrusted = [\"10.0.0.5\"]\nproxy_protocol = [\"SMTP\"]").is_err(), "names are lowercase");
        assert!(parse("[proxy]\nproxy_protocol = [\"smtp\"]").is_err(), "PROXY header without a trusted proxy");
        assert!(parse("[proxy]\ntrusted = [\"10.0.0.5\"]\nbogus = 1").is_err());
    }

}
