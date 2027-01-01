//! The server's side of the certificate cmdlets (`Get-ExchangeCertificate`, `Set-AcmeConfig` and the others): what stands in the
//! certificate files. It reads the files the server reads, in the same order, and never writes one.
//!
//! No private key leaves this module, not even in an error: the texts of the PEM parser quote lines of the file, so they are not used.

use crate::tls;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_core::Config;
use ex_directory::shell::{AcmeState, Certificates, FoundCertificate, FoundCertificates};
use ex_store::acme::AcmeConfig;
use sha1::{Digest, Sha1};
use std::{io::ErrorKind, path::Path};
use tokio_rustls::rustls::{
    CertificateError, Error as TlsError, RootCertStore,
    client::verify_server_cert_signed_by_trust_anchor,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, UnixTime},
    server::ParsedCertificate,
    sign::CertifiedKey,
};
use x509_parser::{extensions::GeneralName, prelude::X509Certificate};

#[cfg(test)]
#[path = "certificates_tests.rs"]
mod tests;

/// Largest file of root certificates read.
const MAX_ROOT_FILE: usize = 1024 * 1024;
const MAX_ROOTS: usize = 20;

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02X}")).collect()
}

/// SHA-1 of the certificate in upper case, as Windows shows it.
pub fn thumbprint(der: &CertificateDer<'_>) -> String {
    hex(&Sha1::digest(der))
}

/// One of [`AcmeConfig::root_certificates`].
pub fn decode_root(root: &str) -> Option<CertificateDer<'static>> {
    B64.decode(root).ok().map(CertificateDer::from)
}

/// Every certificate of a PEM text; `None` when it cannot be read.
fn certificates(pem: &[u8]) -> Option<Vec<CertificateDer<'static>>> {
    rustls_pemfile::certs(&mut &*pem).collect::<Result<Vec<_>, _>>().ok().filter(|c| !c.is_empty())
}

pub struct ServerCertificates {
    config: Config,
}

impl ServerCertificates {
    pub fn new(config: Config) -> ServerCertificates {
        ServerCertificates { config }
    }

    /// The services that have a listener with TLS, in the order of the flags in Exchange.
    fn services(&self) -> Vec<&'static str> {
        let l = &self.config.listen;
        [
            ("IMAP", l.imap.is_some() || l.imaps.is_some()),
            ("POP", l.pop3.is_some() || l.pop3s.is_some()),
            ("IIS", l.https.is_some()),
            ("SMTP", l.smtp.is_some() || l.submission.is_some() || l.submissions.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, on)| on.then_some(name))
        .collect()
    }
}

/// What a file holds, `None` when there is none. Without permission there is no answer at all, rather than one that leaves something out.
fn read(file: &Path) -> Result<Option<Vec<u8>>, String> {
    match tls::read_file(file) {
        Ok(d) => Ok(Some(d)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Err(denied(file)),
        Err(e) => Err(format!("{} can't be read: {e}.", file.display())),
    }
}

fn denied(file: &Path) -> String {
    format!("You don't have permission to read {}. Run the command as root or as the user the server runs as.", file.display())
}

fn describe(der: &CertificateDer<'_>) -> Option<FoundCertificate> {
    let (_, c) = x509_parser::parse_x509_certificate(der).ok()?;
    Some(FoundCertificate {
        subject: c.subject().to_string(),
        issuer: c.issuer().to_string(),
        serial_number: hex(c.raw_serial()),
        thumbprint: thumbprint(der),
        not_before: c.validity().not_before.timestamp(),
        not_after: c.validity().not_after.timestamp(),
        domains: domains(&c),
        key_bits: c.public_key().parsed().ok().and_then(|k| i64::try_from(k.key_size()).ok()).filter(|n| *n > 0),
        has_private_key: None,
        self_signed: c.subject().as_raw() == c.issuer().as_raw(),
        status: "Unknown",
        services: Vec::new(),
    })
}

/// The names in the subject and the alternative names, each once.
fn domains(c: &X509Certificate<'_>) -> Vec<String> {
    let cn = c.subject().iter_common_name().filter_map(|n| n.as_str().ok());
    let san = c.subject_alternative_name().ok().flatten();
    let san = san.iter().flat_map(|s| &s.value.general_names).filter_map(|n| if let GeneralName::DNSName(d) = n { Some(*d) } else { None });
    let mut out: Vec<String> = Vec::new();
    for name in cn.filter(|n| ex_core::config::is_dns_name(n.strip_prefix("*.").unwrap_or(n)) && n.contains('.')).chain(san) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            out.push(name.to_owned());
        }
    }
    out
}

/// The status as a value of Exchange's `CertificateStatus`. The chain is checked against the roots of this system; whether a
/// certificate was revoked is not asked.
fn status(chain: &[CertificateDer<'static>], c: &FoundCertificate, system: &[CertificateDer<'static>], now: i64) -> &'static str {
    if now < c.not_before || now > c.not_after {
        return "DateInvalid";
    }
    let Some((first, rest)) = chain.split_first() else { return "Invalid" };
    if system.is_empty() {
        return "Unknown";
    }
    if system.contains(first) {
        return "Valid";
    }
    if c.self_signed {
        return "Untrusted";
    }
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(system.iter().cloned());
    let time = UnixTime::since_unix_epoch(std::time::Duration::from_secs(now.max(0) as u64));
    let algorithms = aws_lc_rs::default_provider().signature_verification_algorithms;
    let checked = ParsedCertificate::try_from(first).and_then(|p| verify_server_cert_signed_by_trust_anchor(&p, &roots, rest, time, algorithms.all));
    match checked {
        Ok(()) => "Valid",
        Err(TlsError::InvalidCertificate(CertificateError::UnknownIssuer)) => "Untrusted",
        Err(TlsError::InvalidCertificate(
            CertificateError::Expired | CertificateError::ExpiredContext { .. } | CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. },
        )) => "DateInvalid",
        Err(_) => "Invalid",
    }
}

impl Certificates for ServerCertificates {
    fn found(&self) -> Result<FoundCertificates, String> {
        let mut out = FoundCertificates::default();
        let used = tls::certificate_files(&self.config);
        // Those an earlier configuration left are shown as well, and those kept from other directories.
        let kept = crate::acme::kept_files(&self.config).into_iter().map(|f| (f.clone(), f));
        let all = used.iter().cloned().map(|f| (f, true)).chain(tls::own_files(&self.config).into_iter().chain(kept).filter(|f| !used.contains(f)).map(|f| (f, false)));
        let system = rustls_native_certs::load_native_certs().certs;
        let now = chrono::Utc::now().timestamp();
        let mut in_use = false;
        for ((cert, key), can_be_used) in all {
            let Some(pem) = read(&cert)? else {
                if self.tls_section() && can_be_used {
                    out.warnings.push(format!("The certificate file {} named in [tls] doesn't exist.", cert.display()));
                }
                continue;
            };
            let Some((chain, mut c)) = certificates(&pem).and_then(|chain| describe(&chain[0]).map(|c| (chain, c))) else {
                out.warnings.push(format!("{} holds no certificate that can be read.", cert.display()));
                continue;
            };
            c.has_private_key = match if key == cert { Ok(Some(pem)) } else { read(&key) } {
                Err(e) => {
                    out.warnings.push(format!("Whether the certificate {} has its private key isn't shown. {e}", c.thumbprint));
                    None
                }
                Ok(None) => Some(false),
                Ok(Some(k)) => Some(
                    rustls_pemfile::private_key(&mut k.as_slice())
                        .ok()
                        .flatten()
                        .is_some_and(|k| CertifiedKey::from_der(chain.clone(), k, &aws_lc_rs::default_provider()).is_ok_and(|ck| ck.keys_match().is_ok())),
                ),
            };
            if c.has_private_key == Some(false) {
                c.status = "Invalid";
                let keeps = if can_be_used { " A running server goes on with the certificate it has loaded." } else { "" };
                out.warnings.push(format!("{} holds no private key that belongs to the certificate in {}.{keeps}", key.display(), cert.display()));
            } else {
                c.status = status(&chain, &c, &system, now);
                if can_be_used && !in_use {
                    in_use = true;
                    c.services = self.services();
                }
            }
            if !out.certificates.iter().any(|o| o.thumbprint == c.thumbprint) {
                out.certificates.push(c);
            }
        }
        if out.certificates.is_empty() && out.warnings.is_empty() {
            out.warnings.push("The server has no certificate yet. It makes a self-signed one at its first start.".into());
        }
        Ok(out)
    }

    fn tls_section(&self) -> bool {
        self.config.tls.is_some()
    }

    fn read_roots(&self, file: &str) -> Result<Vec<String>, String> {
        let data = tls::read_file(Path::new(file)).map_err(|e| format!("The file '{file}' can't be read: {e}"))?;
        if data.len() > MAX_ROOT_FILE {
            return Err(format!("'{file}' isn't a file with root certificates in PEM format."));
        }
        let mut roots = Vec::new();
        for item in rustls_pemfile::read_all(&mut data.as_slice()) {
            match item {
                Ok(rustls_pemfile::Item::X509Certificate(c)) => roots.push(c),
                Ok(_) => return Err(format!("'{file}' holds something other than certificates. Give a file with the root certificate only.")),
                Err(_) => return Err(format!("'{file}' isn't a valid PEM file.")),
            }
        }
        if roots.is_empty() || roots.len() > MAX_ROOTS {
            return Err(format!("'{file}' holds {} certificates in PEM format. Give a file with one root certificate, or up to {MAX_ROOTS}.", roots.len()));
        }
        let mut store = RootCertStore::empty();
        for c in &roots {
            if store.add(c.clone()).is_err() {
                return Err(format!("A certificate in '{file}' can't be used as a root certificate."));
            }
        }
        Ok(roots.iter().map(|c| B64.encode(c)).collect())
    }

    fn describe_root(&self, root: &str) -> String {
        decode_root(root).and_then(|d| describe(&d)).map_or("(damaged)".into(), |c| format!("{} ({})", c.subject, c.thumbprint))
    }

    fn acme_state(&self, settings: &AcmeConfig, now: i64) -> Result<AcmeState, String> {
        crate::acme::state(&self.config, settings, now).map_err(|e| {
            let dir = self.config.data_dir.join("acme");
            if e.kind() == ErrorKind::PermissionDenied { denied(&dir) } else { format!("{} can't be read: {e}.", dir.display()) }
        })
    }
}
