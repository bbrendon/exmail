//! HTTP(S) transport for EWS: one persistent HTTP/1.1 connection (NTLM authenticates a *connection*, so
//! requests must keep using the one that did the handshake), TLS via rustls, gzip responses, Basic or NTLM.

use crate::{ntlm, progress::{Counting, net}};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{HeaderMap, Request, StatusCode, Uri, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use std::{
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::Mutex,
};
use tokio_rustls::TlsConnector;

/// Largest response body accepted (a 150 MB message becomes ~200 MB of base64 XML).
const MAX_RESPONSE: usize = 768 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("authentication failed (HTTP 401): check the user name, password and the authentication scheme")]
    Auth,
    #[error("request timed out")]
    Timeout,
    #[error("response too large")]
    TooLarge,
}

impl TransportError {
    /// Worth reconnecting and trying again.
    fn is_connection_level(&self) -> bool {
        matches!(self, Self::Connect(_) | Self::Http(_) | Self::Timeout)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum AuthMode {
    /// Probe the server: NTLM if offered (Exchange default), else Basic.
    #[default]
    Auto,
    Ntlm,
    Basic,
}

/// Which TLS implementation talks to the source server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum TlsBackend {
    /// rustls first; OpenSSL when the handshake fails because the server shares no protocol or cipher with rustls.
    #[default]
    Auto,
    /// rustls only (TLS 1.2 and 1.3 with AEAD suites; no CBC suites).
    Rustls,
    /// OpenSSL only (also TLS 1.2 CBC suites, as Exchange 2016 on Windows Server 2012 R2 offers).
    Openssl,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TlsOptions {
    pub backend: TlsBackend,
    /// OpenSSL path only: also accept TLS 1.0 and 1.1 (and security level 0). Off by default.
    pub allow_tls10: bool,
}

#[derive(Clone)]
pub struct Credentials {
    /// `DOMAIN\user`, `user@domain` or a bare name.
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").field("user", &self.user).field("password", &"<hidden>").finish()
    }
}

#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub url: String,
    pub auth: AuthMode,
    pub creds: Credentials,
    /// Accept any server certificate (lab / self-signed).
    pub insecure: bool,
    /// Extra trusted CA certificates (PEM).
    pub ca_file: Option<PathBuf>,
    pub timeout: Duration,
}

pub struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scheme {
    Basic,
    Ntlm,
    None,
}

/// One HTTP request: SOAP posts go to the configured URL, a GET names its own path.
struct Call {
    method: &'static str,
    path: Option<String>,
    body: Bytes,
}

impl Call {
    fn post(body: Bytes) -> Self {
        Self { method: "POST", path: None, body }
    }
}

struct Conn {
    sender: http1::SendRequest<Full<Bytes>>,
    /// NTLM handshake done on this connection.
    authed: bool,
}

struct Inner {
    conn: Option<Conn>,
    scheme: Option<Scheme>,
}

pub struct Transport {
    cfg: TransportConfig,
    uri: Uri,
    host: String,
    port: u16,
    https: bool,
    tls_opts: TlsOptions,
    tls: Option<TlsConnector>,
    ossl: Option<openssl::ssl::SslConnector>,
    /// Auto mode: rustls failed once as "incompatible server", so new connections go straight to OpenSSL.
    use_openssl: AtomicBool,
    /// The TLS summary is logged once per transport.
    logged: AtomicBool,
    inner: Mutex<Inner>,
    /// Extra request headers (`X-AnchorMailbox`, `X-PublicFolderMailbox`).
    extra_headers: Vec<(String, String)>,
}

impl Transport {
    pub fn new(cfg: TransportConfig) -> Result<Self, TransportError> {
        Self::build(cfg, TlsOptions::default())
    }

    /// Adds fixed headers to every request (public folder routing: `X-AnchorMailbox`, `X-PublicFolderMailbox`).
    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = headers;
        self
    }

    /// Selects the TLS backend (default: `Auto`).
    pub fn with_tls(self, opts: TlsOptions) -> Result<Self, TransportError> {
        Self::build(self.cfg, opts)
    }

    fn build(cfg: TransportConfig, tls_opts: TlsOptions) -> Result<Self, TransportError> {
        let uri: Uri = cfg.url.parse().map_err(|e| TransportError::Connect(format!("bad URL {}: {e}", cfg.url)))?;
        let https = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => false,
            _ => return Err(TransportError::Connect(format!("URL must start with http:// or https://: {}", cfg.url))),
        };
        let host = uri.host().ok_or_else(|| TransportError::Connect("URL has no host".into()))?.trim_matches(['[', ']']).to_owned();
        let port = uri.port_u16().unwrap_or(if https { 443 } else { 80 });
        let tls = if https && tls_opts.backend != TlsBackend::Openssl { Some(TlsConnector::from(Arc::new(tls_config(&cfg)?))) } else { None };
        let ossl = if https && tls_opts.backend != TlsBackend::Rustls {
            match openssl_connector(&cfg, tls_opts.allow_tls10) {
                Ok(c) => Some(c),
                // Auto: rustls is the primary path; only an explicit choice makes OpenSSL problems fatal here.
                Err(e) if tls_opts.backend == TlsBackend::Auto && tls.is_some() => {
                    tracing::debug!(error = %e, "OpenSSL connector unavailable");
                    None
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let use_openssl = AtomicBool::new(tls.is_none() && ossl.is_some());
        Ok(Self { cfg, uri, host, port, https, tls_opts, tls, ossl, use_openssl, logged: AtomicBool::new(false), inner: Mutex::new(Inner { conn: None, scheme: None }), extra_headers: Vec::new() })
    }

    pub fn url(&self) -> &str {
        &self.cfg.url
    }

    async fn connect(&self) -> Result<Conn, TransportError> {
        let tcp = self.connect_tcp().await?;
        // Every step is bounded by the request timeout: a server that accepts the connection and then says nothing
        // (also during the TLS handshake) must not hang the run.
        let sender = if self.https {
            let io = tokio::time::timeout(self.cfg.timeout, self.tls_connect(tcp)).await.map_err(|_| TransportError::Timeout)??;
            handshake(TokioIo::new(Counting(io))).await?
        } else {
            handshake(TokioIo::new(Counting(tcp))).await?
        };
        Ok(Conn { sender, authed: false })
    }

    /// TLS handshake with the configured backend; `Auto` retries on a new TCP connection with OpenSSL when rustls found
    /// no common protocol/cipher with the server.
    async fn tls_connect(&self, tcp: TcpStream) -> Result<Box<dyn Io>, TransportError> {
        if self.use_openssl.load(Ordering::Relaxed) {
            return self.openssl_connect(tcp).await;
        }
        let connector = self.tls.as_ref().expect("rustls connector");
        let name = rustls::pki_types::ServerName::try_from(self.host.clone()).map_err(|e| TransportError::Tls(format!("bad server name {}: {e}", self.host)))?;
        match connector.connect(name, tcp).await {
            Ok(stream) => {
                if !self.logged.swap(true, Ordering::Relaxed) {
                    let c = stream.get_ref().1;
                    tracing::info!(
                        "TLS: rustls, {}, {}",
                        c.protocol_version().map_or("?".into(), |v| format!("{v:?}")),
                        c.negotiated_cipher_suite().map_or("?".into(), |s| format!("{:?}", s.suite()))
                    );
                }
                Ok(Box::new(stream))
            }
            Err(e) if rustls_incompatible(&e) => match self.tls_opts.backend {
                TlsBackend::Auto if self.ossl.is_some() => {
                    tracing::debug!(error = %e, "rustls handshake failed, trying OpenSSL");
                    let tcp = self.connect_tcp().await?;
                    match self.openssl_connect(tcp).await {
                        Ok(s) => {
                            self.use_openssl.store(true, Ordering::Relaxed);
                            Ok(s)
                        }
                        Err(e2) => Err(TransportError::Tls(format!("{e}; the OpenSSL fallback failed too: {e2}"))),
                    }
                }
                TlsBackend::Rustls => Err(TransportError::Tls(format!(
                    "{e}. The server probably supports only TLS versions or cipher suites that rustls does not implement (typical for Exchange 2016 on Windows Server 2012 R2: TLS 1.2 with CBC suites only). Use --tls-backend openssl (or auto)"
                ))),
                _ => Err(TransportError::Tls(e.to_string())),
            },
            Err(e) => Err(TransportError::Tls(e.to_string())),
        }
    }

    async fn connect_tcp(&self) -> Result<TcpStream, TransportError> {
        let tcp = tokio::time::timeout(self.cfg.timeout.min(Duration::from_secs(30)), TcpStream::connect((self.host.as_str(), self.port)))
            .await
            .map_err(|_| TransportError::Timeout)?
            .map_err(|e| TransportError::Connect(format!("{}:{}: {e}", self.host, self.port)))?;
        let _ = tcp.set_nodelay(true);
        Ok(tcp)
    }

    async fn openssl_connect(&self, tcp: TcpStream) -> Result<Box<dyn Io>, TransportError> {
        let ossl = self.ossl.as_ref().expect("openssl connector");
        let mut conf = ossl.configure().map_err(|e| TransportError::Tls(e.to_string()))?;
        if self.cfg.insecure {
            conf.set_verify(openssl::ssl::SslVerifyMode::NONE);
            conf.set_verify_hostname(false);
        }
        // Like rustls: a DNS name is sent as SNI and checked; an IP address is no SNI and is matched against the IP SANs.
        let ssl = conf.into_ssl(&self.host).map_err(|e| TransportError::Tls(e.to_string()))?;
        let mut stream = tokio_openssl::SslStream::new(ssl, tcp).map_err(|e| TransportError::Tls(e.to_string()))?;
        Pin::new(&mut stream).connect().await.map_err(|e| {
            let hint = if self.tls_opts.allow_tls10 { "" } else { " (OpenSSL accepts TLS 1.2 and later only unless --allow-tls10 is given)" };
            TransportError::Tls(format!("{e}{hint}"))
        })?;
        if !self.logged.swap(true, Ordering::Relaxed) {
            let s = stream.ssl();
            tracing::info!(
                "TLS: OpenSSL (rustls found no common protocol or cipher with the server), {}, {}",
                s.version_str(),
                s.current_cipher().map_or("?", |c| c.name())
            );
        }
        Ok(Box::new(stream))
    }

    /// One HTTP exchange on the connection.
    async fn exchange(&self, conn: &mut Conn, authorization: Option<&str>, call: &Call) -> Result<Response, TransportError> {
        let body = &call.body;
        let path = call.path.as_deref().unwrap_or_else(|| self.uri.path_and_query().map_or("/", |p| p.as_str()));
        let mut req = Request::builder()
            .method(call.method)
            .uri(path)
            .header(header::HOST, if self.https && self.port == 443 || !self.https && self.port == 80 { self.host.clone() } else { format!("{}:{}", self.host, self.port) })
            .header(header::USER_AGENT, concat!("exmail-migrate/", env!("CARGO_PKG_VERSION")))
            .header(header::ACCEPT, if call.method == "GET" { "*/*" } else { "text/xml" })
            .header(header::ACCEPT_ENCODING, "gzip");
        if call.method == "POST" {
            // Always explicit: IIS answers an empty POST without Content-Length with 411.
            req = req.header(header::CONTENT_TYPE, "text/xml; charset=utf-8").header(header::CONTENT_LENGTH, body.len());
        }
        if let Some(a) = authorization {
            req = req.header(header::AUTHORIZATION, a);
        }
        for (k, v) in &self.extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let req = req.body(Full::new(body.clone())).map_err(|e| TransportError::Http(e.to_string()))?;
        let _inflight = net::request();
        let fut = async {
            conn.sender.ready().await.map_err(|e| TransportError::Http(e.to_string()))?;
            let resp = conn.sender.send_request(req).await.map_err(|e| TransportError::Http(e.to_string()))?;
            let (parts, incoming) = resp.into_parts();
            let bytes = Limited::new(incoming, MAX_RESPONSE).collect().await.map_err(|e| {
                if e.to_string().contains("length limit") { TransportError::TooLarge } else { TransportError::Http(e.to_string()) }
            })?;
            Ok::<_, TransportError>((parts, bytes.to_bytes()))
        };
        let (parts, bytes) = tokio::time::timeout(self.cfg.timeout, fut).await.map_err(|_| TransportError::Timeout)??;
        let body = decode_body(&parts.headers, &bytes)?;
        Ok(Response { status: parts.status, headers: parts.headers, body })
    }

    /// POSTs a SOAP request, authenticating as configured, reconnecting on connection failures.
    pub async fn post(&self, body: Vec<u8>) -> Result<Response, TransportError> {
        self.send(Call::post(Bytes::from(body))).await
    }

    /// GETs below the configured URL (`suffix` = `/s/GetUserPhoto?...` after `/EWS/Exchange.asmx`), authenticating as configured.
    pub async fn get(&self, suffix: &str) -> Result<Response, TransportError> {
        let path = format!("{}{suffix}", self.uri.path().trim_end_matches('/'));
        self.send(Call { method: "GET", path: Some(path), body: Bytes::new() }).await
    }

    async fn send(&self, body: Call) -> Result<Response, TransportError> {
        let mut last = None;
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
            }
            let mut inner = self.inner.lock().await;
            match self.post_locked(&mut inner, &body).await {
                Ok(r) => {
                    // A server that closes after each response gives us a fresh connection next time.
                    let close = r.headers.get(header::CONNECTION).and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case("close"));
                    if close {
                        inner.conn = None;
                    }
                    return Ok(r);
                }
                Err(e) if e.is_connection_level() => {
                    tracing::debug!(error = %e, attempt, "connection-level failure, reconnecting");
                    inner.conn = None;
                    last = Some(e);
                }
                Err(e) => {
                    inner.conn = None;
                    return Err(e);
                }
            }
        }
        Err(last.unwrap_or(TransportError::Http("unknown".into())))
    }

    async fn post_locked(&self, inner: &mut Inner, body: &Call) -> Result<Response, TransportError> {
        if inner.conn.as_ref().is_none_or(|c| c.sender.is_closed()) {
            inner.conn = Some(self.connect().await?);
        }
        if inner.scheme.is_none() {
            inner.scheme = Some(self.resolve_scheme(inner.conn.as_mut().expect("connected")).await?);
            tracing::debug!(scheme = ?inner.scheme, "authentication scheme");
        }
        let scheme = inner.scheme.expect("resolved");
        let conn = inner.conn.as_mut().expect("connected");
        match scheme {
            Scheme::None => self.exchange(conn, None, body).await,
            Scheme::Basic => {
                let value = format!("Basic {}", B64.encode(format!("{}:{}", self.cfg.creds.user, self.cfg.creds.password)));
                let r = self.exchange(conn, Some(&value), body).await?;
                if r.status == StatusCode::UNAUTHORIZED { Err(TransportError::Auth) } else { Ok(r) }
            }
            Scheme::Ntlm => {
                if conn.authed {
                    let r = self.exchange(conn, None, body).await?;
                    if r.status != StatusCode::UNAUTHORIZED {
                        return Ok(r);
                    }
                    conn.authed = false;
                }
                let r = self.ntlm_handshake(conn, body).await?;
                if r.status == StatusCode::UNAUTHORIZED {
                    return Err(TransportError::Auth);
                }
                conn.authed = true;
                Ok(r)
            }
        }
    }

    /// Type 1 -> Type 2 (401 challenge) -> Type 3 plus the real request.
    async fn ntlm_handshake(&self, conn: &mut Conn, body: &Call) -> Result<Response, TransportError> {
        let t1 = format!("NTLM {}", B64.encode(ntlm::negotiate_message()));
        let r1 = self.exchange(conn, Some(&t1), &Call::post(Bytes::new())).await?;
        tracing::debug!(status = %r1.status, headers = ?r1.headers.get_all(header::WWW_AUTHENTICATE), "NTLM type 1 answered");
        if r1.status != StatusCode::UNAUTHORIZED {
            // Already authenticated (e.g. Kerberos/trusted connection): send the request itself.
            return self.exchange(conn, None, body).await;
        }
        let token = r1
            .headers
            .get_all(header::WWW_AUTHENTICATE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .find_map(|v| {
                let v = v.trim();
                v.strip_prefix("NTLM ").or_else(|| v.strip_prefix("Negotiate ")).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned)
            })
            .ok_or(TransportError::Auth)?;
        let raw = B64.decode(token).map_err(|_| TransportError::Http("bad NTLM challenge encoding".into()))?;
        let challenge = ntlm::parse_challenge(&raw).map_err(|e| TransportError::Http(e.to_string()))?;
        tracing::debug!(flags = format!("{:#010x}", challenge.flags), target_info = challenge.target_info.len(), timestamp = challenge.timestamp.is_some(), "NTLM challenge");
        let (mut domain, user) = ntlm::split_account(&self.cfg.creds.user);
        if domain.is_empty() && !user.contains('@') {
            // Bare user name: let the server's NetBIOS domain apply (empty domain works for local and domain accounts).
            domain = String::new();
        }
        let mut rnd = [0u8; 8];
        rnd.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..8]);
        let t3 = ntlm::authenticate_message(&challenge, &domain, &user, &self.cfg.creds.password, "EXMAIL-MIGRATE", rnd, ntlm::filetime_now());
        let r3 = self.exchange(conn, Some(&format!("NTLM {}", B64.encode(t3))), body).await?;
        tracing::debug!(status = %r3.status, headers = ?r3.headers, "NTLM type 3 answered");
        Ok(r3)
    }

    async fn resolve_scheme(&self, conn: &mut Conn) -> Result<Scheme, TransportError> {
        match self.cfg.auth {
            AuthMode::Ntlm => return Ok(Scheme::Ntlm),
            AuthMode::Basic => return Ok(Scheme::Basic),
            AuthMode::Auto => {}
        }
        let r = self.exchange(conn, None, &Call::post(Bytes::new())).await?;
        tracing::debug!(status = %r.status, headers = ?r.headers, "authentication probe");
        if r.status.is_success() {
            return Ok(Scheme::None);
        }
        if r.status != StatusCode::UNAUTHORIZED {
            return Err(TransportError::Http(format!("the server answered the authentication probe with {}", r.status)));
        }
        let offers: Vec<String> = r.headers.get_all(header::WWW_AUTHENTICATE).iter().filter_map(|v| v.to_str().ok()).map(|v| v.to_ascii_lowercase()).collect();
        let has = |s: &str| offers.iter().any(|o| o.split(',').any(|p| p.trim().starts_with(s)));
        if has("ntlm") || has("negotiate") {
            Ok(Scheme::Ntlm)
        } else if has("basic") {
            Ok(Scheme::Basic)
        } else {
            Err(TransportError::Http(format!("server offers no usable authentication scheme: {offers:?}")))
        }
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// The rustls handshake failed in a way that means "this server shares no protocol or cipher with rustls": an alert
/// from the server, an unsupported peer, or the connection closed/reset during the handshake (old Windows Schannel
/// resets instead of sending an alert). Certificate problems are not in this class.
fn rustls_incompatible(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    if let Some(r) = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        return matches!(r, rustls::Error::AlertReceived(_) | rustls::Error::PeerIncompatible(_) | rustls::Error::PeerMisbehaved(_));
    }
    matches!(e.kind(), ConnectionReset | ConnectionAborted | UnexpectedEof | BrokenPipe)
}

async fn handshake<T>(io: TokioIo<T>) -> Result<http1::SendRequest<Full<Bytes>>, TransportError>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (sender, conn) = http1::handshake(io).await.map_err(|e| TransportError::Http(e.to_string()))?;
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!(error = %e, "connection ended");
        }
    });
    Ok(sender)
}

fn decode_body(headers: &HeaderMap, bytes: &Bytes) -> Result<Vec<u8>, TransportError> {
    use std::io::Read;
    let enc = headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_ascii_lowercase();
    match enc.as_str() {
        "gzip" | "x-gzip" => {
            let mut out = Vec::with_capacity(bytes.len() * 4);
            flate2::read::GzDecoder::new(&bytes[..]).take(MAX_RESPONSE as u64 + 1).read_to_end(&mut out).map_err(|e| TransportError::Http(format!("bad gzip body: {e}")))?;
            if out.len() > MAX_RESPONSE { Err(TransportError::TooLarge) } else { Ok(out) }
        }
        "deflate" => {
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(&bytes[..]).take(MAX_RESPONSE as u64 + 1).read_to_end(&mut out).map_err(|e| TransportError::Http(format!("bad deflate body: {e}")))?;
            Ok(out)
        }
        _ => Ok(bytes.to_vec()),
    }
}

// ------------------------------------------------------------------ TLS

fn tls_config(cfg: &TransportConfig) -> Result<rustls::ClientConfig, TransportError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(|e| TransportError::Tls(e.to_string()))?;
    let mut config = if cfg.insecure {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(AcceptAny(provider))).with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for c in native.certs {
            let _ = roots.add(c);
        }
        if let Some(path) = &cfg.ca_file {
            let pem = std::fs::read(path).map_err(|e| TransportError::Tls(format!("{}: {e}", path.display())))?;
            let mut n = 0;
            for cert in rustls::pki_types::CertificateDer::pem_slice_iter(&pem) {
                let cert = cert.map_err(|e| TransportError::Tls(format!("{}: {e}", path.display())))?;
                roots.add(cert).map_err(|e| TransportError::Tls(format!("{}: {e}", path.display())))?;
                n += 1;
            }
            if n == 0 {
                return Err(TransportError::Tls(format!("{}: no certificates found", path.display())));
            }
        }
        if roots.is_empty() {
            return Err(TransportError::Tls("no trusted CA certificates found (install the system CA bundle or pass --ca-file)".into()));
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

use rustls::pki_types::pem::PemObject;

/// `--insecure`: accepts any certificate (signatures are still checked so the handshake is well formed).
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
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// OpenSSL connector with the same trust as the rustls one: the system roots (as `rustls-native-certs` finds them) plus
/// `--ca-file`; chain and host name are checked, `--insecure` turns that off per connection. TLS 1.2+ only.
fn openssl_connector(cfg: &TransportConfig, allow_tls10: bool) -> Result<openssl::ssl::SslConnector, TransportError> {
    use openssl::{
        ssl::{SslConnector, SslMethod, SslVersion},
        x509::{X509, store::X509StoreBuilder},
    };
    let tls = |e: &dyn std::fmt::Display| TransportError::Tls(e.to_string());
    let mut b = SslConnector::builder(SslMethod::tls_client()).map_err(|e| tls(&e))?;
    b.set_min_proto_version(Some(if allow_tls10 { SslVersion::TLS1 } else { SslVersion::TLS1_2 })).map_err(|e| tls(&e))?;
    if allow_tls10 {
        b.set_cipher_list("DEFAULT:@SECLEVEL=0").map_err(|e| tls(&e))?;
    }
    b.set_alpn_protos(b"\x08http/1.1").map_err(|e| tls(&e))?;
    if !cfg.insecure {
        let mut store = X509StoreBuilder::new().map_err(|e| tls(&e))?;
        let mut n = 0;
        for c in rustls_native_certs::load_native_certs().certs {
            if let Ok(x) = X509::from_der(&c) {
                let _ = store.add_cert(x);
                n += 1;
            }
        }
        if let Some(path) = &cfg.ca_file {
            let pem = std::fs::read(path).map_err(|e| TransportError::Tls(format!("{}: {e}", path.display())))?;
            let certs = X509::stack_from_pem(&pem).map_err(|e| TransportError::Tls(format!("{}: {e}", path.display())))?;
            if certs.is_empty() {
                return Err(TransportError::Tls(format!("{}: no certificates found", path.display())));
            }
            for c in certs {
                store.add_cert(c).map_err(|e| tls(&e))?;
                n += 1;
            }
        }
        if n == 0 {
            return Err(TransportError::Tls("no trusted CA certificates found (install the system CA bundle or pass --ca-file)".into()));
        }
        b.set_cert_store(store.build());
    }
    Ok(b.build())
}
