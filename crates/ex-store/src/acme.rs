//! The settings of the automatic certificate (`Get-/Set-AcmeConfig`) and the request for one now (`New-ExchangeCertificate -Acme`),
//! as the cmdlets store them and the running server follows them. Exchange has no ACME. See `docs/acme.md`.
//!
//! Two records of `dir_meta`: [`KEY`] has the settings, [`REQUEST`] the request that waits for the server. The account, the
//! certificate and their keys are files of the server in `data_dir/acme` and not here.

use crate::{Error, Result};
use ex_core::config::{is_dns_name, is_https_url};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;

/// The `dir_meta` key of the settings.
pub const KEY: &str = "acme_config";
/// The `dir_meta` key of the request.
const REQUEST: &str = "acme_request";

pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
pub const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcmeConfig {
    pub enabled: bool,
    /// The administrator accepts the CA's terms of service. Nothing is requested without it.
    pub accept_terms: bool,
    /// Address the CA may write to.
    pub contact_email: Option<String>,
    /// The names in the certificate; empty: [`AcmeConfig::names`] says which.
    pub domain_names: Vec<String>,
    /// Directory URL of the CA.
    pub directory_url: String,
    /// Where the challenge responder listens. The CA connects to port 80 of every name.
    pub http_listen: SocketAddr,
    /// The root certificates of a private CA (DER in base64), trusted besides the system's roots for the ACME server's own HTTPS
    /// certificate.
    pub root_certificates: Vec<String>,
    /// When the settings were changed last (Unix seconds).
    pub changed: i64,
}

impl Default for AcmeConfig {
    fn default() -> Self {
        AcmeConfig {
            enabled: false,
            accept_terms: false,
            contact_email: None,
            domain_names: Vec::new(),
            directory_url: LETS_ENCRYPT.into(),
            http_listen: ([0, 0, 0, 0], 80).into(),
            root_certificates: Vec::new(),
            changed: 0,
        }
    }
}

/// A name as it is stored: in lower case, without the dot at the end.
pub fn normal_name(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// HTTP-01 cannot prove a wildcard name.
pub fn check_name(name: &str) -> std::result::Result<(), String> {
    if is_dns_name(name) && name.contains('.') {
        return Ok(());
    }
    Err(format!("{name:?} can't be in the certificate: it must be a full host name without a wildcard, an internationalized one in its xn-- form."))
}

pub fn check_directory_url(url: &str) -> std::result::Result<(), String> {
    if is_https_url(url) { Ok(()) } else { Err(format!("{url:?} isn't a directory URL: it must be an https:// URL with a host name.")) }
}

/// The host and port of an https URL, and the rest. `None` for a text that is no such URL.
fn split_url(url: &str) -> Option<(String, u16, &str)> {
    let rest = url.strip_prefix("https://").filter(|_| is_https_url(url))?;
    let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    // The colons of an IPv6 address stand inside the brackets.
    let (host, port) = authority.rsplit_once(':').filter(|(_, p)| !p.ends_with(']')).unwrap_or((authority, "443"));
    let host = match host.trim_matches(['[', ']']).parse::<std::net::Ipv6Addr>() {
        Ok(a) => format!("[{a}]"),
        Err(_) => host.to_ascii_lowercase(),
    };
    Some((host, port.parse().ok()?, path))
}

/// A directory URL as it is stored, so that one directory has one spelling.
pub fn normal_url(url: &str) -> String {
    match split_url(url) {
        Some((host, 443, path)) => format!("https://{host}{path}"),
        Some((host, port, path)) => format!("https://{host}:{port}{path}"),
        None => url.to_owned(),
    }
}

/// The server a directory URL leads to. The limits of a CA hold for all of it, whatever path or query is asked for.
pub fn origin(url: &str) -> String {
    split_url(url).map_or_else(|| url.to_owned(), |(host, port, _)| format!("{host}:{port}"))
}

/// Whether the terms of service that were accepted for one directory are those of the other.
pub fn same_terms(a: &str, b: &str) -> bool {
    let of = |url: &str| if origin(url) == origin(LETS_ENCRYPT_STAGING) { origin(LETS_ENCRYPT) } else { origin(url) };
    of(a) == of(b)
}

/// The address goes into a `mailto:` URL, where a comma or a question mark would mean something.
pub fn check_email(address: &str) -> std::result::Result<(), String> {
    let good = address.len() <= 254
        && address.split_once('@').is_some_and(|(local, domain)| !local.is_empty() && is_dns_name(domain))
        && address.bytes().all(|b| b.is_ascii_graphic() && !b",?&#%<>()\"\\:;[]".contains(&b));
    if good { Ok(()) } else { Err(format!("{address:?} isn't an e-mail address that can be given to the certificate authority.")) }
}

impl AcmeConfig {
    /// The names of the certificate, each once: those set, or the host name and `autodiscover.<domain>` of the domains in
    /// exmail.toml.
    pub fn names(&self, hostname: &str, domains: &[String]) -> Vec<String> {
        let all: Vec<String> = if self.domain_names.is_empty() {
            std::iter::once(hostname.to_owned()).chain(domains.iter().map(|d| format!("autodiscover.{d}"))).collect()
        } else {
            self.domain_names.clone()
        };
        let mut out: Vec<String> = Vec::new();
        for n in all.iter().map(|n| normal_name(n)) {
            if !out.contains(&n) {
                out.push(n);
            }
        }
        out
    }

    /// Whether a certificate can be requested with these settings. The cmdlet asks this before it stores them and the server
    /// before it uses them: the host name and the domains can change in exmail.toml at any time.
    pub fn check(&self, hostname: &str, domains: &[String]) -> std::result::Result<(), String> {
        if !self.accept_terms {
            return Err("The terms of service of the certificate authority aren't accepted. Read them, and then use -AcceptTermsOfService $true.".into());
        }
        check_directory_url(&self.directory_url)?;
        self.names(hostname, domains).iter().try_for_each(|n| check_name(n))
    }
}

/// `New-ExchangeCertificate -Acme`: one certificate is to be requested now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcmeRequest {
    /// Tells this request from the one before, so that none is answered twice.
    pub id: String,
    /// Unix seconds.
    pub at: i64,
    pub force: bool,
}

/// The cell the store keeps the current settings in, with the stored text they were read from.
pub(crate) type Cache = Arc<std::sync::RwLock<Option<(String, Arc<AcmeConfig>)>>>;

fn read(stored: Option<&str>) -> Result<AcmeConfig> {
    stored.map(serde_json::from_str).transpose().map_err(|e| Error::Invalid(format!("the stored ACME settings: {e}"))).map(Option::unwrap_or_default)
}

impl crate::Store {
    /// The settings as this process knows them, read from the store the first time only.
    pub async fn acme_config(&self) -> Result<Arc<AcmeConfig>> {
        match self.acme_cache.read().ok().and_then(|g| g.as_ref().map(|(_, c)| c.clone())) {
            Some(c) => Ok(c),
            None => self.load_acme_config().await,
        }
    }

    /// The settings as they are stored now, whichever process changed them. The same `Arc` while nothing changed.
    pub async fn load_acme_config(&self) -> Result<Arc<AcmeConfig>> {
        let stored = self.dir_meta(KEY).await?.unwrap_or_default();
        if let Some(c) = self.acme_cache.read().ok().and_then(|g| g.as_ref().filter(|(s, _)| *s == stored).map(|(_, c)| c.clone())) {
            return Ok(c);
        }
        let c = Arc::new(read(Some(stored.as_str()).filter(|s| !s.is_empty()))?);
        self.cache_acme(stored, &c);
        Ok(c)
    }

    /// Changes the settings. `change` runs with the write lock held, so it cannot wait for anything; an error leaves everything as
    /// it is. Answers the settings before and after.
    pub async fn update_acme_config(&self, change: impl FnOnce(&mut AcmeConfig) -> Result<()>) -> Result<(AcmeConfig, AcmeConfig)> {
        self.change_acme_config(false, change).await.map(|(before, after, _)| (before, after))
    }

    /// The same, but settings that cannot be read are replaced with `replace_damaged`, starting from the defaults. The last answer says
    /// whether that was so.
    pub async fn change_acme_config(&self, replace_damaged: bool, change: impl FnOnce(&mut AcmeConfig) -> Result<()>) -> Result<(AcmeConfig, AcmeConfig, bool)> {
        let mut done = None;
        let mut damaged = false;
        self.update_dir_meta(KEY, |stored| {
            let before = match read(stored.as_deref()) {
                Err(_) if replace_damaged => {
                    damaged = true;
                    AcmeConfig::default()
                }
                r => r?,
            };
            let mut after = before.clone();
            change(&mut after)?;
            if after == before && !damaged {
                done = Some((before, after, None));
                return Ok(None);
            }
            after.changed = chrono::Utc::now().timestamp();
            let text = serde_json::to_string(&after)?;
            done = Some((before, after, Some(text.clone())));
            Ok(Some(Some(text)))
        })
        .await?;
        let (before, after, text) = done.ok_or(Error::NotFound)?;
        if let Some(t) = text {
            self.cache_acme(t, &Arc::new(after.clone()));
        }
        Ok((before, after, damaged))
    }

    fn cache_acme(&self, stored: String, c: &Arc<AcmeConfig>) {
        if let Ok(mut g) = self.acme_cache.write() {
            *g = Some((stored, c.clone()));
        }
    }

    /// The request that waits for the server. One that cannot be read counts as none.
    pub async fn acme_request(&self) -> Result<Option<AcmeRequest>> {
        Ok(self.dir_meta(REQUEST).await?.and_then(|t| serde_json::from_str(&t).ok()))
    }

    /// Hands a request to the server, in place of one it did not take up yet.
    pub async fn add_acme_request(&self, force: bool) -> Result<AcmeRequest> {
        let r = AcmeRequest { id: uuid::Uuid::new_v4().to_string(), at: chrono::Utc::now().timestamp(), force };
        self.set_dir_meta(REQUEST, Some(&serde_json::to_string(&r)?)).await?;
        Ok(r)
    }

    /// Removes the request with this id; a newer one stays.
    pub async fn remove_acme_request(&self, id: &str) -> Result<()> {
        self.update_dir_meta(REQUEST, |stored| {
            let same = stored.and_then(|t| serde_json::from_str::<AcmeRequest>(&t).ok()).is_some_and(|r| r.id == id);
            Ok(same.then_some(None))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn domains() -> Vec<String> {
        vec!["example.com".into(), "example.org".into()]
    }

    #[test]
    fn names_and_what_can_be_requested() {
        let c = AcmeConfig { accept_terms: true, ..Default::default() };
        assert!(!c.enabled && !AcmeConfig::default().accept_terms && c.http_listen.port() == 80 && c.directory_url.starts_with("https://acme-v02"));
        assert_eq!(c.names("Mail.example.com", &domains()), ["mail.example.com", "autodiscover.example.com", "autodiscover.example.org"]);
        assert!(c.check("Mail.example.com", &domains()).is_ok());
        assert!(c.check("h", &[]).is_err(), "the host name \"h\" is not a full name");
        assert!(AcmeConfig::default().check("mail.example.com", &[]).unwrap_err().contains("terms"), "terms not accepted");
        let set = |n: &[&str]| AcmeConfig { domain_names: n.iter().map(|n| (*n).to_owned()).collect(), ..c.clone() };
        assert_eq!(set(&["a.example.com", "A.example.com."]).names("h", &[]), ["a.example.com"]);
        assert!(set(&["a.example.com"]).check("h", &[]).is_ok(), "the host name does not matter then");
        for bad in ["*.example.com", "example", "", "a b.example.com", "a.example.com\u{1b}"] {
            assert!(set(&[bad]).check("mail.example.com", &[]).is_err(), "{bad:?}");
            assert!(!check_name(bad).unwrap_err().contains('\u{1b}'));
        }
        for good in ["https://ca.test", "https://ca.test/acme/acme/directory", "https://localhost:14000/dir?x=1", "https://192.0.2.1/d", "https://[2001:db8::1]:8443/d", "https://[::1]/d"] {
            assert!(check_directory_url(good).is_ok(), "{good}");
            assert!(AcmeConfig { directory_url: good.into(), ..c.clone() }.check("mail.example.com", &[]).is_ok());
        }
        for bad in [
            "http://ca.test", "https://", "https:///d", "https://:443/d", "https://ca example/d", "https://ca.test/a b", "https://ca.test:99999999/d", "https://ca.test:/d",
            "https://ca.test:+1/d", "https://me@ca.test/d", "https://[::1/d", "https://[x]/d", "https://ca.test/d#x", "https://ca.test/<d>", "https://cä.test/d",
        ] {
            assert!(check_directory_url(bad).is_err(), "{bad}");
            assert!(AcmeConfig { directory_url: bad.into(), ..c.clone() }.check("mail.example.com", &[]).is_err(), "{bad}");
        }
        for good in ["postmaster@example.com", "a.b+c@sub.example.com"] {
            assert!(check_email(good).is_ok(), "{good}");
        }
        for bad in ["", "me", "@example.com", "me@", "me@example.com,you@example.com", "me@example.com?subject=x", "me @example.com", "me@example.com\n", "me@a@b"] {
            assert!(check_email(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn one_directory_has_one_spelling_and_one_server() {
        for (url, normal, server) in [
            ("https://CA.Test", "https://ca.test", "ca.test:443"),
            ("https://ca.test:0443/Dir?A=1", "https://ca.test/Dir?A=1", "ca.test:443"),
            ("https://ca.test:8443?x", "https://ca.test:8443?x", "ca.test:8443"),
            ("https://[2001:DB8:0::1]/d", "https://[2001:db8::1]/d", "[2001:db8::1]:443"),
            ("https://[::1]:14000/d", "https://[::1]:14000/d", "[::1]:14000"),
            ("none", "none", "none"),
        ] {
            assert_eq!((normal_url(url).as_str(), origin(url).as_str()), (normal, server), "{url}");
            assert_eq!(normal_url(&normal_url(url)), normal);
        }
        assert!(same_terms(LETS_ENCRYPT, LETS_ENCRYPT_STAGING) && same_terms(LETS_ENCRYPT_STAGING, LETS_ENCRYPT) && same_terms("https://ca.test/a", "https://CA.test/b"));
        assert!(!same_terms(LETS_ENCRYPT, "https://ca.test/a") && !same_terms("https://ca.test/a", "https://ca.test:8443/a"));
    }

    #[tokio::test]
    async fn settings_are_cached_and_another_process_sees_a_change_when_it_looks() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Store::open(dir.path()).await.unwrap(), Store::open(dir.path()).await.unwrap());
        assert_eq!(*a.acme_config().await.unwrap(), AcmeConfig::default());
        let first = b.acme_config().await.unwrap();
        assert_eq!(b.dir_meta(KEY).await.unwrap(), None, "looking writes nothing");
        let (before, after) = a.update_acme_config(|c| { c.accept_terms = true; c.enabled = true; Ok(()) }).await.unwrap();
        assert!(!before.enabled && after.enabled && after.changed > 0 && a.acme_config().await.unwrap().enabled);
        assert!(Arc::ptr_eq(&first, &b.acme_config().await.unwrap()), "cached");
        let seen = b.load_acme_config().await.unwrap();
        assert_eq!(*seen, after);
        assert!(Arc::ptr_eq(&seen, &b.load_acme_config().await.unwrap()), "nothing new");
        // No change and a refused one leave the record.
        let stored = a.dir_meta(KEY).await.unwrap();
        a.update_acme_config(|_| Ok(())).await.unwrap();
        assert!(a.update_acme_config(|c| { c.enabled = false; Err(Error::Refused("no".into())) }).await.is_err());
        assert_eq!(a.dir_meta(KEY).await.unwrap(), stored);
        // A damaged record is an error and is not overwritten.
        a.set_dir_meta(KEY, Some("{\"enabled\":7}")).await.unwrap();
        assert!(a.load_acme_config().await.is_err() && a.update_acme_config(|_| Ok(())).await.is_err());
        assert_eq!(a.dir_meta(KEY).await.unwrap().unwrap(), "{\"enabled\":7}");
    }

    #[tokio::test]
    async fn a_request_waits_until_it_is_removed_by_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.acme_request().await.unwrap(), None);
        let first = store.add_acme_request(false).await.unwrap();
        let second = store.add_acme_request(true).await.unwrap();
        store.remove_acme_request(&first.id).await.unwrap();
        assert_eq!(store.acme_request().await.unwrap(), Some(second.clone()), "the newer one stays");
        store.remove_acme_request(&second.id).await.unwrap();
        assert_eq!(store.acme_request().await.unwrap(), None);
    }
}
