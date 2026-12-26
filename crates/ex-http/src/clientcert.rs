//! TLS client-certificate sign-in for ActiveSync (`Set-ActiveSyncVirtualDirectory -ClientCertAuth`).
//! Design and sources: `analysis/98-eas-clientcert-trace.md`.
//!
//!
//! rustls cannot renegotiate, so the certificate is requested at the handshake, on connections for the configured
//! names only ([`late_verifier`]). The handshake accepts any certificate that proves possession of its key; the
//! verdict ([`classify`]) comes from the full chain check against the configured CA before the certificate is an identity.

use crate::AppState;
use axum::{
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use ex_store::Account;
use std::sync::Arc;
use tokio_rustls::rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error as TlsError, RootCertStore, SignatureScheme,
    client::danger::HandshakeSignatureValid,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, CertificateRevocationListDer, UnixTime},
    server::{
        WebPkiClientVerifier,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
};

/// The vdir key of the setting.
pub const VDIR: &str = "activesync";
/// At most this many certificates in the chain the client sends, each at most [`MAX_CERT`] bytes.
const MAX_CHAIN: usize = 8;
const MAX_CERT: usize = 16 * 1024;

/// `ClientCertAuthTypes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Ignore,
    Accepted,
    Required,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        [Mode::Ignore, Mode::Accepted, Mode::Required].into_iter().find(|m| m.name().eq_ignore_ascii_case(s.trim()))
    }
    pub fn name(self) -> &'static str {
        match self {
            Mode::Ignore => "Ignore",
            Mode::Accepted => "Accepted",
            Mode::Required => "Required",
        }
    }
}

/// Why a certificate was refused (IIS substatus 403.13, 403.17, 403.16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Revoked,
    Expired,
    Untrusted,
}

/// What the TLS layer found on a connection; a request extension.
#[derive(Debug, Clone)]
pub enum ClientCert {
    Absent,
    /// A certificate whose chain verified against the configured CA (DER of the end entity).
    Valid(Arc<Vec<u8>>),
    Invalid(Reason),
}

/// The real verifier: only the given CA certificates (never system roots), optional CRLs (unknown status = failure).
pub fn verifier(roots_der: Vec<Vec<u8>>, crls_der: Vec<Vec<u8>>) -> Result<Arc<dyn ClientCertVerifier>, String> {
    let mut roots = RootCertStore::empty();
    for r in roots_der {
        roots.add(CertificateDer::from(r)).map_err(|e| format!("CA certificate rejected: {e}"))?;
    }
    if roots.is_empty() {
        return Err("no CA certificate".into());
    }
    let mut b = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::new(aws_lc_rs::default_provider()));
    if !crls_der.is_empty() {
        b = b.with_crls(crls_der.into_iter().map(CertificateRevocationListDer::from));
    }
    b.allow_unauthenticated().build().map_err(|e| e.to_string())
}

/// A verifier for the handshake: asks for a certificate, never insists, accepts the chain (the verdict is
/// [`classify`]'s), but checks the handshake signature, so the client proves it holds the key.
#[derive(Debug)]
struct Late(Arc<dyn ClientCertVerifier>);

impl ClientCertVerifier for Late {
    fn offer_client_auth(&self) -> bool {
        true
    }
    fn client_auth_mandatory(&self) -> bool {
        false
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.0.root_hint_subjects()
    }
    fn verify_client_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, TlsError> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        self.0.verify_tls12_signature(m, c, d)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        self.0.verify_tls13_signature(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// The handshake verifier for the certificate names.
pub fn late_verifier(real: Arc<dyn ClientCertVerifier>) -> Arc<dyn ClientCertVerifier> {
    Arc::new(Late(real))
}

/// The verdict on the chain a client sent (`peer_certificates()` after the handshake).
pub fn classify(real: &dyn ClientCertVerifier, chain: Option<&[CertificateDer<'static>]>) -> ClientCert {
    let Some(chain) = chain.filter(|c| !c.is_empty()) else { return ClientCert::Absent };
    if chain.len() > MAX_CHAIN || chain.iter().any(|c| c.len() > MAX_CERT) {
        return ClientCert::Invalid(Reason::Untrusted);
    }
    match real.verify_client_cert(&chain[0], &chain[1..], UnixTime::now()) {
        Ok(_) => ClientCert::Valid(Arc::new(chain[0].to_vec())),
        Err(TlsError::InvalidCertificate(e)) => ClientCert::Invalid(match e {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } | CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => Reason::Expired,
            CertificateError::Revoked => Reason::Revoked,
            _ => Reason::Untrusted,
        }),
        Err(_) => ClientCert::Invalid(Reason::Untrusted),
    }
}

/// The user principal name of the subject alternative name (otherName 1.3.6.1.4.1.311.20.2.3), the name IIS's Active
/// Directory mapping looks up. Only call on a certificate that [`classify`] found valid.
pub fn upn(der: &[u8]) -> Option<String> {
    use x509_parser::{extensions::GeneralName, parse_x509_certificate};
    let (_, cert) = parse_x509_certificate(der).ok()?;
    let san = cert.subject_alternative_name().ok()??;
    for n in san.value.general_names.iter().take(32) {
        if let GeneralName::OtherName(oid, v) = n
            && oid.to_id_string() == "1.3.6.1.4.1.311.20.2.3"
            && let Some(s) = der_utf8(v)
        {
            return Some(s);
        }
    }
    None
}

/// `[0] EXPLICIT UTF8String`, with the lengths checked.
fn der_utf8(v: &[u8]) -> Option<String> {
    fn tlv(b: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
        let (&t, b) = b.split_first()?;
        if t != tag {
            return None;
        }
        let (&l, b) = b.split_first()?;
        let (len, b) = if l < 0x80 {
            (l as usize, b)
        } else {
            let n = (l & 0x7f) as usize;
            if n == 0 || n > 2 || b.len() < n {
                return None;
            }
            (b[..n].iter().fold(0usize, |a, x| a << 8 | *x as usize), &b[n..])
        };
        (b.len() >= len).then(|| (&b[..len], &b[len..]))
    }
    let (inner, _) = tlv(v, 0xA0)?;
    let (s, _) = tlv(inner, 0x0C)?;
    let s = std::str::from_utf8(s).ok()?;
    (!s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)).then(|| s.to_owned())
}

/// What the ActiveSync handler does next.
pub enum Logon {
    /// The normal `Authorization` path.
    Normal,
    /// Signed in by certificate.
    Done(Account),
    /// Answer this.
    Refuse(Response),
}

fn forbidden() -> Response {
    // IIS 403.7 / 403.13 / 403.16 / 403.17: the sub-status is not on the wire.
    let mut r = StatusCode::FORBIDDEN.into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, header::HeaderValue::from_static("text/html"));
    r
}

/// The `ClientCertAuth` logic in front of the ActiveSync authentication (trace: section 2).
pub async fn eas_logon(state: &AppState, parts: &Parts) -> Logon {
    let mode = match state.store.vdir_client_cert_auth(VDIR).await {
        Ok(Some(m)) => Mode::parse(&m).unwrap_or(Mode::Ignore),
        Ok(None) => Mode::Ignore,
        Err(e) => {
            tracing::error!(error = %e, "ClientCertAuth setting unreadable");
            return Logon::Refuse(StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
    };
    if mode == Mode::Ignore {
        return Logon::Normal;
    }
    let cert = parts.extensions.get::<ClientCert>().cloned().unwrap_or(ClientCert::Absent);
    let der = match cert {
        ClientCert::Invalid(r) => {
            tracing::info!(reason = ?r, "client certificate refused");
            return Logon::Refuse(forbidden());
        }
        ClientCert::Absent if mode == Mode::Required => return Logon::Refuse(forbidden()),
        ClientCert::Absent => return Logon::Normal,
        ClientCert::Valid(d) => d,
    };
    // Certificate authentication = no Authorization header.
    if parts.headers.contains_key(header::AUTHORIZATION) {
        return Logon::Normal;
    }
    let Some(upn) = upn(&der) else { return Logon::Normal };
    match ex_auth::find_login(&state.store, &upn, state.default_domain().as_deref()).await {
        Ok(a) => match state.store.account_sign_in_refused(a.id).await {
            Ok(false) => {
                tracing::info!(user = %a.primary_address, "ActiveSync client certificate sign-in");
                crate::ntlm::note_account(a.id);
                Logon::Done(a)
            }
            Ok(true) => Logon::Refuse(state.challenge()),
            Err(e) => {
                tracing::error!(error = %e, "store error during certificate sign-in");
                Logon::Refuse(StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
        },
        // Unknown name or a mailbox that cannot log on: IIS goes on to the next method.
        Err(_) => Logon::Normal,
    }
}

