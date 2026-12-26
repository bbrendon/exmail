//! A cmdlet run from the command line must not keep stdout locked while it works: the log is written to stdout too,
//! and SQLite statements are logged from the connection's own thread, so that thread and the cmdlet would wait for
//! each other for ever. In the field this needed a statement slower than one second (a loaded machine, or another
//! process holding the write lock); `RUST_LOG=sqlx=debug` logs every statement and makes it certain.

use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Runs the server binary's command line; panics if it has not ended within the limit.
fn run(config: &Path, args: &[&str]) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_exmail"))
        .arg("-c")
        .arg(config)
        .args(args)
        .env("RUST_LOG", "warn,sqlx=debug")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Drained while the process runs, so a full pipe cannot stop it.
    let mut pipe = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        pipe.read_to_end(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    });
    // Far above what the command needs on a loaded machine; a deadlock never ends.
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("`exmail {}` hung", args.join(" "));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    (status.success(), reader.join().unwrap())
}

#[test]
fn cmdlets_end_when_other_threads_log_while_they_run() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("exmail.toml");
    std::fs::write(
        &config,
        format!("hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n", dir.path().join("data").display()),
    )
    .unwrap();

    let (ok, out) = run(&config, &["New-DistributionGroup", "-Name", "team"]);
    assert!(ok, "{out}");
    let (ok, out) = run(&config, &["Get-DistributionGroup", "-Identity", "team"]);
    assert!(ok && out.contains("team"), "{out}");
}
