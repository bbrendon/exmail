//! ActiveSync client-certificate sign-in through real TLS connections and the dispatcher
//! (analysis/98-eas-clientcert-trace.md, section 2): the setting, the TLS names that ask for a certificate, the chain
//! check, the mapping and the failure answers.

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, OtherNameValue, SanType};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::{
    ClientConfig, RootCertStore, SignatureScheme,
    client::ResolvesClientCert,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName},
    sign::CertifiedKey,
};

const EAS: &str = "/Microsoft-Server-ActiveSync";
const ASKING: &str = "texch.contoso.com";
const PLAIN: &str = "autodiscover.contoso.com";
const UPN_OID: [u64; 9] = [1, 3, 6, 1, 4, 1, 311, 20, 2];

const SERIAL: [u8; 2] = [0x12, 0x34];

struct Ca {
    cert: rcgen::Certificate,
    params: CertificateParams,
    key: KeyPair,
}

fn ca(name: &str) -> Ca {
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.distinguished_name.push(DnType::CommonName, name);
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let key = KeyPair::generate().unwrap();
    Ca { cert: p.self_signed(&key).unwrap(), params: p, key }
}

/// A client certificate with the UPN in the SAN, valid for `days_from` .. `days_to` around now.
fn client(ca: &Ca, upn: &str, from: i64, to: i64) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.distinguished_name.push(DnType::CommonName, "phone");
    let mut oid = UPN_OID.to_vec();
    oid.push(3);
    p.subject_alt_names = vec![SanType::OtherName((oid, OtherNameValue::Utf8String(upn.into())))];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let now = time::OffsetDateTime::now_utc();
    p.serial_number = Some(SERIAL.to_vec().into());
    p.not_before = now + time::Duration::days(from);
    p.not_after = now + time::Duration::days(to);
    let key = KeyPair::generate().unwrap();
    let issuer = Issuer::new(ca.params.clone(), &ca.key);
    let cert = p.signed_by(&key, &issuer).unwrap();
    (cert.der().clone(), PrivateKeyDer::Pkcs8(key.serialize_der().into()))
}

#[derive(Debug)]
struct Offer {
    key: Option<Arc<CertifiedKey>>,
    asked: Arc<AtomicBool>,
}

impl ResolvesClientCert for Offer {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        self.asked.store(true, Ordering::SeqCst);
        self.key.clone()
    }
    fn has_certs(&self) -> bool {
        self.key.is_some()
    }
}

struct Env {
    certs: Arc<tls::CertStore>,
    ca_auth: Option<Arc<tls::CertAuth>>,
    store: Store,
    addr: std::net::SocketAddr,
    server_cert: CertificateDer<'static>,
    _dir: tempfile::TempDir,
}

async fn env(ca_cert: &Ca) -> Env {
    env_with(ca_cert, None).await
}

/// `crl`: the revocation list to configure (`crl.pem`).
async fn env_with(ca_cert: &Ca, crl: Option<String>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ca.pem"), ca_cert.cert.pem()).unwrap();
    let crl_line = crl.map_or(String::new(), |pem| {
        std::fs::write(dir.path().join("crl.pem"), pem).unwrap();
        format!("crl = [{:?}]\n", dir.path().join("crl.pem"))
    });
    let config = Config::from_toml(&format!(
        "hostname = \"texch.contoso.com\"\ndomains = [\"contoso.com\"]\ndata_dir = {:?}\n[eas_client_cert]\nsni = [\"{ASKING}\"]\nca = {:?}\n{crl_line}",
        dir.path(),
        dir.path().join("ca.pem")
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let (acceptor, certs) = tls::acceptor(&config).await.unwrap();
    let ca_auth = tls::cert_auth(&config, &certs).unwrap();
    let server_cert = rustls_pemfile::certs(&mut std::fs::read(dir.path().join("selfsigned.crt")).unwrap().as_slice()).next().unwrap().unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: Some(acceptor.clone()) };
    let app = Router::new().fallback(dispatch).with_state(state);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(tls::serve_http_with(l, Some(acceptor), ca_auth.clone(), app, None));
    Env { certs, ca_auth, store, addr, server_cert, _dir: dir }
}

impl Env {
    /// One OPTIONS request on a fresh TLS connection for `sni`; returns the status and whether the server asked for a certificate.
    async fn request(&self, sni: &str, cert: Option<&(CertificateDer<'static>, PrivateKeyDer<'static>)>, basic: Option<&str>) -> (u16, bool) {
        let mut roots = RootCertStore::empty();
        roots.add(self.server_cert.clone()).unwrap();
        let asked = Arc::new(AtomicBool::new(false));
        let key = cert.map(|(c, k)| {
            let signer = tokio_rustls::rustls::crypto::aws_lc_rs::sign::any_supported_type(&k.clone_key()).unwrap();
            Arc::new(CertifiedKey::new(vec![c.clone()], signer))
        });
        let cfg = ClientConfig::builder().with_root_certificates(roots).with_client_cert_resolver(Arc::new(Offer { key, asked: asked.clone() }));
        let s = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        let mut tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(ServerName::try_from(sni.to_owned()).unwrap(), s).await.unwrap();
        let auth = basic.map(|b| format!("Authorization: Basic {}\r\n", B64.encode(b))).unwrap_or_default();
        tls.write_all(format!("OPTIONS {EAS} HTTP/1.1\r\nHost: {sni}\r\n{auth}Connection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = tls.read_to_end(&mut out).await;
        let text = String::from_utf8_lossy(&out);
        let status = text.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        (status, asked.load(Ordering::SeqCst))
    }

    async fn mode(&self, m: &str) {
        self.store.set_vdir_client_cert_auth("activesync", m).await.unwrap();
    }

    async fn user(&self, a: &str) -> i64 {
        let acct = self.store.create_account(a, a, None).await.unwrap();
        ex_auth::set_password(&self.store, acct.id, "Main-pw-1!").await.unwrap();
        acct.id
    }
}

const BOB: &str = "bob@contoso.com:Main-pw-1!";

#[tokio::test]
async fn setting_off_changes_nothing_and_other_names_are_never_asked() {
    let ca = ca("Phone CA");
    let e = env(&ca).await;
    e.user("bob@contoso.com").await;
    let good = client(&ca, "bob@contoso.com", -1, 30);
    // Ignore (the default): a certificate is neither needed nor used, Basic works as before.
    assert_eq!(e.request(ASKING, Some(&good), None).await.0, 401);
    assert_eq!(e.request(ASKING, Some(&good), Some(BOB)).await.0, 200);
    // Other TLS names (and none of the connections for them) see a certificate request.
    let (st, asked) = e.request(PLAIN, Some(&good), Some(BOB)).await;
    assert_eq!((st, asked), (200, false));
    e.mode("Accepted").await;
    let (st, asked) = e.request(PLAIN, Some(&good), None).await;
    assert_eq!((st, asked), (401, false), "a name outside [eas_client_cert] never gets a certificate");
}

#[tokio::test]
async fn accepted_signs_in_by_certificate_and_keeps_basic() {
    let ca = ca("Phone CA");
    let e = env(&ca).await;
    e.user("bob@contoso.com").await;
    e.mode("Accepted").await;
    let good = client(&ca, "bob@contoso.com", -1, 30);
    let (st, asked) = e.request(ASKING, Some(&good), None).await;
    assert_eq!((st, asked), (200, true));
    // No certificate: Basic as before; none at all: the normal challenge.
    assert_eq!(e.request(ASKING, None, Some(BOB)).await.0, 200);
    assert_eq!(e.request(ASKING, None, Some("bob@contoso.com:wrong")).await.0, 401);
    assert_eq!(e.request(ASKING, None, None).await.0, 401);
    // A certificate with an Authorization header: the header decides.
    assert_eq!(e.request(ASKING, Some(&good), Some("bob@contoso.com:wrong")).await.0, 401);
    // A certificate that names nobody falls through to the other methods.
    let stranger = client(&ca, "nobody@contoso.com", -1, 30);
    assert_eq!(e.request(ASKING, Some(&stranger), None).await.0, 401);
    assert_eq!(e.request(ASKING, Some(&stranger), Some(BOB)).await.0, 200);
}

#[tokio::test]
async fn required_refuses_without_a_valid_certificate() {
    let ca = ca("Phone CA");
    let other = ca_named();
    let e = env(&ca).await;
    e.user("bob@contoso.com").await;
    e.mode("Required").await;
    let good = client(&ca, "bob@contoso.com", -1, 30);
    assert_eq!(e.request(ASKING, Some(&good), None).await.0, 200);
    // Valid Basic credentials do not help without a certificate.
    assert_eq!(e.request(ASKING, None, Some(BOB)).await.0, 403);
    assert_eq!(e.request(PLAIN, None, Some(BOB)).await.0, 403);
    // The wrong CA, an expired and a not yet valid certificate.
    assert_eq!(e.request(ASKING, Some(&client(&other, "bob@contoso.com", -1, 30)), Some(BOB)).await.0, 403);
    assert_eq!(e.request(ASKING, Some(&client(&ca, "bob@contoso.com", -30, -1)), Some(BOB)).await.0, 403);
    assert_eq!(e.request(ASKING, Some(&client(&ca, "bob@contoso.com", 1, 30)), Some(BOB)).await.0, 403);
    // A certificate that is valid but names nobody: the other methods still decide.
    assert_eq!(e.request(ASKING, Some(&client(&ca, "nobody@contoso.com", -1, 30)), Some(BOB)).await.0, 200);
}

/// A revocation list of `ca` that revokes the serial numbers given.
fn crl(ca: &Ca, revoked: &[&[u8]]) -> String {
    let now = time::OffsetDateTime::now_utc();
    rcgen::CertificateRevocationListParams {
        this_update: now - time::Duration::hours(1),
        next_update: now + time::Duration::days(7),
        crl_number: vec![1].into(),
        issuing_distribution_point: None,
        revoked_certs: revoked
            .iter()
            .map(|s| rcgen::RevokedCertParams { serial_number: s.to_vec().into(), revocation_time: now - time::Duration::hours(1), reason_code: None, invalidity_date: None })
            .collect(),
        key_identifier_method: rcgen::KeyIdMethod::Sha256,
    }
    .signed_by(&Issuer::new(ca.params.clone(), &ca.key))
    .unwrap()
    .pem()
    .unwrap()
}

/// A phone that is lost: its certificate is revoked while the server runs.
#[tokio::test]
async fn a_changed_revocation_list_takes_effect_without_a_restart() {
    let ca = ca("Phone CA");
    let e = env_with(&ca, Some(crl(&ca, &[]))).await;
    e.user("bob@contoso.com").await;
    e.mode("Required").await;
    let phone = client(&ca, "bob@contoso.com", -1, 30);
    assert_eq!(e.request(ASKING, Some(&phone), None).await.0, 200);
    let watcher = tokio::spawn(tls::watch(e.certs.clone(), e.ca_auth.clone(), std::time::Duration::from_millis(50)));
    let file = e._dir.path().join("crl.pem");
    // A list that cannot be read leaves the old one in force.
    std::fs::write(&file, "-----BEGIN X509 CRL-----\nAAAA\n-----END X509 CRL-----\n").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(e.request(ASKING, Some(&phone), None).await.0, 200);
    std::fs::write(&file, crl(&ca, &[&SERIAL])).unwrap();
    let mut last = 0;
    for _ in 0..100 {
        last = e.request(ASKING, Some(&phone), None).await.0;
        if last == 403 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(last, 403);
    watcher.abort();
}

fn ca_named() -> Ca {
    ca("Other CA")
}

#[tokio::test]
async fn disabled_ad_user_is_refused() {
    let ca = ca("Phone CA");
    let e = env(&ca).await;
    let id = e.user("bob@contoso.com").await;
    e.mode("Accepted").await;
    let good = client(&ca, "bob@contoso.com", -1, 30);
    assert_eq!(e.request(ASKING, Some(&good), None).await.0, 200);
    sqlx_disable(&e.store, id).await;
    assert_eq!(e.request(ASKING, Some(&good), None).await.0, 401);
}

async fn sqlx_disable(store: &Store, id: i64) {
    // source = 'ad' and ad_disabled: the state the AD sync leaves for a disabled user.
    store.set_account_source(id, ex_store::Source::Ad, Some("g"), Some("CN=bob")).await.unwrap();
    store.set_account_ad_disabled(id, true).await.unwrap();
}

#[test]
fn upn_is_read_only_from_the_san_other_name() {
    let ca = ca("Phone CA");
    let (der, _) = client(&ca, "bob@contoso.com", -1, 30);
    assert_eq!(ex_http::clientcert::upn(&der).as_deref(), Some("bob@contoso.com"));
    assert_eq!(ex_http::clientcert::upn(b"junk"), None);
}
