//! `Get-ExchangeCertificate` on real certificate files.

use super::*;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use std::{os::unix::fs::PermissionsExt, sync::Arc};

struct Ca {
    params: CertificateParams,
    key: KeyPair,
    der: CertificateDer<'static>,
}

fn ca() -> Ca {
    let mut params = CertificateParams::new(vec![]).unwrap();
    params.distinguished_name.push(DnType::CommonName, "Test Root");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let der = params.self_signed(&key).unwrap().der().clone();
    Ca { params, key, der }
}

/// Certificate and key in PEM, valid from and to so many days from now.
fn issue(ca: &Ca, names: &[&str], from: i64, to: i64) -> (String, String) {
    let key = KeyPair::generate().unwrap();
    let mut p = CertificateParams::new(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>()).unwrap();
    p.distinguished_name.push(DnType::CommonName, names[0]);
    let at = |days: i64| time::OffsetDateTime::now_utc() + time::Duration::days(days);
    (p.not_before, p.not_after) = (at(from), at(to));
    (p.signed_by(&key, &Issuer::new(ca.params.clone(), &ca.key)).unwrap().pem(), key.serialize_pem())
}

struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    fn new() -> Lab {
        Lab { dir: tempfile::tempdir().unwrap() }
    }
    fn write(&self, name: &str, text: &str) -> std::path::PathBuf {
        let f = self.dir.path().join(name);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, text).unwrap();
        f
    }
    fn server(&self, sections: &str) -> ServerCertificates {
        let text = format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n{sections}", self.dir.path());
        ServerCertificates::new(Config::from_toml(&text).unwrap())
    }
    fn tls(&self, cert: &str, key: &str) -> ServerCertificates {
        let (c, k) = (self.write("c.pem", cert), self.write("k.pem", key));
        self.server(&format!("[listen]\nhttps = \"127.0.0.1:1\"\nimaps = \"127.0.0.1:2\"\nsmtp = \"127.0.0.1:3\"\n[tls]\ncert = {c:?}\nkey = {k:?}"))
    }
}

/// The answer, without a line of the keys in it.
fn found(s: &ServerCertificates, keys: &[&str]) -> Result<FoundCertificates, String> {
    let r = s.found();
    let shown = format!("{r:?}");
    for line in keys.iter().flat_map(|k| k.lines()).filter(|l| l.len() > 10) {
        assert!(!shown.contains(line), "{shown}");
    }
    r
}

#[test]
fn the_certificate_of_tls_is_described() {
    let (l, ca) = (Lab::new(), ca());
    let (cert, key) = issue(&ca, &["mail.example.test", "*.example.test"], -1, 30);
    let s = l.tls(&cert, &key);
    let f = found(&s, &[&key]).unwrap();
    assert!(f.warnings.is_empty(), "{f:?}");
    let [c] = &f.certificates[..] else { panic!("{f:?}") };
    assert!(c.subject.contains("mail.example.test") && c.issuer.contains("Test Root") && !c.self_signed);
    assert_eq!(c.domains, ["mail.example.test", "*.example.test"]);
    assert_eq!((c.key_bits, c.has_private_key, c.services.join(",")), (Some(384), Some(true), "IMAP,IIS,SMTP".into()));
    assert_eq!(c.status, "Untrusted", "no root of this system");
    let der = certificates(cert.as_bytes()).unwrap().remove(0);
    assert_eq!((c.thumbprint.len(), &c.thumbprint), (40, &hex(&Sha1::digest(&der))));
    assert!(!l.dir.path().join("selfsigned.crt").exists() && !l.dir.path().join("acme").exists());

    // The chain decides, not the issuer's name.
    let now = chrono::Utc::now().timestamp();
    let chain = [der.clone()];
    assert_eq!(status(&chain, c, std::slice::from_ref(&ca.der), now), "Valid");
    assert_eq!(status(&chain, c, &[self::ca().der], now), "Invalid", "the same name, another key");
    assert_eq!(status(&chain, c, &[], now), "Unknown", "nothing to check with");
    assert_eq!(status(&chain, c, std::slice::from_ref(&ca.der), now + 31 * 86400), "DateInvalid");
    assert_eq!(status(&chain, c, std::slice::from_ref(&ca.der), now - 2 * 86400), "DateInvalid");
}

#[test]
fn files_that_are_missing_wrong_or_unreadable() {
    let (l, ca) = (Lab::new(), ca());
    let (cert, key) = issue(&ca, &["mail.example.test"], -20, -10);
    let (_, other) = issue(&ca, &["mail.example.test"], -1, 1);
    let f = found(&l.tls(&cert, &key), &[&key]).unwrap();
    assert_eq!((f.certificates[0].status, f.certificates[0].services.is_empty()), ("DateInvalid", false), "expired and in use");
    // The key of another certificate; no key; a key on one line, which the PEM parser would quote.
    let one_line = other.replace('\n', "");
    for k in [other.as_str(), "", one_line.as_str()] {
        let f = found(&l.tls(&cert, k), &[&key, &other, &one_line]).unwrap();
        let c = &f.certificates[0];
        assert_eq!((c.status, c.has_private_key, c.services.len()), ("Invalid", Some(false), 0), "{f:?}");
        assert!(f.warnings[0].contains("k.pem"), "{f:?}");
    }
    let s = l.tls(&one_line, &key);
    let f = found(&s, &[&one_line]).unwrap();
    assert!(f.certificates.is_empty() && f.warnings[0].contains("no certificate that can be read"), "{f:?}");
    std::fs::remove_file(l.dir.path().join("c.pem")).unwrap();
    assert!(found(&s, &[]).unwrap().warnings[0].contains("doesn't exist"));

    // Root reads everything, so there is nothing to see then.
    let s = l.tls(&cert, &key);
    let lock = |name: &str, mode| std::fs::set_permissions(l.dir.path().join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    lock("k.pem", 0);
    if std::fs::read(l.dir.path().join("k.pem")).is_ok() {
        return;
    }
    let f = found(&s, &[]).unwrap();
    assert_eq!(f.certificates[0].has_private_key, None, "not known, and not claimed");
    assert!(f.warnings[0].contains("permission"), "{f:?}");
    lock("c.pem", 0);
    assert!(found(&s, &[]).unwrap_err().contains("permission"));
    // The directory of the ACME certificate.
    let s = l.server("");
    l.write("acme/certificate.pem", &cert);
    lock("acme", 0);
    assert!(found(&s, &[]).unwrap_err().contains("permission"));
    assert!(s.acme_state(&AcmeConfig::default(), 0).unwrap_err().contains("permission"));
    lock("acme", 0o700);
}

#[test]
fn the_acme_certificate_and_the_self_signed_one() {
    let (l, ca) = (Lab::new(), ca());
    let s = l.server("");
    let f = found(&s, &[]).unwrap();
    assert!(f.certificates.is_empty() && f.warnings[0].contains("no certificate yet"), "{f:?}");
    assert_eq!(std::fs::read_dir(l.dir.path()).unwrap().count(), 0, "looking makes none");
    let own = rcgen::generate_simple_self_signed(vec!["mail.example.test".to_owned()]).unwrap();
    l.write("selfsigned.crt", &own.cert.pem());
    l.write("selfsigned.key", &own.signing_key.serialize_pem());
    let f = found(&s, &[&own.signing_key.serialize_pem()]).unwrap();
    let c = &f.certificates[0];
    assert!(c.self_signed && c.status == "Untrusted" && c.services == ["IIS"], "{f:?}");
    // The first one of the CA takes over.
    let (cert, key) = issue(&ca, &["mail.example.test"], -1, 30);
    l.write("acme/certificate.pem", &format!("{cert}{key}"));
    let f = found(&s, &[&key]).unwrap();
    let uses: Vec<_> = f.certificates.iter().map(|c| (c.self_signed, c.services.len())).collect();
    assert_eq!(uses, [(false, 1), (true, 0)]);
    // One that cannot be used leaves the service to the other.
    l.write("acme/certificate.pem", &cert);
    let f = found(&s, &[]).unwrap();
    let uses: Vec<_> = f.certificates.iter().map(|c| (c.status, c.services.len())).collect();
    assert_eq!(uses, [("Invalid", 0), ("Untrusted", 1)]);
    // With [tls] both are only there.
    let (c2, k2) = issue(&ca, &["tls.example.test"], -1, 30);
    l.write("acme/certificate.pem", &format!("{cert}{key}"));
    let f = found(&l.tls(&c2, &k2), &[&key, &k2]).unwrap();
    let uses: Vec<_> = f.certificates.iter().map(|c| (c.domains[0].as_str(), c.services.len())).collect();
    assert_eq!(uses, [("tls.example.test", 3), ("mail.example.test", 0), ("mail.example.test", 0)]);
}

#[test]
fn a_root_certificate_is_checked_before_it_is_stored() {
    let (l, ca) = (Lab::new(), ca());
    let s = l.server("");
    let (_, key) = issue(&ca, &["x.test"], 0, 1);
    let pem = ca.params.self_signed(&ca.key).unwrap().pem();
    let read = |f: &std::path::Path| s.read_roots(f.to_str().unwrap());
    let roots = read(&l.write("root.pem", &pem)).unwrap();
    assert_eq!(roots.len(), 1);
    assert!(s.describe_root(&roots[0]).starts_with("CN=Test Root (") && s.describe_root("?") == "(damaged)");
    let one_line = key.replace('\n', "");
    for text in ["", "no PEM", &format!("{pem}{key}"), &one_line, "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n", &pem.repeat(MAX_ROOTS + 1)] {
        let e = read(&l.write("bad.pem", text)).unwrap_err();
        assert!(!key.lines().any(|k| e.contains(k)) && !e.contains(&one_line) && e.contains("bad.pem"), "{e}");
    }
    assert!(read(&l.dir.path().join("none.pem")).is_err() && read(l.dir.path()).is_err());
}

#[test]
fn errors_about_a_key_file_do_not_quote_it() {
    let (l, ca) = (Lab::new(), ca());
    let (cert, key) = issue(&ca, &["mail.example.test"], -1, 1);
    let one_line = key.replace('\n', "");
    let (c, k) = (l.write("c.pem", &cert), l.write("k.pem", &one_line));
    for (c, k) in [(&c, &k), (&k, &k)] {
        let e = format!("{:?}", crate::tls::CertStore::read(c, k).unwrap_err());
        let body = key.lines().nth(1).unwrap();
        assert!(!e.contains(body) && !e.contains(&format!("{:?}", &body.as_bytes()[..8]).trim_matches(['[', ']']).to_owned()), "{e}");
    }
}

#[test]
fn a_file_that_is_none_does_not_hold_up_a_command() {
    let l = Lab::new();
    let s = Arc::new(l.server(""));
    l.write("acme/x", "");
    let run = |work: Box<dyn FnOnce(&ServerCertificates) -> String + Send>| {
        let (tx, rx) = std::sync::mpsc::channel();
        let s = s.clone();
        std::thread::spawn(move || tx.send(work(&s)));
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("no answer")
    };
    let file = |name: &str| l.dir.path().join("acme").join(name);
    let fifo = |name: &str| assert!(std::process::Command::new("mkfifo").arg(file(name)).status().unwrap().success());
    fifo("certificate.pem");
    fifo("state.json");
    let pipe = file("certificate.pem").to_str().unwrap().to_owned();
    for work in [
        Box::new(|s: &ServerCertificates| s.found().unwrap_err()) as Box<dyn FnOnce(&ServerCertificates) -> String + Send>,
        Box::new(|s: &ServerCertificates| s.acme_state(&AcmeConfig::default(), 0).unwrap_err()),
        Box::new(move |s: &ServerCertificates| s.read_roots(&pipe).unwrap_err()),
    ] {
        let e = run(work);
        assert!(e.contains("regular file"), "{e}");
    }
    // Endless.
    for name in ["certificate.pem", "state.json"] {
        std::fs::remove_file(file(name)).unwrap();
        std::os::unix::fs::symlink("/dev/zero", file(name)).unwrap();
    }
    assert!(run(Box::new(|s| s.found().unwrap_err())).contains("regular file"));
    std::fs::remove_file(file("certificate.pem")).unwrap();
    std::fs::File::create(file("certificate.pem")).unwrap().set_len(1 << 40).unwrap();
    assert!(run(Box::new(|s| s.found().unwrap_err())).contains("too large"));
}
