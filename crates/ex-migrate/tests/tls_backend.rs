//! The source connection against a server that only speaks what an old Exchange 2016 (Windows Server 2012 R2) speaks:
//! TLS 1.2 with `ECDHE-RSA-AES256-SHA384` (a CBC suite, which rustls does not implement).

use ex_migrate::transport::{AuthMode, Credentials, TlsBackend, TlsOptions, Transport, TransportConfig, TransportError};
use openssl::{
    asn1::Asn1Time,
    bn::{BigNum, MsbOption},
    hash::MessageDigest,
    pkey::{PKey, Private},
    rsa::Rsa,
    ssl::{SslAcceptor, SslMethod, SslVersion},
    x509::{
        X509, X509NameBuilder,
        extension::{BasicConstraints, KeyUsage, SubjectAlternativeName},
    },
};
use std::{path::PathBuf, pin::Pin, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn name(cn: &str) -> openssl::x509::X509Name {
    let mut n = X509NameBuilder::new().unwrap();
    n.append_entry_by_text("CN", cn).unwrap();
    n.build()
}

fn issue(subject: &str, issuer: Option<(&X509, &PKey<Private>)>, ca: bool, sans: &[&str]) -> (X509, PKey<Private>) {
    let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let mut b = X509::builder().unwrap();
    b.set_version(2).unwrap();
    let mut serial = BigNum::new().unwrap();
    serial.rand(64, MsbOption::MAYBE_ZERO, false).unwrap();
    b.set_serial_number(&serial.to_asn1_integer().unwrap()).unwrap();
    let subject = name(subject);
    b.set_subject_name(&subject).unwrap();
    b.set_issuer_name(issuer.map_or(&subject, |(c, _)| c.subject_name())).unwrap();
    b.set_pubkey(&key).unwrap();
    b.set_not_before(&Asn1Time::days_from_now(0).unwrap()).unwrap();
    b.set_not_after(&Asn1Time::days_from_now(30).unwrap()).unwrap();
    if ca {
        b.append_extension(BasicConstraints::new().critical().ca().build().unwrap()).unwrap();
        b.append_extension(KeyUsage::new().critical().key_cert_sign().crl_sign().build().unwrap()).unwrap();
    } else {
        let mut san = SubjectAlternativeName::new();
        for s in sans {
            if s.parse::<std::net::IpAddr>().is_ok() { san.ip(s) } else { san.dns(s) };
        }
        let ext = san.build(&b.x509v3_context(issuer.map(|(c, _)| c.as_ref()), None)).unwrap();
        b.append_extension(ext).unwrap();
    }
    b.sign(issuer.map_or(&key, |(_, k)| k), MessageDigest::sha256()).unwrap();
    (b.build(), key)
}

struct Fixture {
    port: u16,
    ca_file: PathBuf,
    _dir: tempfile::TempDir,
}

/// A TLS 1.2 + ECDHE-RSA-AES256-SHA384-only HTTP server; the certificate names `sans`.
async fn start(sans: &[&str]) -> Fixture {
    let (ca, ca_key) = issue("exmail test CA", None, true, &[]);
    let (cert, key) = issue("old-exchange", Some((&ca, &ca_key)), false, sans);
    let dir = tempfile::tempdir().unwrap();
    let ca_file = dir.path().join("ca.pem");
    std::fs::write(&ca_file, ca.to_pem().unwrap()).unwrap();

    let mut acc = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server()).unwrap();
    acc.set_min_proto_version(Some(SslVersion::TLS1_2)).unwrap();
    acc.set_max_proto_version(Some(SslVersion::TLS1_2)).unwrap();
    acc.set_cipher_list("ECDHE-RSA-AES256-SHA384").unwrap();
    acc.set_private_key(&key).unwrap();
    acc.set_certificate(&cert).unwrap();
    let acceptor = acc.build();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let ssl = openssl::ssl::Ssl::new(acceptor.context()).unwrap();
                let mut s = tokio_openssl::SslStream::new(ssl, tcp).unwrap();
                if Pin::new(&mut s).accept().await.is_err() {
                    return;
                }
                let cipher = s.ssl().current_cipher().unwrap().name().to_owned();
                assert_eq!((s.ssl().version_str(), cipher.as_str()), ("TLSv1.2", "ECDHE-RSA-AES256-SHA384"));
                // Keep-alive HTTP/1.1: answer every request (the headers end the tiny requests; bodies are empty or small).
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = s.read(&mut chunk).await else { return };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                        if buf.len() < end + 4 + len {
                            break;
                        }
                        buf.drain(..end + 4 + len);
                        let body = "<ok/>";
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                        if s.write_all(resp.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    Fixture { port, ca_file, _dir: dir }
}

fn transport(host: &str, fx: &Fixture, backend: TlsBackend, ca: bool, insecure: bool) -> Transport {
    Transport::new(TransportConfig {
        url: format!("https://{host}:{}/EWS/Exchange.asmx", fx.port),
        auth: AuthMode::Auto,
        creds: Credentials { user: "u".into(), password: "p".into() },
        insecure,
        ca_file: ca.then(|| fx.ca_file.clone()),
        timeout: Duration::from_secs(20),
    })
    .unwrap()
    .with_tls(TlsOptions { backend, allow_tls10: false })
    .unwrap()
}

async fn post(t: &Transport) -> Result<String, TransportError> {
    let r = t.post(b"<x/>".to_vec()).await?;
    assert!(r.status.is_success());
    Ok(String::from_utf8(r.body).unwrap())
}

#[tokio::test]
async fn auto_falls_back_to_openssl_for_a_cbc_only_server_and_reuses_the_connection() {
    let fx = start(&["localhost", "127.0.0.1"]).await;
    let t = transport("localhost", &fx, TlsBackend::Auto, true, false);
    assert_eq!(post(&t).await.unwrap(), "<ok/>");
    // The second request goes over the same connection (NTLM is connection-bound) without another fallback.
    assert_eq!(post(&t).await.unwrap(), "<ok/>");
}

#[tokio::test]
async fn forced_openssl_works_and_forced_rustls_names_the_option() {
    let fx = start(&["localhost", "127.0.0.1"]).await;
    assert_eq!(post(&transport("localhost", &fx, TlsBackend::Openssl, true, false)).await.unwrap(), "<ok/>");
    let e = post(&transport("localhost", &fx, TlsBackend::Rustls, true, false)).await.unwrap_err();
    assert!(matches!(e, TransportError::Tls(_)), "{e}");
    assert!(e.to_string().contains("--tls-backend openssl"), "{e}");
}

#[tokio::test]
async fn certificate_verification_is_the_same_on_both_backends() {
    let fx = start(&["localhost", "127.0.0.1"]).await;
    for backend in [TlsBackend::Auto, TlsBackend::Openssl] {
        // The test CA is unknown without --ca-file (system roots only).
        let e = post(&transport("localhost", &fx, backend, false, false)).await.unwrap_err();
        assert!(matches!(e, TransportError::Tls(_)), "{backend:?}: {e}");
        // --insecure accepts it.
        assert_eq!(post(&transport("localhost", &fx, backend, false, true)).await.unwrap(), "<ok/>", "{backend:?}");
        // Connecting by IP address works when the certificate has the IP address.
        assert_eq!(post(&transport("127.0.0.1", &fx, backend, true, false)).await.unwrap(), "<ok/>", "{backend:?}");
    }
}

#[tokio::test]
async fn wrong_host_name_is_rejected_unless_insecure() {
    let fx = start(&["other.example.test"]).await;
    for backend in [TlsBackend::Auto, TlsBackend::Openssl] {
        let e = post(&transport("localhost", &fx, backend, true, false)).await.unwrap_err();
        assert!(matches!(e, TransportError::Tls(_)), "{backend:?}: {e}");
        let e = post(&transport("127.0.0.1", &fx, backend, true, false)).await.unwrap_err();
        assert!(matches!(e, TransportError::Tls(_)), "{backend:?}: {e}");
        assert_eq!(post(&transport("localhost", &fx, backend, true, true)).await.unwrap(), "<ok/>", "{backend:?}");
    }
}
