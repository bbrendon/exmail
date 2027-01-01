//! The automatic certificate against a small certificate authority inside the test process: it speaks RFC 8555 over HTTPS, checks the signatures of the
//! requests, really fetches the challenges over HTTP and signs the CSR it is sent. No real CA is contacted.

use super::*;
use aws_lc_rs::{digest, signature};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rcgen::{BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use serde_json::{Value, json};
use std::{collections::HashSet, os::unix::fs::PermissionsExt, sync::Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, rustls::ServerConfig};

// The provider the module under test uses has the same name as the crate the signatures are checked with.
use ::aws_lc_rs;

const HOST: &str = "mail.example.test";
const HUGE: &str = "18446744073709551615";
const AUTODISCOVER: &str = "autodiscover.example.test";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Good,
    /// Orders are refused with 429 and `Retry-After: 200000`.
    Limited,
    /// The answer is an HTML page with status 503.
    Down,
    /// The same with `Retry-After: 200000`.
    Pausing,
    /// The certificate is made for another key.
    WrongKey,
    /// The certificate has only the first name.
    MissingName,
    /// The answer has a private key in front of the certificates.
    Smuggled,
    /// The CA lost its accounts.
    Forgetful,
    /// The order lists 60 authorizations.
    ManyAuthorizations,
    /// The authorizations are for a name that was not ordered.
    ForeignName,
    /// The token is not base64url, or too long.
    BadToken,
    LongToken,
    /// Orders come with the largest `Retry-After` there is.
    HugeRetry,
    /// The directory names a URL that is none.
    BadUrl,
    /// The certificate is issued, its download fails.
    NoDownload,
    /// The certificate is issued, but the answer to the request is an error of the CA.
    IssuedWithError,
    /// The CSR is refused with a problem document.
    Refused,
    /// The CSR is accepted, then the order becomes invalid.
    RefusedLater,
}

struct FakeOrder {
    names: Vec<String>,
    errors: Vec<Option<String>>,
    cert: Option<String>,
}

struct Fake {
    params: CertificateParams,
    key: KeyPair,
    pem: String,
    base: String,
    /// Where every name leads (the DNS of the test).
    responder: Mutex<SocketAddr>,
    mode: Mutex<Mode>,
    /// Life of the certificates, in seconds from now.
    life: Mutex<(i64, i64)>,
    window: Mutex<Option<(i64, i64)>>,
    nonces: Mutex<HashSet<String>>,
    /// Account URL: public key and thumbprint.
    accounts: Mutex<HashMap<String, (Vec<u8>, String)>>,
    contacts: Mutex<Vec<Value>>,
    orders: Mutex<Vec<FakeOrder>>,
    proven: Mutex<HashSet<String>>,
    fetches: Mutex<Vec<String>>,
    /// The path of every request.
    hits: Mutex<Vec<String>>,
    /// The state file of the server, and the wait it held when the last CSR arrived.
    state_file: Mutex<PathBuf>,
    saved_wait: Mutex<Option<i64>>,
    /// While it is closed, the answer to a CSR waits.
    gate: tokio::sync::watch::Sender<bool>,
}

fn sign(params: &CertificateParams, key: &KeyPair, mut csr: CertificateSigningRequestParams, (from, to): (i64, i64)) -> String {
    let at = |s: i64| time::OffsetDateTime::from_unix_timestamp(now() + s).unwrap();
    (csr.params.not_before, csr.params.not_after) = (at(from), at(to));
    csr.params.use_authority_key_identifier_extension = true;
    csr.params.serial_number = Some(now().to_be_bytes().to_vec().into());
    csr.signed_by(&Issuer::new(params.clone(), key)).unwrap().pem()
}

impl Fake {
    async fn start() -> Arc<Fake> {
        let mut params = CertificateParams::new(vec![]).unwrap();
        params.distinguished_name.push(DnType::CommonName, "Fake ACME CA");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let pem = params.self_signed(&key).unwrap().pem();
        let server_key = KeyPair::generate().unwrap();
        let server = CertificateParams::new(vec!["localhost".into()]).unwrap().signed_by(&server_key, &Issuer::new(params.clone(), &key)).unwrap();
        let cfg = ServerConfig::builder_with_provider(Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![server.der().clone()], tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(server_key.serialize_der().into()))
            .unwrap();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Arc::new(Fake {
            params,
            key,
            pem,
            base: format!("https://localhost:{}", l.local_addr().unwrap().port()),
            responder: Mutex::new("127.0.0.1:1".parse().unwrap()),
            mode: Mutex::new(Mode::Good),
            life: Mutex::new((-HOUR, 90 * DAY)),
            window: Mutex::default(),
            nonces: Mutex::default(),
            accounts: Mutex::default(),
            contacts: Mutex::default(),
            orders: Mutex::default(),
            proven: Mutex::default(),
            fetches: Mutex::default(),
            hits: Mutex::default(),
            state_file: Mutex::default(),
            saved_wait: Mutex::default(),
            gate: tokio::sync::watch::Sender::new(true),
        });
        let f = fake.clone();
        let app = Router::new().fallback(move |req: Request| {
            let f = f.clone();
            async move { f.handle(req).await }
        });
        tokio::spawn(crate::tls::serve_http(l, Some(TlsAcceptor::from(Arc::new(cfg))), app, None));
        fake
    }

    fn set(&self, m: Mode) {
        *self.mode.lock().unwrap() = m;
    }

    fn orders(&self) -> usize {
        self.orders.lock().unwrap().len()
    }

    fn nonce(&self) -> String {
        let n = B64.encode(std::hash::RandomState::new().build_hasher().finish().to_be_bytes());
        self.nonces.lock().unwrap().insert(n.clone());
        n
    }

    fn reply(&self, status: u16, location: Option<String>, kind: &str, body: String) -> Response {
        let mut r = Response::builder().status(status).header("replay-nonce", self.nonce()).header("content-type", kind);
        if let Some(l) = location {
            r = r.header("location", l);
        }
        if status == 429 {
            r = r.header("retry-after", "200000");
        }
        r.body(Body::from(body)).unwrap()
    }

    fn json(&self, status: u16, location: Option<String>, body: Value) -> Response {
        self.reply(status, location, "application/json", body.to_string())
    }

    fn problem(&self, status: u16, kind: &str, detail: &str) -> Response {
        let body = json!({ "type": format!("urn:ietf:params:acme:error:{kind}"), "detail": detail, "status": status });
        self.reply(status, None, "application/problem+json", body.to_string())
    }

    /// Checks the JWS of a request and returns its payload and the account URL (`None` with a key instead of an account).
    fn verify(&self, url: &str, body: &[u8]) -> Result<(Value, Option<String>, Value), String> {
        let body: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
        let part = |k: &str| body[k].as_str().ok_or(format!("no {k}"));
        let decode = |s: &str| B64.decode(s).map_err(|e| e.to_string());
        let protected: Value = serde_json::from_slice(&decode(part("protected")?)?).map_err(|e| e.to_string())?;
        if protected["alg"] != "ES256" || protected["url"] != url {
            return Err(format!("wrong header {protected}, expected {url}"));
        }
        if !self.nonces.lock().unwrap().remove(protected["nonce"].as_str().unwrap_or_default()) {
            return Err("nonce not known or used twice".into());
        }
        let (point, kid) = match (protected.get("kid").and_then(Value::as_str), protected.get("jwk")) {
            (Some(kid), None) => (self.accounts.lock().unwrap().get(kid).ok_or("accountDoesNotExist")?.0.clone(), Some(kid.to_owned())),
            (None, Some(jwk)) => {
                let xy = |k: &str| decode(jwk[k].as_str().unwrap_or_default());
                ([vec![4], xy("x")?, xy("y")?].concat(), None)
            }
            _ => return Err("either kid or jwk".into()),
        };
        let signed = format!("{}.{}", part("protected")?, part("payload")?);
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &point).verify(signed.as_bytes(), &decode(part("signature")?)?).map_err(|_| "bad signature")?;
        let payload = decode(part("payload")?)?;
        let payload = if payload.is_empty() { Value::Null } else { serde_json::from_slice(&payload).map_err(|e| e.to_string())? };
        Ok((payload, kid, protected["jwk"].clone()))
    }

    fn order(&self, i: usize) -> Value {
        let orders = self.orders.lock().unwrap();
        let (o, proven, base) = (&orders[i], self.proven.lock().unwrap(), &self.base);
        let status = if o.errors.iter().any(Option::is_some) {
            "invalid"
        } else if o.cert.is_some() {
            "valid"
        } else if o.names.iter().all(|n| proven.contains(n)) {
            "ready"
        } else {
            "pending"
        };
        json!({
            "status": status,
            "identifiers": o.names.iter().map(|n| json!({ "type": "dns", "value": n })).collect::<Vec<_>>(),
            "authorizations": (0..if *self.mode.lock().unwrap() == Mode::ManyAuthorizations { 60 } else { o.names.len() }).map(|n| format!("{base}/authz/{i}/{n}")).collect::<Vec<_>>(),
            "finalize": format!("{base}/finalize/{i}"),
            "certificate": o.cert.as_ref().map(|_| format!("{base}/cert/{i}")),
        })
    }

    fn challenge(&self, i: usize, n: usize) -> Value {
        let error = self.orders.lock().unwrap()[i].errors[n].clone();
        let token = match *self.mode.lock().unwrap() {
            Mode::BadToken => "a/../b".to_owned(),
            Mode::LongToken => "a".repeat(100_000),
            _ => format!("token-{i}-{n}"),
        };
        json!({
            "type": "http-01", "url": format!("{}/challenge/{i}/{n}", self.base), "token": token,
            "status": if error.is_some() { "invalid" } else { "pending" },
            "error": error.map(|e| json!({ "type": "urn:ietf:params:acme:error:unauthorized", "detail": e, "status": 403 })),
        })
    }

    /// Fetches the challenge as a CA does: from port 80 of the name, which the test maps to the responder.
    async fn fetch(&self, name: &str, token: &str, thumbprint: &str) -> Result<(), String> {
        let to = *self.responder.lock().unwrap();
        let path = format!("{CHALLENGE_PATH}{token}");
        self.fetches.lock().unwrap().push(name.to_owned());
        let (status, head, body) = get(to, "GET", &path, name).await.map_err(|e| format!("{name}: {e}"))?;
        if status != 200 || !head.contains("content-type: text/plain") || body != format!("{token}.{thumbprint}") {
            return Err(format!("{name}: the answer to {path} is {status} {body:?}"));
        }
        Ok(())
    }

    async fn handle(&self, req: Request) -> Response {
        let path = req.uri().path().to_owned();
        let method = req.method().clone();
        let mode = *self.mode.lock().unwrap();
        if mode == Mode::Down {
            return self.reply(503, None, "text/html", "<html>".into());
        }
        self.hits.lock().unwrap().push(path.clone());
        if mode == Mode::Pausing {
            let mut r = self.reply(503, None, "text/html", "<html>".into());
            r.headers_mut().insert("retry-after", "200000".parse().unwrap());
            return r;
        }
        let base = &self.base;
        if path.ends_with("/directory") {
            let mut d = json!({ "newNonce": format!("{base}/nonce"), "newAccount": format!("{base}/account"), "newOrder": format!("{base}/order"), "meta": {} });
            if mode == Mode::BadUrl {
                d["newNonce"] = json!("https://not a url/");
            }
            if self.window.lock().unwrap().is_some() {
                d["renewalInfo"] = json!(format!("{base}/ari"));
            }
            return self.json(200, None, d);
        }
        if path == "/nonce" {
            return self.json(200, None, Value::Null);
        }
        if path.starts_with("/ari/") {
            let (a, b) = self.window.lock().unwrap().unwrap();
            let at = |s: i64| time::OffsetDateTime::from_unix_timestamp(s).unwrap().format(&time::format_description::well_known::Rfc3339).unwrap();
            let mut r = self.json(200, None, json!({ "suggestedWindow": { "start": at(a), "end": at(b) } }));
            r.headers_mut().insert("retry-after", if mode == Mode::HugeRetry { HUGE } else { "21600" }.parse().unwrap());
            return r;
        }
        if method != Method::POST || req.headers().get("content-type").is_none_or(|v| v != "application/jose+json") {
            return self.problem(405, "malformed", "only signed POST requests");
        }
        let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
        let (payload, kid, jwk) = match self.verify(&format!("{base}{path}"), &body) {
            Ok(v) => v,
            Err(e) if e == "accountDoesNotExist" => return self.problem(400, "accountDoesNotExist", "who are you?"),
            Err(e) => return self.problem(400, "malformed", &e),
        };
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let index = |n: usize| parts[n].parse::<usize>().unwrap();
        if parts[0] == "account" && parts.len() == 1 {
            assert_eq!(payload["termsOfServiceAgreed"], true);
            let text = |k: &str| jwk[k].as_str().unwrap().to_owned();
            let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#, text("x"), text("y"));
            let point = [vec![4], B64.decode(text("x")).unwrap(), B64.decode(text("y")).unwrap()].concat();
            let mut accounts = self.accounts.lock().unwrap();
            let url = format!("{base}/account/{}", self.contacts.lock().unwrap().len());
            accounts.insert(url.clone(), (point, B64.encode(digest::digest(&digest::SHA256, canonical.as_bytes()))));
            self.contacts.lock().unwrap().push(payload["contact"].clone());
            return self.json(201, Some(url), json!({ "status": "valid" }));
        }
        let Some(kid) = kid else { return self.problem(400, "malformed", "no account") };
        match parts[0] {
            "account" => {
                self.contacts.lock().unwrap().push(payload["contact"].clone());
                self.json(200, None, json!({ "status": "valid" }))
            }
            "order" if parts.len() == 1 => {
                if mode == Mode::Limited {
                    return self.problem(429, "rateLimited", "too many certificates already issued");
                }
                if mode == Mode::Forgetful {
                    self.set(Mode::Good);
                    self.accounts.lock().unwrap().clear();
                    return self.problem(400, "accountDoesNotExist", "who are you?");
                }
                let names: Vec<String> = payload["identifiers"].as_array().unwrap().iter().map(|i| i["value"].as_str().unwrap().to_owned()).collect();
                let i = {
                    let mut o = self.orders.lock().unwrap();
                    o.push(FakeOrder { errors: vec![None; names.len()], names, cert: None });
                    o.len() - 1
                };
                self.json(201, Some(format!("{base}/order/{i}")), self.order(i))
            }
            "order" => {
                let mut r = self.json(200, None, self.order(index(1)));
                if mode == Mode::HugeRetry {
                    r.headers_mut().insert("retry-after", HUGE.parse().unwrap());
                }
                r
            }
            "authz" => {
                let (i, n) = (index(1), index(2));
                let name = if mode == Mode::ForeignName { "never.ordered.test".to_owned() } else { self.orders.lock().unwrap()[i].names[n].clone() };
                let c = self.challenge(i, n);
                let status = if self.proven.lock().unwrap().contains(&name) { json!("valid") } else { c["status"].clone() };
                let other = json!({ "type": "dns-01", "url": format!("{base}/no"), "token": "x", "status": "pending" });
                self.json(200, None, json!({ "status": status, "identifier": { "type": "dns", "value": name }, "challenges": [other, c] }))
            }
            "challenge" => {
                let (i, n) = (index(1), index(2));
                let name = self.orders.lock().unwrap()[i].names[n].clone();
                let thumbprint = self.accounts.lock().unwrap()[&kid].1.clone();
                let answer = self.challenge(i, n);
                match self.fetch(&name, &format!("token-{i}-{n}"), &thumbprint).await {
                    Ok(()) => drop(self.proven.lock().unwrap().insert(name)),
                    Err(e) => self.orders.lock().unwrap()[i].errors[n] = Some(e),
                }
                self.json(200, None, answer)
            }
            "finalize" => {
                let i = index(1);
                // Saved before the CA hears of it, for a crash right now.
                *self.saved_wait.lock().unwrap() = std::fs::read(self.state_file.lock().unwrap().as_path()).ok().map(|s| serde_json::from_slice::<Status>(&s).unwrap().next_attempt - now());
                let _ = self.gate.subscribe().wait_for(|open| *open).await;
                if mode == Mode::Refused {
                    return self.problem(400, "badCSR", "not this key");
                }
                if mode == Mode::RefusedLater {
                    self.orders.lock().unwrap()[i].errors[0] = Some("changed its mind".into());
                    let mut o = self.order(i);
                    o["status"] = json!("processing");
                    return self.json(200, None, o);
                }
                let der = B64.decode(payload["csr"].as_str().unwrap()).unwrap();
                let mut csr = CertificateSigningRequestParams::from_der(&der.into()).unwrap();
                let names = self.orders.lock().unwrap()[i].names.clone();
                assert_eq!(csr.params.subject_alt_names.len(), names.len());
                match mode {
                    Mode::WrongKey => {
                        let k = KeyPair::generate().unwrap();
                        let other = csr.params.serialize_request(&k).unwrap();
                        csr = CertificateSigningRequestParams::from_der(other.der()).unwrap();
                    }
                    Mode::MissingName => csr.params.subject_alt_names.truncate(1),
                    _ => {}
                }
                let mut chain = format!("{}{}", sign(&self.params, &self.key, csr, *self.life.lock().unwrap()), self.pem);
                if mode == Mode::Smuggled {
                    chain.insert_str(0, &KeyPair::generate().unwrap().serialize_pem());
                }
                self.orders.lock().unwrap()[i].cert = Some(chain);
                if mode == Mode::IssuedWithError {
                    return self.problem(500, "serverInternal", "something broke");
                }
                self.json(200, None, self.order(i))
            }
            "cert" if mode == Mode::NoDownload => self.reply(503, None, "text/html", "<html>".into()),
            "cert" => {
                let chain = self.orders.lock().unwrap()[index(1)].cert.clone().unwrap();
                self.reply(200, None, "application/pem-certificate-chain", chain)
            }
            _ => self.problem(404, "malformed", "no such resource"),
        }
    }
}

/// One plain HTTP request; status, head in lower case and body.
async fn get(to: SocketAddr, method: &str, path: &str, host: &str) -> std::io::Result<(u16, String, String)> {
    raw(to, &format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")).await
}

async fn raw(to: SocketAddr, request: &str) -> std::io::Result<(u16, String, String)> {
    let mut s = TcpStream::connect(to).await?;
    s.write_all(request.as_bytes()).await?;
    let mut b = Vec::new();
    let _ = timeout(Duration::from_secs(20), s.read_to_end(&mut b)).await?;
    let text = String::from_utf8_lossy(&b).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    Ok((status, head.to_ascii_lowercase(), body.to_owned()))
}

/// The parts of a server whose settings lead to the fake CA.
struct Env {
    fake: Arc<Fake>,
    config: Config,
    store: Store,
    acme: Arc<Acme>,
    certs: Arc<CertStore>,
    acceptor: TlsAcceptor,
    responder: SocketAddr,
    _stop: tokio::sync::watch::Sender<bool>,
    dir: tempfile::TempDir,
}

fn config(dir: &Path, sections: &str) -> Config {
    Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {dir:?}\n{sections}")).unwrap()
}

/// What the cmdlet stores.
async fn set(store: &Store, change: impl FnOnce(&mut AcmeConfig)) {
    store.update_acme_config(|c| { change(c); Ok(()) }).await.unwrap();
}

fn enable(fake: &Fake) -> impl FnOnce(&mut AcmeConfig) {
    let (url, root) = (format!("{}/directory", fake.base), root(&fake.pem));
    move |c| {
        (c.enabled, c.accept_terms, c.directory_url, c.root_certificates) = (true, true, url, vec![root]);
    }
}

fn root(pem: &str) -> String {
    let der = rustls_pemfile::certs(&mut pem.as_bytes()).next().unwrap().unwrap();
    base64::engine::general_purpose::STANDARD.encode(der)
}

impl Env {
    async fn new() -> Env {
        let fake = Fake::start().await;
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), "");
        set(&Store::open(dir.path()).await.unwrap(), enable(&fake)).await;
        Env::with(fake, dir, config).await
    }

    /// The server started (again) with a configuration and what the store has.
    async fn with(fake: Arc<Fake>, dir: tempfile::TempDir, config: Config) -> Env {
        let (acceptor, certs) = crate::tls::acceptor(&config).await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let settings = store.load_acme_config().await.unwrap();
        let acme = Arc::new(Acme::new(&config, &settings, &store, &Tokens::default()).unwrap_or_else(|e| panic!("{e:?}")));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let responder = l.local_addr().unwrap();
        *fake.responder.lock().unwrap() = responder;
        *fake.state_file.lock().unwrap() = dir.path().join("acme/state.json");
        let (stop, rx) = tokio::sync::watch::channel(false);
        let a = acme.clone();
        tokio::spawn(async move { a.serve_challenges(l, rx).await });
        acme.bound.store(true, Ordering::Relaxed);
        Env { fake, config, store, acme, certs, acceptor, responder, _stop: stop, dir }
    }

    async fn restart(self) -> Env {
        Env::with(self.fake, self.dir, self.config).await
    }

    async fn restart_with(self, change: impl FnOnce(&mut AcmeConfig)) -> Env {
        set(&self.store, change).await;
        self.restart().await
    }

    /// What `Get-AcmeConfig` is told.
    async fn state(&self) -> AcmeState {
        state(&self.config, &self.store.load_acme_config().await.unwrap(), now()).unwrap()
    }

    /// As if all waits were over.
    fn waits_over(&self) {
        waits_over(&self.acme);
    }

    async fn check(&self) -> i64 {
        timeout(Duration::from_secs(60), self.acme.check(&self.certs)).await.expect("the check ends")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("acme").join(name)
    }

    /// The certificate a new connection gets, through the acceptor all listeners share.
    async fn served(&self) -> Vec<u8> {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let a = self.acceptor.clone();
        tokio::spawn(async move { a.accept(l.accept().await.unwrap().0).await });
        peer(addr, HOST).await
    }

    fn on_disk(&self) -> CertInfo {
        self.acme.current().unwrap().expect("a usable certificate")
    }

    /// Puts a certificate of the given life in place, as if it had been issued `-from` seconds ago.
    fn put(&self, from: i64, to: i64) {
        let key = KeyPair::generate().unwrap();
        let csr = CertificateParams::new(self.acme.wanted.names.clone()).unwrap().serialize_request(&key).unwrap();
        let cert = sign(&self.fake.params, &self.fake.key, CertificateSigningRequestParams::from_der(csr.der()).unwrap(), (from, to));
        write_atomic(&self.file("certificate.pem"), format!("{cert}{}", key.serialize_pem()).as_bytes()).unwrap();
        self.acme.save(&Status { issued: Some(self.acme.wanted.clone()), ..Status::default() });
        self.certs.reload().unwrap();
    }
}

/// Changes `state.json` as JSON, for what an older version or a wrong clock left there.
fn edit_state(file: &Path, change: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    change(&mut v);
    write_atomic(file, &serde_json::to_vec(&v).unwrap()).unwrap();
}

fn waits_over(acme: &Acme) {
    let s = acme.status().unwrap();
    acme.save(&Status { next_attempt: 0, attempts: vec![], pauses: vec![], ..s });
}

/// Accepts any certificate, to see which one a server shows.
#[derive(Debug)]
struct Any;

impl tokio_rustls::rustls::client::danger::ServerCertVerifier for Any {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &tokio_rustls::rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: tokio_rustls::rustls::pki_types::UnixTime,
    ) -> Result<tokio_rustls::rustls::client::danger::ServerCertVerified, tokio_rustls::rustls::Error> {
        Ok(tokio_rustls::rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &tokio_rustls::rustls::DigitallySignedStruct,
    ) -> Result<tokio_rustls::rustls::client::danger::HandshakeSignatureValid, tokio_rustls::rustls::Error> {
        Ok(tokio_rustls::rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &tokio_rustls::rustls::DigitallySignedStruct,
    ) -> Result<tokio_rustls::rustls::client::danger::HandshakeSignatureValid, tokio_rustls::rustls::Error> {
        Ok(tokio_rustls::rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<tokio_rustls::rustls::SignatureScheme> {
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

async fn peer(addr: SocketAddr, name: &'static str) -> Vec<u8> {
    let cfg = ClientConfig::builder().dangerous().with_custom_certificate_verifier(Arc::new(Any)).with_no_client_auth();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let s = TlsConnector::from(Arc::new(cfg)).connect(name.try_into().unwrap(), tcp).await.expect("handshake");
    s.get_ref().1.peer_certificates().unwrap()[0].to_vec()
}

fn free_port() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

#[tokio::test]
async fn the_first_certificate_replaces_the_self_signed_one_without_a_restart() {
    let fake = Fake::start().await;
    let dir = tempfile::tempdir().unwrap();
    let listen = free_port();
    *fake.responder.lock().unwrap() = listen;
    // A TLS name that asks for client certificates has a TLS configuration of its own.
    std::fs::write(dir.path().join("ca.pem"), &fake.pem).unwrap();
    let config = config(dir.path(), &format!("[eas_client_cert]\nsni = [\"eas.example.test\"]\nca = {:?}", dir.path().join("ca.pem")));
    let store = Store::open(dir.path()).await.unwrap();
    set(&store, enable(&fake)).await;
    set(&store, |c| (c.http_listen, c.contact_email) = (listen, Some("postmaster@example.test".into()))).await;
    let (acceptor, certs) = crate::tls::acceptor(&config).await.unwrap();
    let auth = crate::tls::cert_auth(&config, &certs).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let https = l.local_addr().unwrap();
    tokio::spawn(crate::tls::serve_http_with(l, Some(acceptor), auth, Router::new(), None));
    let first = peer(https, HOST).await;
    assert!(CertInfo::parse(&first.clone().into()).unwrap().issuer.contains("rcgen"), "self-signed at first");

    let a = Service::new(&config, &store);
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { a.run(certs, rx).await });
    let mut now_served = first.clone();
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        now_served = peer(https, HOST).await;
        if now_served != first {
            break;
        }
    }
    let new = CertInfo::parse(&now_served.clone().into()).unwrap();
    assert!(new.issuer.contains("Fake ACME CA"), "{}", new.issuer);
    assert!(new.covers(&[HOST.into(), AUTODISCOVER.into()]));
    assert_eq!(peer(https, "eas.example.test").await, now_served, "also for the names that ask for a client certificate");
    assert!(!task.is_finished(), "the task goes on");
    assert_eq!(*fake.contacts.lock().unwrap(), [json!(["mailto:postmaster@example.test"])]);
    assert_eq!(*fake.fetches.lock().unwrap(), [HOST, AUTODISCOVER]);
    // The answers are gone once the CA has asked.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(get(listen, "GET", &format!("{CHALLENGE_PATH}token-0-0"), HOST).await.unwrap().0, 404);

    // Only the service user can read what was written.
    let dir = dir.path().join("acme");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    let files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).collect();
    assert_eq!(files.len(), 3, "{files:?}");
    for f in &files {
        assert_eq!(mode(f), 0o600, "{}", f.display());
    }
    // Key type: ECDSA P-256.
    let text = std::fs::read(dir.join("certificate.pem")).unwrap();
    let key = rustls_pemfile::private_key(&mut text.as_slice()).unwrap().unwrap();
    let key = tokio_rustls::rustls::crypto::aws_lc_rs::sign::any_ecdsa_type(&key).unwrap();
    assert!(key.choose_scheme(&[tokio_rustls::rustls::SignatureScheme::ECDSA_NISTP256_SHA256]).is_some());
}

#[tokio::test]
async fn a_good_certificate_is_kept_and_the_account_is_used_again() {
    let e = Env::new().await;
    let wait = e.check().await;
    assert!((10 * HOUR..=13 * HOUR).contains(&wait), "{wait}");
    let first = e.served().await;
    assert_eq!(first, e.on_disk().der.to_vec());
    // Nothing more to do, and after a restart the same certificate is there from the first connection.
    e.check().await;
    let e = e.restart().await;
    assert_eq!(e.served().await, first);
    e.check().await;
    assert_eq!(e.fake.orders(), 1);

    // Deleting the state asks for a new certificate: same account, new key, and the names proved before need no challenge.
    std::fs::remove_file(e.file("state.json")).unwrap();
    e.check().await;
    assert_eq!(e.fake.orders(), 2);
    assert_ne!(e.served().await, first);
    assert_eq!(e.fake.contacts.lock().unwrap().len(), 1, "one account");
    assert_eq!(e.fake.fetches.lock().unwrap().len(), 2, "the authorizations were still valid");

    // A CA that lost its accounts gets a new one within the same attempt.
    std::fs::remove_file(e.file("state.json")).unwrap();
    e.fake.set(Mode::Forgetful);
    e.check().await;
    assert_eq!((e.fake.orders(), e.fake.contacts.lock().unwrap().len()), (3, 2));
    assert!(e.acme.status().unwrap().last_error.is_none(), "{:?}", e.acme.status().unwrap());
}

#[test]
fn less_than_a_third_of_the_life_means_renewal() {
    let wanted = Wanted { directory: "https://ca.test".into(), names: vec![HOST.into()] };
    let state = Status { issued: Some(wanted.clone()), ..Status::default() };
    for days in [90, 45, 6] {
        let cert = CertInfo { der: vec![].into(), names: [HOST.to_owned()].into(), issuer: String::new(), not_before: 0, directory: None, not_after: days * DAY };
        let at = days * DAY * 2 / 3;
        assert_eq!(due(Some(&cert), &state, &wanted, at), None, "{days} days");
        assert!(due(Some(&cert), &state, &wanted, at + 1).unwrap().contains("third"), "{days} days");
        assert!(due(Some(&cert), &state, &wanted, 2 * days * DAY).is_some(), "expired");
        let names = Wanted { names: vec![HOST.into(), "new.example.test".into()], ..wanted.clone() };
        assert!(due(Some(&cert), &state, &names, 1).unwrap().contains("names changed"));
        let ca = Wanted { directory: "https://other.test".into(), ..wanted.clone() };
        assert!(due(Some(&cert), &state, &ca, 1).unwrap().contains("another directory"), "for example the staging directory before");
        // Names the CA added itself are no reason, or every certificate would be replaced at once.
        let more = CertInfo { names: [HOST.to_owned(), "extra.example.test".to_owned()].into(), ..cert };
        assert_eq!(due(Some(&more), &state, &wanted, 1), None);
    }
    assert!(due(None, &state, &wanted, 0).is_some());
}

fn until(s: &Status, wanted: &Wanted, now: i64) -> Option<i64> {
    s.blocked(wanted, now, false).map(|w| w.until)
}

#[test]
fn what_force_passes_over_and_what_not() {
    let wanted = |directory: &str, name: &str| Wanted { directory: directory.into(), names: vec![name.into()] };
    let (a, b, other) = (wanted("d", "a"), wanted("d", "b"), wanted("e", "a"));
    let now = 100 * DAY;
    let forced = |s: &Status, w: &Wanted, now: i64| s.blocked(w, now, true).map(|w| w.until);
    let mut s = Status::default();
    s.begin(&a, now);
    s.next_attempt = now + DAY;
    // Its own wait, but not the time between two attempts.
    assert_eq!((until(&s, &a, now + 1), forced(&s, &a, now + 1)), (Some(now + DAY), Some(now + SPACING)));
    assert_eq!(forced(&s, &a, now + SPACING), None);
    assert_eq!((until(&s, &b, now + 1), until(&s, &other, now + 1)), (None, None), "not asked for yet");
    // Changing the names there and back does not end the wait, nor the count of the failures.
    s.begin(&b, now + 10);
    assert_eq!((s.failures, until(&s, &a, now + 11)), (1, Some(now + DAY)));
    s.next_attempt = now + 2 * HOUR;
    s.begin(&a, now + SPACING);
    assert_eq!((s.failures, until(&s, &b, now + SPACING)), (2, Some(now + 2 * HOUR)));
    // Four attempts within an hour, whatever the names are. Another CA is not concerned.
    s.begin(&b, now + 2 * SPACING);
    let c = wanted("d", "c");
    assert_eq!((forced(&s, &c, now + 2 * SPACING + 1), until(&s, &other, now + 2 * SPACING + 1)), (Some(now + HOUR), None));
    assert_eq!(forced(&s, &c, now + HOUR), None);
    // What the CA asked for holds for all names, and a shorter pause does not replace it.
    s.pause("d", now + 3 * DAY);
    s.pause("d", now + 2 * DAY);
    for w in [&a, &b, &c] {
        assert_eq!(forced(&s, w, now + DAY), Some(now + 3 * DAY));
        assert!(s.blocked(w, now + DAY, true).unwrap().reason.contains("asked for this pause"));
    }
    assert_eq!(forced(&s, &other, now + DAY), None);
    let again: Status = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(forced(&again, &a, now + DAY), Some(now + 3 * DAY));
    // Nothing grows without end.
    for i in 0..1000 {
        s.begin(&wanted("d", &i.to_string()), now + HOUR);
        s.next_attempt = now + DAY;
    }
    assert!(s.earlier.len() <= MAX_EARLIER + 1);

    assert_eq!((retry_after(" 120 "), retry_after("soon"), retry_after("-5")), (Some(120), None, None));
    assert!((3598..=3601).contains(&retry_after(&httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(3600))).unwrap()));
    assert_eq!(retry_after("Sun, 06 Nov 1994 08:49:37 GMT"), Some(0));
}

#[test]
fn waits_grow_from_an_hour_to_a_day() {
    for (failures, hours) in [(1, 1), (2, 2), (3, 4), (4, 8), (5, 16), (6, 24), (7, 24), (u32::MAX, 24)] {
        let w = backoff(failures);
        assert!((hours * HOUR..=hours * HOUR * 5 / 4).contains(&w), "{failures}: {w}");
    }
    let wanted = Wanted { directory: "d".into(), names: vec![] };
    let s = Status { requested: Some(wanted.clone()), next_attempt: 1000, ..Status::default() };
    assert_eq!(until(&s, &wanted, 999), Some(1000));
    assert_eq!(until(&s, &wanted, 1000), None);
    assert_eq!(until(&s, &Wanted { directory: "e".into(), names: vec![] }, 999), None, "another request");
    let wrong_clock = Status { next_attempt: 1000 * DAY, ..s };
    assert_eq!(until(&wrong_clock, &wanted, 999), Some(999 + AFTER_ISSUE));
    for id in ["a", "b", "c"] {
        assert!((100..=200).contains(&within(100, 200, id)));
        assert_eq!(within(100, 200, id), within(100, 200, id));
    }
    assert_eq!(within(100, 50, "a"), 100);
}

#[tokio::test]
async fn an_old_certificate_is_renewed_and_an_expired_one_used_until_then() {
    let e = Env::new().await;
    // Six days, a little under two left.
    e.put(-(4 * DAY + HOUR), 2 * DAY - HOUR);
    let old = e.served().await;
    e.check().await;
    assert_eq!(e.fake.orders(), 1);
    assert_ne!(e.served().await, old);
    // Six days, three left: nothing to do, but it is looked at in time.
    e.put(-3 * DAY, 3 * DAY);
    assert!(e.check().await <= 13 * HOUR);
    assert_eq!(e.fake.orders(), 1);
    // A certificate that expired while the server was off is still better than the self-signed one.
    e.put(-90 * DAY, -DAY);
    let e = e.restart().await;
    assert_eq!(e.served().await, e.on_disk().der.to_vec());
    assert!(e.state().await.expires.unwrap() < now());
    e.check().await;
    assert!(e.on_disk().not_after > now());
}

#[tokio::test]
async fn the_ca_can_ask_for_an_earlier_renewal() {
    let e = Env::new().await;
    e.check().await;
    let first = e.on_disk().der;
    // Later: the wait is shortened to the time suggested.
    *e.fake.window.lock().unwrap() = Some((now() + 600, now() + 600));
    assert!((500..=600).contains(&e.check().await));
    assert_eq!(e.fake.orders(), 1);
    let ask_again = || edit_state(&e.file("state.json"), |s| s["ari"]["next"] = json!(0));
    ask_again();
    // Now, but the certificate is only seconds old: a CA that always says so gets no endless requests.
    *e.fake.window.lock().unwrap() = Some((now() - 600, now() - 300));
    e.check().await;
    assert_eq!(e.on_disk().der, first);
    e.waits_over();
    e.check().await;
    assert_ne!(e.on_disk().der, first);
}

#[tokio::test]
async fn changed_names_get_a_new_certificate_at_once() {
    let e = Env::new().await;
    e.check().await;
    let first = e.served().await;
    let e = e.restart_with(|c| c.domain_names = vec![HOST.into(), "imap.example.test".into()]).await;
    assert_eq!(e.served().await, first, "the old one until the new one is there");
    e.check().await;
    assert_eq!(e.on_disk().names, [HOST.to_owned(), "imap.example.test".to_owned()].into());
    assert_eq!(e.served().await, e.on_disk().der.to_vec());
    // A name taken away counts as well.
    let e = e.restart_with(|c| c.domain_names = vec![HOST.into()]).await;
    e.check().await;
    assert_eq!(e.on_disk().names, [HOST.to_owned()].into());
}

#[tokio::test]
async fn a_failure_keeps_the_certificate_and_the_wait_outlives_a_restart() {
    let e = Env::new().await;
    e.put(-80 * DAY, 10 * DAY);
    let old = e.served().await;
    // The names lead somewhere else: the reason of the CA is kept.
    *e.fake.responder.lock().unwrap() = free_port();
    let wait = e.check().await;
    assert!((HOUR - 5..=2 * HOUR).contains(&wait), "{wait}");
    let s = e.acme.status().unwrap();
    let error = s.last_error.clone().unwrap();
    assert!(error.contains(HOST) && error.contains("unauthorized"), "{error}");
    assert_eq!((s.failures, e.fake.orders()), (1, 1));
    assert_eq!(e.served().await, old);
    let shown = e.state().await;
    assert_eq!((shown.last_error.unwrap().1, shown.wait.unwrap().until, shown.failures), (error, s.next_attempt, 1));

    // Restarts in a loop do not reach the CA.
    let mut e = e;
    for _ in 0..3 {
        e = e.restart().await;
        assert!(e.check().await > HOUR - 60);
    }
    assert_eq!((e.fake.orders(), e.acme.status().unwrap().failures), (1, 1));

    // A CA that says how long to wait is obeyed.
    e.waits_over();
    e.fake.set(Mode::Limited);
    e.check().await;
    let s = e.acme.status().unwrap();
    assert_eq!(s.failures, 2);
    assert!(s.last_error.as_ref().unwrap().contains("too many certificates"), "{s:?}");
    let wait = e.state().await.wait.unwrap().until - now();
    assert!((199_000..=200_100).contains(&wait), "{wait}");
    // An error page instead of ACME.
    e.waits_over();
    e.fake.set(Mode::Down);
    e.check().await;
    let s = e.acme.status().unwrap();
    assert!(s.failures == 3 && s.last_error.as_ref().unwrap().contains("503"), "{s:?}");
    assert_eq!(e.served().await, old);
    // Everything right again.
    e.waits_over();
    e.fake.set(Mode::Good);
    e.check().await;
    let s = e.acme.status().unwrap();
    assert!(s.failures == 0 && s.last_error.is_none(), "{s:?}");
    assert_ne!(e.served().await, old);
}

#[tokio::test]
async fn a_bad_certificate_from_the_ca_is_refused() {
    let e = Env::new().await;
    e.put(-80 * DAY, 10 * DAY);
    let (old, file) = (e.served().await, std::fs::read(e.file("certificate.pem")).unwrap());
    for (mode, life, expect) in [
        (Mode::WrongKey, (-HOUR, 90 * DAY), "does not belong"),
        (Mode::MissingName, (-HOUR, 90 * DAY), "does not have the name"),
        (Mode::Smuggled, (-HOUR, 90 * DAY), "other than certificates"),
        (Mode::Good, (-2 * DAY, -DAY), "expired"),
        (Mode::Good, (DAY, 90 * DAY), "not valid before"),
    ] {
        e.waits_over();
        e.fake.set(mode);
        *e.fake.life.lock().unwrap() = life;
        e.check().await;
        let s = e.acme.status().unwrap();
        assert!(s.last_error.as_ref().unwrap().contains(expect), "{mode:?}: {s:?}");
        assert!(s.next_attempt > now() + 35 * HOUR, "certificates were issued, so the limit on duplicates counts them");
        assert_eq!(e.served().await, old, "{mode:?}");
        assert_eq!(std::fs::read(e.file("certificate.pem")).unwrap(), file, "{mode:?}");
    }
}

#[tokio::test]
async fn a_crash_while_writing_does_not_stop_the_next_start() {
    let e = Env::new().await;
    e.check().await;
    let good = e.served().await;
    // Killed while the next certificate was being written: the old file is whole, the new one is not used.
    std::fs::write(e.file("certificate.new"), "-----BEGIN CERTIFICATE-----\nAAAA").unwrap();
    std::fs::write(e.file("state.new"), "{").unwrap();
    std::fs::set_permissions(e.file("certificate.new"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let e = e.restart().await;
    assert_eq!(e.served().await, good);
    std::fs::remove_file(e.file("state.json")).unwrap();
    e.check().await;
    assert_ne!(e.served().await, good, "the leftovers are not in the way");
    assert_eq!(std::fs::metadata(e.file("certificate.pem")).unwrap().permissions().mode() & 0o777, 0o600);

    // Killed between the request and its end: counted as a failure.
    e.acme.save(&Status { requested: Some(e.acme.wanted.clone()), failures: 1, next_attempt: now() + HOUR, ..Status::default() });
    let orders = e.fake.orders();
    let e = e.restart().await;
    e.check().await;
    assert_eq!(e.fake.orders(), orders);

    // A file damaged by something else: the server starts on the self-signed certificate and gets a new one.
    std::fs::write(e.file("certificate.pem"), "damaged").unwrap();
    std::fs::write(e.file("state.json"), "damaged").unwrap();
    let e = e.restart().await;
    assert!(CertInfo::parse(&e.served().await.into()).unwrap().issuer.contains("rcgen"));
    // What the lost state said about waits is not known, so that is not at once.
    e.check().await;
    assert_eq!(e.fake.orders(), orders);
    edit_state(&e.file("state.json"), |s| s["lost"] = json!(now() - DAY));
    e.check().await;
    assert_eq!(e.served().await, e.on_disk().der.to_vec());
    assert_eq!(e.fake.orders(), orders + 1);
}

#[tokio::test]
async fn nothing_is_requested_when_it_could_not_succeed_or_be_recorded() {
    // Port taken and no other way in.
    let e = Env::new().await;
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = other.local_addr().unwrap();
    let e = e.restart_with(|c| c.http_listen = listen).await;
    e.acme.bound.store(false, Ordering::Relaxed);
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let (a, certs) = (e.acme.clone(), e.certs.clone());
    let task = tokio::spawn(async move { a.run(&certs, &rx).await });
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!task.is_finished(), "the task must not end the server");
    task.abort();
    let shown = e.state().await;
    assert!(shown.port_error.as_ref().unwrap().contains(&format!("cannot listen on {listen}")), "{shown:?}");
    assert_eq!(e.fake.contacts.lock().unwrap().len(), 0, "the CA was not contacted");

    // The state cannot be written.
    e.acme.bound.store(true, Ordering::Relaxed);
    std::fs::create_dir_all(e.file("state.new/in_the_way")).unwrap();
    assert_eq!(e.check().await, HOUR);
    assert_eq!(e.fake.contacts.lock().unwrap().len(), 0);
    // Nor read.
    std::fs::remove_dir_all(e.file("")).unwrap();
    std::fs::write(e.dir.path().join("acme"), "a file in the way").unwrap();
    assert_eq!(e.check().await, UNREADABLE);
    assert_eq!(e.fake.contacts.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn the_responder_serves_challenges_and_nothing_else() {
    let e = Env::new().await;
    e.acme.tokens.add("known", "known.thumbprint");
    let to = e.responder;
    let known = format!("{CHALLENGE_PATH}known");
    let (st, head, body) = get(to, "GET", &known, HOST).await.unwrap();
    assert_eq!((st, body.as_str()), (200, "known.thumbprint"));
    assert!(head.contains("content-type: text/plain"), "{head}");
    let (st, _, body) = get(to, "HEAD", &known, HOST).await.unwrap();
    assert_eq!((st, body.as_str()), (200, ""));
    for (method, path) in [
        ("GET", "/.well-known/acme-challenge/unknown"),
        ("GET", "/.well-known/acme-challenge/"),
        ("GET", "/.well-known/acme-challenge/known/"),
        ("GET", "/.well-known/acme-challenge/../../etc/passwd"),
        ("POST", known.as_str()),
        ("POST", "/ews/exchange.asmx"),
        ("OPTIONS", "/Microsoft-Server-ActiveSync"),
    ] {
        let (st, _, body) = get(to, method, path, HOST).await.unwrap();
        assert_eq!((st, body.as_str()), (404, ""), "{method} {path}");
    }
    // Everything else leads to the configured name, whatever the client says the host is.
    for path in ["/", "/owa/", "/healthcheck", "/mapi/emsmdb/", "//evil.example/x"] {
        let (st, head, body) = get(to, "GET", path, "evil.example").await.unwrap();
        assert_eq!((st, body.as_str()), (302, ""), "{path}");
        assert!(head.contains("location: https://mail.example.test/\r\n") && !head.contains("evil"), "{path}: {head}");
    }
    let (st, head, _) = raw(to, "GET http://evil.example/x HTTP/1.1\r\nHost: evil.example\r\n\r\n").await.unwrap();
    assert!(st == 302 && !head.contains("evil"), "{head}");
    // A head without end, and one that never comes.
    let (st, ..) = raw(to, &format!("GET / HTTP/1.1\r\nHost: x\r\nX: {}\r\n\r\n", "a".repeat(40_000))).await.unwrap_or((431, String::new(), String::new()));
    assert!(matches!(st, 0 | 431), "{st}");
    let start = std::time::Instant::now();
    let (st, ..) = raw(to, "GET / HTTP/1.1\r\nHost:").await.unwrap();
    assert!(matches!(st, 0 | 408) && start.elapsed() < CONNECTION_TIME + Duration::from_secs(3), "{st}");
    // One request on each connection.
    let two = format!("GET {known} HTTP/1.1\r\nHost: x\r\n\r\nGET {known} HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(raw(to, &two).await.unwrap().2, "known.thumbprint");
}

#[tokio::test]
async fn the_plain_listener_answers_challenges_before_the_403() {
    use ex_http::proxy::ConnInfo;
    use tower_service::Service as _;
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path(), "");
    let store = Store::open(dir.path()).await.unwrap();
    let settings = store.load_acme_config().await.unwrap();
    assert!(matches!(Acme::new(&config, &settings, &store, &Tokens::default()), Err(None)), "nothing runs before it is enabled");
    let acme = Service::new(&config, &store);
    acme.tokens.add("known", "known.thumbprint");
    let state = ex_http::AppState { config: Arc::new(config), store, tls: None };
    let plain = Router::new().fallback(crate::dispatch).with_state(state);
    let mut with = acme.on_plain_http(plain.clone());
    let mut without = plain;
    let request = |method: &str, path: &str, peer: &str| {
        let mut r = Request::builder().method(method).uri(path).body(Body::empty()).unwrap();
        r.extensions_mut().insert(ConnInfo { peer: peer.parse().unwrap(), tls: false });
        r
    };
    let known = format!("{CHALLENGE_PATH}known");
    let r = with.call(request("GET", &known, "203.0.113.7:5000")).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(axum::body::to_bytes(r.into_body(), 1000).await.unwrap(), "known.thumbprint");
    // Everything else is what it is without the challenges: 403 for strangers, exmail's own answers for the proxy.
    for (method, path) in [("GET", "/.well-known/acme-challenge/unknown"), ("POST", known.as_str()), ("GET", "/ews/exchange.asmx"), ("GET", "/healthcheck"), ("GET", "/")] {
        for peer in ["203.0.113.7:5000", "127.0.0.1:5000"] {
            let a = with.call(request(method, path, peer)).await.unwrap();
            let b = without.call(request(method, path, peer)).await.unwrap();
            assert_eq!(a.status(), b.status(), "{method} {path} {peer}");
            // These two differ from one request to the next.
            let same = |r: &Response| r.headers().iter().filter(|(n, _)| !matches!(n.as_str(), "date" | "request-id")).map(|(n, v)| (n.clone(), v.clone())).collect::<Vec<_>>();
            assert_eq!(same(&a), same(&b), "{method} {path} {peer}");
            if peer.starts_with("203") {
                assert_eq!(a.status(), StatusCode::FORBIDDEN);
            }
        }
    }
    assert_eq!(without.call(request("GET", &known, "203.0.113.7:5000")).await.unwrap().status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_ca_must_be_trusted() {
    let e = Env::new().await;
    // Without a root certificate of its own only the public ones count.
    let e = e.restart_with(|c| c.root_certificates.clear()).await;
    e.check().await;
    let error = e.acme.status().unwrap().last_error.unwrap();
    assert!(error.contains("certificate") && e.fake.contacts.lock().unwrap().is_empty(), "{error}");
}

#[tokio::test]
async fn an_order_that_does_not_fit_the_request_is_refused() {
    let e = Env::new().await;
    for (mode, expect) in [
        (Mode::ManyAuthorizations, "more names than were ordered"),
        (Mode::ForeignName, "never.ordered.test, which was not ordered"),
        (Mode::BadToken, "no usable token"),
        (Mode::LongToken, "no usable token"),
    ] {
        e.acme.save(&Status::default());
        e.fake.set(mode);
        e.check().await;
        let s = e.acme.status().unwrap();
        assert!(s.last_error.as_ref().unwrap().contains(expect), "{mode:?}: {s:?}");
        assert!(e.fake.fetches.lock().unwrap().is_empty() && e.acme.tokens.0.read().unwrap().is_empty(), "{mode:?}");
    }
    for (token, good) in [("abc-_09Z", true), ("", false), ("a b", false), ("a.b", false), ("\u{e9}", false)] {
        assert_eq!(is_token(token), good, "{token:?}");
    }
    assert!(is_token(&"a".repeat(256)) && !is_token(&"a".repeat(257)));
}

#[tokio::test]
async fn an_answer_that_makes_the_library_panic_is_an_ordinary_failure() {
    let e = Env::new().await;
    e.fake.set(Mode::BadUrl);
    e.check().await;
    let s = e.acme.status().unwrap();
    assert!(s.failures == 1 && s.last_error.as_ref().unwrap().contains("unexpected failure while talking to the CA"), "{s:?}");
    assert!(e.acme.tokens.0.read().unwrap().is_empty());
    // A Retry-After that no clock can hold, on an order that is ready all the same.
    e.acme.save(&Status::default());
    e.fake.set(Mode::HugeRetry);
    e.check().await;
    let s = e.acme.status().unwrap();
    assert!(s.last_error.is_none() && s.issued.is_some(), "{s:?}");
    // The same with the renewal information, whose date still counts.
    e.acme.save(&Status::default());
    e.fake.set(Mode::Good);
    e.check().await;
    e.fake.set(Mode::HugeRetry);
    *e.fake.window.lock().unwrap() = Some((now() + 600, now() + 600));
    assert!((500..=600).contains(&e.check().await));
    // And a directory that turned bad: the lifetime decides.
    e.acme.save(&Status { ari: None, ..e.acme.status().unwrap() });
    e.fake.set(Mode::BadUrl);
    *e.fake.window.lock().unwrap() = None;
    assert!(e.check().await >= 10 * HOUR);
}

#[tokio::test]
async fn a_certificate_the_ca_may_have_issued_is_not_requested_again_soon() {
    let e = Env::new().await;
    for (mode, long) in [(Mode::NoDownload, true), (Mode::IssuedWithError, true), (Mode::Refused, false), (Mode::RefusedLater, false)] {
        e.acme.save(&Status::default());
        e.fake.set(mode);
        e.check().await;
        let s = e.acme.status().unwrap();
        let wait = s.next_attempt - now();
        assert!(if long { wait > 35 * HOUR } else { (HOUR - 60..2 * HOUR).contains(&wait) }, "{mode:?}: {wait} {s:?}");
        assert!(e.fake.saved_wait.lock().unwrap().take().unwrap() > 35 * HOUR, "{mode:?}: the wait was saved before the CSR was sent");
    }
    // A private CA whose certificates live for a day: the next one must come before the end.
    e.put(-20 * HOUR, 4 * HOUR);
    e.fake.set(Mode::NoDownload);
    e.check().await;
    assert!(e.acme.status().unwrap().next_attempt < now() + 9 * HOUR);
}

#[test]
fn connections_are_counted_by_source_and_forgotten() {
    let sources = Sources::default();
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    let fill = |s: &str| std::iter::from_fn(|| sources.enter(ip(s))).take(1000).collect::<Vec<_>>();
    let mut v4 = fill("203.0.113.7");
    assert_eq!(v4.len(), MAX_PER_SOURCE);
    assert!(sources.enter(ip("::ffff:203.0.113.7")).is_none(), "the same host over an IPv6 socket");
    assert!(sources.enter(ip("203.0.113.8")).is_some());
    v4.pop();
    assert!(sources.enter(ip("203.0.113.7")).is_some(), "a place is free again");
    let v6 = fill("2001:db8:1:2::1");
    assert_eq!(v6.len(), MAX_PER_SOURCE);
    assert!(sources.enter(ip("2001:db8:1:2:ffff:ffff:ffff:ffff")).is_none(), "the same /64");
    assert!(sources.enter(ip("2001:db8:1:3::1")).is_some());
    // A proxy or NAT in front stands for everyone.
    let private = fill("172.17.0.1");
    assert_eq!(private.len(), MAX_PER_PRIVATE_SOURCE);
    drop((v4, v6, private));
    assert!(sources.0.lock().unwrap().is_empty(), "nothing is kept");
}

#[tokio::test]
async fn one_host_with_idle_connections_does_not_keep_the_ca_waiting() {
    let e = Env::new().await;
    e.acme.tokens.add("known", "known.thumbprint");
    let start = std::time::Instant::now();
    let mut idle = Vec::new();
    for _ in 0..MAX_CONNECTIONS + 50 {
        idle.push(TcpStream::connect(e.responder).await.unwrap());
    }
    // The CA comes from another address.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.2:0".parse().unwrap()).unwrap();
    let mut ca = socket.connect(e.responder).await.unwrap();
    ca.write_all(format!("GET {CHALLENGE_PATH}known HTTP/1.1\r\nHost: {HOST}\r\n\r\n").as_bytes()).await.unwrap();
    let mut b = Vec::new();
    timeout(Duration::from_millis(1000), ca.read_to_end(&mut b)).await.expect("answered at once").unwrap();
    assert!(String::from_utf8_lossy(&b).ends_with("known.thumbprint"));
    // Those over the limit are closed at once, the others when the time for the head is over.
    let mut last = idle.pop().unwrap();
    assert!(matches!(timeout(Duration::from_millis(500), last.read(&mut [0; 8])).await, Ok(Ok(0) | Err(_))));
    for mut s in idle {
        let _ = timeout(CONNECTION_TIME, s.read_to_end(&mut b)).await.expect("closed");
    }
    assert!(start.elapsed() < HEADER_TIME + Duration::from_secs(2), "{:?}", start.elapsed());
}

/// A running server: the service itself, and a listener that shows the certificate in use.
struct Running {
    fake: Arc<Fake>,
    config: Config,
    /// Opened apart from the server's own, as the command line does.
    store: Store,
    acceptor: TlsAcceptor,
    listen: SocketAddr,
    task: tokio::task::JoinHandle<()>,
    dir: tempfile::TempDir,
}

impl Running {
    async fn new(sections: &str) -> Running {
        let fake = Fake::start().await;
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), sections);
        let listen = free_port();
        set(&Store::open(dir.path()).await.unwrap(), |c| c.http_listen = listen).await;
        Running::start(fake, dir, config, listen).await
    }

    async fn start(fake: Arc<Fake>, dir: tempfile::TempDir, config: Config, listen: SocketAddr) -> Running {
        *fake.responder.lock().unwrap() = listen;
        *fake.state_file.lock().unwrap() = dir.path().join("acme/state.json");
        let (acceptor, certs) = crate::tls::acceptor(&config).await.unwrap();
        let service = Service::new(&config, &Store::open(dir.path()).await.unwrap());
        let (stop, rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            let _stop = stop;
            service.run(certs, rx).await;
        });
        let store = Store::open(dir.path()).await.unwrap();
        Running { fake, config, store, acceptor, listen, task, dir }
    }

    /// The process is gone at once.
    async fn kill(self) -> (Arc<Fake>, tempfile::TempDir, Config, SocketAddr, Store) {
        self.task.abort();
        let _ = self.task.await;
        (self.fake, self.dir, self.config, self.listen, self.store)
    }

    async fn restart(self) -> Running {
        let (fake, dir, config, listen, _) = self.kill().await;
        Running::start(fake, dir, config, listen).await
    }

    async fn served(&self) -> CertInfo {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let a = self.acceptor.clone();
        tokio::spawn(async move { a.accept(l.accept().await.unwrap().0).await });
        CertInfo::parse(&peer(addr, HOST).await.into()).unwrap()
    }

    /// The certificate for these names, as soon as a new connection gets it.
    async fn served_for(&self, names: &[&str]) -> CertInfo {
        for _ in 0..150 {
            let c = self.served().await;
            if c.issuer.contains("Fake ACME CA") && c.names == names.iter().map(|n| (*n).to_owned()).collect() {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{:?} {:?}", self.served().await, self.saved());
    }

    fn saved(&self) -> Status {
        std::fs::read(self.dir.path().join("acme/state.json")).ok().map(|d| serde_json::from_slice(&d).unwrap()).unwrap_or_default()
    }

    fn change_saved(&self, change: impl FnOnce(&mut Status)) {
        let mut s = self.saved();
        change(&mut s);
        write_atomic(&self.dir.path().join("acme/state.json"), &serde_json::to_vec(&s).unwrap()).unwrap();
    }

    async fn cmd(&self, line: &str) -> Result<String, String> {
        cmd(&self.store, &self.config, line).await
    }

    async fn open(&self, port: SocketAddr, expect: bool) {
        for _ in 0..100 {
            if TcpStream::connect(port).await.is_ok() == expect {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{port} open: {}", !expect);
    }

    async fn request_gone(&self) {
        for _ in 0..100 {
            if self.store.acme_request().await.unwrap().is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the request is still there: {:?}", self.saved());
    }
}

/// A cmdlet with the real parts of the server behind it: the output and the warnings together. No key may be in them.
async fn cmd(store: &Store, config: &Config, line: &str) -> Result<String, String> {
    let env = ex_directory::shell::Env {
        hostname: config.hostname.clone(),
        domains: config.domains.clone(),
        hash_password: Box::new(|p| p.into()),
        nt_hash: Box::new(|_| [0; 16]),
        data_dir: config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: Some(Arc::new(crate::certificates::ServerCertificates::new(config.clone()))),
    };
    let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let r = ex_directory::shell::run(store, &env, &args, &mut out, &mut err).await;
    out.extend(err);
    let out = String::from_utf8(out).unwrap();
    assert!(!out.contains("PRIVATE KEY") && !format!("{r:?}").contains("PRIVATE KEY"), "{line}");
    r.map(|()| out).map_err(|e| e.0)
}

#[tokio::test]
async fn a_running_server_follows_the_cmdlets() {
    let r = Running::new("").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    r.open(r.listen, false).await;
    assert!(!r.dir.path().join("acme").exists(), "nothing is done before it is enabled");
    let first = r.served().await;
    // Enabled from another process.
    std::fs::write(r.dir.path().join("root.pem"), &r.fake.pem).unwrap();
    let said = r
        .cmd(&format!("Set-AcmeConfig -Enabled $true -AcceptTermsOfService $true -DirectoryUrl {}/directory -RootCertificateFile {}", r.fake.base, r.dir.path().join("root.pem").display()))
        .await
        .unwrap();
    assert!(said.contains(HOST) && said.contains("within seconds"), "{said}");
    std::fs::remove_file(r.dir.path().join("root.pem")).unwrap();
    let one = r.served_for(&[HOST, AUTODISCOVER]).await;
    assert_ne!(one.der, first.der);
    r.open(r.listen, true).await;
    let shown = r.cmd("Get-AcmeConfig").await.unwrap();
    assert!(shown.contains("CN=Fake ACME CA (") && shown.contains("Valid"), "{shown}");

    // Other names: a certificate for these, without waiting for the 36 hours of the first.
    r.cmd("Set-AcmeConfig -DomainName mail.example.test,imap.example.test").await.unwrap();
    let two = r.served_for(&[HOST, "imap.example.test"]).await;
    // Another port: the old one is closed, and no certificate is requested for it.
    let moved = free_port();
    *r.fake.responder.lock().unwrap() = moved;
    r.cmd(&format!("Set-AcmeConfig -HttpListen {moved}")).await.unwrap();
    r.open(moved, true).await;
    r.open(r.listen, false).await;
    // One that is taken is shown, and the next change is followed all the same.
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    r.cmd(&format!("Set-AcmeConfig -HttpListen {}", other.local_addr().unwrap())).await.unwrap();
    r.open(moved, false).await;
    for _ in 0..50 {
        if r.saved().port_error.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let shown = r.cmd("Get-AcmeConfig").await.unwrap();
    assert!(shown.contains("PortUnavailable") && shown.contains(&format!("cannot listen on {}", other.local_addr().unwrap())), "{shown}");
    r.cmd(&format!("Set-AcmeConfig -HttpListen {moved}")).await.unwrap();
    r.open(moved, true).await;
    assert!(r.cmd("Get-AcmeConfig").await.unwrap().contains("Valid"));
    assert_eq!((r.fake.orders(), r.served().await.der), (2, two.der.clone()));

    // Off: the port is closed, the certificate stays, also after a restart.
    let said = r.cmd("Set-AcmeConfig -Enabled $false").await.unwrap();
    assert!(said.contains("no longer renewed"), "{said}");
    r.open(moved, false).await;
    let r = r.restart().await;
    assert_eq!(r.served().await.der, two.der);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    r.open(moved, false).await;
    assert_eq!(r.fake.orders(), 2);
    // Back to the first names within the 36 hours: their wait still holds.
    r.cmd("Set-AcmeConfig -Enabled $true -DomainName $null").await.unwrap();
    r.open(moved, true).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.fake.orders(), 2);
    let shown = r.cmd("Get-AcmeConfig").await.unwrap();
    assert!(shown.contains("Waiting") && shown.contains("issued a short time ago"), "{shown}");
}

#[tokio::test]
async fn an_administrator_asks_for_a_certificate() {
    let r = Running::new("").await;
    assert!(r.cmd("New-ExchangeCertificate -Acme").await.unwrap_err().contains("isn't enabled"));
    set(&r.store, enable(&r.fake)).await;
    let first = r.served_for(&[HOST, AUTODISCOVER]).await;
    // A certificate was issued a moment ago. -Force does not help before 15 minutes are over.
    let refused = r.cmd("New-ExchangeCertificate -Acme").await.unwrap_err();
    assert!(refused.contains("issued a short time ago") && refused.contains("With -Force it can be made from") && refused.contains("15 minutes"), "{refused}");
    assert!(r.cmd("New-ExchangeCertificate -Acme -Force").await.unwrap_err().contains("15 minutes"));
    // The server itself refuses as well, for commands that came at the same time.
    for force in [false, true] {
        r.store.add_acme_request(force).await.unwrap();
        r.request_gone().await;
    }
    assert_eq!(r.fake.orders(), 1);
    // Later.
    r.change_saved(|s| s.attempts.clear());
    assert!(r.cmd("New-ExchangeCertificate -Acme").await.unwrap_err().contains("With -Force"));
    let said = r.cmd("New-ExchangeCertificate -Acme -Force").await.unwrap();
    assert!(said.contains("handed over"), "{said}");
    r.request_gone().await;
    for _ in 0..100 {
        if r.served().await.der != first.der {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_ne!(r.served().await.der, first.der, "without a restart");
    assert_eq!(r.fake.orders(), 2);

    // The CA asks for a pause: nothing passes over that, not even other names.
    r.change_saved(|s| s.attempts.clear());
    r.fake.set(Mode::Limited);
    r.cmd("New-ExchangeCertificate -Acme -Force").await.unwrap();
    for _ in 0..100 {
        if !r.saved().pauses.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    r.change_saved(|s| s.attempts.clear());
    let e = r.cmd("New-ExchangeCertificate -Acme -Force").await.unwrap_err();
    assert!(e.contains("asked for this pause"), "{e}");
    assert!(r.cmd("Get-ExchangeCertificate").await.unwrap().contains("Get-AcmeConfig shows the reason"));
    r.fake.set(Mode::Good);
    r.cmd("Set-AcmeConfig -DomainName imap.example.test").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(r.fake.orders(), 2);
    let shown = r.cmd("Get-AcmeConfig").await.unwrap();
    assert!(shown.contains("Waiting") && shown.contains("asked for this pause"), "{shown}");
}

#[tokio::test]
async fn a_request_waits_for_the_server_and_is_answered_once() {
    let r = Running::new("").await;
    set(&r.store, enable(&r.fake)).await;
    r.served_for(&[HOST, AUTODISCOVER]).await;
    r.change_saved(|s| s.attempts.clear());
    let (fake, dir, config, listen, store) = r.kill().await;
    cmd(&store, &config, "New-ExchangeCertificate -Acme -Force").await.unwrap();
    let request = serde_json::to_string(&store.acme_request().await.unwrap().unwrap()).unwrap();
    // Killed in the middle of the attempt. The request was taken up, whether it could be removed or not.
    fake.gate.send_replace(false);
    *fake.saved_wait.lock().unwrap() = None;
    let r = Running::start(fake, dir, config, listen).await;
    for _ in 0..100 {
        if r.fake.saved_wait.lock().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(r.fake.orders(), 2);
    let (fake, dir, config, listen, store) = r.kill().await;
    store.set_dir_meta("acme_request", Some(&request)).await.unwrap();
    fake.gate.send_replace(true);
    let r = Running::start(fake, dir, config, listen).await;
    // Nothing else holds it back than that it was answered.
    r.change_saved(|s| { s.attempts.clear(); s.next_attempt = 0; });
    r.request_gone().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.fake.orders(), 2, "one request, one attempt");
    // Killed before it was taken up: it is still there for the next start. One that is a day old is not wanted any more.
    let (fake, dir, config, listen, store) = r.kill().await;
    for (age, orders) in [(25 * HOUR, 2), (23 * HOUR, 3)] {
        let old = AcmeRequest { id: age.to_string(), at: now() - age, force: true };
        store.set_dir_meta("acme_request", Some(&serde_json::to_string(&old).unwrap())).await.unwrap();
        let (_, certs) = crate::tls::acceptor(&config).await.unwrap();
        let settings = store.load_acme_config().await.unwrap();
        let acme = Acme::new(&config, &settings, &store, &Tokens::default()).ok().unwrap();
        let l = TcpListener::bind(listen).await.unwrap();
        acme.bound.store(true, Ordering::Relaxed);
        let (_stop, rx) = tokio::sync::watch::channel(false);
        tokio::select! {
            _ = acme.serve_challenges(l, rx) => {}
            _ = acme.check(&certs) => {}
        }
        assert_eq!((fake.orders(), store.acme_request().await.unwrap()), (orders, None), "{age}");
    }
    drop(dir);
}

#[tokio::test]
async fn a_request_waits_for_the_port() {
    let e = Env::new().await;
    e.acme.bound.store(false, Ordering::Relaxed);
    e.store.add_acme_request(false).await.unwrap();
    assert_eq!(e.check().await, 60);
    assert!(e.store.acme_request().await.unwrap().is_some() && e.fake.orders() == 0);
    e.acme.bound.store(true, Ordering::Relaxed);
    e.check().await;
    assert_eq!((e.fake.orders(), e.store.acme_request().await.unwrap()), (1, None));
}

#[tokio::test]
async fn a_change_during_a_request_does_not_install_the_old_certificate() {
    let r = Running::new("").await;
    r.fake.gate.send_replace(false);
    set(&r.store, enable(&r.fake)).await;
    let csr = async |orders: usize| {
        for _ in 0..150 {
            if r.fake.orders() == orders && r.fake.saved_wait.lock().unwrap().take().is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no CSR");
    };
    csr(1).await;
    // A change that the certificate does not depend on waits for its end: the CA counts what was begun.
    set(&r.store, |c| c.contact_email = Some("postmaster@example.test".into())).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    r.fake.gate.send_replace(true);
    let first = r.served_for(&[HOST, AUTODISCOVER]).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.fake.orders(), 1);

    r.fake.gate.send_replace(false);
    set(&r.store, |c| c.domain_names = vec!["a.example.test".into()]).await;
    csr(2).await;
    set(&r.store, |c| c.domain_names = vec!["b.example.test".into()]).await;
    csr(3).await;
    r.fake.gate.send_replace(true);
    r.served_for(&["b.example.test"]).await;
    let s = r.saved();
    assert_eq!(s.issued.as_ref().unwrap().names, ["b.example.test"]);
    // The CA may have issued the one for a: it is not requested again soon.
    let a = s.earlier.iter().find(|e| e.wanted.names == ["a.example.test"]).unwrap();
    assert!(a.next_attempt > now() + 35 * HOUR, "{s:?}");
    assert_eq!(s.earlier.len(), 2, "{s:?}");

    // Off in the middle: nothing is installed, and the wait stays.
    let before = r.served().await;
    r.change_saved(|s| s.attempts.clear());
    r.fake.gate.send_replace(false);
    set(&r.store, |c| c.domain_names = vec!["c.example.test".into()]).await;
    csr(4).await;
    set(&r.store, |c| c.enabled = false).await;
    r.open(r.listen, false).await;
    r.fake.gate.send_replace(true);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(r.served().await.der, before.der);
    assert_ne!(first.der, before.der);
    assert!(r.saved().next_attempt > now() + 35 * HOUR);
}

#[tokio::test]
async fn a_change_just_before_the_end_of_a_request_counts() {
    let e = Env::new().await;
    let before = e.served().await;
    e.fake.gate.send_replace(false);
    let (acme, certs) = (e.acme.clone(), e.certs.clone());
    let task = tokio::spawn(async move { acme.check(&certs).await });
    while e.fake.saved_wait.lock().unwrap().is_none() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    set(&e.store, |c| c.domain_names = vec!["other.example.test".into()]).await;
    e.fake.gate.send_replace(true);
    task.await.unwrap();
    let s = e.acme.status().unwrap();
    assert!(s.last_error.as_ref().unwrap().contains("settings were changed") && s.issued.is_none(), "{s:?}");
    assert!(s.next_attempt > now() + 35 * HOUR);
    assert!(!e.file("certificate.pem").exists());
    assert_eq!(e.served().await, before);
    assert!(e.state().await.last_error.is_none(), "it was about other names");
}

#[tokio::test]
async fn a_certificate_in_tls_wins() {
    let fake = Fake::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ck = rcgen::generate_simple_self_signed(vec!["from.tls.test".to_owned()]).unwrap();
    std::fs::write(dir.path().join("c.pem"), ck.cert.pem()).unwrap();
    std::fs::write(dir.path().join("k.pem"), ck.signing_key.serialize_pem()).unwrap();
    // Enabled first; [tls] came later. An ACME certificate is there as well.
    let listen = free_port();
    let store = Store::open(dir.path()).await.unwrap();
    set(&store, enable(&fake)).await;
    set(&store, |c| c.http_listen = listen).await;
    let acme = rcgen::generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
    write_atomic(&dir.path().join("acme/certificate.pem"), format!("{}{}", acme.cert.pem(), acme.signing_key.serialize_pem()).as_bytes()).unwrap();
    store.add_acme_request(true).await.unwrap();
    let tls = format!("[tls]\ncert = {:?}\nkey = {:?}", dir.path().join("c.pem"), dir.path().join("k.pem"));
    let config = config(dir.path(), &tls);
    let r = Running::start(fake, dir, config, listen).await;
    r.request_gone().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    r.open(listen, false).await;
    assert_eq!(r.served().await.der.as_ref(), ck.cert.der().as_ref());
    assert_eq!(r.fake.contacts.lock().unwrap().len(), 0);
    let shown = r.cmd("Get-AcmeConfig").await.unwrap();
    assert!(shown.contains("NotUsed") && shown.contains("WARNING") && shown.contains("[tls]"), "{shown}");
    assert!(r.cmd("New-ExchangeCertificate -Acme").await.unwrap_err().contains("[tls]"));
    r.cmd("Set-AcmeConfig -Enabled $false").await.unwrap();
    assert!(r.cmd("Set-AcmeConfig -Enabled $true").await.unwrap_err().contains("[tls]"));
}

#[tokio::test]
async fn damaged_settings_do_not_stop_the_server() {
    let r = Running::new("").await;
    let (fake, dir, config, listen, store) = r.kill().await;
    store.set_dir_meta(ex_store::acme::KEY, Some("{\"enabled\":7}")).await.unwrap();
    let r = Running::start(fake, dir, config, listen).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!r.task.is_finished());
    assert!(r.cmd("Get-AcmeConfig").await.unwrap_err().contains("ACME settings"));
    r.cmd("Set-AcmeConfig -Force").await.unwrap();
    set(&store, enable(&r.fake)).await;
    set(&store, |c| c.http_listen = listen).await;
    r.served_for(&[HOST, AUTODISCOVER]).await;
}

#[tokio::test]
async fn replaced_files_are_read_again_and_deleted_ones_keep_serving() {
    let e = Env::new().await;
    let pair = || rcgen::generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
    let (own, first) = (pair(), e.served().await);
    std::fs::write(e.dir.path().join("selfsigned.key"), own.signing_key.serialize_pem()).unwrap();
    assert!(e.certs.files_changed() && e.certs.reload().is_err(), "the key only: the old one stays");
    assert_eq!(e.served().await, first);
    std::fs::write(e.dir.path().join("selfsigned.crt"), own.cert.pem()).unwrap();
    e.certs.reload().unwrap();
    assert_eq!(e.served().await, own.cert.der().to_vec());
    // The ACME certificate comes first once it is there, and does not give way to the self-signed one while the server runs.
    e.check().await;
    let acme = e.on_disk().der.to_vec();
    assert_eq!(e.served().await, acme);
    std::fs::remove_file(e.file("certificate.pem")).unwrap();
    assert!(e.certs.files_changed() && e.certs.reload().is_err());
    assert_eq!(e.served().await, acme);
}

/// Both CAs are trusted, and the settings lead to this one.
fn go_to(fake: &Fake, other: &Fake) -> impl FnOnce(&mut AcmeConfig) {
    let (url, roots) = (format!("{}/directory", fake.base), vec![root(&fake.pem), root(&other.pem)]);
    move |c| (c.directory_url, c.root_certificates) = (url, roots)
}

#[tokio::test]
async fn the_certificate_of_a_directory_is_kept_while_another_one_is_tried() {
    let e = Env::new().await;
    let (production, staging) = (e.fake.clone(), Fake::start().await);
    e.check().await;
    let good = e.served().await;
    let good_file = std::fs::read(e.file("certificate.pem")).unwrap();
    // The cmdlet says what the change does.
    std::fs::write(e.dir.path().join("roots.pem"), format!("{}{}", production.pem, staging.pem)).unwrap();
    let line = format!("Set-AcmeConfig -AcceptTermsOfService $true -DirectoryUrl {}/directory -RootCertificateFile {}", staging.base, e.dir.path().join("roots.pem").display());
    let said = cmd(&e.store, &e.config, &line).await.unwrap();
    assert!(said.contains(&format!("comes from {}/directory", production.base)) && said.contains("kept"), "{said}");
    let e = e.restart().await;
    *staging.responder.lock().unwrap() = e.responder;
    e.check().await;
    let tried = e.served().await;
    assert!(tried != good && staging.orders() == 1);

    // Back, while the CA wants no request and the port is not even open.
    production.set(Mode::Pausing);
    edit_state(&e.file("state.json"), |s| s["pauses"] = json!([{ "directory": format!("{}/directory", production.base), "until": now() + 6 * DAY }]));
    production.hits.lock().unwrap().clear();
    let e = e.restart_with(go_to(&production, &staging)).await;
    e.acme.bound.store(false, Ordering::Relaxed);
    e.check().await;
    assert_eq!(e.served().await, good, "the good one is used again");
    assert_eq!((production.orders(), production.hits.lock().unwrap().len()), (1, 0), "and the CA not asked");
    assert!(e.state().await.needed.is_none());
    assert_eq!(std::fs::metadata(e.file("certificate.pem")).unwrap().permissions().mode() & 0o777, 0o600);
    // The other one was kept as well.
    let kept_file = kept_files(&e.config).remove(0);
    let (kept, entry) = (std::fs::read(&kept_file).unwrap(), serde_json::to_value(&e.acme.status().unwrap().kept[0]).unwrap());
    let e = e.restart_with(go_to(&staging, &production)).await;
    e.check().await;
    assert_eq!((e.served().await, staging.orders()), (tried.clone(), 1));

    // Killed after the state was written and before the certificate was: what is recorded does not fit the file.
    write_atomic(&e.file("certificate.pem"), &good_file).unwrap();
    write_atomic(&kept_file, &kept).unwrap();
    edit_state(&e.file("state.json"), |s| s["kept"].as_array_mut().unwrap().push(entry));
    assert!(e.state().await.kept);
    let e = e.restart().await;
    e.check().await;
    assert_eq!((e.served().await, staging.orders()), (tried, 1));
    let e = e.restart_with(go_to(&production, &staging)).await;
    e.check().await;
    assert_eq!((e.served().await, production.orders()), (good.clone(), 1));
    // For other names it is of no use.
    let e = e.restart_with(go_to(&staging, &production)).await;
    e.check().await;
    let e = e.restart_with(go_to(&production, &staging)).await;
    production.set(Mode::Good);
    edit_state(&e.file("state.json"), |s| s["pauses"] = json!([]));
    let e = e.restart_with(|c| c.domain_names = vec![HOST.into()]).await;
    *production.responder.lock().unwrap() = e.responder;
    e.check().await;
    assert_eq!(production.orders(), 2);
    assert!(e.served().await != good && e.on_disk().names == [HOST.to_owned()].into());
}

#[test]
fn limits_hold_for_the_whole_ca_however_its_url_is_written() {
    let at = |directory: &str| Wanted { directory: directory.into(), names: vec!["a.test".into()] };
    let now = 100 * DAY;
    let mut s = Status::default();
    s.begin(&at("https://ca.test/directory"), now);
    s.next_attempt = now + 30 * HOUR;
    let same = ["https://CA.test/directory", "https://ca.test:443/directory", "https://ca.test/directory?x=1", "https://ca.test/"];
    for url in same {
        assert_eq!(until(&s, &at(url), now + 1), Some(now + 30 * HOUR), "{url}");
        assert_eq!(s.blocked(&at(url), now + 1, true).map(|w| w.until), Some(now + SPACING), "{url}");
    }
    s.pause("https://Ca.test/other?y", now + 3 * DAY);
    for url in same {
        assert_eq!(s.blocked(&at(url), now + DAY, true).map(|w| w.until), Some(now + 3 * DAY), "{url}");
    }
    // Another port is another server, and so is the staging directory of Let's Encrypt.
    for url in ["https://ca.test:8443/directory", "https://ca.test.example/directory"] {
        assert_eq!(until(&s, &at(url), now + 1), None, "{url}");
    }
    s.pause("https://acme-v02.api.letsencrypt.org/directory", now + DAY);
    assert_eq!(until(&s, &at("https://acme-staging-v02.api.letsencrypt.org/directory"), now + 1), None);
}

#[tokio::test]
async fn the_order_of_the_names_does_not_matter() {
    let e = Env::new().await;
    e.check().await;
    let first = e.served().await;
    let e = e.restart_with(|c| c.domain_names = vec![AUTODISCOVER.into(), HOST.into()]).await;
    assert_eq!(e.state().await.needed, None);
    e.waits_over();
    e.check().await;
    assert_eq!((e.fake.orders(), e.served().await), (1, first));
    // The waits as well.
    let old = Status { requested: Some(Wanted { directory: e.acme.wanted.directory.clone(), names: vec![HOST.into(), AUTODISCOVER.into()] }), next_attempt: now() + HOUR, ..Status::default() };
    assert!(old.blocked(&e.acme.wanted, now(), false).is_some());
}

#[tokio::test]
async fn nothing_goes_to_the_ca_while_it_wants_a_pause() {
    let e = Env::new().await;
    e.check().await;
    let first = e.on_disk().der;
    let hits = |e: &Env| std::mem::take(&mut *e.fake.hits.lock().unwrap()).len();
    *e.fake.window.lock().unwrap() = Some((now() + 40 * DAY, now() + 41 * DAY));
    edit_state(&e.file("state.json"), |s| s["ari"] = Value::Null);
    hits(&e);
    // The CA says when it wants to be asked again (6 hours): restarts and changed settings do not ask earlier, the server itself does not
    // ask much later.
    let wait = e.check().await;
    assert!(hits(&e) > 0 && wait <= 6 * HOUR, "{wait}");
    let mut e = e;
    for address in ["a@example.test", "b@example.test"] {
        e = e.restart_with(|c| c.contact_email = Some(address.into())).await;
        e.check().await;
    }
    assert_eq!(hits(&e), 0);
    // Its time has come, and the answer is a pause.
    let later = |e: &Env| edit_state(&e.file("state.json"), |s| if s["ari"].is_object() { s["ari"]["next"] = json!(0) });
    later(&e);
    e.fake.set(Mode::Pausing);
    e.check().await;
    assert_eq!(hits(&e), 1, "one question, and nothing after the refusal");
    let pause = e.state().await.wait.expect("recorded");
    assert!(pause.reason.contains("asked for this pause") && (199_000..=200_001).contains(&(pause.until - now())), "{pause:?}");
    later(&e);
    e.fake.set(Mode::Good);
    let e = e.restart_with(|c| c.contact_email = None).await;
    e.check().await;
    assert_eq!(hits(&e), 0);
    // After the pause an earlier renewal is noticed in the normal course of things.
    e.waits_over();
    later(&e);
    *e.fake.window.lock().unwrap() = Some((now() - 600, now() - 300));
    e.check().await;
    assert_ne!(e.on_disk().der, first);
}

#[tokio::test]
async fn a_refusal_with_a_pause_ends_the_attempt_at_once() {
    let e = Env::new().await;
    e.fake.set(Mode::Limited);
    e.check().await;
    let hits = e.fake.hits.lock().unwrap().clone();
    assert_eq!(hits.last().unwrap(), "/order", "{hits:?}");
    assert!(e.state().await.forced_wait.unwrap().reason.contains("asked for this pause"));
}

#[tokio::test]
async fn a_request_in_progress_is_not_shown_as_failed() {
    let e = Env::new().await;
    e.fake.gate.send_replace(false);
    let (acme, certs) = (e.acme.clone(), e.certs.clone());
    let task = tokio::spawn(async move { acme.check(&certs).await });
    while e.fake.saved_wait.lock().unwrap().is_none() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let shown = async |line: &str| cmd(&e.store, &e.config, line).await.unwrap();
    let s = shown("Get-AcmeConfig --fl Status,StatusDetails,FailedAttempts,LastError").await;
    assert!(s.contains(": Requesting") && s.contains("FailedAttempts : 0") && !s.contains("not ended"), "{s}");
    let s = shown("Get-ExchangeCertificate").await;
    assert!(!s.contains("failed"), "{s}");
    assert!(cmd(&e.store, &e.config, "New-ExchangeCertificate -Acme").await.unwrap_err().contains("in progress"));
    // The server was killed. After the longest time an attempt can take it is taken for that.
    task.abort();
    edit_state(&e.file("state.json"), |s| s["requesting"] = json!(now() - 20 * 60));
    let s = shown("Get-AcmeConfig").await;
    assert!(s.contains(": Waiting") && s.contains("FailedAttempts       : 1") && s.contains("before its end") | s.contains("before it arrived"), "{s}");
    // The next one that ends says so.
    e.fake.gate.send_replace(true);
    e.waits_over();
    e.check().await;
    let s = shown("Get-AcmeConfig").await;
    assert!(s.contains(": Valid"), "{s}");
}

#[tokio::test]
async fn a_state_that_cannot_be_read_is_not_taken_for_an_empty_one() {
    let e = Env::new().await;
    e.put(-80 * DAY, 10 * DAY);
    let file = e.file("state.json");
    edit_state(&file, |s| s["pauses"] = json!([{ "directory": e.acme.wanted.directory, "until": now() + 2 * DAY }]));
    let lock = |mode| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    lock(0);
    // Root reads everything.
    if std::fs::read(&file).is_err() {
        assert!(e.check().await <= HOUR);
        assert_eq!(e.fake.orders(), 0);
        lock(0o600);
        assert!(until(&serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap(), &e.acme.wanted, now()).is_some(), "the pause is still there");
    }
    // Damaged: what was in it is lost, so nothing is requested for a day, and not for ever.
    std::fs::write(&file, "{\"pauses\": [").unwrap();
    e.check().await;
    let wait = e.state().await.wait.expect("a wait");
    assert!((DAY - 60..=DAY).contains(&(wait.until - now())) && wait.reason.contains("damaged"), "{wait:?}");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let e = e.restart().await;
    e.check().await;
    assert_eq!((e.state().await.wait.unwrap().until, e.fake.orders()), (wait.until, 0), "the end does not move");
    // An administrator can pass over that.
    e.store.add_acme_request(true).await.unwrap();
    e.check().await;
    assert_eq!(e.fake.orders(), 1);
    assert!(e.state().await.needed.is_none());
}

#[tokio::test]
async fn waits_from_a_clock_that_ran_ahead_are_bounded() {
    let e = Env::new().await;
    let (t, wanted) = (now(), e.acme.wanted.clone());
    for (left, most) in [
        (json!({ "pauses": [{ "directory": wanted.directory, "until": t + 13 * DAY }] }), 7 * DAY),
        (json!({ "pauses": [{ "directory": wanted.directory, "until": t + 900 * DAY }] }), 7 * DAY),
        (json!({ "requested": wanted, "next_attempt": t + 13 * DAY }), AFTER_ISSUE),
        (json!({ "earlier": [{ "wanted": wanted, "failures": 1, "next_attempt": t + 900 * DAY }] }), AFTER_ISSUE),
        (json!({ "attempts": [{ "wanted": wanted, "at": t + 900 * DAY }] }), SPACING),
    ] {
        write_atomic(&e.file("state.json"), left.to_string().as_bytes()).unwrap();
        e.check().await;
        let wait = e.state().await.wait.unwrap_or_else(|| panic!("no wait: {left}"));
        assert!((most - 60..=most + 60).contains(&(wait.until - t)), "{left}: {}", wait.until - t);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        e.check().await;
        assert_eq!(e.state().await.wait.unwrap().until, wait.until, "the end does not move with the clock");
    }
    assert_eq!(e.fake.orders(), 0);
}

#[tokio::test]
async fn a_certificate_that_ends_without_a_renewal_is_reported() {
    let e = Env::new().await;
    let service = Service::new(&e.config, &e.store);
    let ending = async || service.ending(now()).await.unwrap_or_default();
    assert_eq!(ending().await, "", "there is no ACME certificate");
    e.put(-76 * DAY, 14 * DAY - HOUR);
    assert_eq!(ending().await, "", "it is going to be renewed");
    let port = PortError { listen: ([0, 0, 0, 0], 80).into(), error: "in use".into() };
    let base = Status { issued: Some(e.acme.wanted.clone()), requested: Some(e.acme.wanted.clone()), last_error: Some("no such name".into()), ..Status::default() };
    let write = |s: &Status| write_atomic(&e.file("state.json"), &serde_json::to_vec(s).unwrap()).unwrap();
    for (state, expect) in [
        (Status { failures: 1, ..base.clone() }, ""),
        (Status { failures: 3, ..base.clone() }, "the last 3 requests failed: no such name"),
        (Status { port_error: Some(port), ..base.clone() }, "cannot listen on 0.0.0.0:80"),
    ] {
        write(&state);
        let said = ending().await;
        assert!(said.contains(expect) && said.is_empty() == expect.is_empty(), "{said}");
    }
    write(&base);
    set(&e.store, |c| c.domain_names = vec!["*.example.test".into()]).await;
    assert!(ending().await.contains("wildcard"));
    set(&e.store, |c| c.enabled = false).await;
    assert!(ending().await.contains("not enabled"));
    e.store.set_dir_meta(ex_store::acme::KEY, Some("{")).await.unwrap();
    let said = ending().await;
    assert!(said.contains("ends on") && said.contains("Set-AcmeConfig -Force"), "{said}");
    e.put(-90 * DAY, -DAY);
    assert!(ending().await.contains("ended on"));
    e.put(-DAY, 15 * DAY);
    assert_eq!(ending().await, "", "not yet");
    e.put(-DAY, DAY);
    let tls = config(e.dir.path(), "[tls]\ncert = \"c\"\nkey = \"k\"");
    assert_eq!(Service::new(&tls, &e.store).ending(now()).await, None, "another certificate is in use");
}

#[tokio::test]
async fn a_certificate_is_kept_without_the_record_of_where_it_is_from() {
    let e = Env::new().await;
    let (production, staging) = (e.fake.clone(), Fake::start().await);
    e.check().await;
    let good = e.served().await;
    let lose_state = |e: &Env| std::fs::write(e.file("state.json"), "damaged").unwrap();
    let day_over = |e: &Env| edit_state(&e.file("state.json"), |s| s["lost"] = json!(now() - DAY));
    std::fs::write(e.dir.path().join("roots.pem"), format!("{}{}", production.pem, staging.pem)).unwrap();
    let line = |to: &Fake| format!("Set-AcmeConfig -AcceptTermsOfService $true -DirectoryUrl {}/directory -RootCertificateFile {}", to.base, e.dir.path().join("roots.pem").display());
    let (to_staging, to_production) = (line(&staging), line(&production));

    // The file itself says it.
    lose_state(&e);
    let said = cmd(&e.store, &e.config, &to_staging).await.unwrap();
    assert!(said.contains(&format!("comes from {}/directory", production.base)), "{said}");
    let e = e.restart().await;
    *staging.responder.lock().unwrap() = e.responder;
    e.check().await;
    day_over(&e);
    e.check().await;
    assert!(e.served().await != good && staging.orders() == 1);
    let e = e.restart_with(go_to(&production, &staging)).await;
    e.check().await;
    assert_eq!((e.served().await, production.orders()), (good.clone(), 1), "used again without a request");

    // A file without that line, as an older version wrote it or an administrator put it there.
    let pem = std::fs::read_to_string(e.file("certificate.pem")).unwrap();
    let plain = pem[pem.find("-----BEGIN").unwrap()..].to_owned();
    write_atomic(&e.file("certificate.pem"), plain.as_bytes()).unwrap();
    let e = e.restart().await;
    e.check().await;
    assert_eq!((e.served().await, production.orders(), e.state().await.needed), (good.clone(), 1, None));
    lose_state(&e);
    let said = cmd(&e.store, &e.config, &to_staging).await.unwrap();
    assert!(said.contains("isn't recorded where") && said.contains("certificate-unknown.pem"), "{said}");
    let e = e.restart().await;
    *staging.responder.lock().unwrap() = e.responder;
    e.check().await;
    day_over(&e);
    e.check().await;
    assert!(e.served().await != good && staging.orders() == 2);
    assert_eq!(std::fs::read_to_string(e.file("certificate-unknown.pem")).unwrap(), plain);
    assert_eq!(std::fs::metadata(e.file("certificate-unknown.pem")).unwrap().permissions().mode() & 0o777, 0o600);
    let shown = cmd(&e.store, &e.config, "Get-ExchangeCertificate").await.unwrap();
    assert!(shown.contains(&crate::certificates::thumbprint(&good.into())), "{shown}");
    // With both files there is nothing to say about the directory that is set.
    let said = cmd(&e.store, &e.config, &to_production).await.unwrap();
    assert!(said.contains(&format!("comes from {}/directory", staging.base)), "{said}");
}

#[test]
fn only_the_first_line_names_the_directory() {
    let ca = "https://ca.test/directory";
    let pem = b"-----BEGIN CERTIFICATE-----\n";
    let named = with_directory(ca, pem);
    assert_eq!(directory_in(&named).as_deref(), Some(ca));
    assert_eq!(with_directory(ca, &named), named);
    assert_eq!(directory_in(pem), None);
    // What a CA writes in front of its certificates does not count.
    let other = with_directory("https://other.test/", pem);
    assert_eq!(directory_in(&with_directory(ca, &other)).as_deref(), Some(ca));
}

#[test]
fn directories_do_not_share_a_file_name() {
    let name = |url: &str| file_of(Path::new(""), "account", url, "json").to_str().unwrap().to_owned();
    let long = format!("https://ca.test/{}", "a".repeat(200));
    let urls = ["https://ca.test/a/b", "https://ca.test/a_b", "https://ca.test/a?b", "https://ca.test/a~b", "https://ca.test:80/a", "https://ca.test/80/a", &long, &format!("{long}b")];
    assert_eq!(urls.iter().map(|u| name(u)).collect::<HashSet<_>>().len(), urls.len());
    // The files there are for the usual ones keep their names.
    assert_eq!(name("https://acme-v02.api.letsencrypt.org/directory"), "account-acme-v02.api.letsencrypt.org_directory.json");
}

#[tokio::test]
async fn going_back_to_a_kept_directory_costs_no_other() {
    let e = Env::new().await;
    let (production, staging) = (e.fake.clone(), Fake::start().await);
    e.check().await;
    let good = e.served().await;
    let e = e.restart_with(go_to(&staging, &production)).await;
    *staging.responder.lock().unwrap() = e.responder;
    e.check().await;
    let mut state = e.acme.status().unwrap();
    for i in 1..MAX_KEPT {
        let wanted = Wanted { directory: format!("https://ca{i}.test/directory"), names: vec![HOST.into()] };
        write_atomic(&file_of(&e.acme.dir, "certificate", &wanted.directory, "pem"), b"").unwrap();
        state.kept.insert(i - 1, Kept { wanted, certificate: String::new() });
    }
    e.acme.save(&state);
    let e = e.restart_with(go_to(&production, &staging)).await;
    e.check().await;
    assert_eq!(e.served().await, good);
    assert_eq!((e.acme.status().unwrap().kept.len(), kept_files(&e.config).len()), (MAX_KEPT, MAX_KEPT));
    assert!(e.file("certificate-ca1.test_directory.pem").exists());
}

#[tokio::test]
async fn an_account_that_cannot_be_loaded_is_made_again() {
    let e = Env::new().await;
    e.check().await;
    let file = e.acme.account_file();
    let good = std::fs::read(&file).unwrap();
    let accounts = |e: &Env| e.fake.contacts.lock().unwrap().len();
    let again = async |e: &Env| {
        std::fs::remove_file(e.file("state.json")).unwrap();
        e.check().await;
        e.acme.status().unwrap().last_error
    };
    // Not because the CA refuses or does not answer.
    for mode in [Mode::Limited, Mode::Down, Mode::Pausing] {
        e.fake.set(mode);
        assert!(again(&e).await.is_some(), "{mode:?}");
        assert_eq!((std::fs::read(&file).unwrap(), accounts(&e)), (good.clone(), 1), "{mode:?}");
    }
    e.fake.set(Mode::Good);
    let damages: [fn(&mut Value); 4] =
        [|c| c["key_pkcs8"] = json!("AAAA"), |c| c["key_pkcs8"] = json!("?"), |c| *c = json!({}), |c| c["directory"] = Value::Null];
    for (i, damage) in damages.into_iter().enumerate() {
        edit_state(&file, |s| damage(&mut s["credentials"]));
        assert_eq!(again(&e).await, None, "{i}");
        assert_eq!(accounts(&e), i + 2);
    }
}
