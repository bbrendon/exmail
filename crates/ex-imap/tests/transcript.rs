//! A long, seeded IMAP session on a generated mailbox, recorded as a transcript: SELECT, FETCH, SEARCH, STORE, EXPUNGE,
//! COPY/MOVE, APPEND and the notifications another connection's changes cause (NOOP, IDLE). The transcript has
//! nothing that depends on the run (UIDVALIDITY is masked), so the same test compiled from two commits gives
//! transcripts that must be equal: `EXMAIL_TRANSCRIPT=<file> cargo test -p ex-imap --test transcript`, then `cmp`.

use ex_core::Config;
use ex_http::AppState;
use ex_imap::Mode;
use ex_store::NewItem;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

struct Client {
    r: BufReader<tokio_rustls::client::TlsStream<TcpStream>>,
    n: u32,
    name: &'static str,
}

/// The number of messages a SELECT answered with.
fn exists(answer: &str) -> usize {
    answer.lines().find_map(|l| l.strip_prefix("* ")?.strip_suffix(" EXISTS")?.parse().ok()).unwrap_or(0)
}

fn literal_len(l: &str) -> Option<usize> {
    let l = l.strip_suffix('}')?;
    let open = l.rfind('{')?;
    l[open + 1..].parse().ok()
}

impl Client {
    async fn line(&mut self) -> String {
        let mut s = String::new();
        let n = tokio::time::timeout(Duration::from_secs(60), self.r.read_line(&mut s)).await.expect("timeout").unwrap_or(0);
        if n == 0 {
            return "<connection closed>".to_owned();
        }
        s.trim_end_matches(['\r', '\n']).to_owned()
    }

    async fn send(&mut self, c: &str) -> String {
        self.n += 1;
        let tag = format!("{}{}", self.name, self.n);
        self.r.get_mut().write_all(format!("{tag} {c}\r\n").as_bytes()).await.unwrap();
        tag
    }

    /// The lines (literals inline) up to the tagged answer.
    async fn until(&mut self, tag: &str, out: &mut String) {
        loop {
            let l = self.line().await;
            if l == "<connection closed>" {
                let tail: String = out.chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect();
                panic!("the server closed the connection; the transcript ends:\n{tail}");
            }
            let mut cur = l.clone();
            let _ = writeln!(out, "{}", mask(&l));
            while let Some(n) = literal_len(&cur) {
                let mut buf = vec![0u8; n];
                self.r.read_exact(&mut buf).await.unwrap();
                let _ = writeln!(out, "<<{}>>", String::from_utf8_lossy(&buf));
                cur = self.line().await;
                let _ = writeln!(out, "{}", mask(&cur));
            }
            if l.starts_with(&format!("{tag} ")) {
                return;
            }
        }
    }

    /// Runs a command; returns the text of its answer (also added to the transcript).
    async fn cmd(&mut self, c: &str, out: &mut String) -> String {
        let at = out.len();
        let _ = writeln!(out, "{}> {c}", self.name);
        let tag = self.send(c).await;
        self.until(&tag, out).await;
        out[at..].to_owned()
    }

    /// Lines that arrive without a command, until the connection is quiet.
    async fn quiet(&mut self, out: &mut String) {
        while let Ok(Ok(l)) = tokio::time::timeout(Duration::from_millis(400), async {
            let mut s = String::new();
            self.r.read_line(&mut s).await.map(|_| s)
        })
        .await
        {
            if l.is_empty() {
                break;
            }
            let _ = writeln!(out, "{} ~ {}", self.name, mask(l.trim_end()));
        }
    }
}

fn mask(l: &str) -> String {
    // Items made when the test runs (the appointments) have the time of the run as their delivery time.
    if let Some(i) = l.find("INTERNALDATE \"08-Dec-") {
        let rest = &l[i + 14..];
        if let Some(end) = rest.find('"') {
            return format!("{}INTERNALDATE \"#\"{}", &l[..i], &rest[end + 1..]);
        }
    }
    for key in ["COPYUID ", "APPENDUID "] {
        if let Some(i) = l.find(key) {
            let rest = &l[i + key.len()..];
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            return format!("{}{key}#{}", &l[..i], &rest[end..]);
        }
    }
    match l.find("UIDVALIDITY ") {
        Some(i) => {
            let rest = &l[i + 12..];
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            format!("{}UIDVALIDITY #{}", &l[..i], &rest[end..])
        }
        None => l.to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_session_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let store = ex_store::Store::open(dir.path()).await.unwrap();
    let acct = store.create_account("perf@example.test", "Perf User", Some(&ex_auth::hash_password("secret"))).await.unwrap();
    struct Fx {
        address: String,
    }
    let inbox = store.folder_by_role(acct.id, ex_store::FolderRole::Inbox).await.unwrap().id;
    let sent = store.folder_by_role(acct.id, ex_store::FolderRole::SentItems).await.unwrap().id;
    let deleted = store.folder_by_role(acct.id, ex_store::FolderRole::DeletedItems).await.unwrap().id;
    let calendar = store.folder_by_role(acct.id, ex_store::FolderRole::Calendar).await.unwrap().id;
    let fx = Fx { address: "perf@example.test".into() };
    // The mailbox is made one message at a time, so that UIDs and contents are the same in every run.
    let mut g = Rng(0x5eed_1234_abcd_0001);
    let topics = ["Quarterly budget review", "Invoice 40213 overdue", "Project Falcon status", "Lunch on Friday?", "Contract renewal", "Server maintenance window"];
    let people = ["alice@example.com", "bob@example.net", "carol@example.org", "dave@contoso.test"];
    for (folder, count) in [(inbox, 240usize), (sent, 40), (deleted, 30)] {
        for k in 0..count {
            let topic = topics[g.below(topics.len())];
            let from = people[g.below(people.len())];
            let at = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 11, 1 + g.below(28) as u32, g.below(24) as u32, g.below(60) as u32, g.below(60) as u32).unwrap();
            let sent_at = at - chrono::Duration::minutes(g.below(90) as i64);
            let mut body = String::new();
            for l in 0..1 + g.below(30) {
                body.push_str(&format!("line {l} of {topic}: please find the budget and timeline attached\r\n"));
            }
            let raw = if g.below(12) == 0 {
                format!(
                    "From: {from}\r\nTo: perf@example.test\r\nCc: team@example.test\r\nSubject: RE: {topic} {k}\r\nMessage-ID: <m{k}.{}@example.test>\r\nReferences: <c{}.@example.test>\r\nDate: {}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"BB\"\r\n\r\n--BB\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--BB\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--BB--\r\n",
                    folder,
                    k % 7,
                    sent_at.format("%a, %d %b %Y %H:%M:%S +0000"),
                    "QUJD".repeat(2000 + g.below(500))
                )
            } else {
                format!("From: {from}\r\nTo: perf@example.test\r\nSubject: {topic} {k}\r\nMessage-ID: <m{k}.{folder}@example.test>\r\nDate: {}\r\n\r\n{body}\r\n", sent_at.format("%a, %d %b %Y %H:%M:%S +0000"))
            };
            let mut flags = ex_store::Flags::default();
            if g.below(10) < 6 {
                flags = flags.with(ex_store::Flags::SEEN);
            }
            if g.below(20) == 0 {
                flags = flags.with(ex_store::Flags::FLAGGED);
            }
            if g.below(15) == 0 {
                flags = flags.with(ex_store::Flags::ANSWERED);
            }
            let keywords = if g.below(25) == 0 { vec!["Blue".to_owned()] } else { Vec::new() };
            store.append_message(acct.id, folder, raw.as_bytes(), flags, &keywords, Some(at)).await.unwrap();
        }
    }
    // Items without MIME: appointments (delivery time of the run, masked below), a note and a task.
    for k in 0..10 {
        let props = serde_json::json!({ "start": "2026-12-01T10:00:00+00:00", "end": "2026-12-01T11:00:00+00:00", "location": format!("Room {k}"), "body": "agenda" });
        store.create_item(acct.id, calendar, NewItem { item_class: "IPM.Appointment".into(), subject: format!("Meeting {k}"), props, flags: ex_store::Flags::default(), keywords: Vec::new() }).await.unwrap();
    }
    for (class, subject) in [("IPM.StickyNote", "A note"), ("IPM.Task", "A task")] {
        store.create_item(acct.id, inbox, NewItem { item_class: class.into(), subject: subject.into(), props: serde_json::json!({}), flags: ex_store::Flags::default(), keywords: Vec::new() }).await.unwrap();
    }
    // One message appended the way an IMAP client does (INTERNALDATE kept in UTC).
    let raw: &[u8] = b"From: Zed <zed@example.test>\r\nTo: perf@example.test\r\nSubject: Appended by IMAP\r\nMessage-ID: <imap-appended@example.test>\r\nDate: Mon, 30 Nov 2026 08:00:00 +0000\r\n\r\nappended body\r\n";
    store.append_imap_message(acct.id, inbox, raw, ex_store::Flags::default(), &["Blue".to_owned()], chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 11, 28, 9, 30, 0).unwrap()).await.unwrap();

    let config = Config::from_toml(&format!("hostname = \"mail.example.com\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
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
    let connect = |name: &'static str| {
        let connector = connector.clone();
        async move {
            let s = TcpStream::connect(addr).await.unwrap();
            let tls = connector.connect(ServerName::try_from("localhost").unwrap(), s).await.unwrap();
            let mut c = Client { r: BufReader::new(tls), n: 0, name };
            c.line().await;
            c
        }
    };

    let mut out = String::new();
    let mut a = connect("a").await;
    let mut b = connect("b").await;
    for c in [&mut a, &mut b] {
        c.cmd(&format!("LOGIN {} secret", fx.address), &mut out).await;
    }
    a.cmd("CREATE \"Work\"", &mut out).await;
    a.cmd("LIST \"\" *", &mut out).await;
    for f in ["INBOX", "Sent Items", "Calendar", "Work", "Deleted Items"] {
        a.cmd(&format!("STATUS \"{f}\" (MESSAGES UNSEEN UIDNEXT RECENT)"), &mut out).await;
    }
    let mut r = Rng(0xfeed_beef_1234_5678);
    let searches = [
        "UNSEEN", "SEEN", "FLAGGED", "UNFLAGGED", "ANSWERED", "DELETED", "ALL", "RECENT", "NEW", "OLD", "SINCE 1-Nov-2026", "BEFORE 1-Jan-2025", "ON 1-Dec-2026",
        "SENTSINCE 1-Jan-2026", "SENTBEFORE 1-Jan-2023", "SUBJECT \"Invoice\"", "SUBJECT RE:", "FROM \"alice\"", "TO \"perf\"", "LARGER 20000", "SMALLER 1500",
        "KEYWORD Blue", "UNKEYWORD Blue", "BODY \"budget\"", "TEXT \"timeline\"", "HEADER References \"c1.\"", "UID 5:50", "OR SEEN FLAGGED", "NOT SEEN", "1:20 UNSEEN",
        "SUBJECT \"Quarterly\" UNSEEN SINCE 1-Jan-2020", "OR FROM \"bob\" TO \"carol\"", "LARGER 100 SMALLER 40000 SEEN",
    ];
    let fetches = [
        "(FLAGS)", "(UID FLAGS RFC822.SIZE INTERNALDATE)", "(ENVELOPE)", "(BODYSTRUCTURE)", "(BODY[HEADER.FIELDS (SUBJECT FROM)])", "(BODY.PEEK[TEXT]<0.120>)", "(RFC822.SIZE)",
        "(UID INTERNALDATE FLAGS ENVELOPE)", "(BODY.PEEK[1])", "(RFC822.HEADER)",
    ];
    for f in ["INBOX", "Sent Items", "Calendar", "Deleted Items"] {
        let sel = a.cmd(&format!("SELECT \"{f}\""), &mut out).await;
        let have = exists(&sel).max(1);
        a.cmd("FETCH 1:* (FLAGS)", &mut out).await;
        a.cmd("UID FETCH 1:* (UID FLAGS RFC822.SIZE INTERNALDATE)", &mut out).await;
        for _ in 0..14 {
            let lo = 1 + r.below(have);
            let hi = (lo + 1 + r.below(10)).min(have);
            let set = ["1", "1:*", "1:2,3", "1:1"][r.below(4)];
            match r.below(6) {
                0 | 1 => a.cmd(&format!("SEARCH {}", searches[r.below(searches.len())]), &mut out).await,
                2 => a.cmd(&format!("UID SEARCH {}", searches[r.below(searches.len())]), &mut out).await,
                3 => a.cmd(&format!("FETCH {lo}:{hi} {}", fetches[r.below(fetches.len())]), &mut out).await,
                4 => a.cmd(&format!("UID FETCH {lo}:{} {}", lo + (hi - lo) * 3, fetches[r.below(fetches.len())]), &mut out).await,
                _ => a.cmd(&format!("FETCH {set} (FLAGS UID)"), &mut out).await,
            };
        }
        a.cmd("CLOSE", &mut out).await;
    }

    // Changes: a connection selects the Inbox read-write, the other one changes things.
    a.cmd("SELECT INBOX", &mut out).await;
    b.cmd("SELECT INBOX", &mut out).await;
    for round in 0..14 {
        match r.below(7) {
            0 => b.cmd(&format!("STORE {} +FLAGS (\\Seen \\Flagged)", 1 + r.below(200)), &mut out).await,
            1 => b.cmd(&format!("UID STORE {}:{} -FLAGS (\\Seen)", 1 + r.below(100), 100 + r.below(100)), &mut out).await,
            2 => {
                b.cmd(&format!("STORE {}:{} +FLAGS (\\Deleted)", 1 + r.below(50), 50 + r.below(10)), &mut out).await;
                b.cmd("EXPUNGE", &mut out).await
            }
            3 => b.cmd(&format!("APPEND INBOX (\\Seen) \"05-Dec-2026 10:00:00 +0100\" {{{}}}\r\n{}", raw.len(), String::from_utf8_lossy(raw)), &mut out).await,
            4 => b.cmd(&format!("COPY {} \"Work\"", 1 + r.below(100)), &mut out).await,
            5 => b.cmd(&format!("STORE {} +FLAGS (Blue)", 1 + r.below(100)), &mut out).await,
            _ => {
                b.cmd(&format!("STORE {} +FLAGS (\\Deleted)", 1 + r.below(100)), &mut out).await;
                b.cmd("UID EXPUNGE 1:300", &mut out).await
            }
        };
        if round % 2 == 0 {
            a.cmd("NOOP", &mut out).await;
        } else {
            let tag = a.send("IDLE").await;
            let _ = writeln!(out, "a> IDLE");
            let l = a.line().await;
            let _ = writeln!(out, "{l}");
            a.quiet(&mut out).await;
            a.r.get_mut().write_all(b"DONE\r\n").await.unwrap();
            a.until(&tag, &mut out).await;
        }
        a.cmd("FETCH 1:* (FLAGS)", &mut out).await;
        a.cmd(&format!("SEARCH {}", searches[r.below(searches.len())]), &mut out).await;
        if round % 3 == 0 {
            a.cmd(&format!("STORE {}:{} +FLAGS (\\Answered)", 1 + r.below(20), 20 + r.below(20)), &mut out).await;
            a.cmd(&format!("FETCH {} (BODY[TEXT])", 1 + r.below(20)), &mut out).await;
            a.cmd(&format!("MOVE {}:{} \"Work\"", 1 + r.below(20), 20 + r.below(5)), &mut out).await;
        }
        b.cmd("NOOP", &mut out).await;
    }
    a.cmd("EXAMINE INBOX", &mut out).await;
    a.cmd("UID FETCH 1:* (UID FLAGS)", &mut out).await;
    a.cmd("LOGOUT", &mut out).await;
    if let Ok(path) = std::env::var("EXMAIL_TRANSCRIPT") {
        std::fs::write(path, &out).unwrap();
    }
    assert!(out.len() > 100_000, "a transcript of {} bytes", out.len());
}
