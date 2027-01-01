//! `Get-ExchangeCertificate`, `New-ExchangeCertificate`: the certificates of the server.
//!
//! The first shows them with the properties it has in Exchange. The second makes self-signed certificates and certificate requests
//! there; here it does one thing only, which Exchange does not know: with `-Acme`, a switch of our own, the running server requests a
//! certificate from the ACME certificate authority now. The settings for that are in `acmeconfig.rs`. See `docs/acme.md`.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::remotedomain::time;
use super::{Ctx, Error, Out};
use ex_store::acme::AcmeConfig;
use std::sync::Arc;

/// What the cmdlets need of the server, which alone knows its certificate files and its ACME client. This crate cannot reach them
/// (`ex-server` sits above it), so they are handed in with [`super::Env`]. An `Err` is a text for the administrator. Nothing in
/// any answer is a private key.
pub trait Certificates: Send + Sync {
    /// The certificates in the files of the server. Makes none.
    fn found(&self) -> Result<FoundCertificates, String>;
    /// `[tls]` in exmail.toml names the certificate.
    fn tls_section(&self) -> bool;
    /// The root certificates in a PEM file, as [`AcmeConfig::root_certificates`] has them.
    fn read_roots(&self, file: &str) -> Result<Vec<String>, String>;
    /// Subject and thumbprint of one of them.
    fn describe_root(&self, root: &str) -> String;
    /// Where the ACME client stands, from the files the server keeps.
    fn acme_state(&self, settings: &AcmeConfig, now: i64) -> Result<AcmeState, String>;
}

#[derive(Debug, Clone, Default)]
pub struct FoundCertificates {
    pub certificates: Vec<FoundCertificate>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FoundCertificate {
    pub subject: String,
    pub issuer: String,
    pub serial_number: String,
    /// SHA-1 of the certificate in upper case, as Windows shows it.
    pub thumbprint: String,
    pub not_before: i64,
    pub not_after: i64,
    pub domains: Vec<String>,
    pub key_bits: Option<i64>,
    /// `None`: the key file could not be read.
    pub has_private_key: Option<bool>,
    pub self_signed: bool,
    /// A value of Exchange's `CertificateStatus`.
    pub status: &'static str,
    /// The services whose listeners use it; empty for a certificate that is only there.
    pub services: Vec<&'static str>,
}

/// Until when nothing is requested, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub until: i64,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct AcmeState {
    /// Why a certificate has to be requested, if it has to.
    pub needed: Option<&'static str>,
    /// What a request waits for, and what one with `-Force` waits for.
    pub wait: Option<Wait>,
    pub forced_wait: Option<Wait>,
    /// When the certificate is renewed at the latest.
    pub renewal: Option<i64>,
    /// The end of the certificate that was issued last.
    pub expires: Option<i64>,
    pub last_error: Option<(i64, String)>,
    pub failures: u32,
    /// Since when a request is in progress.
    pub requesting: Option<i64>,
    /// The directory the certificate in use came from, if it is not the one that is set and the certificate is valid.
    pub other_directory: Option<String>,
    /// The certificate in use is valid, and it is not recorded which directory it came from.
    pub unknown_directory: bool,
    /// A certificate that was kept from the directory that is set fits, and is used again without a request.
    pub kept: bool,
    /// The server could not open the port for the challenges.
    pub port_error: Option<String>,
}

const TABLE: &[&str] = &["Thumbprint", "Services", "Subject"];

pub(super) fn host(ctx: &Ctx<'_>) -> Result<Arc<dyn Certificates>, Error> {
    ctx.env.certificates.clone().ok_or_else(|| Error::new("The certificates of the server can't be managed here. Use the command line."))
}

/// Text from a certificate or a certificate authority, safe to show: control characters, and those that hide or reorder text, are
/// written as escapes.
pub(super) fn shown(text: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
    text.chars().fold(String::with_capacity(text.len()), |mut out, c| {
        if hidden(c) { out.extend(c.escape_unicode()) } else { out.push(c) }
        out
    })
}

/// A point in time in a message.
pub(super) fn utc(secs: i64) -> String {
    format!("{} (UTC)", time(secs, true).render())
}

/// The stored settings of the automatic certificate. Nothing follows damaged ones, so the way out is named.
pub(super) async fn settings(ctx: &Ctx<'_>) -> Result<Arc<AcmeConfig>, Error> {
    ctx.store.load_acme_config().await.map_err(damaged)
}

pub(super) fn damaged(e: ex_store::Error) -> Error {
    match e {
        ex_store::Error::Invalid(why) => Error::new(format!(
            "The settings of the automatic certificate are damaged ({}), and no certificate is renewed with them. Set-AcmeConfig -Force replaces them, starting from the defaults; give the settings you need in the same command.",
            shown(&why)
        )),
        e => e.into(),
    }
}

fn object(c: &FoundCertificate) -> Obj {
    let services = if c.services.is_empty() { "None".to_owned() } else { c.services.join(", ") };
    Obj::new()
        // The permissions of the key in the certificate store of Windows.
        .with("AccessRules", Cell::Empty)
        .with("CertificateDomains", Cell::multi(c.domains.iter().map(|d| shown(d))))
        .with("HasPrivateKey", c.has_private_key.map_or(Cell::Empty, Cell::Bool))
        .with("IsSelfSigned", Cell::Bool(c.self_signed))
        .with("Issuer", Cell::text(shown(&c.issuer)))
        .with("NotAfter", time(c.not_after, false))
        .with("NotBefore", time(c.not_before, false))
        .with("PublicKeySize", c.key_bits.map_or(Cell::Empty, Cell::Int))
        // Exchange asks the certificate store of Windows where the root came from.
        .with("RootCAType", Cell::text(if c.self_signed { "None" } else { "Unknown" }))
        .with("SerialNumber", Cell::text(&c.serial_number))
        .with("Services", Cell::text(services))
        .with("Status", Cell::text(c.status))
        .with("Subject", Cell::text(shown(&c.subject)))
        .with("Thumbprint", Cell::text(&c.thumbprint))
}

/// A thumbprint as people copy it: with spaces or colons, in any case, and from the Windows dialog with an invisible mark in front.
fn thumbprint(text: &str) -> String {
    text.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}

fn not_found(ctx: &Ctx<'_>, what: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because object '{}' couldn't be found on '{}'.", shown(what), ctx.env.hostname))
}

fn this_server(ctx: &Ctx<'_>, server: &str) -> Result<(), Error> {
    if super::is_this_server(&ctx.env.hostname, server.trim()) { Ok(()) } else { Err(not_found(ctx, server)) }
}

pub(crate) async fn get_certificate(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let host = host(ctx)?;
    if let Some(s) = b.str("Server") {
        this_server(ctx, s)?;
    }
    let found = host.found().map_err(Error::new)?;
    let mut list = found.certificates;
    ctx.warnings.extend(found.warnings.iter().map(|w| shown(w)));
    if let Some(ident) = b.str("Identity") {
        let wanted = match ident.split_once('\\') {
            Some((server, t)) => {
                this_server(ctx, server)?;
                thumbprint(t)
            }
            None => thumbprint(ident),
        };
        // Documented: an identity that does not exist gives all certificates, as if there were none.
        if list.iter().any(|c| c.thumbprint == wanted) {
            list.retain(|c| c.thumbprint == wanted);
        }
    }
    if let Some(t) = b.str("Thumbprint") {
        list.retain(|c| c.thumbprint == thumbprint(t));
        if list.is_empty() {
            return Err(Error::new(format!("The certificate with thumbprint {} wasn't found.", shown(t))).with_param("Thumbprint"));
        }
    }
    let names = b.list("DomainName");
    if !names.is_empty() {
        let same = |a: &str, b: &str| a.trim_end_matches('.').eq_ignore_ascii_case(b.trim().trim_end_matches('.'));
        list.retain(|c| c.domains.iter().any(|d| names.iter().any(|n| same(d, n))));
    }
    // The certificates are the answer also when something about the automatic one cannot be read.
    if host.tls_section() {
        return Ok(Out::table(list.iter().map(object).collect(), TABLE));
    }
    let settings = settings(ctx).await;
    if let Err(e) = &settings {
        ctx.warn(e.to_string());
    }
    if let Ok(settings) = settings
        && settings.enabled
        && host.acme_state(&settings, chrono::Utc::now().timestamp()).is_ok_and(|s| s.last_error.is_some() || s.port_error.is_some())
    {
        ctx.warn("The last request for a new certificate failed. Get-AcmeConfig shows the reason.");
    }
    Ok(Out::table(list.iter().map(object).collect(), TABLE))
}

pub(crate) async fn new_certificate(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let host = host(ctx)?;
    if !b.switch("Acme") {
        return Err(Error::new(
            "Self-signed certificates and certificate requests (CSR) aren't made by this command here. Use -Acme to have the server request a certificate from the certificate authority set with Set-AcmeConfig. For a certificate from elsewhere, name its files in [tls] of exmail.toml.",
        )
        .with_param("Acme"));
    }
    let settings = settings(ctx).await?;
    if host.tls_section() {
        return Err(Error::new("No certificate is requested while [tls] in exmail.toml names the certificate of the server."));
    }
    if !settings.enabled {
        return Err(Error::new("The automatic certificate isn't enabled. Use Set-AcmeConfig -AcceptTermsOfService $true -Enabled $true; the first certificate is then requested without this command."));
    }
    settings.check(&ctx.env.hostname, &ctx.env.domains).map_err(Error::new)?;
    let state = host.acme_state(&settings, chrono::Utc::now().timestamp()).map_err(Error::new)?;
    let force = b.switch("Force");
    if let Some(w) = if force { &state.forced_wait } else { &state.wait } {
        // Said only where it helps.
        let hint = match &state.forced_wait {
            None => " With -Force the request is made now all the same; it counts against the limits of the certificate authority.".into(),
            Some(f) if f.until < w.until => format!(" With -Force it can be made from {} on: {}.", utc(f.until), f.reason),
            Some(_) => String::new(),
        };
        return Err(Error::new(format!("No certificate is requested before {}: {}.{hint}", utc(w.until), w.reason)));
    }
    ctx.store.add_acme_request(force).await?;
    ctx.warn(format!(
        "The request for {} was handed over to the server, which takes it up within seconds. If exmail isn't running, it does so at its next start, within 24 hours. The certificate in use stays until the new one is there. Get-AcmeConfig shows the result.",
        settings.names(&ctx.env.hostname, &ctx.env.domains).join(", ")
    ));
    if let Some(e) = &state.port_error {
        ctx.warn(format!("The request waits for the port of the challenges: {}.", shown(e)));
    }
    Ok(Out::none())
}
