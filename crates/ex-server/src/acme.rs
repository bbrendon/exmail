//! Certificates from Let's Encrypt or another ACME CA (RFC 8555), requested and renewed by the server itself. Not part of
//! Exchange: nothing here runs before `Set-AcmeConfig -Enabled $true`. The cmdlets may run in another process, so the server looks
//! at the settings and for requests in the store every few seconds ([`Service`]). See `docs/acme.md`.
//!
//! Everything is kept in `data_dir/acme`:
//!
//! * `certificate.pem`: the chain and its private key in **one** file, replaced with a rename. The certificate and the key
//!   can therefore never be seen as a mismatching pair, not by a reload and not after a crash. The first line names the directory the
//!   certificate is from ([`with_directory`]).
//! * `certificate-<directory>.pem`: the last certificate of another directory than the one in use, so that trying a staging directory
//!   does not cost the good one. `certificate-unknown.pem` is one of which that was not known.
//! * `account-<directory>.json`: the account at the CA, one file for each directory URL.
//! * `state.json`: what was requested last, when the next request may be made, and the last error. It is written *before* the CA is
//!   contacted, so a server that crashes and restarts in a loop still waits between two requests, and a request of an administrator
//!   is never answered twice. A file that cannot be read is an error and never taken for an empty one.

use crate::tls::{CertStore, read_file};
use anyhow::{Context, bail, ensure};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use ex_core::Config;
use ex_directory::shell::{AcmeState, Wait};
use ex_store::{
    Store,
    acme::{AcmeConfig, AcmeRequest, normal_url, origin},
};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto,
    service::TowerToHyperService,
};
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse, CertificateIdentifier, ChallengeType, Error as AcmeError, HttpClient,
    Identifier, Key, NewAccount, NewOrder, Order, OrderStatus, RetryPolicy,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    future::Future,
    hash::{BuildHasher, DefaultHasher, Hash, Hasher},
    net::{IpAddr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs, pki_types::CertificateDer, sign::CertifiedKey};
use tracing::{debug, error, info, warn};
use x509_parser::extensions::GeneralName;

#[cfg(test)]
#[path = "acme_tests.rs"]
mod tests;

/// Path under which the CA asks for the answer to an HTTP-01 challenge.
const CHALLENGE_PATH: &str = "/.well-known/acme-challenge/";

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// How often the certificate is looked at (10 to 12.5 hours with the jitter: twice a day); more often for certificates that live
/// for a day or less.
const CHECK_INTERVAL: i64 = 10 * HOUR;
/// Longest wait after a failure.
const MAX_BACKOFF: i64 = DAY;
/// Wait after the CA issued a certificate, whether it could be used or not, unless its life is too short for that. Let's Encrypt
/// issues five certificates for the same names in a week; this keeps below that whatever goes wrong here.
const AFTER_ISSUE: i64 = 36 * HOUR;
/// Longest wait taken from a `Retry-After` of the CA.
const MAX_RETRY_AFTER: i64 = 7 * DAY;
/// Between two attempts for the same names, also with `New-ExchangeCertificate -Force`.
const SPACING: i64 = 15 * 60;
/// Attempts at one CA in an hour, whatever the names are, so that commands in a loop cannot flood it. Let's Encrypt accepts five failures
/// for a name in an hour.
const MAX_PER_HOUR: usize = 4;
/// A request of an administrator that waited longer than this for the server is not what he wants any more.
const REQUEST_AGE: i64 = DAY;
/// Wait after the record of the earlier requests was lost, and with it what the CA may have asked for.
const AFTER_LOSS: i64 = DAY;
/// Longest time between two questions for the renewal information of the CA, whatever it says.
const MAX_ARI: i64 = DAY;
/// Until the state is read again after it could not be.
const UNREADABLE: i64 = 10 * 60;
/// A certificate that ends this soon and is not going to be renewed is logged every day.
const ENDING: i64 = 14 * DAY;
/// Certificates kept from other directories.
const MAX_KEPT: usize = 10;
/// Waits kept for names that were requested before the settings changed.
const MAX_EARLIER: usize = 100;

/// One HTTP request to the CA, with its answer.
const REQUEST_TIME: Duration = Duration::from_secs(30);
/// Largest answer read from the CA. An order of 100 names and a certificate chain are a tenth of it. The library keeps an answer for
/// every name of the order, so this and the check of [`fits`] bound the memory an attempt can take.
const MAX_ANSWER: usize = 128 * 1024;
/// Longest challenge token taken (Let's Encrypt: 43 characters).
const MAX_TOKEN: usize = 256;
/// Waiting for the CA to check the challenges, and to issue the certificate.
const POLL: RetryPolicy = RetryPolicy::new().initial_delay(Duration::from_millis(500)).backoff(1.5).timeout(Duration::from_secs(180));
/// One whole attempt.
const ATTEMPT_TIME: Duration = Duration::from_secs(900);

/// The responder's limits: any host on the internet can connect to it.
const MAX_CONNECTIONS: usize = 256;
/// For one address on the internet, so that a single host cannot keep the CA waiting.
const MAX_PER_SOURCE: usize = 16;
/// For one private address, which may be a proxy or a NAT (Docker's bridge) that everyone comes through, the CA too.
const MAX_PER_PRIVATE_SOURCE: usize = MAX_CONNECTIONS / 2;
const HEADER_TIME: Duration = Duration::from_secs(2);
const CONNECTION_TIME: Duration = Duration::from_secs(5);
const MAX_HEAD: usize = 16 * 1024;
/// Between two attempts to open the responder's port.
const BIND_RETRY: Duration = Duration::from_secs(60);
/// How often the store is asked for changed settings and requests.
const POLL_STORE: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 3000 });

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn seconds(n: i64) -> Duration {
    Duration::from_secs(n.max(0) as u64)
}

/// `n` lengthened by up to a quarter, so that servers started together do not ask the CA together.
fn jitter(n: i64) -> i64 {
    let random = std::hash::RandomState::new().build_hasher().finish();
    n + (random % (n.max(0) as u64 / 4 + 1)) as i64
}

/// The wait after the given number of failures in a row: about an hour, doubled each time up to [`MAX_BACKOFF`].
fn backoff(failures: u32) -> i64 {
    jitter((HOUR << failures.saturating_sub(1).min(10)).min(MAX_BACKOFF))
}

/// Where the ACME certificate is kept.
fn directory_of(config: &Config) -> PathBuf {
    config.data_dir.join("acme")
}

/// The file with the certificate chain and its private key.
pub fn certificate_file(config: &Config) -> PathBuf {
    directory_of(config).join("certificate.pem")
}

/// Replaces `path` in one step with a file only the service user can read.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let new = path.with_extension("new");
    // Left behind by a crash; made again so that the mode is ours.
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&new, path)?;
    std::fs::File::open(dir)?.sync_all()
}

/// In front of the directory URL in the first line of a certificate file. Readers of PEM files pass over such a line.
const FROM: &str = "ACME directory: ";

/// The directory the certificate in a file is from, if the file says so.
fn directory_in(pem: &[u8]) -> Option<String> {
    let line = pem.strip_prefix(FROM.as_bytes())?.split(|b| *b == b'\n').next()?;
    Some(normal_url(std::str::from_utf8(line).ok()?.trim_end()))
}

/// The content of a certificate file with the directory it is from in front.
fn with_directory(directory: &str, pem: &[u8]) -> Vec<u8> {
    if directory_in(pem).as_deref() == Some(directory) { pem.to_vec() } else { [FROM.as_bytes(), directory.as_bytes(), b"\n", pem].concat() }
}

/// The file name of something that belongs to one directory URL. A hash tells URLs apart that would have the same name without it.
fn file_of(dir: &Path, kind: &str, directory: &str, extension: &str) -> PathBuf {
    let url = directory.trim_start_matches("https://");
    let name: String = url.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).take(150).collect();
    let plain = url.len() <= 150 && url.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '/'));
    let hash = if plain { String::new() } else { format!("-{}", &crate::certificates::thumbprint(&CertificateDer::from(url.as_bytes()))[..8]) };
    dir.join(format!("{kind}-{name}{hash}.{extension}"))
}

/// The certificates kept from other directories.
pub fn kept_files(config: &Config) -> Vec<PathBuf> {
    let name = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_str().is_some_and(|n| n.starts_with("certificate-") && n.ends_with(".pem")));
    let mut out: Vec<PathBuf> = std::fs::read_dir(directory_of(config)).into_iter().flatten().flatten().map(|f| f.path()).filter(name).collect();
    out.sort();
    out
}

/// What a certificate was requested for. Equal when it would be the same certificate, whatever the order of the names is.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Wanted {
    directory: String,
    names: Vec<String>,
}

impl Wanted {
    fn same_names(&self, other: &Wanted) -> bool {
        self.names.iter().collect::<BTreeSet<_>>() == other.names.iter().collect::<BTreeSet<_>>()
    }

    /// The limits for one are those for the other: the same names at the same CA.
    fn shares_limits(&self, other: &Wanted) -> bool {
        origin(&self.directory) == origin(&other.directory) && self.same_names(other)
    }
}

impl PartialEq for Wanted {
    fn eq(&self, other: &Wanted) -> bool {
        normal_url(&self.directory) == normal_url(&other.directory) && self.same_names(other)
    }
}

/// `state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Status {
    /// The last request made.
    requested: Option<Wanted>,
    /// The request the certificate in `certificate.pem` came from. Without it a new certificate is requested.
    issued: Option<Wanted>,
    /// The thumbprint of that certificate. Written before the file is replaced: when another one is in the file, `issued` says nothing.
    certificate: Option<String>,
    /// The certificates of other directories that were kept.
    kept: Vec<Kept>,
    /// Since when the request `requested` is in progress.
    requesting: Option<i64>,
    /// When the record of the earlier requests was lost.
    lost: Option<i64>,
    /// What the CA said last about the renewal.
    ari: Option<Ari>,
    /// Failures in a row of `requested`.
    failures: u32,
    /// `requested` is not made again before this time (Unix seconds), unless an administrator forces it.
    next_attempt: i64,
    last_error: Option<String>,
    last_error_at: i64,
    /// What was requested before the settings changed, as long as it has to wait: changing them back must not end the wait.
    earlier: Vec<Earlier>,
    /// What the CAs asked for with `Retry-After`. Nothing overrides it.
    pauses: Vec<Pause>,
    /// The attempts of the last hour.
    attempts: Vec<Attempt>,
    /// The request of an administrator ([`AcmeRequest::id`]) that was taken up last.
    answered: Option<String>,
    port_error: Option<PortError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Earlier {
    wanted: Wanted,
    failures: u32,
    next_attempt: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kept {
    wanted: Wanted,
    /// Thumbprint.
    certificate: String,
}

/// The renewal information of the CA for a certificate (RFC 9773).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ari {
    certificate: String,
    /// When the CA is asked again.
    next: i64,
    /// The time it suggested for the renewal.
    at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pause {
    directory: String,
    until: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Attempt {
    wanted: Wanted,
    at: i64,
}

/// Why the responder does not listen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PortError {
    listen: SocketAddr,
    error: String,
}

impl Status {
    /// `state.json`, empty when there is none. A damaged one is as if something had been requested just now.
    fn read(dir: &Path, now: i64) -> std::io::Result<Status> {
        match read_file(&dir.join("state.json")) {
            Ok(d) => Ok(serde_json::from_slice(&d).unwrap_or_else(|_| Status { lost: Some(now), ..Status::default() })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Status::default()),
            Err(e) => Err(e),
        }
    }

    /// Shortens what reaches further ahead than any wait set here: it comes from a clock that was wrong. True when something did. To end,
    /// the shortened wait has to be saved.
    fn bound(&mut self, now: i64) -> bool {
        let mut changed = false;
        let mut limit = |t: &mut i64, most: i64| {
            if *t > now + most {
                *t = now + most;
                changed = true;
            }
        };
        self.pauses.iter_mut().for_each(|p| limit(&mut p.until, MAX_RETRY_AFTER));
        limit(&mut self.next_attempt, AFTER_ISSUE);
        self.earlier.iter_mut().for_each(|e| limit(&mut e.next_attempt, AFTER_ISSUE));
        self.attempts.iter_mut().for_each(|a| limit(&mut a.at, 0));
        self.lost.iter_mut().for_each(|t| limit(t, 0));
        self.ari.iter_mut().for_each(|a| limit(&mut a.next, MAX_ARI));
        changed
    }

    /// Until when the CA wants no request at all.
    fn paused(&self, directory: &str, now: i64) -> Option<i64> {
        self.pauses.iter().filter(|p| origin(&p.directory) == origin(directory)).map(|p| p.until).filter(|u| *u > now).max()
    }

    /// Since when a request for `wanted` is in progress. One that takes longer than it can was interrupted.
    fn in_progress(&self, wanted: &Wanted, now: i64) -> Option<i64> {
        self.requesting.filter(|t| self.requested.as_ref() == Some(wanted) && (*t..=*t + ATTEMPT_TIME.as_secs() as i64 + 60).contains(&now))
    }

    /// Until when `wanted` may not be requested. Names that were not requested before need not wait for the others, except when the CA
    /// asked for a pause or was asked too often. `force` passes over the waits this server set itself.
    fn blocked(&self, wanted: &Wanted, now: i64, force: bool) -> Option<Wait> {
        let mut s = self.clone();
        s.bound(now);
        let mut waits = Vec::new();
        waits.extend(s.paused(&wanted.directory, now).map(|until| Wait { until, reason: "the certificate authority asked for this pause" }));
        let mut recent: Vec<&Attempt> = s.attempts.iter().filter(|a| origin(&a.wanted.directory) == origin(&wanted.directory)).collect();
        recent.sort_by_key(|a| a.at);
        if let Some(a) = recent.iter().rev().nth(MAX_PER_HOUR - 1) {
            waits.push(Wait { until: a.at + HOUR, reason: "four requests within an hour are the most this server makes, to keep within the limits of the certificate authority" });
        }
        if let Some(a) = recent.iter().rfind(|a| a.wanted.shares_limits(wanted)) {
            waits.push(Wait { until: a.at + SPACING, reason: "the last request for these names was made less than 15 minutes ago" });
        }
        if !force {
            waits.extend(s.lost.map(|t| Wait { until: t + AFTER_LOSS, reason: "the record of the earlier requests was damaged, so it is not known what the certificate authority asked for" }));
            let last = s.requested.iter().map(|w| (w, s.next_attempt, s.failures));
            let all = last.chain(s.earlier.iter().map(|e| (&e.wanted, e.next_attempt, e.failures)));
            waits.extend(all.filter(|(w, ..)| w.shares_limits(wanted)).map(|(_, until, failures)| {
                let reason = if s.in_progress(wanted, now).is_some() {
                    "a request for these names is in progress"
                } else if failures > 0 {
                    "the last request for these names failed, and the server waits before it tries again"
                } else {
                    "a certificate for these names was issued a short time ago, and the certificate authority limits how many it issues"
                };
                Wait { until, reason }
            }));
        }
        waits.into_iter().filter(|w| w.until > now).max_by_key(|w| w.until)
    }

    /// An attempt for `wanted` begins: `requested` and `failures` are its own from here on.
    fn begin(&mut self, wanted: &Wanted, now: i64) {
        if self.requested.as_ref() != Some(wanted) {
            let mine = self.earlier.iter().position(|e| e.wanted == *wanted).map(|i| self.earlier.remove(i));
            if let Some(old) = self.requested.replace(wanted.clone()) {
                self.earlier.push(Earlier { wanted: old, failures: self.failures, next_attempt: self.next_attempt });
            }
            self.failures = mine.map_or(0, |e| e.failures);
        }
        self.failures = self.failures.saturating_add(1);
        self.requesting = Some(now);
        self.lost = None;
        self.earlier.retain(|e| e.next_attempt > now);
        let over = self.earlier.len().saturating_sub(MAX_EARLIER);
        self.earlier.drain(..over);
        self.pauses.retain(|p| p.until > now);
        self.attempts.retain(|a| a.at > now - HOUR && a.at <= now);
        self.attempts.push(Attempt { wanted: wanted.clone(), at: now });
    }

    /// What the certificate was requested for, if that is recorded.
    fn issued_for(&self, cert: &CertInfo) -> Option<&Wanted> {
        self.issued.as_ref().filter(|_| self.certificate.as_ref().is_none_or(|c| *c == cert.thumbprint()))
    }

    /// What the certificate in use was requested for. When only its file says where it is from, the names are those it has.
    fn came_from(&self, cert: &CertInfo) -> Option<Wanted> {
        let recorded = self.issued_for(cert);
        match &cert.directory {
            Some(d) if recorded.is_none_or(|w| normal_url(&w.directory) != *d) => Some(Wanted { directory: d.clone(), names: cert.names.iter().cloned().collect() }),
            _ => recorded.cloned(),
        }
    }

    /// The certificate kept for `wanted` and its file, if it can be used now.
    fn kept_for(&self, dir: &Path, wanted: &Wanted, now: i64) -> Option<(CertInfo, Vec<u8>)> {
        let kept = self.kept.iter().find(|k| k.wanted == *wanted)?;
        let file = file_of(dir, "certificate", &wanted.directory, "pem");
        let pem = read_file(&file).ok()?;
        let ck = CertStore::parse((&file, &pem), (&file, &pem)).ok()?;
        let cert = CertInfo::parse(ck.cert.first()?).ok()?;
        (cert.thumbprint() == kept.certificate && cert.valid(now) && cert.covers(&wanted.names)).then_some((cert, pem))
    }

    /// Notes the `Retry-After` of a CA. A longer one that was noted before stays.
    fn pause(&mut self, directory: &str, until: i64) {
        match self.pauses.iter_mut().find(|p| origin(&p.directory) == origin(directory)) {
            Some(p) => p.until = p.until.max(until),
            None => self.pauses.push(Pause { directory: directory.to_owned(), until }),
        }
    }

    fn port_error(&self, config: &Config, settings: &AcmeConfig) -> Option<String> {
        let p = self.port_error.as_ref().filter(|p| p.listen == settings.http_listen && config.listen.http != Some(p.listen))?;
        Some(format!("exmail cannot listen on {} ({}); it tries again every minute", p.listen, p.error))
    }

    fn failed(&mut self, now: i64, error: String) {
        self.last_error = Some(error);
        self.last_error_at = now;
    }
}

/// The parts of a certificate the decisions are made on.
#[derive(Debug, Clone)]
struct CertInfo {
    der: CertificateDer<'static>,
    names: BTreeSet<String>,
    issuer: String,
    not_before: i64,
    not_after: i64,
    /// The directory it is from, if its file says so.
    directory: Option<String>,
}

impl CertInfo {
    fn parse(der: &CertificateDer<'_>) -> anyhow::Result<CertInfo> {
        let (_, c) = x509_parser::parse_x509_certificate(der).context("the certificate cannot be parsed")?;
        let names = match c.subject_alternative_name().context("the subject alternative names cannot be parsed")? {
            Some(san) => san.value.general_names.iter().filter_map(|n| if let GeneralName::DNSName(d) = n { Some(d.to_ascii_lowercase()) } else { None }).collect(),
            None => BTreeSet::new(),
        };
        Ok(CertInfo {
            der: der.clone().into_owned(),
            names,
            issuer: c.issuer().to_string(),
            not_before: c.validity().not_before.timestamp(),
            not_after: c.validity().not_after.timestamp(),
            directory: None,
        })
    }

    fn thumbprint(&self) -> String {
        crate::certificates::thumbprint(&self.der)
    }

    fn valid(&self, now: i64) -> bool {
        (self.not_before..self.not_after).contains(&now)
    }

    fn lifetime(&self) -> i64 {
        (self.not_after - self.not_before).max(0)
    }

    /// When less than a third of the life remains: 30 days of 90, 15 of 45, 2 of 6.
    fn renew_at(&self) -> i64 {
        self.not_after - self.lifetime() / 3
    }

    fn covers(&self, names: &[String]) -> bool {
        names.iter().all(|n| self.names.contains(n))
    }
}

/// Why a certificate has to be requested now, if it has to.
fn due(cert: Option<&CertInfo>, state: &Status, wanted: &Wanted, now: i64) -> Option<&'static str> {
    let Some(cert) = cert else { return Some("there is no certificate yet") };
    match state.issued_for(cert) {
        None => return Some("it is not recorded what the certificate was requested for"),
        Some(i) if normal_url(&i.directory) != normal_url(&wanted.directory) => return Some("the certificate comes from another directory"),
        // Compared with the names requested and not with those issued: a CA may add names of its own.
        Some(i) if !i.same_names(wanted) => return Some("the configured names changed"),
        Some(_) => {}
    }
    if !cert.covers(&wanted.names) {
        return Some("the certificate does not have all configured names");
    }
    (now > cert.renew_at()).then_some("less than a third of the lifetime is left")
}

/// Checks what the CA sent before it replaces a certificate that works, and returns it as the content of `certificate.pem`.
fn check_issued(chain: &str, key: &str, names: &[String], now: i64) -> anyhow::Result<(CertInfo, String)> {
    let mut certs = Vec::new();
    for item in rustls_pemfile::read_all(&mut chain.as_bytes()) {
        // The cause may quote a line of the text, and nothing that could be a key is logged.
        match item.map_err(|_| anyhow::anyhow!("the CA's answer is not valid PEM"))? {
            rustls_pemfile::Item::X509Certificate(c) => certs.push(c),
            _ => bail!("the CA's answer holds something other than certificates"),
        }
    }
    let info = CertInfo::parse(certs.first().context("the CA's answer holds no certificate")?)?;
    let private = rustls_pemfile::private_key(&mut key.as_bytes()).ok().flatten().context("no private key")?;
    CertifiedKey::from_der(certs, private, &aws_lc_rs::default_provider())
        .and_then(|ck| ck.keys_match())
        .context("the certificate does not belong to the private key it was requested for")?;
    if let Some(missing) = names.iter().find(|n| !info.names.contains(*n)) {
        bail!("the certificate does not have the name {missing}");
    }
    ensure!(info.not_after > now, "the certificate expired on {}", crate::utc(info.not_after));
    ensure!(info.not_before <= now + HOUR, "the certificate is not valid before {} (is the clock of this server right?)", crate::utc(info.not_before));
    Ok((info, format!("{}\n{key}", chain.trim_end())))
}

/// An error with everything it was caused by; hyper's own text is only "client error (Connect)".
fn causes(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut next = e.source();
    while let Some(s) = next {
        let part = s.to_string();
        if !text.contains(&part) {
            text = format!("{text}: {part}");
        }
        next = s.source();
    }
    text
}

/// The seconds of a `Retry-After`, which is a number or a date (RFC 9110).
fn retry_after(value: &str) -> Option<u64> {
    let value = value.trim();
    value.parse().ok().or_else(|| httpdate::parse_http_date(value).ok().map(|t| t.duration_since(SystemTime::now()).map_or(0, |d| d.as_secs() + 1)))
}

/// The connection to the CA: HTTPS with the crypto provider named (the process-wide default is not touched and not needed), a time limit
/// on every request and a size limit on every answer.
struct Http {
    client: Client<hyper_rustls::HttpsConnector<HttpConnector>, BodyWrapper<Bytes>>,
    /// Seconds of the last `Retry-After` that came with a refusal.
    retry_after: Arc<AtomicU64>,
}

impl Http {
    /// `own` are trusted besides the roots of the system.
    fn new(own: &[CertificateDer<'static>], retry_after: Arc<AtomicU64>) -> anyhow::Result<Http> {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        for c in own {
            roots.add(c.clone()).context("the root certificate set with Set-AcmeConfig")?;
        }
        ensure!(!roots.is_empty(), "this server has no trusted root certificates (package ca-certificates)");
        let tls = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = hyper_rustls::HttpsConnectorBuilder::new().with_tls_config(tls).https_only().enable_http1().build();
        Ok(Http { client: Client::builder(TokioExecutor::new()).build(connector), retry_after })
    }
}

impl HttpClient for Http {
    fn request(&self, req: axum::http::Request<BodyWrapper<Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, AcmeError>> + Send>> {
        let uri = req.uri().clone();
        let last = self.retry_after.clone();
        let other = |text: String| AcmeError::Other(text.into());
        if last.load(Ordering::Relaxed) > 0 {
            return Box::pin(async move { Err(other(format!("{uri}: not asked, because the CA has just asked for a pause"))) });
        }
        let answer = self.client.request(req);
        Box::pin(async move {
            let work = async {
                let (mut parts, body) = answer.await.map_err(|e| other(format!("{uri}: {}", causes(&e))))?.into_parts();
                let body = axum::body::to_bytes(Body::new(body), MAX_ANSWER).await.map_err(|e| other(format!("{uri}: {}", causes(&e))))?;
                let wait = parts.headers.get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(retry_after);
                if let Some(n) = wait {
                    // The library adds the number to the clock, which panics when the sum is out of range.
                    parts.headers.insert(header::RETRY_AFTER, n.min(MAX_RETRY_AFTER as u64).into());
                }
                if !parts.status.is_success() {
                    if let Some(n) = wait {
                        last.store(n, Ordering::Relaxed);
                    }
                    // An error page of a proxy is not a problem document; reading it as one would hide the status.
                    if !parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.contains("json")) {
                        return Err(other(format!("{uri}: HTTP {}", parts.status)));
                    }
                }
                Ok(BytesResponse { parts, body: Box::new(body) })
            };
            timeout(REQUEST_TIME, work).await.unwrap_or_else(|_| Err(other(format!("{uri}: no answer within {} seconds", REQUEST_TIME.as_secs()))))
        })
    }
}

/// The answers to the challenges of the request in progress: token and key authorization.
#[derive(Debug, Clone, Default)]
struct Tokens(Arc<RwLock<HashMap<String, String>>>);

impl Tokens {
    fn add(&self, token: &str, answer: &str) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).insert(token.to_owned(), answer.to_owned());
    }

    fn clear(&self) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// The response to a request for a challenge that is known; `None` for everything else.
    fn answer(&self, method: &Method, path: &str) -> Option<Response> {
        if !matches!(*method, Method::GET | Method::HEAD) {
            return None;
        }
        let text = self.0.read().unwrap_or_else(|e| e.into_inner()).get(path.strip_prefix(CHALLENGE_PATH)?)?.clone();
        Some(([(header::CONTENT_TYPE, "text/plain")], text).into_response())
    }
}

/// The open connections of the responder by where they come from. An entry goes with its last connection, so there are never more than
/// [`MAX_CONNECTIONS`].
#[derive(Debug, Clone, Default)]
struct Sources(Arc<Mutex<HashMap<IpAddr, usize>>>);

/// One connection in [`Sources`], counted until this is dropped.
#[derive(Debug)]
struct Counted(Sources, IpAddr);

impl Sources {
    /// `None` when the source has as many connections as it may have.
    fn enter(&self, ip: IpAddr) -> Option<Counted> {
        // An IPv4 client of an IPv6 socket is `::ffff:a.b.c.d`. An IPv6 host has a whole /64 to choose its address from.
        let ip = ip.to_canonical();
        let (source, private) = match ip {
            IpAddr::V4(a) => (ip, a.is_private() || a.is_loopback() || a.is_link_local()),
            IpAddr::V6(a) => (Ipv6Addr::from_bits(a.to_bits() >> 64 << 64).into(), a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local()),
        };
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let n = open.get(&source).copied().unwrap_or(0);
        if n >= if private { MAX_PER_PRIVATE_SOURCE } else { MAX_PER_SOURCE } {
            return None;
        }
        open.insert(source, n + 1);
        Some(Counted(self.clone(), source))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut open = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        match open.get_mut(&self.1) {
            Some(n) if *n > 1 => *n -= 1,
            _ => drop(open.remove(&self.1)),
        }
    }
}

/// The responder's answer: the challenge, a redirect to this server's HTTPS address, or 404. The address is the configured one,
/// never the `Host` header, which would let anyone make links here that lead elsewhere.
fn respond(tokens: &Tokens, hostname: &str, method: &Method, path: &str) -> Response {
    if let Some(r) = tokens.answer(method, path) {
        return r;
    }
    if matches!(*method, Method::GET | Method::HEAD)
        && !path.starts_with(CHALLENGE_PATH)
        && let Ok(to) = HeaderValue::from_str(&format!("https://{hostname}/"))
    {
        return (StatusCode::FOUND, [(header::LOCATION, to)]).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

/// The ACME client of the running server. It follows the settings in the store, which the cmdlets change, from this process or another.
pub struct Service {
    config: Config,
    store: Store,
    tokens: Tokens,
}

impl Service {
    pub fn new(config: &Config, store: &Store) -> Arc<Service> {
        Arc::new(Service { config: config.clone(), store: store.clone(), tokens: Tokens::default() })
    }

    /// The plain-HTTP listener with the challenges answered in front of it: the proxy that forwards them, or the CA itself, need not be in
    /// `[proxy] trusted`. Every other request reaches `app` as before, and all of them do while no certificate is being requested.
    pub fn on_plain_http(&self, app: Router) -> Router {
        app.layer(axum::middleware::from_fn_with_state(self.tokens.clone(), |State(tokens): State<Tokens>, req: Request, next: Next| async move {
            match tokens.answer(req.method(), req.uri().path()) {
                Some(r) => r,
                None => next.run(req).await,
            }
        }))
    }

    /// Runs the responder and the renewals while they are enabled. Never returns: a failure here must not stop the mail service.
    pub async fn run(&self, certs: Arc<CertStore>, stop: tokio::sync::watch::Receiver<bool>) {
        tokio::join!(self.follow(certs, stop), self.watch_end());
    }

    /// Logs every day that the certificate ends and is not renewed.
    async fn watch_end(&self) {
        // By then the responder has its port, or not.
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            let text = caught(async { Ok(self.ending(now()).await) }).await.unwrap_or_else(|e| Some(format!("{e:#}")));
            if let Some(text) = &text {
                warn!("ACME: {text}");
            }
            tokio::time::sleep(seconds(if text.is_some() { DAY } else { HOUR })).await;
        }
    }

    /// What to say when the ACME certificate in use ends soon and nothing is going to renew it.
    async fn ending(&self, now: i64) -> Option<String> {
        let dir = directory_of(&self.config);
        // With [tls] another certificate is in use. Files that cannot be read are reported where they are read.
        let cert = current(&dir).ok().flatten().filter(|c| self.config.tls.is_none() && c.not_after <= now + ENDING)?;
        let why = match self.store.load_acme_config().await {
            Err(e) => format!("the settings cannot be read ({e}); Set-AcmeConfig -Force replaces damaged ones"),
            Ok(s) => match wanted(&self.config, &s) {
                Err(None) => "the automatic certificate is not enabled (Set-AcmeConfig)".into(),
                Err(Some(why)) => why,
                Ok(wanted) => match Status::read(&dir, now) {
                    Err(e) => format!("{} cannot be read: {e}", dir.join("state.json").display()),
                    Ok(state) => {
                        let failed = state.requested.as_ref() == Some(&wanted) && state.failures > 1 && state.in_progress(&wanted, now).is_none();
                        if let Some(e) = state.port_error(&self.config, &s) {
                            e
                        } else if let Some(w) = state.blocked(&wanted, now, false).filter(|w| w.until >= cert.not_after) {
                            format!("nothing is requested before {}: {}", crate::utc(w.until), w.reason)
                        } else if failed {
                            format!("the last {} requests failed: {}", state.failures, state.last_error.unwrap_or_default())
                        } else {
                            return None;
                        }
                    }
                },
            },
        };
        let end = if cert.not_after > now { "ends" } else { "ended" };
        Some(format!("the certificate in use {end} on {} and is not renewed: {why}", crate::utc(cert.not_after)))
    }

    async fn follow(&self, certs: Arc<CertStore>, stop: tokio::sync::watch::Receiver<bool>) {
        loop {
            let settings = match self.store.load_acme_config().await {
                Ok(s) => s,
                Err(e) => {
                    error!(error = %e, "ACME: the settings cannot be read; nothing is requested. Set-AcmeConfig -Force replaces damaged ones");
                    // Until `Set-AcmeConfig -Force` replaced the record. No other cmdlet changes one that cannot be read.
                    while self.store.load_acme_config().await.is_err() {
                        tokio::time::sleep(POLL_STORE).await;
                    }
                    continue;
                }
            };
            match Acme::new(&self.config, &settings, &self.store, &self.tokens) {
                Ok(acme) => {
                    info!(names = %acme.wanted.names.join(", "), directory = %acme.wanted.directory, "ACME: the certificate is requested and renewed automatically");
                    // Dropping the work closes the port and ends the request in progress. Its waits are in state.json already. A change
                    // that the request does not depend on lets it finish first.
                    tokio::select! {
                        () = acme.run(&certs, &stop) => {}
                        () = self.changed(&settings, |new| acme.busy.load(Ordering::Relaxed) && acme.wanted_by(new)) => info!("ACME: the settings changed"),
                    }
                    acme.ended();
                    self.tokens.clear();
                }
                Err(why) => {
                    if let Some(why) = why {
                        warn!(why, "ACME: enabled, but no certificate is requested");
                    }
                    match self.store.acme_request().await {
                        Ok(Some(r)) => {
                            warn!("ACME: a request for a new certificate is dropped, because the automatic certificate is not in use");
                            forget(&self.store, &r).await;
                        }
                        Ok(None) => {}
                        Err(e) => warn!(error = %e, "ACME: the store cannot be read"),
                    }
                    self.changed(&settings, |_| false).await;
                }
            }
        }
    }

    /// Returns when the store has other settings, unless they can wait.
    async fn changed(&self, settings: &Arc<AcmeConfig>, can_wait: impl Fn(&AcmeConfig) -> bool) {
        let mut logged = false;
        loop {
            tokio::time::sleep(POLL_STORE).await;
            match self.store.load_acme_config().await {
                Ok(new) if !Arc::ptr_eq(&new, settings) && new != *settings && !can_wait(&new) => return,
                Ok(_) => logged = false,
                Err(e) if !logged => {
                    warn!(error = %e, "ACME: the settings cannot be read; the ones in use stay");
                    logged = true;
                }
                Err(_) => {}
            }
        }
    }
}

async fn forget(store: &Store, request: &AcmeRequest) {
    if let Err(e) = store.remove_acme_request(&request.id).await {
        warn!(error = %e, "ACME: a request that is dealt with cannot be removed from the store");
    }
}

/// Requests, renews and installs the certificate for one version of the settings.
struct Acme {
    config: Config,
    store: Store,
    dir: PathBuf,
    email: Option<String>,
    roots: Vec<CertificateDer<'static>>,
    wanted: Wanted,
    http_listen: SocketAddr,
    /// `[listen] http`, where a proxy in front may send the challenges.
    plain_listen: Option<SocketAddr>,
    tokens: Tokens,
    /// The responder has its port.
    bound: AtomicBool,
    port_error: Mutex<Option<PortError>>,
    /// A request is in progress.
    busy: AtomicBool,
    /// Seconds of the last `Retry-After` of the attempt in progress.
    retry_after: Arc<AtomicU64>,
}

/// What is to be requested with these settings; otherwise why nothing is, when they are enabled.
fn wanted(config: &Config, settings: &AcmeConfig) -> Result<Wanted, Option<String>> {
    if !settings.enabled {
        return Err(None);
    }
    if config.tls.is_some() {
        return Err(Some("[tls] in exmail.toml names the certificate".into()));
    }
    settings.check(&config.hostname, &config.domains).map_err(Some)?;
    Ok(unchecked(config, settings))
}

fn unchecked(config: &Config, settings: &AcmeConfig) -> Wanted {
    Wanted { directory: normal_url(&settings.directory_url), names: settings.names(&config.hostname, &config.domains) }
}

/// The state for the cmdlets, from the files only. Unlike the server it makes a difference between no file and one that must not be read.
pub fn state(config: &Config, settings: &AcmeConfig, now: i64) -> std::io::Result<AcmeState> {
    let (dir, wanted) = (directory_of(config), unchecked(config, settings));
    let state = Status::read(&dir, now)?;
    let cert = current(&dir)?;
    // What was said about other names or another directory is not about these.
    let same = state.requested.as_ref() == Some(&wanted);
    let requesting = state.in_progress(&wanted, now);
    let valid = cert.as_ref().filter(|c| c.valid(now));
    let from = valid.and_then(|c| state.came_from(c));
    let needed = due(cert.as_ref(), &state, &wanted, now);
    Ok(AcmeState {
        kept: valid.and_then(|c| state.issued_for(c)) != Some(&wanted) && state.kept_for(&dir, &wanted, now).is_some(),
        unknown_directory: valid.is_some() && from.is_none(),
        other_directory: from.map(|f| f.directory).filter(|d| normal_url(d) != wanted.directory),
        needed,
        wait: state.blocked(&wanted, now, false),
        forced_wait: state.blocked(&wanted, now, true),
        renewal: cert.as_ref().map(CertInfo::renew_at),
        expires: cert.as_ref().map(|c| c.not_after),
        // The one in progress was counted when it began.
        failures: if same { state.failures - u32::from(requesting.is_some() && state.failures > 0) } else { 0 },
        port_error: state.port_error(config, settings),
        last_error: state.last_error.filter(|_| same && requesting.is_none()).map(|e| (state.last_error_at, e)),
        requesting,
    })
}

/// The certificate on disk, if it can be used. An error says that it is not known whether there is one.
fn current(dir: &Path) -> std::io::Result<Option<CertInfo>> {
    let file = dir.join("certificate.pem");
    let pem = match read_file(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    let ck = CertStore::parse((&file, &pem), (&file, &pem));
    Ok(ck.ok().and_then(|ck| CertInfo::parse(ck.cert.first()?).ok()).map(|c| CertInfo { directory: directory_in(&pem), ..c }))
}

impl Acme {
    fn new(config: &Config, settings: &AcmeConfig, store: &Store, tokens: &Tokens) -> Result<Acme, Option<String>> {
        let wanted = wanted(config, settings)?;
        let roots = settings.root_certificates.iter().map(|r| crate::certificates::decode_root(r)).collect::<Option<_>>().ok_or_else(|| Some("the stored root certificate is damaged".to_owned()))?;
        Ok(Acme {
            config: config.clone(),
            store: store.clone(),
            dir: directory_of(config),
            email: settings.contact_email.clone(),
            roots,
            wanted,
            http_listen: settings.http_listen,
            plain_listen: config.listen.http,
            tokens: tokens.clone(),
            bound: AtomicBool::new(false),
            port_error: Mutex::default(),
            busy: AtomicBool::new(false),
            retry_after: Arc::default(),
        })
    }

    /// The same certificate is wanted with other settings.
    fn wanted_by(&self, settings: &AcmeConfig) -> bool {
        wanted(&self.config, settings).is_ok_and(|w| w == self.wanted)
    }

    /// Runs the responder and the renewals. Never returns.
    async fn run(&self, certs: &CertStore, stop: &tokio::sync::watch::Receiver<bool>) {
        use futures_util::FutureExt as _;
        loop {
            // What another process or a failure here left unfinished.
            self.ended();
            let work = async { tokio::join!(self.responder(stop.clone()), self.renewals(certs)) };
            if std::panic::AssertUnwindSafe(work).catch_unwind().await.is_err() {
                error!("ACME: unexpected failure in the certificate task; it starts again in an hour");
            }
            self.bound.store(false, Ordering::Relaxed);
            self.busy.store(false, Ordering::Relaxed);
            tokio::time::sleep(seconds(HOUR)).await;
        }
    }

    /// Answers the CA on `http_listen`. Nothing else of exmail can be reached there.
    async fn responder(&self, stop: tokio::sync::watch::Receiver<bool>) {
        if self.plain_listen == Some(self.http_listen) {
            info!(addr = %self.http_listen, "ACME challenges are answered by the plain-HTTP listener ([listen] http)");
            return;
        }
        let mut logged = false;
        let listener = loop {
            match TcpListener::bind(self.http_listen).await {
                Ok(l) => break l,
                Err(e) if !logged => {
                    error!(addr = %self.http_listen, error = %e, "ACME: cannot listen for the challenges (Set-AcmeConfig -HttpListen); mail service is not affected, trying again every minute");
                    self.set_port_error(Some(e.to_string()));
                    logged = true;
                }
                Err(e) => debug!(addr = %self.http_listen, error = %e, "ACME: still cannot listen for the challenges"),
            }
            tokio::time::sleep(BIND_RETRY).await;
        };
        info!(addr = %self.http_listen, "ACME challenge responder listening");
        self.set_port_error(None);
        self.bound.store(true, Ordering::Relaxed);
        self.serve_challenges(listener, stop).await;
    }

    /// Notes for `Get-AcmeConfig` whether the port could be opened.
    fn set_port_error(&self, error: Option<String>) {
        let error = error.map(|error| PortError { listen: self.http_listen, error });
        self.port_error.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&error);
        // One that cannot be read must not be replaced.
        if let Ok(state) = self.status()
            && state.port_error != error
        {
            self.save(&state);
        }
    }

    async fn serve_challenges(&self, listener: TcpListener, stop: tokio::sync::watch::Receiver<bool>) {
        let (tokens, hostname) = (self.tokens.clone(), Arc::<str>::from(self.config.hostname.as_str()));
        let app = Router::new().fallback(move |req: Request| {
            let r = respond(&tokens, &hostname, req.method(), req.uri().path());
            async move { r }
        });
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let sources = Sources::default();
        loop {
            // Further connections wait in the kernel's queue until one ends, which takes CONNECTION_TIME at most.
            let Ok(slot) = slots.clone().acquire_owned().await else { return };
            let (tcp, peer) = match listener.accept().await {
                Ok(c) => c,
                Err(e) => {
                    warn!(error = %e, "ACME challenge responder: accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let Some(counted) = sources.enter(peer.ip()) else {
                debug!(%peer, "ACME challenge responder: too many connections from this address");
                continue; // closes it
            };
            let (app, mut stop) = (app.clone(), stop.clone());
            tokio::spawn(async move {
                let _held = (slot, counted);
                let mut builder = auto::Builder::new(TokioExecutor::new());
                builder.http1().timer(TokioTimer::new()).header_read_timeout(HEADER_TIME).max_buf_size(MAX_HEAD).keep_alive(false);
                let builder = builder.http1_only();
                tokio::select! {
                    _ = timeout(CONNECTION_TIME, builder.serve_connection(TokioIo::new(tcp), TowerToHyperService::new(app))) => {}
                    _ = stop.wait_for(|s| *s) => {}
                }
            });
        }
    }

    async fn renewals(&self, certs: &CertStore) {
        // The listeners come first; the responder also has its port by then.
        tokio::time::sleep(Duration::from_secs(1)).await;
        loop {
            // One that stays in the store (it waits for the port) is looked at again with the next check, not every few seconds.
            let seen = self.pending().await;
            let wait = self.check(certs).await;
            let until = tokio::time::Instant::now() + seconds(wait.max(30));
            while tokio::time::Instant::now() < until {
                tokio::time::sleep(POLL_STORE).await;
                let pending = self.pending().await;
                if pending.is_some() && pending != seen {
                    break;
                }
            }
        }
    }

    async fn pending(&self) -> Option<String> {
        self.store.acme_request().await.ok().flatten().map(|r| r.id)
    }

    /// The request of an administrator that is to be taken up now. One that was taken up before (exmail was stopped before it could be
    /// removed) or is too old is removed.
    async fn asked(&self, state: &Status) -> Option<AcmeRequest> {
        let request = self.store.acme_request().await.unwrap_or_else(|e| {
            warn!(error = %e, "ACME: the store cannot be read");
            None
        })?;
        let age = now() - request.at;
        if state.answered.as_ref() == Some(&request.id) {
            debug!("ACME: a request was taken up before");
        } else if (-HOUR..=REQUEST_AGE).contains(&age) {
            return Some(request);
        } else {
            warn!(age, "ACME: a request for a new certificate is dropped, because it is not from the last 24 hours");
        }
        forget(&self.store, &request).await;
        None
    }

    /// Looks at the certificate and requests a new one when it is time or an administrator asked for it. Returns the seconds until the
    /// next look.
    async fn check(&self, certs: &CertStore) -> i64 {
        let (mut cert, mut state) = match self.current().and_then(|c| Ok((c, self.status()?))) {
            Ok(r) => r,
            Err(e) => {
                error!(dir = %self.dir.display(), error = %e, "ACME: the certificate or the state cannot be read; nothing is requested, because the waits are not known");
                return UNREADABLE;
            }
        };
        if state.bound(now()) {
            warn!("ACME: a wait was further ahead than any can be, so the clock was wrong; it is shortened");
            self.save(&state);
        }
        if let Some(kept) = self.restore(cert.as_ref(), &mut state, certs) {
            cert = Some(kept);
        }
        let asked = self.asked(&state).await;
        let interval = jitter(cert.as_ref().map_or(CHECK_INTERVAL, |c| (c.lifetime() / 12).clamp(300, CHECK_INTERVAL)));
        let why = match (due(cert.as_ref(), &state, &self.wanted, now()), &cert) {
            (Some(why), _) => why,
            (None, _) if asked.is_some() => "an administrator asked for a new certificate",
            (None, Some(c)) => {
                if let Some(until) = state.paused(&self.wanted.directory, now()) {
                    return interval.min(until - now());
                }
                match self.suggested(c, &mut state, interval).await {
                    Some(at) if at <= now() => "the CA asks for the renewal",
                    // Asked again when the CA said, so that an earlier date is noticed.
                    Some(at) => return interval.min(at - now()).min(state.ari.as_ref().map_or(interval, |a| a.next - now())),
                    None => return interval,
                }
            }
            (None, None) => return interval,
        };
        let start = now();
        if let Some(wait) = state.blocked(&self.wanted, start, asked.as_ref().is_some_and(|r| r.force)) {
            if let Some(r) = &asked {
                warn!(reason = wait.reason, not_before = %crate::utc(wait.until), "ACME: the request for a new certificate is refused");
                forget(&self.store, r).await;
            }
            info!(why, next_attempt = %crate::utc(wait.until), reason = wait.reason, last_error = state.last_error.as_deref().unwrap_or("-"), "ACME: waiting before the next request");
            return interval.min(wait.until - start);
        }
        if !self.bound.load(Ordering::Relaxed) && self.plain_listen.is_none() {
            // The CA could not reach us, and would count the failure. The request of an administrator waits as well.
            return BIND_RETRY.as_secs() as i64;
        }
        // A certificate that may exist already is not requested again soon; one that lives for a day must be replaced before it ends.
        let hold = match &cert {
            Some(c) if state.issued.as_ref() == Some(&self.wanted) => AFTER_ISSUE.min(c.lifetime() / 3),
            _ => AFTER_ISSUE,
        };
        state.begin(&self.wanted, start);
        let failures = state.failures;
        let soon = start + backoff(failures);
        state.next_attempt = soon;
        state.failed(start, "the request has not ended: it is in progress, or exmail was stopped or the settings were changed before its end".into());
        if let Some(r) = &asked {
            state.answered = Some(r.id.clone());
        }
        if !self.save(&state) {
            error!("ACME: no certificate is requested while the state cannot be saved, to keep within the limits of the CA");
            return HOUR;
        }
        // From here on state.json says that it was taken up.
        if let Some(r) = &asked {
            forget(&self.store, r).await;
        }
        info!(why, names = %self.wanted.names.join(", "), directory = %self.wanted.directory, "ACME: requesting a certificate");
        self.retry_after.store(0, Ordering::Relaxed);
        self.busy.store(true, Ordering::Relaxed);
        let mut sent = false;
        let answer = timeout(ATTEMPT_TIME, caught(self.request(&mut state, &mut sent, hold))).await.unwrap_or_else(|_| bail!("the request took too long"));
        self.tokens.clear();
        let result = match answer {
            // The store is asked once more: what was changed a moment ago must not be overtaken by this certificate.
            Ok(_) if !self.still_wanted().await => Err(anyhow::anyhow!("the certificate is not used, because the settings were changed while it was requested")),
            Ok((chain, key)) => self.install(&chain, &key, &mut state, certs),
            Err(e) => Err(e),
        };
        let end = now();
        state.requesting = None;
        // The time until the next attempt counts from the end of this one.
        if let Some(a) = state.attempts.last_mut() {
            a.at = end;
        }
        if let Some(asked) = self.asked_pause() {
            state.pause(&self.wanted.directory, end + asked);
        }
        match result {
            Ok(new) => {
                info!(names = %self.wanted.names.join(", "), issuer = %new.issuer, not_after = %crate::utc(new.not_after), "ACME: new certificate in use");
                state.failures = 0;
                state.next_attempt = end + AFTER_ISSUE.min(new.lifetime() / 3);
                (state.last_error, state.last_error_at) = (None, 0);
            }
            Err(e) => {
                let text: String = format!("{e:#}").chars().map(|c| if c.is_control() { ' ' } else { c }).take(2000).collect();
                state.next_attempt = soon.max(if sent { end + hold } else { 0 });
                let next = state.blocked(&self.wanted, end, false).map_or(state.next_attempt, |w| w.until);
                error!(error = %text, failures, next_attempt = %crate::utc(next),
                    certificate_in_use_until = %cert.as_ref().map_or("none (self-signed)".to_owned(), |c| crate::utc(c.not_after)), "ACME: no new certificate");
                state.failed(end, text);
            }
        }
        self.save(&state);
        self.busy.store(false, Ordering::Relaxed);
        interval.min(state.blocked(&self.wanted, end, false).map_or(0, |w| w.until - end))
    }

    async fn still_wanted(&self) -> bool {
        self.store.load_acme_config().await.map_or(true, |s| self.wanted_by(&s))
    }

    /// The pause the CA asked for during the attempt.
    fn asked_pause(&self) -> Option<i64> {
        match self.retry_after.swap(0, Ordering::Relaxed) {
            0 => None,
            n => Some(i64::try_from(n).unwrap_or(MAX_RETRY_AFTER).min(MAX_RETRY_AFTER)),
        }
    }

    /// Notes that no request is in progress any more, and the pause the CA asked for in one that was ended from outside.
    fn ended(&self) {
        let asked = self.asked_pause();
        match self.status() {
            Ok(mut state) if asked.is_some() || state.requesting.is_some() => {
                state.requesting = None;
                if let Some(asked) = asked {
                    state.pause(&self.wanted.directory, now() + asked);
                }
                self.save(&state);
            }
            Ok(_) => {}
            Err(e) => warn!(error = %e, pause = asked, "ACME: the state cannot be read"),
        }
    }

    fn current(&self) -> std::io::Result<Option<CertInfo>> {
        current(&self.dir)
    }

    /// Replaces the certificate, if the new one is good, and puts it into use for all listeners.
    fn install(&self, chain: &str, key: &str, state: &mut Status, certs: &CertStore) -> anyhow::Result<CertInfo> {
        let (info, pem) = check_issued(chain, key, &self.wanted.names, now()).context("the new certificate is refused")?;
        self.replace(&info, pem.as_bytes(), state, certs)?;
        Ok(info)
    }

    /// Uses the certificate kept from this directory again, when the settings came back to it.
    fn restore(&self, cert: Option<&CertInfo>, state: &mut Status, certs: &CertStore) -> Option<CertInfo> {
        if cert.is_some_and(|c| state.issued_for(c) == Some(&self.wanted)) {
            return None;
        }
        let (kept, pem) = state.kept_for(&self.dir, &self.wanted, now())?;
        match self.replace(&kept, &pem, state, certs) {
            Ok(()) => {
                self.save(state);
                info!(directory = %self.wanted.directory, not_after = %crate::utc(kept.not_after), "ACME: the certificate kept from this directory is used again");
                Some(kept)
            }
            Err(e) => {
                error!(error = format!("{e:#}"), "ACME: the certificate kept from this directory cannot be used again");
                None
            }
        }
    }

    /// Puts `new` in the place of the certificate in use, which is kept unless it is from the same directory. Each step leaves files that
    /// belong together: `state.json` names the new certificate before it is there, and until then does not fit the old one.
    fn replace(&self, new: &CertInfo, pem: &[u8], state: &mut Status, certs: &CertStore) -> anyhow::Result<()> {
        let file = self.dir.join("certificate.pem");
        if let Some(old) = self.current()?.filter(|c| c.valid(now())) {
            let keep = |to: PathBuf, pem: &[u8]| write_atomic(&to, pem).with_context(|| format!("writing {}", to.display()));
            match state.came_from(&old) {
                Some(from) if normal_url(&from.directory) != self.wanted.directory => {
                    let directory = normal_url(&from.directory);
                    keep(file_of(&self.dir, "certificate", &directory, "pem"), &with_directory(&directory, &read_file(&file)?))?;
                    state.kept.retain(|k| normal_url(&k.wanted.directory) != directory);
                    state.kept.push(Kept { wanted: from, certificate: old.thumbprint() });
                    // The one of the wanted directory goes below, when it is not needed any more.
                    let others = |k: &Kept| normal_url(&k.wanted.directory) != self.wanted.directory;
                    if state.kept.iter().filter(|k| others(k)).count() > MAX_KEPT
                        && let Some(oldest) = state.kept.iter().position(others)
                    {
                        self.forget_kept(&state.kept.remove(oldest).wanted.directory);
                    }
                }
                Some(_) => {}
                None => {
                    keep(self.dir.join("certificate-unknown.pem"), &read_file(&file)?)?;
                    warn!("ACME: it is not recorded where the certificate in use comes from; it is kept in certificate-unknown.pem");
                }
            }
        }
        let before = (state.issued.replace(self.wanted.clone()), state.certificate.replace(new.thumbprint()));
        let done = || {
            ensure!(self.save(state), "the state cannot be saved");
            write_atomic(&file, &with_directory(&self.wanted.directory, pem)).with_context(|| format!("writing {}", file.display()))?;
            certs.reload()
        };
        if let Err(e) = done() {
            (state.issued, state.certificate) = before;
            return Err(e);
        }
        // What was kept from this directory is older, or is this one.
        state.kept.retain(|k| normal_url(&k.wanted.directory) != self.wanted.directory);
        self.forget_kept(&self.wanted.directory);
        Ok(())
    }

    fn forget_kept(&self, directory: &str) {
        let file = file_of(&self.dir, "certificate", &normal_url(directory), "pem");
        if let Err(e) = std::fs::remove_file(&file)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(file = %file.display(), error = %e, "ACME: a certificate that is not needed any more cannot be removed");
        }
    }

    /// The state. A damaged one is replaced at once, so that the wait for that begins now and not at every look.
    fn status(&self) -> std::io::Result<Status> {
        let now = now();
        let state = Status::read(&self.dir, now)?;
        if state.lost == Some(now) {
            error!(dir = %self.dir.display(), "ACME: state.json is damaged and replaced; nothing is requested for 24 hours, except with New-ExchangeCertificate -Acme -Force");
            self.save(&state);
        }
        Ok(state)
    }

    fn save(&self, state: &Status) -> bool {
        let file = self.dir.join("state.json");
        let state = Status { port_error: self.port_error.lock().unwrap_or_else(|e| e.into_inner()).clone(), ..state.clone() };
        let r = serde_json::to_vec_pretty(&state).map_err(std::io::Error::other).and_then(|d| write_atomic(&file, &d));
        if let Err(e) = &r {
            error!(file = %file.display(), error = %e, "ACME: cannot save the state");
        }
        r.is_ok()
    }

    fn client(&self) -> anyhow::Result<Box<dyn HttpClient>> {
        Ok(Box::new(Http::new(&self.roots, self.retry_after.clone())?))
    }

    fn account_file(&self) -> PathBuf {
        file_of(&self.dir, "account", &self.wanted.directory, "json")
    }

    /// The account made earlier at this directory.
    async fn saved_account(&self) -> anyhow::Result<Option<Account>> {
        let file = self.account_file();
        let data = match read_file(&file) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        // Everything the library checks before it contacts the CA, so that no later failure is taken for a damaged file. A cause may quote
        // the file, which holds the key of the account.
        let loaded = serde_json::from_slice::<SavedAccount>(&data).ok().and_then(|s| {
            let credentials = serde_json::from_value::<AccountCredentials>(s.credentials.clone()).ok()?;
            Key::from_pkcs8_der(credentials.private_key().clone_key()).ok()?;
            s.credentials["directory"].is_string().then_some((s, credentials))
        });
        let Some((saved, credentials)) = loaded else {
            warn!(file = %file.display(), "ACME: the saved account is damaged; a new one is made");
            return Ok(None);
        };
        if saved.directory != self.wanted.directory {
            return Ok(None);
        }
        let again = SavedAccount { email: self.email.clone(), credentials: saved.credentials, directory: saved.directory };
        let account = Account::builder_with_http(self.client()?).from_credentials(credentials).await.context("the ACME directory")?;
        if saved.email != self.email {
            let contact = self.contact();
            let contact: Vec<&str> = contact.iter().map(String::as_str).collect();
            match account.update_contacts(&contact).await {
                Ok(()) => again.write(&file)?,
                Err(e) => warn!(error = %e, "ACME: the CA did not take the new contact address"),
            }
        }
        Ok(Some(account))
    }

    fn contact(&self) -> Option<String> {
        self.email.as_ref().map(|e| format!("mailto:{e}"))
    }

    async fn new_account(&self) -> anyhow::Result<Account> {
        let contact = self.contact();
        let contact: Vec<&str> = contact.iter().map(String::as_str).collect();
        // Nothing is requested before the administrator accepted the terms (`AcmeConfig::check`).
        let request = NewAccount { contact: &contact, terms_of_service_agreed: true, only_return_existing: false };
        let (account, credentials) =
            Account::builder_with_http(self.client()?).create(&request, self.wanted.directory.clone(), None).await.context("creating the ACME account")?;
        SavedAccount { directory: self.wanted.directory.clone(), email: self.email.clone(), credentials: serde_json::to_value(&credentials)? }.write(&self.account_file())?;
        info!(directory = %self.wanted.directory, account = account.id(), "ACME: account created");
        Ok(account)
    }

    /// One order from start to end: the certificate chain and the private key made for it, both PEM. `sent` is true when it returns if
    /// the CA may have issued a certificate, also when it was not received; `state` is saved with a wait of `hold` before that.
    async fn request(&self, state: &mut Status, sent: &mut bool, hold: i64) -> anyhow::Result<(String, String)> {
        let account = match self.saved_account().await? {
            Some(a) => a,
            None => self.new_account().await?,
        };
        let names: Vec<Identifier> = self.wanted.names.iter().cloned().map(Identifier::Dns).collect();
        let request = NewOrder::new(&names);
        let mut order = match account.new_order(&request).await {
            // A private CA that was set up again does not know the accounts it had.
            Err(AcmeError::Api(p)) if p.r#type.as_deref().is_some_and(|t| t.ends_with(":accountDoesNotExist")) => {
                warn!("ACME: the CA does not know the account any more; a new one is made");
                self.new_account().await?.new_order(&request).await
            }
            r => r,
        }
        .context("ordering the certificate")?;
        ensure!(self.fits(&mut order), "the CA wants proof for more names than were ordered");
        if let Err(e) = self.prove(&mut order).await {
            // The order only says that it failed; the reason stands in the authorization of the name.
            let why = self.refused(&mut order).await;
            return Err(if why.is_empty() { e } else { e.context(why) }).context("proving control of the names");
        }
        // A new key for every certificate. ECDSA P-256 is named because rcgen's default is P-384; docs/acme.md says which clients this suits.
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let mut csr = rcgen::CertificateParams::new(self.wanted.names.clone())?;
        csr.distinguished_name = rcgen::DistinguishedName::new();
        let csr = csr.serialize_request(&key)?;
        // From here on the CA may issue a certificate, which counts against its limits whether it arrives or not. Saved first, for the
        // case that exmail is stopped before it knows.
        state.next_attempt = state.next_attempt.max(now() + hold);
        state.failed(now(), "the certificate was requested but is not received: this is in progress, or exmail was stopped or the settings were changed before it arrived".into());
        ensure!(self.save(state), "the state cannot be saved");
        *sent = true;
        if let Err(e) = order.finalize_csr(csr.der()).await {
            // Refused for certain only with a problem document that blames the request: after an error of its own the CA may still issue.
            *sent = !matches!(&e, AcmeError::Api(p) if p.status.is_some_and(|s| (400..500).contains(&s)));
            return Err(e).context("requesting the certificate");
        }
        let chain = match order.poll_certificate(&POLL).await {
            Ok(c) => c,
            Err(e) => {
                // An invalid order never gets a certificate.
                *sent = order.state().status != OrderStatus::Invalid;
                return Err(e).context("waiting for the certificate");
            }
        };
        Ok((chain, key.serialize_pem()))
    }

    /// The order has one authorization for each name at most. The library fetches and keeps all that the CA lists.
    fn fits(&self, order: &mut Order) -> bool {
        order.state().authorizations.len() <= self.wanted.names.len()
    }

    /// Why the CA did not accept the names, read from the authorizations of the order.
    async fn refused(&self, order: &mut Order) -> String {
        let mut out = Vec::new();
        // The CA sent the order again since it was made.
        if !self.fits(order) {
            return String::new();
        }
        let mut all = order.authorizations();
        while let Some(next) = all.next().await {
            let Ok(mut authorization) = next else { break };
            if authorization.refresh().await.is_err() {
                break;
            }
            let name = authorization.identifier().to_string();
            out.extend(authorization.challenges.iter().filter_map(|c| c.error.as_ref()).map(|e| format!("{name}: {e}")));
        }
        out.join("; ")
    }

    /// Answers the challenge of every name that is not yet authorized and waits until the CA has checked them.
    async fn prove(&self, order: &mut Order) -> anyhow::Result<()> {
        let mut all = order.authorizations();
        while let Some(next) = all.next().await {
            let mut authorization = next?;
            let name = authorization.identifier().to_string();
            ensure!(self.wanted.names.iter().any(|n| n.eq_ignore_ascii_case(&name)), "the CA wants proof for {name:.300}, which was not ordered");
            match authorization.status {
                AuthorizationStatus::Pending => {}
                // The CA remembers names proved earlier.
                AuthorizationStatus::Valid => continue,
                other => bail!("the authorization of {name} is {other:?}"),
            }
            let mut challenge = authorization.challenge(ChallengeType::Http01).with_context(|| format!("the CA offers no HTTP-01 challenge for {name}"))?;
            ensure!(is_token(&challenge.token), "the challenge of {name} has no usable token");
            self.tokens.add(&challenge.token, challenge.key_authorization().as_str());
            challenge.set_ready().await.with_context(|| format!("the challenge of {name}"))?;
        }
        match order.poll_ready(&POLL).await? {
            OrderStatus::Ready => Ok(()),
            other => bail!("the order is {other:?}"),
        }
    }

    /// The time the CA suggests for the renewal (RFC 9773, ARI), which lets it move renewals forward when it has to revoke certificates.
    /// `None` when it has no such service or cannot be asked: the lifetime decides then. The CA is asked only when it is time for that;
    /// `state` has the answer until then, so neither restarts nor changed settings ask again.
    async fn suggested(&self, cert: &CertInfo, state: &mut Status, interval: i64) -> Option<i64> {
        let id = CertificateIdentifier::try_from(&cert.der).ok()?;
        let certificate = cert.thumbprint();
        let known = state.ari.as_ref().filter(|a| a.certificate == certificate);
        let at = known.and_then(|a| a.at);
        if known.is_some_and(|a| a.next > now()) {
            return at;
        }
        // Saved first, for a server that is stopped again and again before the answer.
        state.ari = Some(Ari { certificate: certificate.clone(), next: now() + HOUR.min(interval), at });
        if !self.save(state) {
            return at;
        }
        let ask = async {
            let Some(account) = self.saved_account().await? else { return Ok(None) };
            match account.renewal_info(&id).await {
                Ok((info, again)) => Ok(Some((info.suggested_window, again))),
                Err(AcmeError::Unsupported(_)) => Ok(None),
                Err(e) => Err(anyhow::Error::from(e)),
            }
        };
        let (at, next) = match timeout(2 * REQUEST_TIME, caught(ask)).await {
            Ok(Ok(Some((window, again)))) => {
                let at = within(window.start.unix_timestamp(), window.end.unix_timestamp(), &id.to_string());
                (Some(at), i64::try_from(again.as_secs()).unwrap_or(MAX_ARI).clamp(HOUR.min(interval), MAX_ARI))
            }
            Ok(Ok(None)) => (None, interval),
            // What it said before still counts.
            Ok(Err(e)) => {
                info!(error = format!("{e:#}"), "ACME: the CA's renewal information cannot be read; the lifetime decides");
                (at, interval)
            }
            Err(_) => (at, interval),
        };
        state.ari = Some(Ari { certificate, next: now() + next, at });
        if let Some(asked) = self.asked_pause() {
            state.pause(&self.wanted.directory, now() + asked);
        }
        self.save(state);
        at
    }
}

/// A time in the suggested window: spread over the servers, the same at every look at the same certificate.
fn within(start: i64, end: i64, id: &str) -> i64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    start + (h.finish() % (end.saturating_sub(start).max(0) as u64 + 1)) as i64
}

/// A challenge token is base64url (RFC 8555, section 8.3).
fn is_token(t: &str) -> bool {
    (1..=MAX_TOKEN).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Turns a panic into an error. The library panics on some answers (a URL that is none, for example); this must neither stop the
/// responder nor hide what happened.
async fn caught<T>(work: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    use futures_util::FutureExt as _;
    std::panic::AssertUnwindSafe(work).catch_unwind().await.unwrap_or_else(|p| {
        let text = p.downcast_ref::<&str>().copied().or_else(|| p.downcast_ref::<String>().map(String::as_str)).unwrap_or("no message");
        bail!("unexpected failure while talking to the CA: {text}")
    })
}

/// `account-*.json`.
#[derive(Serialize, Deserialize)]
struct SavedAccount {
    directory: String,
    email: Option<String>,
    credentials: serde_json::Value,
}

impl SavedAccount {
    fn write(&self, file: &Path) -> anyhow::Result<()> {
        write_atomic(file, &serde_json::to_vec_pretty(self)?).with_context(|| format!("writing {}", file.display()))
    }
}
