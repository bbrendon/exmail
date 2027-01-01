//! TLS: certificate loading (or self-signed generation) and the HTTPS accept loop.

use anyhow::Context;
use axum::Router;
use ex_core::Config;
use ex_http::proxy::ConnInfo;
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto,
    service::TowerToHyperService,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::net::TcpListener;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer},
        server::{ClientHello, ResolvesServerCert},
        sign::CertifiedKey,
    },
};
use tracing::{debug, error, info, warn};

/// The certificate every TLS listener (HTTPS, SMTP STARTTLS/465, IMAP, POP3) presents. One
/// [`ServerConfig`] is shared by all of them and asks this resolver for the certificate at the start of each
/// handshake, so replacing it ([`CertStore::reload`]) takes effect for the next connection everywhere while
/// established connections carry on with the certificate they negotiated.
#[derive(Debug)]
struct Current(RwLock<Arc<CertifiedKey>>);

impl ResolvesServerCert for Current {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.read().unwrap_or_else(|e| e.into_inner()).clone())
    }
}

/// Size and modification time of a file: enough to notice that a renewal replaced it.
type Stamp = Option<(std::time::SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Largest file read here. Certificates and the files of acme.rs are far smaller.
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// Reads a whole file. The cmdlets do this as root in a directory of the service user, and the server at any time: neither a pipe nor a
/// device nor an endless file may hold them up.
pub fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("it is not a regular file"));
    }
    let mut data = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_FILE {
        return Err(std::io::Error::other("it is too large"));
    }
    Ok(data)
}

/// The certificate in use and where it comes from; reloads it on request.
#[derive(Debug)]
pub struct CertStore {
    current: Arc<Current>,
    /// The files of [`certificate_files`]. The first certificate that exists is used.
    files: Vec<(PathBuf, PathBuf)>,
    /// Which one is in use, and what the files looked like when they were last read (successfully or not).
    seen: Mutex<(usize, Vec<(Stamp, Stamp)>)>,
}

/// The files with the certificate and its key, in the order in which they are tried: those of `[tls]` and no others; or the ACME
/// certificate (one file with both, acme.rs), also when no more are requested, and then the self-signed one.
pub fn certificate_files(config: &Config) -> Vec<(PathBuf, PathBuf)> {
    match &config.tls {
        Some(t) => vec![(t.cert.clone(), t.key.clone())],
        None => own_files(config).into(),
    }
}

/// The files that the server writes itself: the ACME certificate and the self-signed one.
pub fn own_files(config: &Config) -> [(PathBuf, PathBuf); 2] {
    let acme = crate::acme::certificate_file(config);
    [(acme.clone(), acme), (config.data_dir.join("selfsigned.crt"), config.data_dir.join("selfsigned.key"))]
}

impl CertStore {
    pub(crate) fn read(cert: &Path, key_path: &Path) -> anyhow::Result<CertifiedKey> {
        let data = |p: &Path| read_file(p).with_context(|| format!("reading {}", p.display()));
        Self::parse((cert, &data(cert)?), (key_path, &data(key_path)?))
    }

    /// The certificate and the key in the content of their files.
    pub(crate) fn parse((cert, chain): (&Path, &[u8]), (key_path, key): (&Path, &[u8])) -> anyhow::Result<CertifiedKey> {
        let certs = load_certs(cert, chain)?;
        let key = load_key(key_path, key)?;
        let ck = CertifiedKey::from_der(certs, key, &aws_lc_rs::default_provider())
            .with_context(|| format!("{} and {} do not form a usable certificate", cert.display(), key_path.display()))?;
        // The private key must belong to the first certificate: a renewal that replaced one file and not
        // (yet) the other must not take effect.
        ck.keys_match().with_context(|| format!("the private key does not match the certificate in {}", cert.display()))?;
        Ok(ck)
    }

    fn stamps(&self) -> Vec<(Stamp, Stamp)> {
        self.files.iter().map(|(cert, key)| (stamp(cert), stamp(key))).collect()
    }

    /// The files to read now: the first that exist, but never ones that come after those in use. A certificate that was deleted
    /// stays in use until the next start.
    fn to_read(&self, in_use: usize) -> Option<usize> {
        if self.files.len() == 1 { Some(0) } else { (0..=in_use).find(|i| self.files[*i].0.exists()) }
    }

    /// Reads the certificate chain and key again. On any error (missing or unreadable file, bad PEM, key not
    /// matching the certificate) the certificate in use stays and the error is returned.
    pub fn reload(&self) -> anyhow::Result<()> {
        // Held until the certificate is in place: two reloads at once (the watcher and the ACME task) must not end
        // with the older file in use and the newer one marked as seen.
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.1 = self.stamps();
        let i = self.to_read(seen.0).with_context(|| format!("{} does not exist", self.files[seen.0].0.display()))?;
        let ck = Self::read(&self.files[i].0, &self.files[i].1)?;
        *self.current.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(ck);
        seen.0 = i;
        Ok(())
    }

    /// True when a file changed since it was last read.
    pub fn files_changed(&self) -> bool {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).1 != self.stamps()
    }

    /// The reload as the server logs it.
    fn reload_logged(&self, why: &str) {
        let result = self.reload();
        let cert = &self.files[self.seen.lock().unwrap_or_else(|e| e.into_inner()).0].0;
        match result {
            Ok(()) => info!(cert = %cert.display(), why, "TLS certificate reloaded"),
            Err(e) => error!(cert = %cert.display(), why, error = format!("{e:#}"), "TLS certificate NOT reloaded; keeping the previous one"),
        }
    }
}

/// The self-signed certificate for `hostname` kept in `data_dir/selfsigned.{crt,key}`, made when it is not there.
fn self_signed(config: &Config) -> anyhow::Result<(PathBuf, PathBuf)> {
    let [_, (cert, key)] = own_files(config);
    if !cert.exists() || !key.exists() {
        warn!(hostname = %config.hostname, "no [tls] configured; generating a self-signed certificate");
        let names = vec![config.hostname.clone(), format!("autodiscover.{}", domain_of(&config.hostname))];
        let ck = rcgen::generate_simple_self_signed(names)?;
        write_private(&key, ck.signing_key.serialize_pem().as_bytes())?;
        std::fs::write(&cert, ck.cert.pem())?;
    }
    Ok((cert, key))
}

/// Builds the TLS acceptor from the configured PEM files, or a self-signed certificate for `hostname`
/// kept in `data_dir/selfsigned.{crt,key}` so it stays the same across restarts. Once an ACME certificate was issued it is that one:
/// the start never waits for the certificate authority. The
/// returned store reloads the files into the same acceptor (see [`watch`]).
pub async fn acceptor(config: &Config) -> anyhow::Result<(TlsAcceptor, Arc<CertStore>)> {
    let files = certificate_files(config);
    let (in_use, first) = if config.tls.is_some() {
        (0, CertStore::read(&files[0].0, &files[0].1)?)
    } else {
        let acme = &files[0].0;
        match CertStore::read(acme, acme) {
            Ok(ck) => (0, ck),
            Err(e) => {
                if acme.exists() {
                    error!(cert = %acme.display(), error = format!("{e:#}"), "the ACME certificate cannot be used; starting with the self-signed one");
                }
                let (cert, key) = self_signed(config)?;
                (1, CertStore::read(&cert, &key)?)
            }
        }
    };
    let store = CertStore { current: Arc::new(Current(RwLock::new(Arc::new(first)))), files, seen: Mutex::default() };
    *store.seen.lock().unwrap_or_else(|e| e.into_inner()) = (in_use, store.stamps());
    let (store, cert_path) = (Arc::new(store), certificate_files(config).swap_remove(in_use).0);
    let mut cfg = ServerConfig::builder().with_no_client_auth().with_cert_resolver(store.current.clone());
    // HTTP/1.1 only: Exchange clients (EAS, EWS, MAPI/HTTP) all speak HTTP/1.1.
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    info!(cert = %cert_path.display(), "TLS ready");
    Ok((TlsAcceptor::from(Arc::new(cfg)), store))
}

/// ActiveSync client certificates (`[eas_client_cert]`): the HTTPS connections for the configured TLS names ask the
/// client for a certificate; all others use the configuration without it.
pub struct CertAuth {
    names: Vec<String>,
    /// The ordinary configuration, for every other name.
    plain: Arc<ServerConfig>,
    /// The server certificate to present, shared with `plain`.
    server: Arc<Current>,
    ca: PathBuf,
    crls: Vec<PathBuf>,
    trust: RwLock<Trust>,
    /// What the CA and revocation list files looked like when they were last read (successfully or not).
    seen: Mutex<Vec<Stamp>>,
}

/// What the CA file and the revocation lists say, as read together.
#[derive(Clone)]
struct Trust {
    /// The configuration that requests a certificate (never requires one).
    asking: Arc<ServerConfig>,
    /// Decides whether a presented chain is trusted.
    real: Arc<dyn tokio_rustls::rustls::server::danger::ClientCertVerifier>,
}

fn http1_config(server: &Arc<Current>, verifier: Option<Arc<dyn tokio_rustls::rustls::server::danger::ClientCertVerifier>>) -> Arc<ServerConfig> {
    let b = ServerConfig::builder();
    let mut cfg = match verifier {
        Some(v) => b.with_client_cert_verifier(v),
        None => b.with_no_client_auth(),
    }
    .with_cert_resolver(server.clone());
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(cfg)
}

impl CertAuth {
    fn read(server: &Arc<Current>, ca: &Path, crl_files: &[PathBuf]) -> anyhow::Result<Trust> {
        let data = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
        let roots: Vec<Vec<u8>> = rustls_pemfile::certs(&mut data.as_slice()).map(|r| r.map(|c| c.to_vec())).collect::<Result<_, _>>()?;
        let mut crls = Vec::new();
        for f in crl_files {
            let d = std::fs::read(f).with_context(|| format!("reading {}", f.display()))?;
            let pem: Vec<_> = rustls_pemfile::crls(&mut d.as_slice()).collect::<Result<_, _>>()?;
            if pem.is_empty() {
                crls.push(d);
            } else {
                crls.extend(pem.into_iter().map(|c| c.to_vec()));
            }
        }
        let real = ex_http::clientcert::verifier(roots, crls).map_err(anyhow::Error::msg)?;
        Ok(Trust { asking: http1_config(server, Some(ex_http::clientcert::late_verifier(real.clone()))), real })
    }

    fn stamps(&self) -> Vec<Stamp> {
        std::iter::once(&self.ca).chain(&self.crls).map(|p| stamp(p)).collect()
    }

    fn trust(&self) -> Trust {
        self.trust.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Reads the CA certificates and the revocation lists again; new connections use them. On any error the ones in use
    /// stay and the error is returned.
    pub fn reload(&self) -> anyhow::Result<()> {
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = self.stamps();
        let t = Self::read(&self.server, &self.ca, &self.crls)?;
        *self.trust.write().unwrap_or_else(|e| e.into_inner()) = t;
        Ok(())
    }

    /// True when a file changed since it was last read.
    pub fn files_changed(&self) -> bool {
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) != self.stamps()
    }

    fn reload_logged(&self, why: &str) {
        match self.reload() {
            Ok(()) => info!(ca = %self.ca.display(), revocation_lists = self.crls.len(), why, "client certificate CA and revocation lists reloaded"),
            Err(e) => error!(ca = %self.ca.display(), why, error = format!("{e:#}"), "client certificate CA and revocation lists NOT reloaded; keeping the previous ones"),
        }
    }
}

/// Builds [`CertAuth`] from the config; `None` when the section names no TLS name.
pub fn cert_auth(config: &Config, store: &CertStore) -> anyhow::Result<Option<Arc<CertAuth>>> {
    let c = &config.eas_client_cert;
    if c.sni.is_empty() {
        return Ok(None);
    }
    let ca = c.ca.clone().context("[eas_client_cert] sni needs ca")?;
    let trust = CertAuth::read(&store.current, &ca, &c.crl)?;
    let auth = CertAuth {
        names: c.sni.iter().map(|n| n.trim().trim_end_matches('.').to_ascii_lowercase()).collect(),
        plain: http1_config(&store.current, None),
        server: store.current.clone(),
        ca,
        crls: c.crl.clone(),
        trust: RwLock::new(trust),
        seen: Mutex::default(),
    };
    *auth.seen.lock().unwrap_or_else(|e| e.into_inner()) = auth.stamps();
    Ok(Some(Arc::new(auth)))
}

/// How often the certificate files are checked for a change.
pub const POLL_INTERVAL: Duration = Duration::from_secs(60);

/// Reloads the certificate, and the CA and revocation lists for client certificates, on SIGHUP (`systemctl reload exmail`)
/// and, every `poll`, when the files changed (a renewal that did not signal us). Runs until the process ends.
pub async fn watch(store: Arc<CertStore>, clients: Option<Arc<CertAuth>>, poll: Duration) {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hup = match signal(SignalKind::hangup()) {
        Ok(s) => Some(s),
        Err(e) => {
            error!(error = %e, "cannot listen for SIGHUP; the certificate is only reloaded when its files change");
            None
        }
    };
    let mut tick = tokio::time::interval(poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await; // the first tick is immediate
    loop {
        tokio::select! {
            Some(()) = async { match hup.as_mut() { Some(h) => h.recv().await, None => std::future::pending().await } } => {
                store.reload_logged("SIGHUP");
                if let Some(c) = &clients {
                    c.reload_logged("SIGHUP");
                }
            }
            _ = tick.tick() => {
                if store.files_changed() {
                    store.reload_logged("certificate files changed");
                }
                if let Some(c) = clients.as_ref().filter(|c| c.files_changed()) {
                    c.reload_logged("files changed");
                }
            }
        }
    }
}

fn domain_of(host: &str) -> &str {
    host.split_once('.').map_or(host, |(_, d)| d)
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::io::Write;
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?.write_all(data)
}

/// The parser's own text quotes the line it stumbled over, which can be a private key.
fn not_pem(path: &Path) -> anyhow::Error {
    anyhow::anyhow!("{} is not a valid PEM file", path.display())
}

fn load_certs(path: &Path, mut data: &[u8]) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let certs = rustls_pemfile::certs(&mut data).collect::<Result<Vec<_>, _>>().map_err(|_| not_pem(path))?;
    anyhow::ensure!(!certs.is_empty(), "no certificates in {}", path.display());
    Ok(certs)
}

fn load_key(path: &Path, mut data: &[u8]) -> anyhow::Result<PrivateKeyDer<'static>> {
    rustls_pemfile::private_key(&mut data).map_err(|_| not_pem(path))?.with_context(|| format!("no private key in {}", path.display()))
}

/// How long a client may take to send a request head (slowloris guard; also bounds an idle keep-alive
/// connection). Nothing limits how long a request may *run*: EAS Ping (up to 59 min), EWS streaming (up to 30 min)
/// and MAPI notification waits are long-lived responses, and neither hyper nor axum cuts those off.
/// Keep HAProxy's `timeout http-keep-alive` below this so the proxy closes idle connections first.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Runs one connection; on the stop signal asks it to finish the request in progress and close.
macro_rules! drive {
    ($conn:expr, $stop:expr) => {{
        let mut conn = std::pin::pin!($conn);
        let mut asked = false;
        loop {
            tokio::select! {
                r = conn.as_mut() => break r,
                _ = async { match $stop.as_mut() { Some(rx) => { let _ = rx.wait_for(|s| *s).await; } None => std::future::pending().await } }, if !asked => {
                    asked = true;
                    conn.as_mut().graceful_shutdown();
                }
            }
        }
    }};
}

/// Accepts connections and serves the router over HTTP/1.1: with TLS on the HTTPS listener, as plain HTTP
/// when `acceptor` is `None` (the listener behind a reverse proxy). Every request carries a [`ConnInfo`]
/// extension so the dispatcher knows the TCP peer and applies the proxy rules.
/// With `stop`: when it turns true every connection finishes its current request, then closes
/// (idle keep-alive connections close at once). The caller stops the accept loop by dropping this future.
pub async fn serve_http(
    listener: TcpListener,
    acceptor: Option<TlsAcceptor>,
    app: Router,
    stop: Option<tokio::sync::watch::Receiver<bool>>,
) -> anyhow::Result<()> {
    serve_http_with(listener, acceptor, None, app, stop).await
}

/// [`serve_http`] with ActiveSync client certificates: with `cert_auth`, connections whose TLS server name is one of
/// the configured names are asked for a certificate and carry the verdict as a [`ex_http::clientcert::ClientCert`]
/// extension; without it the accept path is the plain one.
pub async fn serve_http_with(
    listener: TcpListener,
    acceptor: Option<TlsAcceptor>,
    cert_auth: Option<Arc<CertAuth>>,
    app: Router,
    stop: Option<tokio::sync::watch::Receiver<bool>>,
) -> anyhow::Result<()> {
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                // EMFILE and friends: back off instead of spinning.
                warn!(error = %e, "accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let cert_auth = cert_auth.clone();
        // One authentication state per TCP connection: NTLM/Negotiate is bound to the connection (ex_http::ntlm).
        let mut app = app
            .clone()
            .layer(axum::Extension(ConnInfo { peer, tls: acceptor.is_some() }))
            .layer(axum::Extension(ex_http::ntlm::ConnAuth::default()));
        let mut stop = stop.clone();
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            let mut builder = auto::Builder::new(TokioExecutor::new());
            builder.http1().timer(TokioTimer::new()).header_read_timeout(HEADER_READ_TIMEOUT);
            let builder = builder.http1_only();
            let result = match acceptor {
                Some(acceptor) => {
                    let handshake = async {
                        match &cert_auth {
                            None => acceptor.accept(tcp).await,
                            Some(ca) => {
                                let start = tokio_rustls::LazyConfigAcceptor::new(tokio_rustls::rustls::server::Acceptor::default(), tcp).await?;
                                let sni = start.client_hello().server_name().map(|n| n.trim_end_matches('.').to_ascii_lowercase());
                                let asks = sni.is_some_and(|n| ca.names.contains(&n));
                                start.into_stream(if asks { ca.trust().asking } else { ca.plain.clone() }).await
                            }
                        }
                    };
                    let tls = match tokio::time::timeout(Duration::from_secs(30), handshake).await {
                        Ok(Ok(s)) => s,
                        Ok(Err(e)) => return debug!(%peer, error = %e, "TLS handshake failed"),
                        Err(_) => return debug!(%peer, "TLS handshake timed out"),
                    };
                    let (_, conn) = tls.get_ref();
                    if let Some(ca) = &cert_auth
                        && conn.server_name().is_some_and(|n| ca.names.contains(&n.trim_end_matches('.').to_ascii_lowercase()))
                    {
                        // Exchange (IIS): the chain is checked against the trusted CA before it is an identity.
                        let verdict = ex_http::clientcert::classify(ca.trust().real.as_ref(), conn.peer_certificates());
                        app = app.layer(axum::Extension(verdict));
                    }
                    let service = TowerToHyperService::new(app);
                    drive!(builder.serve_connection_with_upgrades(TokioIo::new(crate::wirecase::CaseIo::new(tls)), service), stop)
                }
                None => {
                    let service = TowerToHyperService::new(app);
                    drive!(builder.serve_connection_with_upgrades(TokioIo::new(crate::wirecase::CaseIo::new(tcp)), service), stop)
                }
            };
            if let Err(e) = result {
                debug!(%peer, error = %e, "connection ended with error");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::{TlsConnector, rustls::RootCertStore};

    struct Pair {
        cert_pem: String,
        key_pem: String,
        der: Vec<u8>,
    }

    fn pair() -> Pair {
        let ck = rcgen::generate_simple_self_signed(vec!["mail.example.test".to_string()]).unwrap();
        Pair { cert_pem: ck.cert.pem(), key_pem: ck.signing_key.serialize_pem(), der: ck.cert.der().to_vec() }
    }

    fn put(dir: &Path, p: &Pair) {
        std::fs::write(dir.join("cert.pem"), &p.cert_pem).unwrap();
        std::fs::write(dir.join("key.pem"), &p.key_pem).unwrap();
    }

    async fn setup(first: &Pair) -> (tempfile::TempDir, TlsAcceptor, Arc<CertStore>, std::net::SocketAddr) {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), first);
        let config = Config::from_toml(&format!(
            "hostname = \"mail.example.test\"\ndata_dir = {:?}\n[tls]\ncert = {:?}\nkey = {:?}\n",
            dir.path(),
            dir.path().join("cert.pem"),
            dir.path().join("key.pem")
        ))
        .unwrap();
        let (acceptor, store) = acceptor(&config).await.unwrap();
        // An echo server on the shared acceptor, like every listener uses it.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let a = acceptor.clone();
        tokio::spawn(async move {
            loop {
                let Ok((s, _)) = l.accept().await else { return };
                let a = a.clone();
                tokio::spawn(async move {
                    let Ok(mut t) = a.accept(s).await else { return };
                    let mut buf = [0u8; 64];
                    while let Ok(n) = t.read(&mut buf).await {
                        if n == 0 || t.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (dir, acceptor, store, addr)
    }

    /// Connects, trusting both certificates, and returns the stream and the DER of the certificate it was served.
    async fn connect(addr: std::net::SocketAddr, trust: &[&Pair]) -> (tokio_rustls::client::TlsStream<tokio::net::TcpStream>, Vec<u8>) {
        let mut roots = RootCertStore::empty();
        for p in trust {
            roots.add(CertificateDer::from(p.der.clone())).unwrap();
        }
        let cfg = tokio_rustls::rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        let tcp = TcpStream::connect(addr).await.unwrap();
        let s = TlsConnector::from(Arc::new(cfg)).connect("mail.example.test".try_into().unwrap(), tcp).await.expect("handshake");
        let der = s.get_ref().1.peer_certificates().unwrap()[0].as_ref().to_vec();
        (s, der)
    }

    use tokio::net::TcpStream;

    async fn echo(s: &mut tokio_rustls::client::TlsStream<TcpStream>, what: &[u8]) {
        s.write_all(what).await.unwrap();
        let mut b = vec![0u8; what.len()];
        tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut b)).await.expect("echo timeout").unwrap();
        assert_eq!(b, what);
    }

    #[tokio::test]
    async fn reload_changes_the_certificate_for_new_connections_without_dropping_old_ones() {
        let (a, b) = (pair(), pair());
        let (dir, _acc, store, addr) = setup(&a).await;
        let (mut old, der) = connect(addr, &[&a, &b]).await;
        assert_eq!(der, a.der);
        echo(&mut old, b"before").await;

        put(dir.path(), &b);
        assert!(store.files_changed(), "renewal noticed");
        store.reload().unwrap();
        assert!(!store.files_changed());

        let (mut fresh, der) = connect(addr, &[&a, &b]).await;
        assert_eq!(der, b.der, "new connections get the new certificate");
        echo(&mut fresh, b"new").await;
        // The connection opened before the reload is still up and still using the old certificate.
        echo(&mut old, b"after").await;
        assert_eq!(old.get_ref().1.peer_certificates().unwrap()[0].as_ref(), a.der.as_slice());
    }

    #[tokio::test]
    async fn a_certificate_that_fails_to_load_is_refused_and_the_old_one_stays() {
        let (a, b) = (pair(), pair());
        let (dir, _acc, store, addr) = setup(&a).await;
        // Garbage in the certificate file.
        std::fs::write(dir.path().join("cert.pem"), "not a certificate").unwrap();
        let err = store.reload().unwrap_err();
        assert!(format!("{err:#}").contains("no certificates"), "{err:#}");
        // The certificate of one pair with the key of the other (a renewal caught half way).
        std::fs::write(dir.path().join("cert.pem"), &b.cert_pem).unwrap();
        let err = store.reload().unwrap_err();
        assert!(format!("{err:#}").contains("does not match") || format!("{err:#}").contains("usable"), "{err:#}");
        // A missing file.
        std::fs::remove_file(dir.path().join("key.pem")).unwrap();
        assert!(store.reload().is_err());
        assert_eq!(connect(addr, &[&a, &b]).await.1, a.der, "still the original certificate");
        // Once the files are right, the next reload takes it.
        put(dir.path(), &b);
        store.reload().unwrap();
        assert_eq!(connect(addr, &[&a, &b]).await.1, b.der);
    }

    async fn serving_eventually(addr: std::net::SocketAddr, want: &Pair, trust: &[&Pair]) -> bool {
        for _ in 0..100 {
            if connect(addr, trust).await.1 == want.der {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[tokio::test]
    async fn sighup_reloads_the_certificate() {
        let (a, b) = (pair(), pair());
        let (dir, _acc, store, addr) = setup(&a).await;
        tokio::spawn(watch(store.clone(), None, Duration::from_secs(3600)));
        tokio::time::sleep(Duration::from_millis(300)).await; // the handler is installed
        put(dir.path(), &b);
        assert_eq!(connect(addr, &[&a, &b]).await.1, a.der, "no reload without the signal (and the long poll interval)");
        let st = std::process::Command::new("kill").args(["-HUP", &std::process::id().to_string()]).status().unwrap();
        assert!(st.success());
        assert!(serving_eventually(addr, &b, &[&a, &b]).await, "SIGHUP reloaded the certificate");
    }

    #[tokio::test]
    async fn changed_files_are_picked_up_by_the_poll() {
        let (a, b) = (pair(), pair());
        let (dir, _acc, store, addr) = setup(&a).await;
        tokio::spawn(watch(store.clone(), None, Duration::from_millis(100)));
        // Half-written renewal first (new certificate, old key): refused, then fixed: accepted.
        std::fs::write(dir.path().join("cert.pem"), &b.cert_pem).unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(connect(addr, &[&a, &b]).await.1, a.der);
        std::fs::write(dir.path().join("key.pem"), &b.key_pem).unwrap();
        assert!(serving_eventually(addr, &b, &[&a, &b]).await, "the poll reloaded after the key arrived");
    }
}
