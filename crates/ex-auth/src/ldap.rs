//! Active Directory / LDAP password checking: connect to a domain controller over TLS, bind as the user
//! with the password the client presented, and map the answer.
//!
//! The password is only ever sent to the domain controller in a simple bind; it is neither stored nor
//! logged. Two ways of finding the name to bind as (see `ex_core::config::Ldap`): a template (UPN or
//! `DOMAIN\user`), or a search with a service account for the user's DN.

use ex_core::config::{DEFAULT_LDAP_FILTER, Ldap as LdapConfig};
use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry, SearchOptions};
use native_tls::{Certificate, Protocol, TlsConnector};
use std::{
    fmt,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tracing::{debug, error, info, warn};

/// How long a domain controller that failed to connect is tried last.
const DOWN_FOR: Duration = Duration::from_secs(30);
/// Idle search connections older than this are dropped (AD closes idle LDAP sessions after ~15 minutes).
const POOL_IDLE: Duration = Duration::from_secs(240);
/// Concurrent connections to the domain controllers.
const MAX_CONCURRENT: usize = 16;
/// Longest password we send to AD (AD's own limit is 256).
const MAX_PASSWORD_CHARS: usize = 512;

/// Why AD (or our own checks) refused a password. The client only ever sees "invalid user name or
/// password"; the reason goes to the log and to `exmail user test-login`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// Wrong password (AD data 52e, or an invalidCredentials result without a data code).
    InvalidCredentials,
    /// AD data 525.
    UnknownUser,
    /// AD data 530.
    LogonHours,
    /// AD data 531.
    Workstation,
    /// AD data 532.
    PasswordExpired,
    /// AD data 533.
    AccountDisabled,
    /// AD data 701.
    AccountExpired,
    /// AD data 773.
    MustChangePassword,
    /// AD data 775.
    LockedOut,
    /// The search found no AD user for the mailbox.
    NoMatch,
    /// The search found several AD users for the mailbox.
    Ambiguous,
    /// Empty password, control characters or absurd length: never sent to AD.
    BadInput,
    /// Another refusal, with the LDAP result code (and AD data code if present).
    Other(String),
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::InvalidCredentials => f.write_str("invalid credentials"),
            Reason::UnknownUser => f.write_str("AD user does not exist (525)"),
            Reason::LogonHours => f.write_str("logon not permitted at this time of day (530)"),
            Reason::Workstation => f.write_str("logon not permitted from this workstation (531)"),
            Reason::PasswordExpired => f.write_str("password expired (532)"),
            Reason::AccountDisabled => f.write_str("account disabled (533)"),
            Reason::AccountExpired => f.write_str("account expired (701)"),
            Reason::MustChangePassword => {
                f.write_str("user must change password at next logon (773)")
            }
            Reason::LockedOut => f.write_str("account locked out (775)"),
            Reason::NoMatch => {
                f.write_str("no AD user matches this mailbox (check filter / ldap_login)")
            }
            Reason::Ambiguous => f.write_str(
                "more than one AD user matches this mailbox (narrow the filter or set ldap_login)",
            ),
            Reason::BadInput => f.write_str("empty, over-long or control-character password"),
            Reason::Other(s) => f.write_str(s),
        }
    }
}

/// Result of a failed check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The credentials were refused.
    Rejected(Reason),
    /// No answer could be obtained (domain controllers unreachable, TLS failure, misconfiguration):
    /// the client should retry later, not conclude the password is wrong.
    Unavailable(String),
}

impl Failure {
    /// True for a plain wrong password (safe to remember briefly; never for lockouts, which AD resets
    /// itself and where the correct password may be typed next).
    pub(crate) fn is_wrong_password(&self) -> bool {
        matches!(self, Failure::Rejected(Reason::InvalidCredentials))
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Rejected(r) => write!(f, "rejected: {r}"),
            Failure::Unavailable(s) => write!(f, "directory unavailable: {s}"),
        }
    }
}

/// Extracts the AD sub-error ("data 52e") from an LDAP bind diagnostic such as
/// `80090308: LdapErr: DSID-0C090569, comment: AcceptSecurityContext error, data 52e, v4563`.
pub fn ad_data_code(text: &str) -> Option<String> {
    let (_, rest) = text.split_once("data ")?;
    let code: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
    (!code.is_empty()).then(|| code.to_ascii_lowercase())
}

/// Maps the result of a bind (LDAP result code and diagnostic message) to success, a refusal, or "try later".
pub fn map_bind_result(rc: u32, text: &str) -> Result<(), Failure> {
    use Failure::*;
    match rc {
        0 => Ok(()),
        49 => Err(Rejected(match ad_data_code(text).as_deref() {
            None | Some("52e") => Reason::InvalidCredentials,
            Some("525") => Reason::UnknownUser,
            Some("530") => Reason::LogonHours,
            Some("531") => Reason::Workstation,
            Some("532") => Reason::PasswordExpired,
            Some("533") => Reason::AccountDisabled,
            Some("701") => Reason::AccountExpired,
            Some("773") => Reason::MustChangePassword,
            Some("775") => Reason::LockedOut,
            Some(other) => Reason::Other(format!("invalid credentials (AD data {other})")),
        })),
        // noSuchObject, inappropriateAuthentication, invalidDNSyntax, insufficientAccess, unwillingToPerform:
        // the bind name or password was refused (AD answers some malformed or empty binds this way).
        32 | 34 | 48 | 50 | 53 => Err(Rejected(Reason::Other(format!(
            "bind refused (LDAP result {rc})"
        )))),
        // strongerAuthRequired / authMethodNotSupported: the DC wants signing or TLS we did not use. Our
        // configuration problem, not the user's.
        7 | 8 => Err(Unavailable(format!(
            "directory requires a stronger authentication method (LDAP result {rc})"
        ))),
        _ => Err(Unavailable(format!("LDAP result {rc}"))),
    }
}

/// Whether a failed login must not be sent to AD at all.
pub fn bad_input(user: &str, password: &str) -> bool {
    password.is_empty()
        || user.is_empty()
        || password.chars().count() > MAX_PASSWORD_CHARS
        || password.chars().any(char::is_control)
        || user.chars().any(char::is_control)
}

fn has_placeholders_in_dn(template: &str) -> bool {
    template.contains('=')
}

/// Fills `{user}` / `{address}` of a direct-bind template. A template that is a DN (`uid={user},ou=...`)
/// gets DN escaping; UPN and `DOMAIN\user` forms are used as they are (control characters are refused earlier).
pub fn fill_login_template(template: &str, user: &str, address: &str) -> String {
    let dn = has_placeholders_in_dn(template);
    let esc = |s: &str| {
        if dn {
            ldap3::dn_escape(s).into_owned()
        } else {
            s.to_owned()
        }
    };
    template
        .replace("{user}", &esc(user))
        .replace("{address}", &esc(address))
}

/// Fills `{user}` / `{address}` of a search filter with RFC 4515 escaping, so a name can never change the filter.
pub fn fill_filter(template: &str, user: &str, address: &str) -> String {
    template
        .replace("{user}", &ldap3::ldap_escape(user))
        .replace("{address}", &ldap3::ldap_escape(address))
}

/// Who to authenticate: derived from the mailbox, never from what the client typed, so that one user's
/// AD password cannot open another user's mailbox through an alias.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    /// Local part of the primary address.
    pub user: &'a str,
    /// Primary SMTP address.
    pub address: &'a str,
    /// Per-user override: a DN or UPN to bind as.
    pub explicit_login: Option<&'a str>,
}

struct Secret(String);
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// OpenSSL (native-tls) connector. Real Exchange talks to domain controllers through SChannel, which
/// negotiates the TLS 1.2 CBC suites that older domain controllers (Windows Server 2012 R2) offer
/// exclusively; rustls implements no CBC suites, so LDAP uses OpenSSL. Minimum protocol TLS 1.2.
fn tls_config(cfg: &LdapConfig) -> Result<TlsConnector, String> {
    let mut b = TlsConnector::builder();
    b.min_protocol_version(Some(Protocol::Tlsv12));
    if cfg.insecure_skip_verify {
        b.danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true);
    } else if let Some(path) = &cfg.ca_file {
        let pem =
            std::fs::read(path).map_err(|e| format!("[ldap] ca_file {}: {e}", path.display()))?;
        let certs: Vec<_> = rustls_pemfile::certs(&mut pem.as_slice())
            .collect::<Result<_, _>>()
            .map_err(|e| format!("[ldap] ca_file {}: {e}", path.display()))?;
        let mut added = 0;
        b.disable_built_in_roots(true);
        for der in certs {
            if let Ok(c) = Certificate::from_der(der.as_ref()) {
                b.add_root_certificate(c);
                added += 1;
            }
        }
        if added == 0 {
            return Err(format!(
                "[ldap] ca_file {} contains no usable PEM certificate",
                path.display()
            ));
        }
    }
    b.build().map_err(|e| format!("TLS setup: {e}"))
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A configured directory: connection settings, failover state and the service-account search connections.
pub struct LdapAuth {
    cfg: LdapConfig,
    id: u64,
    tls: TlsConnector,
    service_password: Option<Secret>,
    /// Per URL: when it may be tried in normal order again.
    down: Mutex<Vec<Option<Instant>>>,
    pool: Mutex<Vec<(ldap3::Ldap, Instant)>>,
    limit: tokio::sync::Semaphore,
}

impl fmt::Debug for LdapAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LdapAuth")
            .field("urls", &self.cfg.urls)
            .finish_non_exhaustive()
    }
}

impl LdapAuth {
    /// Validates the configuration, reads the CA and service-password files and logs warnings for lab-only options.
    pub fn new(cfg: &LdapConfig) -> Result<Self, String> {
        cfg.validate()?;
        let tls = tls_config(cfg)?;
        let service_password = match (&cfg.bind_password_file, cfg.searches()) {
            (Some(path), true) => {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| format!("[ldap] bind_password_file {}: {e}", path.display()))?;
                let pw = text.lines().next().unwrap_or("").to_owned();
                if pw.is_empty() {
                    return Err(format!(
                        "[ldap] bind_password_file {} is empty",
                        path.display()
                    ));
                }
                Some(Secret(pw))
            }
            _ => None,
        };
        if cfg.insecure_skip_verify {
            warn!(
                "LDAP: insecure_skip_verify is set: domain controller certificates are NOT verified; anyone on the network path can capture AD passwords. Lab use only!"
            );
        }
        if cfg.allow_plaintext {
            let plain = cfg.urls.iter().filter(|u| u.starts_with("ldap://")).count();
            warn!(
                plain_urls = plain,
                "LDAP: allow_plaintext is set: ldap:// URLs are used WITHOUT TLS and AD passwords cross the network in clear text. Lab use only!"
            );
        }
        for u in cfg
            .urls
            .iter()
            .filter(|u| u.starts_with("ldap://") && !cfg.allow_plaintext)
        {
            info!(url = %u, "LDAP: ldap:// URL will use StartTLS (required)");
        }
        Ok(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            tls,
            service_password,
            down: Mutex::new(vec![None; cfg.urls.len()]),
            pool: Mutex::new(Vec::new()),
            limit: tokio::sync::Semaphore::new(MAX_CONCURRENT),
            cfg: cfg.clone(),
        })
    }

    pub fn config(&self) -> &LdapConfig {
        &self.cfg
    }

    /// Identifies this instance in cache keys, so entries never outlive a reconfiguration.
    pub(crate) fn instance(&self) -> u64 {
        self.id
    }

    pub(crate) fn op_timeout(&self) -> Duration {
        Duration::from_secs(self.cfg.timeout_secs)
    }

    fn unavailable(&self, what: impl fmt::Display) -> Failure {
        Failure::Unavailable(what.to_string())
    }

    /// Checks `password` for `target`: finds the name to bind as, binds with the password, returns the name
    /// that was bound. The caller must have refused bad input already (see [`bad_input`]).
    pub async fn verify(&self, target: Target<'_>, password: &str) -> Result<String, Failure> {
        if bad_input(target.user, password) {
            return Err(Failure::Rejected(Reason::BadInput));
        }
        let _permit = tokio::time::timeout(self.op_timeout(), self.limit.acquire())
            .await
            .map_err(|_| self.unavailable("too many concurrent directory requests"))?
            .map_err(|_| self.unavailable("directory client shut down"))?;
        let whole = self.op_timeout() * 2
            + Duration::from_secs(self.cfg.connect_timeout_secs) * self.cfg.urls.len() as u32;
        tokio::time::timeout(whole, async {
            let name = self.bind_name(target).await?;
            self.user_bind(&name, password).await?;
            Ok(name)
        })
        .await
        .map_err(|_| self.unavailable("timed out"))?
    }

    /// The name to bind as: the explicit per-user login, the filled template, or the DN found by searching.
    async fn bind_name(&self, t: Target<'_>) -> Result<String, Failure> {
        if let Some(login) = t.explicit_login {
            return Ok(login.to_owned());
        }
        if let Some(template) = &self.cfg.login_template {
            return Ok(fill_login_template(template, t.user, t.address));
        }
        self.search_dn(t).await
    }

    fn url_order(&self) -> Vec<usize> {
        let now = Instant::now();
        let down = self.down.lock().unwrap_or_else(|e| e.into_inner());
        let (mut up, later): (Vec<usize>, Vec<usize>) =
            (0..self.cfg.urls.len()).partition(|&i| down[i].is_none_or(|t| t <= now));
        up.extend(later);
        up
    }

    /// One connection to `url`, TLS or StartTLS as configured.
    async fn open(&self, url: &str) -> Result<ldap3::Ldap, String> {
        let starttls = url.starts_with("ldap://") && !self.cfg.allow_plaintext;
        let timeout = Duration::from_secs(self.cfg.connect_timeout_secs);
        let settings = LdapConnSettings::new()
            .set_conn_timeout(timeout)
            .set_connector(self.tls.clone())
            .set_starttls(starttls);
        match tokio::time::timeout(timeout * 2, LdapConnAsync::with_settings(settings, url)).await {
            Ok(Ok((conn, ldap))) => {
                tokio::spawn(async move {
                    if let Err(e) = conn.drive().await {
                        debug!(error = %e, "LDAP connection ended");
                    }
                });
                Ok(ldap)
            }
            Ok(Err(e)) => Err(format!("{url}: {e}")),
            Err(_) => Err(format!("{url}: connect timed out")),
        }
    }

    /// The global catalog servers: `gc_urls`, or the domain controllers on the catalog's ports.
    fn catalog_urls(&self) -> Vec<String> {
        if !self.cfg.gc_urls.is_empty() {
            return self.cfg.gc_urls.clone();
        }
        self.cfg.urls.iter().filter_map(|u| catalog_url(u)).collect()
    }

    /// A connection to a global catalog server, bound as the service account.
    pub(crate) async fn catalog_connection(&self) -> Result<ldap3::Ldap, Failure> {
        let mut last = String::from("no global catalog server configured");
        for url in self.catalog_urls() {
            match self.open(&url).await {
                Ok(ldap) => return self.bind_service(ldap).await,
                Err(e) => last = e,
            }
        }
        Err(self.unavailable(last))
    }

    /// Opens a connection to the first reachable domain controller (TLS or StartTLS as configured).
    async fn connect(&self) -> Result<ldap3::Ldap, Failure> {
        let mut last = String::from("no domain controller configured");
        for i in self.url_order() {
            let url = &self.cfg.urls[i];
            match self.open(url).await {
                Ok(ldap) => {
                    self.down.lock().unwrap_or_else(|e| e.into_inner())[i] = None;
                    return Ok(ldap);
                }
                Err(e) => last = e,
            }
            warn!(%url, error = %last, "LDAP connection failed");
            self.down.lock().unwrap_or_else(|e| e.into_inner())[i] =
                Some(Instant::now() + DOWN_FOR);
        }
        Err(self.unavailable(last))
    }

    /// Binds as the user on a fresh connection (never a pooled one: the bind state of a pooled search
    /// connection must stay the service account's).
    async fn user_bind(&self, name: &str, password: &str) -> Result<(), Failure> {
        let mut ldap = self.connect().await?;
        let result = ldap
            .with_timeout(self.op_timeout())
            .simple_bind(name, password)
            .await;
        let _ = ldap.unbind().await;
        match result {
            Ok(r) => map_bind_result(r.rc, &r.text),
            Err(e) => Err(self.unavailable(e)),
        }
    }

    /// A connection bound as the service account, from the pool or new.
    async fn service_connection(&self, fresh: bool) -> Result<ldap3::Ldap, Failure> {
        if !fresh {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            while let Some((ldap, since)) = pool.pop() {
                if since.elapsed() < POOL_IDLE {
                    return Ok(ldap);
                }
            }
        }
        let ldap = self.connect().await?;
        self.bind_service(ldap).await
    }

    async fn bind_service(&self, mut ldap: ldap3::Ldap) -> Result<ldap3::Ldap, Failure> {
        let (Some(dn), Some(pw)) = (&self.cfg.bind_dn, &self.service_password) else {
            return Err(self.unavailable("service account not configured"));
        };
        match ldap
            .with_timeout(self.op_timeout())
            .simple_bind(dn, &pw.0)
            .await
        {
            Ok(r) if r.rc == 0 => Ok(ldap),
            Ok(r) => {
                // Misconfiguration, not the user's problem: never answer "wrong password" for it.
                error!(bind_dn = %dn, rc = r.rc, "LDAP: service account bind failed: {}", r.text);
                Err(self.unavailable(format!(
                    "service account bind failed (LDAP result {})",
                    r.rc
                )))
            }
            Err(e) => Err(self.unavailable(e)),
        }
    }

    /// A fresh connection bound as the service account, for the directory synchronisation.
    pub(crate) async fn sync_connection(&self) -> Result<ldap3::Ldap, Failure> {
        self.service_connection(true).await
    }

    fn return_connection(&self, ldap: ldap3::Ldap) {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < self.cfg.search_pool_size {
            pool.push((ldap, Instant::now()));
        }
    }

    /// Finds the DN of the one AD user for this mailbox.
    async fn search_dn(&self, t: Target<'_>) -> Result<String, Failure> {
        let (Some(base), filter) = (
            &self.cfg.base_dn,
            self.cfg.filter.as_deref().unwrap_or(DEFAULT_LDAP_FILTER),
        ) else {
            return Err(self.unavailable("base_dn not configured"));
        };
        let filter = fill_filter(filter, t.user, t.address);
        // A pooled connection may have been closed by the server meanwhile: retry once on a fresh one.
        let mut last = String::new();
        for fresh in [false, true] {
            let mut ldap = self.service_connection(fresh).await?;
            let res = ldap
                .with_timeout(self.op_timeout())
                .with_search_options(SearchOptions::new().sizelimit(2))
                .search(base, Scope::Subtree, &filter, vec!["1.1"])
                .await;
            match res {
                Ok(ldap3::SearchResult(entries, result)) => {
                    // Referral (10) or size limit (4) are fine here; anything else is a directory problem.
                    if !matches!(result.rc, 0 | 4 | 10) {
                        error!(rc = result.rc, "LDAP: search failed: {}", result.text);
                        return Err(
                            self.unavailable(format!("search failed (LDAP result {})", result.rc))
                        );
                    }
                    self.return_connection(ldap);
                    let mut dns: Vec<String> = entries
                        .into_iter()
                        .map(|e| SearchEntry::construct(e).dn)
                        .collect();
                    return match (dns.len(), result.rc) {
                        (1, 0 | 10) => Ok(dns.remove(0)),
                        (0, _) => Err(Failure::Rejected(Reason::NoMatch)),
                        _ => Err(Failure::Rejected(Reason::Ambiguous)),
                    };
                }
                Err(e) => last = e.to_string(),
            }
        }
        Err(self.unavailable(last))
    }

    /// Startup check, logged only: reaches a domain controller (and binds the service account in search mode).
    pub async fn probe(&self) {
        let result = if self.cfg.searches() {
            self.service_connection(true)
                .await
                .map(|l| self.return_connection(l))
        } else {
            self.connect().await.map(|mut l| {
                tokio::spawn(async move {
                    let _ = l.unbind().await;
                });
            })
        };
        match result {
            Ok(()) => {
                info!(urls = ?self.cfg.urls, search = self.cfg.searches(), "LDAP: domain controller reachable")
            }
            Err(e) => {
                warn!(urls = ?self.cfg.urls, "LDAP: startup check failed ({e}); AD users get a temporary failure until a domain controller is reachable")
            }
        }
    }
}

/// The global catalog on the host of the domain controller URL `url`.
fn catalog_url(url: &str) -> Option<String> {
    let (scheme, port, host) = match (url.strip_prefix("ldaps://"), url.strip_prefix("ldap://")) {
        (Some(h), _) => ("ldaps", 3269, h),
        (None, Some(h)) => ("ldap", 3268, h),
        _ => return None,
    };
    let host = host.trim_end_matches('/');
    let host = match host.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    };
    Some(format!("{scheme}://{host}:{port}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_catalog_is_the_same_host_on_its_own_port() {
        for (url, gc) in [
            ("ldaps://dc1.contoso.com", "ldaps://dc1.contoso.com:3269"),
            ("ldaps://dc1:636/", "ldaps://dc1:3269"),
            ("ldap://192.0.2.1:389", "ldap://192.0.2.1:3268"),
            ("ldap://[::1]", "ldap://[::1]:3268"),
            ("ldap://[fe80::1]:389", "ldap://[fe80::1]:3268"),
        ] {
            assert_eq!(super::catalog_url(url).as_deref(), Some(gc), "{url}");
        }
    }

    use super::*;

    const ERR_52E: &str =
        "80090308: LdapErr: DSID-0C090569, comment: AcceptSecurityContext error, data 52e, v4563";

    fn reason(rc: u32, text: &str) -> Failure {
        map_bind_result(rc, text).unwrap_err()
    }

    #[test]
    fn data_code_is_parsed() {
        assert_eq!(ad_data_code(ERR_52E).as_deref(), Some("52e"));
        assert_eq!(
            ad_data_code("... error, data 775, v1db1").as_deref(),
            Some("775")
        );
        assert_eq!(
            ad_data_code("... error, data 52E, v1").as_deref(),
            Some("52e")
        );
        assert_eq!(ad_data_code("no code here"), None);
        assert_eq!(ad_data_code("data , v1"), None);
    }

    #[test]
    fn ad_error_codes_map_to_reasons() {
        let case = |code: &str| {
            reason(
                49,
                &format!(
                    "80090308: LdapErr: DSID-0C09044E, comment: AcceptSecurityContext error, data {code}, v4563"
                ),
            )
        };
        assert_eq!(case("52e"), Failure::Rejected(Reason::InvalidCredentials));
        assert_eq!(case("525"), Failure::Rejected(Reason::UnknownUser));
        assert_eq!(case("530"), Failure::Rejected(Reason::LogonHours));
        assert_eq!(case("531"), Failure::Rejected(Reason::Workstation));
        assert_eq!(case("532"), Failure::Rejected(Reason::PasswordExpired));
        assert_eq!(case("533"), Failure::Rejected(Reason::AccountDisabled));
        assert_eq!(case("701"), Failure::Rejected(Reason::AccountExpired));
        assert_eq!(case("773"), Failure::Rejected(Reason::MustChangePassword));
        assert_eq!(case("775"), Failure::Rejected(Reason::LockedOut));
        assert!(matches!(case("568"), Failure::Rejected(Reason::Other(_))));
        assert_eq!(
            reason(49, ""),
            Failure::Rejected(Reason::InvalidCredentials),
            "plain LDAP server"
        );
        assert!(!case("775").is_wrong_password() && case("52e").is_wrong_password());
    }

    #[test]
    fn other_result_codes() {
        assert_eq!(map_bind_result(0, ""), Ok(()));
        for rc in [32, 34, 48, 50, 53] {
            assert!(
                matches!(reason(rc, ""), Failure::Rejected(Reason::Other(_))),
                "rc {rc}"
            );
        }
        for rc in [1, 2, 3, 7, 8, 51, 52, 80, 81] {
            assert!(matches!(reason(rc, ""), Failure::Unavailable(_)), "rc {rc}");
        }
    }

    #[test]
    fn input_guard() {
        assert!(
            bad_input("bob", ""),
            "empty password would be an anonymous bind"
        );
        assert!(bad_input("", "pw"));
        assert!(bad_input("bob", "pw\nx"));
        assert!(bad_input("bob", "pw\0x"));
        assert!(bad_input("bo\tb", "pw"));
        assert!(bad_input("bob", &"x".repeat(MAX_PASSWORD_CHARS + 1)));
        assert!(!bad_input("bob", "pä ss wörd!"));
        assert!(!bad_input("bob", " "), "a single space is a password");
    }

    #[test]
    fn templates_and_filters() {
        assert_eq!(
            fill_login_template("{user}@contoso.com", "bob", "bob@example.com"),
            "bob@contoso.com"
        );
        assert_eq!(
            fill_login_template("CONTOSO\\{user}", "bob", "bob@example.com"),
            "CONTOSO\\bob"
        );
        assert_eq!(
            fill_login_template("{address}", "bob", "bob@example.com"),
            "bob@example.com"
        );
        assert_eq!(
            fill_login_template("uid={user},ou=people,dc=x", "a,b", "a@x"),
            "uid=a\\2cb,ou=people,dc=x"
        );
        let f = fill_filter(DEFAULT_LDAP_FILTER, "bob", "bob@example.com");
        assert!(
            f.contains("(mail=bob@example.com)")
                && f.contains("(sAMAccountName=bob)")
                && f.contains("proxyAddresses=smtp:bob@example.com")
        );
        let evil = fill_filter("(mail={address})", "x", "a*)(objectClass=*");
        assert_eq!(
            evil, "(mail=a\\2a\\29\\28objectClass=\\2a)",
            "filter metacharacters are escaped"
        );
    }

    #[test]
    fn config_files_are_checked() {
        let base = |extra: &str| {
            toml_cfg(&format!(
                "urls = [\"ldaps://dc1\"]\nlogin_template = \"{{user}}@c.com\"\n{extra}"
            ))
        };
        // A CA file that does not exist or has no certificates is a startup error, not a runtime surprise.
        assert!(
            LdapAuth::new(&base("ca_file = \"/nonexistent/ca.pem\""))
                .unwrap_err()
                .contains("ca_file")
        );
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "not a certificate").unwrap();
        assert!(
            LdapAuth::new(&base(&format!(
                "ca_file = {:?}",
                empty.display().to_string()
            )))
            .is_err()
        );
        // insecure_skip_verify needs no CA at all.
        assert!(LdapAuth::new(&base("insecure_skip_verify = true")).is_ok());
        // Service password file must exist and be non-empty.
        let search = |pw: &str| {
            toml_cfg(&format!(
                "urls = [\"ldaps://dc1\"]\ninsecure_skip_verify = true\nbind_dn = \"CN=s,DC=c\"\nbase_dn = \"DC=c\"\nbind_password_file = {pw:?}"
            ))
        };
        assert!(
            LdapAuth::new(&search("/nonexistent/pw"))
                .unwrap_err()
                .contains("bind_password_file")
        );
        let pw = dir.path().join("pw");
        std::fs::write(&pw, "\n").unwrap();
        assert!(
            LdapAuth::new(&search(pw.to_str().unwrap()))
                .unwrap_err()
                .contains("empty")
        );
        std::fs::write(&pw, "s3cret\n").unwrap();
        assert!(LdapAuth::new(&search(pw.to_str().unwrap())).is_ok());
    }

    pub(crate) fn toml_cfg(ldap: &str) -> LdapConfig {
        ex_core::Config::from_toml(&format!("hostname = \"h\"\n[ldap]\n{ldap}"))
            .unwrap()
            .ldap
            .unwrap()
    }
}
