//! Timings of IMAP sessions on a mailbox of about 102,000 items (the first migrated mailbox), through a real socket:
//! `EXMAIL_BENCH_DIR=<dir> cargo test --release -p ex-imap --test bench_large -- --ignored --nocapture`.
//! The fixture (`ex_store::fixture`) is generated into `<dir>` once and reused; `EXMAIL_BENCH_SMALL=1` uses a small one.
//! Every line `BENCH <operation> <ms> rows=<item rows loaded by the store listing calls> bytes=<response bytes>`.

use ex_core::Config;
use ex_http::AppState;
use ex_imap::Mode;
use ex_store::fixture::{self, FixtureSpec};
use ex_store::ITEM_ROWS_LOADED;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};

struct Client {
    r: BufReader<tokio_rustls::client::TlsStream<TcpStream>>,
    n: u32,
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

    /// Sends a command; returns the lines of the response up to the tagged completion (literals skipped).
    async fn cmd(&mut self, c: &str) -> Vec<String> {
        self.n += 1;
        let tag = format!("a{}", self.n);
        self.r.get_mut().write_all(format!("{tag} {c}\r\n").as_bytes()).await.unwrap();
        self.until(&tag).await
    }

    async fn until(&mut self, tag: &str) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let l = self.line().await;
            let mut cur = l.clone();
            while let Some(n) = literal_len(&cur) {
                let mut buf = vec![0u8; n];
                self.r.read_exact(&mut buf).await.unwrap();
                self.bytes += n;
                cur = self.line().await;
            }
            let done = l.starts_with(&format!("{tag} "));
            out.push(l);
            if done {
                return out;
            }
        }
    }
}

fn literal_len(l: &str) -> Option<usize> {
    let l = l.strip_suffix('}')?;
    let open = l.rfind('{')?;
    l[open + 1..].parse().ok()
}

async fn timed(c: &mut Client, label: &str, cmd: &str) -> Vec<String> {
    let mut best = u128::MAX;
    let mut out = Vec::new();
    for run in 0..3 {
        ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
        c.bytes = 0;
        let t = Instant::now();
        out = c.cmd(cmd).await;
        let ms = t.elapsed().as_millis();
        assert!(out.last().unwrap().contains(" OK"), "{label}: {:?}", out.last());
        if run == 0 {
            println!("BENCH {label} first={ms}ms rows={} bytes={}", ITEM_ROWS_LOADED.load(Ordering::Relaxed), c.bytes);
        }
        best = best.min(ms);
    }
    println!("BENCH {label} best={best}ms rows={} bytes={}", ITEM_ROWS_LOADED.load(Ordering::Relaxed), c.bytes);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn bench_large_mailbox() {
    let dir = std::path::PathBuf::from(std::env::var("EXMAIL_BENCH_DIR").expect("EXMAIL_BENCH_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    let spec = if std::env::var("EXMAIL_BENCH_SMALL").is_ok() { FixtureSpec::small() } else { FixtureSpec::full() };
    let t = Instant::now();
    let (store, fx) = fixture::build(&dir, &spec, &ex_auth::hash_password("secret")).await.unwrap();
    println!("BENCH fixture ready in {:?}", t.elapsed());

    let config = Config::from_toml(&format!("hostname = \"mail.example.com\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir)).unwrap();
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = ck.cert.der().clone();
    let key = tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    let server_cfg = tokio_rustls::rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert.clone()], key).unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: Some(tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg))) };
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let connector = TlsConnector::from(Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()));
    let (_stop, stop_rx) = tokio::sync::watch::channel(false);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(ex_imap::serve_until(l, state, Mode::Implicit, stop_rx));

    let connect = || async {
        let s = TcpStream::connect(addr).await.unwrap();
        let tls = connector.connect(ServerName::try_from("localhost").unwrap(), s).await.unwrap();
        let mut c = Client { r: BufReader::new(tls), n: 0, bytes: 0 };
        c.line().await;
        c
    };
    let mut c = connect().await;
    let t = Instant::now();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    let out = c.cmd(&format!("LOGIN {} secret", fx.address)).await;
    assert!(out.last().unwrap().contains(" OK"), "{out:?}");
    println!("BENCH LOGIN {}ms", t.elapsed().as_millis());
    let list = timed(&mut c, "LIST \"\" *", "LIST \"\" *").await;
    let names: Vec<String> = list.iter().filter_map(|l| l.strip_prefix("* LIST ")).filter_map(|l| l.split_once("\"/\" ").map(|(_, n)| n.trim_matches('"').to_owned())).collect();
    let t = Instant::now();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    for n in &names {
        let out = c.cmd(&format!("STATUS \"{n}\" (MESSAGES UNSEEN UIDNEXT RECENT)")).await;
        assert!(out.last().unwrap().contains(" OK"), "{out:?}");
    }
    println!("BENCH STATUS x{} (all folders) {}ms rows={}", names.len(), t.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
    timed(&mut c, "STATUS INBOX (46,404)", "STATUS INBOX (MESSAGES UNSEEN UIDNEXT RECENT)").await;
    timed(&mut c, "STATUS Calendar (13,900)", "STATUS Calendar (MESSAGES UNSEEN UIDNEXT)").await;

    let sel = timed(&mut c, "SELECT INBOX", "SELECT INBOX").await;
    let exists: u32 = sel.iter().find_map(|l| l.strip_prefix("* ")?.strip_suffix(" EXISTS")?.parse().ok()).unwrap();
    println!("BENCH INBOX EXISTS {exists}");
    timed(&mut c, "FETCH last 50 (FLAGS ENVELOPE)", &format!("FETCH {}:* (FLAGS ENVELOPE)", exists - 49)).await;
    timed(&mut c, "FETCH last 50 (UID FLAGS RFC822.SIZE INTERNALDATE)", &format!("FETCH {}:* (UID FLAGS RFC822.SIZE INTERNALDATE)", exists - 49)).await;
    timed(&mut c, "UID FETCH 1:* (FLAGS)", "UID FETCH 1:* (FLAGS)").await;
    timed(&mut c, "UID FETCH 1:* (UID FLAGS RFC822.SIZE INTERNALDATE)", "UID FETCH 1:* (UID FLAGS RFC822.SIZE INTERNALDATE)").await;
    timed(&mut c, "UID SEARCH UNSEEN", "UID SEARCH UNSEEN").await;
    timed(&mut c, "UID SEARCH SINCE 1-Nov-2026", "UID SEARCH SINCE 1-Nov-2026").await;
    timed(&mut c, "UID SEARCH ALL", "UID SEARCH ALL").await;
    timed(&mut c, "UID SEARCH FLAGGED", "UID SEARCH FLAGGED").await;
    timed(&mut c, "UID SEARCH SUBJECT \"Invoice\"", "UID SEARCH SUBJECT \"Invoice\"").await;
    timed(&mut c, "NOOP (nothing changed)", "NOOP").await;

    // Another client changes ten messages while this one idles / does NOOP.
    let some: Vec<i64> = store.items_page_by_received(fx.account_id, fx.inbox, true, true, 0, 10).await.unwrap().into_iter().map(|i| i.id).collect();
    for id in &some {
        store.set_flags(fx.account_id, *id, ex_store::Flags::SEEN.with(ex_store::Flags::FLAGGED), None).await.unwrap();
    }
    timed_once(&mut c, "NOOP (10 flag changes)", "NOOP").await;
    // IDLE: setup, one change, DONE.
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    c.bytes = 0;
    let t = Instant::now();
    c.n += 1;
    let tag = format!("a{}", c.n);
    c.r.get_mut().write_all(format!("{tag} IDLE\r\n").as_bytes()).await.unwrap();
    let l = c.line().await;
    assert!(l.starts_with("+ "), "{l}");
    println!("BENCH IDLE setup {}ms rows={}", t.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
    let t = Instant::now();
    store.set_flags(fx.account_id, some[0], ex_store::Flags::default(), None).await.unwrap();
    let l = c.line().await;
    println!("BENCH IDLE one change notified in {}ms rows={} ({l})", t.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
    c.r.get_mut().write_all(b"DONE\r\n").await.unwrap();
    c.until(&tag).await;
    let mut cs = connect().await;
    let out = cs.cmd(&format!("LOGIN {} secret", fx.address)).await;
    assert!(out.last().unwrap().contains(" OK"), "{out:?}");
    timed(&mut cs, "SELECT Sent Items", "SELECT \"Sent Items\"").await;
    timed(&mut cs, "SELECT Calendar (13,900 items, no MIME)", "SELECT Calendar").await;
    timed(&mut cs, "SELECT INBOX (second session)", "SELECT INBOX").await;
    timed(&mut cs, "EXAMINE INBOX", "EXAMINE INBOX").await;
    // A client that selects every folder in turn (some do after login).
    let t = Instant::now();
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    for n in &names {
        let out = cs.cmd(&format!("EXAMINE \"{n}\"")).await;
        assert!(out.last().unwrap().contains(" OK"), "{out:?}");
    }
    println!("BENCH EXAMINE x{} (all folders) {}ms rows={}", names.len(), t.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed));
}

async fn timed_once(c: &mut Client, label: &str, cmd: &str) {
    ITEM_ROWS_LOADED.store(0, Ordering::Relaxed);
    c.bytes = 0;
    let t = Instant::now();
    let out = c.cmd(cmd).await;
    println!("BENCH {label} {}ms rows={} bytes={} lines={}", t.elapsed().as_millis(), ITEM_ROWS_LOADED.load(Ordering::Relaxed), c.bytes, out.len());
}
