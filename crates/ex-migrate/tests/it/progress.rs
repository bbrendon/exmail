//! Progress output, stalled servers, `--synchronous`, interruption and resume. The CLI runs as a child process
//! against exmail's own EWS endpoint (slowed down where a run has to last a while).

use axum::{Router, extract::State};
use ex_core::Config;
use ex_http::AppState;
use ex_migrate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options},
    source::Source,
    transport::{AuthMode, Credentials, Transport, TransportConfig, TransportError},
};
use ex_store::{Durability, FolderRole, Store};
use std::{
    process::Stdio,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

const PW: &str = "s3cret";
const ADDR: &str = "alice@example.test";
const TARGET: &str = "alice@new.test";

struct Server {
    url: String,
    _dir: tempfile::TempDir,
}

/// Every request takes at least `delay`.
async fn start_source(delay: Duration, mails: usize) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n", dir.path())).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account(ADDR, "Alice Example", Some(&ex_auth::hash_password(PW))).await.unwrap();
    crate::grant_impersonation(&store, ADDR).await;
    let a = store.account_by_address(ADDR).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    for i in 0..mails {
        let m = format!("From: Bob <bob@remote.test>\r\nTo: alice@example.test\r\nSubject: mail {i}\r\nMessage-ID: <m{i}@remote.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\r\nbody {i}\r\n");
        store.append_message(a, inbox, m.as_bytes(), ex_store::Flags(0), &[], None).await.unwrap();
    }
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let app = Router::new()
        .fallback(|State(st): State<AppState>, req: axum::extract::Request| async move { ex_ews::handle(st, req).await })
        .layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| async move {
            tokio::time::sleep(delay).await;
            next.run(req).await
        }))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/EWS/Exchange.asmx", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { url, _dir: dir }
}

struct Dirs {
    root: tempfile::TempDir,
}

impl Dirs {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("pw"), format!("{PW}\n")).unwrap();
        Self { root }
    }
    fn data(&self) -> std::path::PathBuf {
        self.root.path().join("data")
    }
    fn cmd(&self, server: &Server, extra: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_exmail-migrate"));
        c.args(["--ews-url", &server.url, "--admin-user", ADDR, "--auth", "basic", "--admin-password-file"])
            .arg(self.root.path().join("pw"))
            .arg("--data-dir")
            .arg(self.data())
            .arg("--state-dir")
            .arg(self.root.path().join("state"))
            .args(["--mailbox", &format!("{ADDR}={TARGET}")])
            .arg("migrate")
            .args(extra)
            .env_remove("EXMAIL_CONFIG")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        c
    }
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run(mut c: Command) -> Out {
    let o = c.output().await.unwrap();
    Out { code: o.status.code(), stdout: String::from_utf8_lossy(&o.stdout).into(), stderr: String::from_utf8_lossy(&o.stderr).into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_progress_goes_to_stderr_and_stdout_is_the_same_without_it() {
    let server = start_source(Duration::from_millis(60), 30).await;
    let (a, b, q) = (Dirs::new(), Dirs::new(), Dirs::new());
    let plain = run(a.cmd(&server, &["--progress", "plain", "--progress-interval-ms", "100"])).await;
    let none = run(b.cmd(&server, &["--progress", "none"])).await;
    let quiet = run(q.cmd(&server, &["-q", "--progress", "plain", "--progress-interval-ms", "100"])).await;
    if std::env::var_os("SHOW_PROGRESS").is_some() {
        eprintln!("{}", plain.stderr);
    }
    assert_eq!(plain.code, Some(0), "{}\n{}", plain.stdout, plain.stderr);
    assert_eq!(none.code, Some(0), "{}", none.stderr);

    // stdout (the report and the summary) is byte for byte the same, with and without progress.
    let norm = |o: &Out, d: &Dirs| o.stdout.replace(d.root.path().to_str().unwrap(), "<root>");
    assert_eq!(norm(&plain, &a), norm(&none, &b));
    assert!(plain.stdout.contains("   result: ok\n") && plain.stdout.contains("\n1 mailbox(es): 1 ok, 0 with errors\n"), "{}", plain.stdout);
    assert!(!plain.stdout.contains("progress:"));

    // The phases before the first folder and the progress lines are on stderr.
    for phase in ["connecting to the source and signing in", "reading the folder hierarchy", "copying "] {
        assert!(plain.stderr.contains(phase), "missing phase {phase:?}:\n{}", plain.stderr);
    }
    let lines: Vec<&str> = plain.stderr.lines().filter(|l| l.starts_with("progress: ")).collect();
    assert!(!lines.is_empty(), "no progress line:\n{}", plain.stderr);
    let l = lines.iter().find(|l| l.contains("Inbox:")).unwrap_or_else(|| panic!("no Inbox progress line:\n{}", plain.stderr));
    assert!(l.contains("/30 items") && l.contains("MiB") && l.contains("items/s") && l.contains("all: "), "{l}");
    // The per-folder result line is still printed, as before.
    assert!(plain.stderr.contains("  Inbox: +30 ~0 -0 skipped 0 errors 0"), "{}", plain.stderr);

    // --progress none: no phases and no progress lines, result lines as before.
    assert!(!none.stderr.contains("progress:") && !none.stderr.contains("reading the folder hierarchy"), "{}", none.stderr);
    assert!(none.stderr.contains("  Inbox: +30 ~0 -0 skipped 0 errors 0"));
    // -q implies none.
    assert!(!quiet.stderr.contains("progress:") && !quiet.stderr.contains("reading the folder hierarchy"), "{}", quiet.stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn synchronous_overrides_the_configuration_for_this_run() {
    let server = start_source(Duration::ZERO, 2).await;
    // Default: full, with the hint.
    let d = Dirs::new();
    let o = run(d.cmd(&server, &["--progress", "none"])).await;
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.stderr.contains("store durability: full (from the configuration)"), "{}", o.stderr);
    assert!(o.stderr.contains("--synchronous normal is much faster"), "{}", o.stderr);

    // The override.
    let d = Dirs::new();
    let o = run(d.cmd(&server, &["--progress", "none", "--synchronous", "normal"])).await;
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.stderr.contains("store durability: normal (--synchronous)") && !o.stderr.contains("hint:"), "{}", o.stderr);
    assert_eq!(state_meta(&d, "run_durability").await.as_deref(), Some("normal"));

    // The configuration says normal, `--synchronous full` wins.
    let d = Dirs::new();
    let cfg = d.root.path().join("exmail.toml");
    std::fs::write(&cfg, format!("hostname = \"mail.new.test\"\ndomains = [\"new.test\"]\ndata_dir = {:?}\n[storage]\nsynchronous = \"normal\"\n", d.data())).unwrap();
    let mut c = d.cmd(&server, &["--progress", "none"]);
    c.arg("-c").arg(&cfg);
    let o = run(c).await;
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.stderr.contains("store durability: normal (from the configuration)"), "{}", o.stderr);
    assert_eq!(state_meta(&d, "run_durability").await.as_deref(), Some("normal"));
    let mut c = d.cmd(&server, &["--progress", "none", "--synchronous", "full"]);
    c.arg("-c").arg(&cfg);
    let o = run(c).await;
    assert!(o.stderr.contains("store durability: full (--synchronous)"), "{}", o.stderr);
    assert_eq!(state_meta(&d, "run_durability").await.as_deref(), Some("full"));
}

async fn state_meta(d: &Dirs, key: &str) -> Option<String> {
    use sqlx::{Connection, Row};
    let db = ex_migrate::migrate::mailbox_dir(&d.root.path().join("state"), ADDR).join("state.db");
    let mut c = sqlx::SqliteConnection::connect(&format!("sqlite://{}", db.display())).await.unwrap();
    sqlx::query("SELECT value FROM meta WHERE key = ?").bind(key).fetch_optional(&mut c).await.unwrap().map(|r| r.get(0))
}

#[tokio::test(flavor = "multi_thread")]
async fn sigint_stops_at_an_item_boundary_and_a_second_run_continues() {
    let server = start_source(Duration::from_millis(120), 60).await;
    let d = Dirs::new();
    let mut child = d.cmd(&server, &["--progress", "plain", "--progress-interval-ms", "100", "--sync-batch", "10"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let pid = child.id().unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap()).lines();
    // Wait until the Inbox is part-way, then interrupt.
    let mut stderr = String::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let line = tokio::time::timeout(Duration::from_secs(30), err.next_line()).await.expect("no output").unwrap().expect("exited early");
        stderr.push_str(&line);
        stderr.push('\n');
        if line.starts_with("progress: ") && line.contains("Inbox: ") && !line.contains("Inbox: 0/") && line.contains("/60 items") {
            break;
        }
        assert!(Instant::now() < deadline, "{stderr}");
    }
    assert!(std::process::Command::new("kill").args(["-INT", &pid.to_string()]).status().unwrap().success());
    while let Some(l) = err.next_line().await.unwrap() {
        stderr.push_str(&l);
        stderr.push('\n');
    }
    let mut stdout = String::new();
    out.read_to_string(&mut stdout).await.unwrap();
    let status = child.wait().await.unwrap();
    assert_eq!(status.code(), Some(130), "{stdout}\n{stderr}");
    assert!(stderr.contains("interrupt received"), "{stderr}");
    assert!(stdout.contains("INTERRUPTED") && stdout.contains("   result: interrupted") && stdout.contains("interrupted: stopped early"), "{stdout}");

    // Store and state agree: every state row has its item; fewer than all items are there.
    let target = Store::open(d.data()).await.unwrap();
    let a = target.account_by_address(TARGET).await.unwrap().unwrap().id;
    let inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    let n = target.items(a, inbox).await.unwrap().len();
    assert!(n > 0 && n < 60, "{n} of 60 copied");
    drop(target);
    assert_eq!(state_meta(&d, "run_open").await.as_deref(), Some("0"), "an interrupted run still ends in order");

    // Run again: continues, no duplicates, everything there.
    let o = run(d.cmd(&server, &["--progress", "none"])).await;
    assert_eq!(o.code, Some(0), "{}\n{}", o.stdout, o.stderr);
    let target = Store::open(d.data()).await.unwrap();
    assert_eq!(target.items(a, inbox).await.unwrap().len(), 60);
    let subjects: std::collections::HashSet<String> = target.items(a, inbox).await.unwrap().into_iter().map(|i| i.subject).collect();
    assert_eq!(subjects.len(), 60);
}

fn local_source(url: &str, timeout: Duration) -> Source {
    let t = Transport::new(TransportConfig { url: url.into(), auth: AuthMode::Basic, creds: Credentials { user: ADDR.into(), password: PW.into() }, insecure: true, ca_file: None, timeout }).unwrap();
    Source::new(EwsClient::new(Arc::new(t), Some(ADDR.into()), Throttle::default()))
}

/// A server that takes connections and, depending on `partial`, says nothing or stops in the middle of a response.
async fn stalling_server(partial: bool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (mut s, _) = listener.accept().await.unwrap();
            if partial {
                let mut buf = vec![0u8; 8192];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: 100000\r\n\r\n<xml").await;
            }
            held.push(s); // never answer, never close
        }
    });
    format!("{addr}")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_stops_sending_hits_the_timeout() {
    for (scheme, partial) in [("http", false), ("http", true), ("https", false)] {
        let addr = stalling_server(partial).await;
        let src = local_source(&format!("{scheme}://{addr}/EWS/Exchange.asmx"), Duration::from_secs(1));
        let t = Instant::now();
        let r = tokio::time::timeout(Duration::from_secs(30), src.distinguished_folders()).await.unwrap_or_else(|_| panic!("{scheme} partial={partial}: the request hung past the timeout"));
        let e = r.expect_err("no answer");
        assert!(e.to_string().contains("timed out"), "{scheme} partial={partial}: {e}");
        // Three attempts of one second each plus the pauses between them.
        assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
    }
    // The transport error itself.
    let addr = stalling_server(true).await;
    let t = Transport::new(TransportConfig { url: format!("http://{addr}/x"), auth: AuthMode::Basic, creds: Credentials { user: "u".into(), password: "p".into() }, insecure: false, ca_file: None, timeout: Duration::from_millis(500) }).unwrap();
    assert!(matches!(t.post(b"<x/>".to_vec()).await, Err(TransportError::Timeout)));
}

fn spec() -> MailboxSpec {
    MailboxSpec { source: ADDR.into(), target: TARGET.into(), password: Some("pw".into()), ..Default::default() }
}

async fn count_inbox(t: &Store) -> usize {
    let a = t.account_by_address(TARGET).await.unwrap().unwrap().id;
    let inbox = t.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
    t.items(a, inbox).await.unwrap().len()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_before_the_first_folder_changes_nothing_and_the_next_run_copies_everything() {
    let server = start_source(Duration::ZERO, 12).await;
    let src = local_source(&server.url, Duration::from_secs(30));
    let (state_dir, target_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let target = Store::open(target_dir.path()).await.unwrap();
    let opts = Options { state_dir: state_dir.path().to_path_buf(), quiet: true, ..Default::default() };
    opts.cancel.store(true, Ordering::Relaxed);
    let rep = Migrator::new(Some(target.clone()), opts).migrate_mailbox(&src, &spec()).await;
    assert!(rep.interrupted && !rep.ok() && rep.errors.is_empty(), "{:?}", rep.errors);
    assert_eq!(count_inbox(&target).await, 0);
    let rep = Migrator::new(Some(target.clone()), Options { state_dir: state_dir.path().to_path_buf(), quiet: true, ..Default::default() }).migrate_mailbox(&src, &spec()).await;
    assert!(rep.ok() && !rep.interrupted, "{:?}", rep.errors);
    assert_eq!(count_inbox(&target).await, 12);
}

#[tokio::test(flavor = "multi_thread")]
async fn state_ahead_of_a_store_that_lost_its_last_commits_is_repaired_after_a_normal_durability_run() {
    let server = start_source(Duration::ZERO, 8).await;
    let src = local_source(&server.url, Duration::from_secs(30));
    for durability in [Durability::Normal, Durability::Full] {
        let (state_dir, target_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let target = Store::open(target_dir.path()).await.unwrap();
        let mk = || Options { state_dir: state_dir.path().to_path_buf(), quiet: true, durability, ..Default::default() };
        assert!(Migrator::new(Some(target.clone()), mk()).migrate_mailbox(&src, &spec()).await.ok());
        assert_eq!(count_inbox(&target).await, 8);
        // The power failure: the store loses its last items, the state db (written back earlier) still lists them.
        let a = target.account_by_address(TARGET).await.unwrap().unwrap().id;
        let inbox = target.folder_by_role(a, FolderRole::Inbox).await.unwrap().id;
        for i in target.items(a, inbox).await.unwrap().into_iter().take(3) {
            target.purge_item(a, i.id).await.unwrap();
        }
        let rep = Migrator::new(Some(target.clone()), mk()).migrate_mailbox(&src, &spec()).await;
        assert!(rep.ok(), "{:?}", rep.errors);
        if durability == Durability::Normal {
            assert_eq!(count_inbox(&target).await, 8, "lost items are copied again");
            assert!(rep.warnings.iter().any(|w| w.contains("missing from the store")), "{:?}", rep.warnings);
        } else {
            // With full durability the state cannot be ahead, so a deletion on the target is the user's and stays.
            assert_eq!(count_inbox(&target).await, 5);
        }
    }
}
