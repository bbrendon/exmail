//! Timings of POP3 sessions on a mailbox of about 102,000 items (the first migrated mailbox), through a real socket:
//! `EXMAIL_BENCH_DIR=<dir> cargo test --release -p ex-pop --test bench_large -- --ignored --nocapture`.
//! The fixture (`ex_store::fixture`) is generated into `<dir>` once and reused; `EXMAIL_BENCH_SMALL=1` uses a small one.
//! Every line `BENCH <operation> <ms> rows=<item rows loaded by the store listing calls> bytes=<response bytes>`.

use ex_core::Config;
use ex_http::AppState;
use ex_pop::Mode;
use ex_store::ITEM_ROWS_LOADED;
use ex_store::fixture::{self, FixtureSpec};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};

struct Client {
    r: BufReader<tokio_rustls::client::TlsStream<TcpStream>>,
    bytes: usize,
}

impl Client {
    async fn line(&mut self) -> String {
        let mut s = String::new();
        let n = tokio::time::timeout(Duration::from_secs(120), self.r.read_line(&mut s)).await.expect("timeout").unwrap();
        assert!(n > 0, "connection closed");
        self.bytes += n;
        s.trim_end_matches(['\r', '\n']).to_owned()
    }

    async fn cmd(&mut self, c: &str) -> String {
        self.r.get_mut().write_all(format!("{c}\r\n").as_bytes()).await.unwrap();
        self.line().await
    }

    async fn multi(&mut self, c: &str) -> usize {
        let first = self.cmd(c).await;
        assert!(first.starts_with("+OK"), "{first}");
        let mut n = 0;
        while self.line().await != "." {
            n += 1;
        }
        n
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn bench_large_mailbox() {
    let dir = std::path::PathBuf::from(std::env::var("EXMAIL_BENCH_DIR").expect("EXMAIL_BENCH_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let spec = if std::env::var("EXMAIL_BENCH_SMALL").is_ok() { FixtureSpec::small() } else { FixtureSpec::full() };
    let t0 = Instant::now();
    let (store, fx) = fixture::build(&dir, &spec, &ex_auth::hash_password("secret")).await.unwrap();
    println!("BENCH fixture ready in {:?}", t0.elapsed());
    let config = Config::from_toml(&format!("hostname = \"mail.example.com\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir)).unwrap();
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = ck.cert.der().clone();
    let key = tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    let server_cfg = tokio_rustls::rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert.clone()], key).unwrap();
    let state = AppState { config: Arc::new(config), store, tls: Some(tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg))) };
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let connector = TlsConnector::from(Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()));
    let (_stop, stop_rx) = tokio::sync::watch::channel(false);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(ex_pop::serve_until(l, state, Mode::Implicit, stop_rx));

    for run in 0..3 {
        let s = TcpStream::connect(addr).await.unwrap();
        let tls = connector.connect(ServerName::try_from("localhost").unwrap(), s).await.unwrap();
        let mut c = Client { r: BufReader::new(tls), bytes: 0 };
        c.line().await;
        assert_eq!(c.cmd(&format!("USER {}", fx.address)).await, "+OK");
        ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
        let t0 = Instant::now();
        let r = c.cmd("PASS secret").await;
        assert!(r.starts_with("+OK"), "{r}");
        println!("BENCH POP login (maildrop load of the Inbox) run={run} {}ms rows={}", t0.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
        let t0 = Instant::now();
        println!("BENCH POP STAT run={run} {}ms ({})", t0.elapsed().as_millis(), c.cmd("STAT").await);
        for cmd in ["UIDL", "LIST"] {
            c.bytes = 0;
            let t0 = Instant::now();
            let n = c.multi(cmd).await;
            println!("BENCH POP {cmd} run={run} {}ms lines={n} bytes={}", t0.elapsed().as_millis(), c.bytes);
        }
        c.cmd("QUIT").await;
    }
}
