//! The automatic certificate in the real server process, turned on and off by the command line, a process of its own. A CA that cannot
//! be reached is no reason to wait or to stop. The directory
//! is a closed port of this machine; no CA is contacted.

use std::{
    io::Read,
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn free() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

/// Ends the server when the test fails half way.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_server_runs_without_the_ca_and_stops_as_usual() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("exmail.toml");
    let (https, imap, responder, closed) = (free(), free(), free(), free());
    std::fs::write(
        &config,
        format!(
            "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {:?}\n[listen]\nhttps = \"{https}\"\nimap = \"{imap}\"\n",
            dir.path().join("data")
        ),
    )
    .unwrap();
    let server = Command::new(env!("CARGO_BIN_EXE_exmail")).arg("-c").arg(&config).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let mut server = Server(server.unwrap());
    let run = |args: &[&str]| {
        // With everything in the log, which goes to the standard output as well.
        let out = Command::new(env!("CARGO_BIN_EXE_exmail")).arg("-c").arg(&config).args(args).env("RUST_LOG", "trace").output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        if let Ok(key) = std::fs::read_to_string(dir.path().join("data/selfsigned.key")) {
            assert!(!text.contains("PRIVATE KEY") && !key.lines().filter(|l| l.len() > 20).any(|l| text.contains(l)), "{args:?}: {text}");
        }
        (out.status.success(), text)
    };
    let start = Instant::now();
    while TcpStream::connect(https).is_err() {
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    TcpStream::connect(responder).unwrap_err();
    let (_, before) = run(&["Get-ExchangeCertificate"]);
    assert!(before.contains("IMAP, IIS") && before.contains("rcgen"), "{before}");
    let (ok, said) = run(&["Set-AcmeConfig", "-AcceptTermsOfService", "$true", "-Enabled", "$true", "-DirectoryUrl", &format!("https://{closed}/directory"), "-HttpListen", &responder.to_string()]);
    assert!(ok, "{said}");
    let start = Instant::now();
    let failed = loop {
        let (ok, s) = run(&["Get-AcmeConfig"]);
        assert!(ok, "{s}");
        if s.contains(&format!("https://{closed}/directory:")) {
            break s;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{s}");
        std::thread::sleep(Duration::from_millis(300));
    };
    let value = |name: &str| failed.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.trim() == name)).map(|(_, v)| v.trim().to_owned());
    assert_eq!(value("RequestedDomains").unwrap(), "{mail.example.com, autodiscover.example.com}");
    assert_eq!((value("Status").unwrap().as_str(), value("CertificateExpires").unwrap().as_str(), value("FailedAttempts").unwrap().as_str()), ("Waiting", "", "1"), "{failed}");
    let (ok, refused) = run(&["New-ExchangeCertificate", "-Acme", "-Force"]);
    assert!(!ok && refused.contains("15 minutes"), "{refused}");
    // Failed, and still there.
    std::thread::sleep(Duration::from_secs(1));
    assert!(server.0.try_wait().unwrap().is_none(), "the server goes on");
    for a in [https, imap, responder] {
        TcpStream::connect(a).unwrap();
    }
    // Off: only the port for the challenges is closed.
    assert!(run(&["Set-AcmeConfig", "-Enabled", "$false"]).0);
    let start = Instant::now();
    while TcpStream::connect(responder).is_ok() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(200));
    }
    TcpStream::connect(imap).unwrap();
    let stop = Instant::now();
    assert!(Command::new("kill").arg(server.0.id().to_string()).status().unwrap().success());
    let end = server.0.wait().unwrap();
    let mut log = String::new();
    server.0.stdout.take().unwrap().read_to_string(&mut log).unwrap();
    assert!(end.success() && log.contains("ACME: no new certificate") && log.contains("stopped"), "{log}");
    assert!(stop.elapsed() < Duration::from_secs(10), "nothing of the ACME task holds up the shutdown: {log}");
}
