//! The one-shot HTTPS GET behind `AuthMetadataClient`: downloads a metadata document or a JWKS.
//!
//! Differences, all deliberate: the response is capped
//! (`MAX_BODY`), only `https` is fetched (plain `http` only from a loopback IP literal: the tests, and an issuer
//! on the same machine), at most `MAX_REDIRECTS` redirects are followed, and the certificate of the server is
//! always validated unless the administrator passed `-TrustAnySSLCertificate` to the cmdlet.

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, Uri, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use std::{sync::Arc, time::Duration};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// `AuthMetadataClient.AuthMetadataClientUserAgent`.
pub const USER_AGENT: &str = "MicrosoftExchangeAuthManagement";
/// Largest document accepted. Real metadata documents and JWKS are a few KB (ADFS federation metadata ~100 KB).
pub const MAX_BODY: usize = 1024 * 1024;
const MAX_REDIRECTS: u32 = 3;

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// `-TrustAnySSLCertificate` (`CertificateValidationManager` "NoSsl" component): accept any server certificate.
    pub trust_any_cert: bool,
    /// Connect + request + body time.
    pub timeout: Duration,
    /// PEM file with extra CA certificates trusted besides the system roots (an issuer with a private CA).
    pub ca_file: Option<std::path::PathBuf>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            trust_any_cert: false,
            timeout: Duration::from_secs(30),
            ca_file: None,
        }
    }
}

/// A failed download, worded like the `WebException` Exchange shows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct FetchError(pub String);

fn fail<T>(m: impl Into<String>) -> Result<T, FetchError> {
    Err(FetchError(m.into()))
}

/// `127.0.0.1` / `[::1]` literals: the only hosts plain `http` is allowed for.
fn is_loopback_literal(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Downloads `url` as text.
pub async fn get(url: &str, opts: &FetchOptions) -> Result<String, FetchError> {
    match tokio::time::timeout(opts.timeout, get_inner(url, opts)).await {
        Ok(r) => r,
        Err(_) => fail("The operation has timed out."),
    }
}

/// POSTs a form (`application/x-www-form-urlencoded`) and returns the body of a 200 answer. Redirects are not followed
/// (a token endpoint never redirects a POST). Used by the OpenID Connect sign-in (`[oidc]`), not by Exchange's metadata client.
pub async fn post_form(url: &str, form: &str, opts: &FetchOptions) -> Result<String, FetchError> {
    let r = async {
        let (status, _, body) =
            request_once("POST", url, Some(form.as_bytes().to_vec()), opts).await?;
        if status != 200 {
            return fail(format!(
                "The remote server returned an error: ({status}) {}.",
                reason(status)
            ));
        }
        String::from_utf8(body)
            .map_err(|_| FetchError("The response is not valid UTF-8 text.".into()))
    };
    match tokio::time::timeout(opts.timeout, r).await {
        Ok(r) => r,
        Err(_) => fail("The operation has timed out."),
    }
}

async fn get_once(
    url: &str,
    opts: &FetchOptions,
) -> Result<(u16, Option<String>, Vec<u8>), FetchError> {
    request_once("GET", url, None, opts).await
}

async fn get_inner(url: &str, opts: &FetchOptions) -> Result<String, FetchError> {
    let mut current = url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        let (status, location, body) = get_once(&current, opts).await?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = location else {
                return fail(format!(
                    "The remote server returned an error: ({status}) Moved."
                ));
            };
            current = resolve(&current, &loc)?;
            continue;
        }
        if status != 200 {
            return fail(format!(
                "The remote server returned an error: ({status}) {}.",
                reason(status)
            ));
        }
        return String::from_utf8(body)
            .map_err(|_| FetchError("The response is not valid UTF-8 text.".into()));
    }
    fail("Too many automatic redirections were attempted.")
}

fn reason(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// A `Location` header against the URL it came from.
fn resolve(base: &str, location: &str) -> Result<String, FetchError> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return Ok(location.to_owned());
    }
    let uri: Uri = base
        .parse()
        .map_err(|_| FetchError("Invalid URI.".into()))?;
    let (Some(scheme), Some(auth)) = (uri.scheme_str(), uri.authority()) else {
        return fail("Invalid URI.");
    };
    if location.starts_with('/') {
        Ok(format!("{scheme}://{auth}{location}"))
    } else {
        fail("Unsupported redirect.")
    }
}

async fn request_once(
    method: &str,
    url: &str,
    form: Option<Vec<u8>>,
    opts: &FetchOptions,
) -> Result<(u16, Option<String>, Vec<u8>), FetchError> {
    let uri: Uri = url.parse().map_err(|_| {
        FetchError("Invalid URI: The format of the URI could not be determined.".into())
    })?;
    let host = uri
        .host()
        .ok_or_else(|| FetchError("Invalid URI: The hostname could not be parsed.".into()))?
        .to_owned();
    let https = match uri.scheme_str() {
        Some("https") => true,
        Some("http") if is_loopback_literal(&host) => false,
        Some("http") => return fail("The auth metadata can only be downloaded over https."),
        _ => return fail("Invalid URI: The URI scheme is not valid."),
    };
    let port = uri.port_u16().unwrap_or(if https { 443 } else { 80 });
    let tcp = TcpStream::connect((host.trim_matches(['[', ']']), port))
        .await
        .map_err(|e| FetchError(format!("Unable to connect to the remote server: {e}")))?;
    let _ = tcp.set_nodelay(true);
    let target = uri.path_and_query().map_or("/", |p| p.as_str());
    let host_header = if (https && port == 443) || (!https && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let mut req = Request::builder()
        .method(method)
        .uri(target)
        .header(header::HOST, host_header)
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT, "*/*")
        .header(header::CONNECTION, "close");
    if form.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let req = req
        .body(Full::new(Bytes::from(form.unwrap_or_default())))
        .map_err(|e| FetchError(e.to_string()))?;
    if https {
        let name =
            rustls::pki_types::ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
                .map_err(|_| FetchError("Invalid URI: The hostname could not be parsed.".into()))?;
        let tls = TlsConnector::from(Arc::new(tls_config(opts)?));
        let stream = tls
            .connect(name, tcp)
            .await
            .map_err(|e| FetchError(format!("The underlying connection was closed: Could not establish trust relationship for the SSL/TLS secure channel. ({e})")))?;
        exchange(TokioIo::new(stream), req).await
    } else {
        exchange(TokioIo::new(tcp), req).await
    }
}

async fn exchange<T>(
    io: TokioIo<T>,
    req: Request<Full<Bytes>>,
) -> Result<(u16, Option<String>, Vec<u8>), FetchError>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = http1::handshake(io)
        .await
        .map_err(|e| FetchError(e.to_string()))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| FetchError(format!("The underlying connection was closed: {e}")))?;
    let (parts, incoming) = resp.into_parts();
    let location = parts
        .headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = match Limited::new(incoming, MAX_BODY).collect().await {
        Ok(b) => b.to_bytes().to_vec(),
        Err(e) if e.to_string().contains("length limit") => {
            return fail("The auth metadata document is too large.");
        }
        Err(e) => return fail(e.to_string()),
    };
    Ok((parts.status.as_u16(), location, body))
}

fn tls_config(opts: &FetchOptions) -> Result<rustls::ClientConfig, FetchError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| FetchError(e.to_string()))?;
    let mut config = if opts.trust_any_cert {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
            .with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore::empty();
        for c in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(c);
        }
        if let Some(f) = &opts.ca_file {
            let pem = std::fs::read(f)
                .map_err(|e| FetchError(format!("cannot read the CA file {}: {e}", f.display())))?;
            for c in rustls_pemfile::certs(&mut pem.as_slice()).flatten() {
                let _ = roots.add(c);
            }
        }
        if roots.is_empty() {
            return fail("No trusted CA certificates were found on this server.");
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// `-TrustAnySSLCertificate` (`ServerCertificateValidatorIgnoreSslErrors`).
#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
