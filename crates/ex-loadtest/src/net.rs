//! Plain/TLS connections with a line reader, TLS verification disabled (self-signed test certificates).

use crate::stats::{ConnGuard, LErr, Res};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier};
use tokio_rustls::rustls::client::Resumption;
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);
impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<tokio_rustls::rustls::client::danger::ServerCertVerified, TlsError> {
        Ok(tokio_rustls::rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[allow(deprecated)]
fn connector() -> TlsConnector {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    let cfg = CFG.get_or_init(|| {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut c = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
            .with_no_client_auth();
        // Every simulated client is a distinct device: no session resumption.
        c.resumption = Resumption::disabled();
        Arc::new(c)
    });
    TlsConnector::from(cfg.clone())
}

pub struct Conn {
    rd: BufReader<Box<dyn Io>>,
    _g: ConnGuard,
}

impl Conn {
    pub async fn tcp(addr: SocketAddr) -> Res<Conn> {
        let s = tokio::time::timeout(Duration::from_secs(20), TcpStream::connect(addr))
            .await
            .map_err(|_| LErr::new("timeout", "connect"))?
            .map_err(|e| LErr::new(if e.kind() == std::io::ErrorKind::ConnectionRefused { "refused" } else { "connect" }, e.to_string()))?;
        s.set_nodelay(true).ok();
        Ok(Conn { rd: BufReader::with_capacity(16 * 1024, Box::new(s)), _g: ConnGuard::new() })
    }
    pub async fn tls(addr: SocketAddr) -> Res<Conn> {
        Conn::tcp(addr).await?.starttls().await
    }
    /// TLS handshake on the existing socket (implicit TLS or after STARTTLS).
    pub async fn starttls(self) -> Res<Conn> {
        let Conn { rd, _g } = self;
        let inner = rd.into_inner();
        let name = ServerName::try_from("mail.load.test").unwrap();
        let t = connector().connect(name, inner).await.map_err(|e| LErr::new("tls", e.to_string()))?;
        Ok(Conn { rd: BufReader::with_capacity(16 * 1024, Box::new(t)), _g })
    }
    /// One line without its line ending.
    pub async fn line(&mut self) -> Res<String> {
        let mut buf = Vec::with_capacity(128);
        let n = self.rd.read_until(b'\n', &mut buf).await?;
        if n == 0 {
            return Err(LErr::new("reset", "connection closed by server"));
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
    pub async fn send(&mut self, b: &[u8]) -> Res<()> {
        self.rd.get_mut().write_all(b).await?;
        Ok(())
    }
    pub async fn flush(&mut self) -> Res<()> {
        self.rd.get_mut().flush().await?;
        Ok(())
    }
    pub async fn read_n(&mut self, n: usize) -> Res<Vec<u8>> {
        let mut v = vec![0u8; n];
        self.rd.read_exact(&mut v).await?;
        Ok(v)
    }
}
