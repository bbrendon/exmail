//! The SMTP receive and send protocol logs (`RECV` / `SEND` files) of sessions over real sockets.

use super::*;
use base64::Engine;
use ex_directory::transport::protocollog::{self, Kind, Role};
use ex_directory::transport::{AddressSpace, AuthMechanism, SendConnector, connector};

fn b64(s: impl AsRef<[u8]>) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

fn shell_env(e: &Env) -> ex_directory::shell::Env {
    ex_directory::shell::Env {
        hostname: e.state.config.hostname.clone(),
        domains: e.state.config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}

async fn shell(e: &Env, line: &[&str]) -> String {
    let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &shell_env(e), &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
    String::from_utf8(out).unwrap()
}

/// One parsed row of a protocol log.
#[derive(Debug, Clone)]
struct Row {
    connector: String,
    session: String,
    seq: u32,
    local: String,
    remote: String,
    event: String,
    data: String,
    context: String,
}

impl Row {
    /// What the row says: the data, else the context.
    fn text(&self) -> &str {
        if self.data.is_empty() { &self.context } else { &self.data }
    }
}

/// Splits one CSV record (`Utf8Csv`: quotes double up inside a quoted field).
fn csv(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                cur.push('"');
                it.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// The text of every log file of the directory, oldest first, and their names.
fn files(e: &Env, role: Role, kind: Kind) -> Vec<(String, Vec<u8>)> {
    crate::protolog::flush_all(&e.state);
    let dir = protocollog::default_dir(&e.state.config.data_dir, role, kind);
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .map(|d| d.filter_map(Result::ok).map(|f| (f.file_name().to_string_lossy().into_owned(), std::fs::read(f.path()).unwrap())).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn rows_of(e: &Env, role: Role, kind: Kind) -> Vec<Row> {
    let mut out = Vec::new();
    for (_, bytes) in files(e, role, kind) {
        let text = String::from_utf8(bytes).unwrap();
        for l in text.trim_start_matches('\u{feff}').split("\r\n").filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let f = csv(l);
            assert_eq!(f.len(), 9, "{l}");
            out.push(Row {
                connector: f[1].clone(),
                session: f[2].clone(),
                seq: f[3].parse().unwrap(),
                local: f[4].clone(),
                remote: f[5].clone(),
                event: f[6].clone(),
                data: f[7].clone(),
                context: f[8].clone(),
            });
        }
    }
    out
}

/// The whole text of the log files.
fn raw_log(e: &Env, role: Role, kind: Kind) -> String {
    let log: String = files(e, role, kind).into_iter().map(|(_, b)| String::from_utf8(b).unwrap()).collect();
    if std::env::var_os("EX_DUMP_PROTOCOL_LOG").is_some() {
        eprintln!("{log}");
    }
    log
}

/// The data rows as `(event, text)` of the sessions in the log.
fn events(rows: &[Row]) -> Vec<(String, String)> {
    rows.iter().map(|r| (r.event.clone(), r.text().to_owned())).collect()
}

/// Asserts that the wanted `(event, text prefix)` pairs occur in this order (other rows may be in between).
fn in_order(rows: &[Row], wanted: &[(&str, &str)]) {
    let ev = events(rows);
    let mut at = 0;
    for (e, t) in wanted {
        match ev[at..].iter().position(|(re, rt)| re == e && rt.starts_with(t)) {
            Some(p) => at += p + 1,
            None => panic!("no `{e}` row starting {t:?} after row {at}; rows:\n{}", ev.iter().map(|(a, b)| format!("{a} {b}")).collect::<Vec<_>>().join("\n")),
        }
    }
}

async fn ended(e: &Env, role: Role, kind: Kind) {
    wait_for("the disconnect row", || rows_of(e, role, kind).iter().any(|r| r.event == "-")).await;
}

#[tokio::test]
async fn a_receive_session_is_logged_row_by_row_like_exchange() {
    let e = env().await;
    // The Default Frontend connector logs at Verbose from the start.
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    assert_eq!(c.reply().await.0, 220);
    c.expect("EHLO client.example.test", 250).await;
    c.starttls().await;
    c.expect("EHLO client.example.test", 250).await;
    c.expect("MAIL FROM:<sender@remote.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: sender@remote.test\r\nTo: bob@example.test\r\nSubject: logged, \"quoted\"\r\n\r\nthe body is never logged\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    c.expect("QUIT", 221).await;
    ended(&e, Role::FrontEnd, Kind::Receive).await;

    let rows = rows_of(&e, Role::FrontEnd, Kind::Receive);
    assert!(rows.iter().all(|r| r.session == rows[0].session && r.session.len() == 16 && r.session.chars().all(|c| c.is_ascii_hexdigit())));
    let seqs: Vec<u32> = rows.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, (0..rows.len() as u32).collect::<Vec<_>>(), "sequence numbers count up from 0");
    assert_eq!(rows[0].connector, "MAIL\\Default Frontend MAIL");
    assert_eq!((rows[0].event.as_str(), rows[0].data.as_str(), rows[0].context.as_str()), ("+", "", ""));
    assert!(rows[0].local.starts_with("127.0.0.1:") && rows[0].remote.starts_with("127.0.0.1:"), "{:?}", rows[0]);
    assert_eq!(rows[0].local, addr.to_string());
    in_order(
        &rows,
        &[
            ("+", ""),
            (">", "220 mail.example.test Microsoft ESMTP MAIL Service ready at "),
            ("<", "EHLO client.example.test"),
            // A reply of several lines is one row: code, an empty enhanced status, the lines joined by blanks.
            (">", "250  mail.example.test Hello [127.0.0.1] SIZE 37748736 PIPELINING DSN ENHANCEDSTATUSCODES STARTTLS X-ANONYMOUSTLS"),
            ("<", "STARTTLS"),
            (">", "220 2.0.0 SMTP server ready"),
            ("*", "TLS protocol SP_PROT_TLS1_"),
            ("<", "EHLO client.example.test"),
            ("*", "Client certificate chain validation status: 'EmptyCertificate'"),
            ("*", "TlsDomainCapabilities='None'; Status='NoRemoteCertificate'"),
            (">", "250  mail.example.test Hello [127.0.0.1] SIZE 37748736 PIPELINING DSN ENHANCEDSTATUSCODES"),
            ("<", "MAIL FROM:<sender@remote.test>"),
            ("*", &format!("{};", rows[0].session)),
            (">", "250 2.1.0 Sender OK"),
            ("<", "RCPT TO:<bob@example.test>"),
            (">", "250 2.1.5 Recipient OK"),
            ("<", "DATA"),
            (">", "354 Start mail input; end with <CRLF>.<CRLF>"),
            (">", "250 "),
            ("<", "QUIT"),
            (">", "221 2.0.0 Service closing transmission channel"),
            ("-", "Local"),
        ],
    );
    let msg = rows.iter().find(|r| r.context == "receiving message").unwrap();
    assert!(msg.data.starts_with(&format!("{};20", rows[0].session)) && msg.data.ends_with(";1"), "{msg:?}");
    // The message itself is not logged, and the file starts the way Exchange's do: a UTF-8 BOM, then the `#` header.
    let log = raw_log(&e, Role::FrontEnd, Kind::Receive);
    assert!(!log.contains("the body is never logged") && !log.contains("Subject"));
    let (name, bytes) = &files(&e, Role::FrontEnd, Kind::Receive)[0];
    let hour = chrono::Utc::now().format("%Y%m%d%H").to_string();
    assert!(name.starts_with("RECV") && name.ends_with("-1.LOG") && name.len() == "RECV2026121423-1.LOG".len(), "{name}");
    assert!(name.starts_with(&format!("RECV{}", &hour[..8])), "{name}");
    assert_eq!(&bytes[..3], [0xEF, 0xBB, 0xBF]);
    let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
    let head: Vec<&str> = text.split("\r\n").take(5).collect();
    assert_eq!(head[0], "#Software: Microsoft Exchange Server");
    assert_eq!(head[1], "#Version: 15.0.0.0");
    assert_eq!(head[2], "#Log-type: SMTP Receive Protocol Log");
    assert!(head[3].starts_with("#Date: 20") && head[3].ends_with('Z'), "{}", head[3]);
    assert_eq!(head[4], "#Fields: date-time,connector-id,session-id,sequence-number,local-endpoint,remote-endpoint,event,data,context");
    // Rows are CRLF-terminated CSV with the time in front.
    let first = text.split("\r\n").nth(5).unwrap();
    assert!(first.len() > 24 && first.as_bytes()[10] == b'T' && first.as_bytes()[23] == b'Z' && first.contains(",MAIL\\Default Frontend MAIL,"), "{first}");
}

#[tokio::test]
async fn auth_secrets_never_reach_the_log() {
    let e = env().await;
    shell(&e, &["Set-ReceiveConnector", "-Identity", "Client Frontend MAIL", "-ProtocolLoggingLevel", "Verbose", "-TarpitInterval", "00:00:00"]).await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.starttls().await;
    c.expect("EHLO client.test", 250).await;
    // The three ways a client can hand over credentials: the user name on the command line, the long form with a
    // prompt for each, and a wrong password; plus an initial response on a mechanism the connector does not take.
    let (code, t) = c.auth_plain("alice@example.test", "not the password").await;
    assert_eq!(code, 535, "{t}");
    c.expect("AUTH LOGIN", 334).await;
    c.expect(&b64("alice@example.test"), 334).await;
    assert_eq!(c.cmd(&b64(PW)).await.0, 235);
    c.send(&format!("AUTH PLAIN {}", b64(format!("\0alice@example.test\0{PW}")))).await;
    let (code, _) = c.reply().await;
    assert_eq!(code, 503, "already authenticated");
    c.expect("QUIT", 221).await;
    ended(&e, Role::FrontEnd, Kind::Receive).await;

    let log = raw_log(&e, Role::FrontEnd, Kind::Receive);
    for secret in [
        PW.to_owned(),
        "not the password".to_owned(),
        b64(PW),
        b64("not the password"),
        b64("alice@example.test"),
        b64(format!("\0alice@example.test\0{PW}")),
    ] {
        assert!(!log.contains(&secret), "{secret} is in the log:\n{log}");
    }
    let rows = rows_of(&e, Role::FrontEnd, Kind::Receive);
    assert_eq!(rows[0].connector, "MAIL\\Client Frontend MAIL");
    // The command is logged up to the mechanism; the prompts as `334 <authentication response>`; no row for the answers.
    in_order(
        &rows,
        &[("<", "AUTH LOGIN"), (">", "334 <authentication response>"), (">", "535 "), ("<", "AUTH LOGIN"), (">", "334 <authentication response>"), (">", "235 "), ("<", "AUTH PLAIN"), ("<", "QUIT")],
    );
    let cmds: Vec<&str> = rows.iter().filter(|r| r.event == "<").map(Row::text).collect();
    assert_eq!(cmds.iter().filter(|c| c.starts_with("AUTH")).copied().collect::<Vec<_>>(), ["AUTH LOGIN", "AUTH LOGIN", "AUTH PLAIN"]);
    assert!(!cmds.iter().any(|c| c.len() > 30 && !c.contains(' ')), "a lone blob was logged: {cmds:?}");
}

#[tokio::test]
async fn tarpit_is_logged_before_the_delayed_reply() {
    let e = env().await;
    let limits = Limits { tarpit: Duration::from_millis(150), ..Limits::default() };
    let addr = start(&e, Mode::Relay, limits).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.expect("BOGUS", 500).await;
    c.expect("QUIT", 221).await;
    ended(&e, Role::FrontEnd, Kind::Receive).await;
    in_order(
        &rows_of(&e, Role::FrontEnd, Kind::Receive),
        &[("<", "BOGUS"), ("*", "Tarpit for '0.00:00:00' due to '500 5.3.3 Unrecognized command 'BOGUS''"), (">", "500 5.3.3 Unrecognized command 'BOGUS'"), ("<", "QUIT")],
    );
}

#[tokio::test]
async fn protocol_logging_level_none_writes_nothing() {
    let e = env().await;
    let out = shell(&e, &["Set-ReceiveConnector", "-Identity", "Default Frontend MAIL", "-ProtocolLoggingLevel", "None"]).await;
    assert!(out.trim().is_empty(), "{out}");
    let (list, _) = (shell(&e, &["Get-ReceiveConnector", "-Identity", "Default Frontend MAIL", "--fl", "ProtocolLoggingLevel"]).await, ());
    assert!(list.contains("None"), "{list}");
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.expect("QUIT", 221).await;
    assert!(c.is_closed().await);
    assert!(files(&e, Role::FrontEnd, Kind::Receive).is_empty());
    assert!(!protocollog::default_dir(&e.state.config.data_dir, Role::FrontEnd, Kind::Receive).exists(), "nothing is created for a connector at None");
    // The Client Frontend connector is at None from the start.
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("QUIT", 221).await;
    assert!(c.is_closed().await);
    assert!(files(&e, Role::FrontEnd, Kind::Receive).is_empty());
    // And back to Verbose.
    shell(&e, &["Set-ReceiveConnector", "-Identity", "Default Frontend MAIL", "-ProtocolLoggingLevel", "Verbose"]).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("QUIT", 221).await;
    ended(&e, Role::FrontEnd, Kind::Receive).await;
}

/// A smart host with STARTTLS and `AUTH PLAIN` (or, for `login_only`, `AUTH LOGIN`) that accepts one message.
async fn gateway(login_only: bool) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let tls = acceptor();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = l.accept().await else { return };
            let tls = tls.clone();
            tokio::spawn(async move {
                let mut io = BufReader::new(Box::new(sock) as BoxIo);
                io.get_mut().write_all(b"220 gateway.test ESMTP\r\n").await.unwrap();
                let mut secure = false;
                loop {
                    let mut line = String::new();
                    if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let up = line.trim_end().to_ascii_uppercase();
                    if up.starts_with("EHLO") {
                        let mut r = String::from("250-gateway.test\r\n250-SIZE 10000000\r\n");
                        if !secure {
                            r.push_str("250-STARTTLS\r\n");
                        }
                        r.push_str(if login_only { "250 AUTH LOGIN\r\n" } else { "250 AUTH PLAIN LOGIN\r\n" });
                        io.get_mut().write_all(r.as_bytes()).await.unwrap();
                    } else if up == "STARTTLS" {
                        io.get_mut().write_all(b"220 go ahead\r\n").await.unwrap();
                        let t = tls.accept(io.into_inner()).await.unwrap();
                        secure = true;
                        io = BufReader::new(Box::new(t) as BoxIo);
                    } else if up == "AUTH LOGIN" {
                        for (prompt, ok) in [("334 VXNlcm5hbWU6", false), ("334 UGFzc3dvcmQ6", false), ("235 2.7.0 ok", true)] {
                            io.get_mut().write_all(format!("{prompt}\r\n").as_bytes()).await.unwrap();
                            if ok {
                                break;
                            }
                            let mut answer = String::new();
                            io.read_line(&mut answer).await.unwrap();
                        }
                    } else if up.starts_with("AUTH PLAIN ") {
                        io.get_mut().write_all(b"235 2.7.0 ok\r\n").await.unwrap();
                    } else if up == "DATA" {
                        io.get_mut().write_all(b"354 go\r\n").await.unwrap();
                        loop {
                            let mut l = String::new();
                            io.read_line(&mut l).await.unwrap();
                            if l == ".\r\n" {
                                break;
                            }
                        }
                        io.get_mut().write_all(b"250 2.6.0 queued\r\n").await.unwrap();
                    } else if up == "QUIT" {
                        let _ = io.get_mut().write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        io.get_mut().write_all(b"250 OK\r\n").await.unwrap();
                    }
                }
            });
        }
    });
    addr
}

fn opts() -> QueueOptions {
    let mut o = QueueOptions::new(Router::system().unwrap());
    o.poll_interval = Duration::from_millis(50);
    o.backoff = vec![Duration::from_millis(100)];
    o
}

async fn send_one(e: &Env, gw: SocketAddr, configure: impl FnOnce(&mut SendConnector)) {
    let mut c = SendConnector::new("Gateway");
    c.address_spaces = vec![AddressSpace::parse("*").unwrap()];
    c.dns_routing_enabled = false;
    c.smart_hosts = vec!["[127.0.0.1]".into()];
    c.port = gw.port();
    configure(&mut c);
    connector::save(&e.state.store, &[c]).await.unwrap();
    queue::enqueue(&e.state, "alice@example.test", None, "gmail.test", vec!["x@gmail.test".into()], b"From: alice@example.test\r\nSubject: out\r\n\r\nthe outbound body\r\n").await.unwrap();
    let w = tokio::spawn(run_queue_with(e.state.clone(), opts()));
    wait_for("delivery", || queue_files(e, "json") == 0).await;
    w.abort();
}

#[tokio::test]
async fn a_send_session_to_a_smart_host_is_logged_and_the_credential_is_not() {
    let e = env().await;
    let gw = gateway(false).await;
    send_one(&e, gw, |c| {
        c.protocol_logging_verbose = true;
        c.smart_host_auth = AuthMechanism::BasicAuthRequireTLS;
        c.user = Some("relayuser".into());
        c.password = Some("s3cret-pw".into());
    })
    .await;
    ended(&e, Role::Hub, Kind::Send).await;
    let rows = rows_of(&e, Role::Hub, Kind::Send);
    assert_eq!(rows[0].connector, "Gateway");
    let seqs: Vec<u32> = rows.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, (0..rows.len() as u32).collect::<Vec<_>>());
    // Before the connection there is no local end (`Set Session Permissions`, `attempting to connect`); then both ends.
    assert_eq!((rows[0].event.as_str(), rows[0].data.as_str(), rows[0].context.as_str(), rows[0].local.as_str()), ("*", "None", "Set Session Permissions", ""));
    assert_eq!((rows[1].context.as_str(), rows[1].local.as_str(), rows[1].remote.as_str()), ("attempting to connect", "", gw.to_string().as_str()));
    assert_eq!(rows[2].event, "+");
    assert!(rows[2].local.starts_with("127.0.0.1:") && rows[2].remote == gw.to_string(), "{:?}", rows[2]);
    // `>` is what we sent, `<` what the server answered: the other way round than in the receive log.
    in_order(
        &rows,
        &[
            ("<", "220 gateway.test ESMTP"),
            (">", "EHLO mail.example.test"),
            ("<", "250  gateway.test SIZE 10000000 STARTTLS AUTH PLAIN LOGIN"),
            (">", "STARTTLS"),
            ("<", "220 go ahead"),
            ("*", "TLS protocol SP_PROT_TLS1_"),
            (">", "EHLO mail.example.test"),
            ("<", "250  gateway.test SIZE 10000000 AUTH PLAIN LOGIN"),
            (">", "AUTH PLAIN"),
            ("<", "235 2.7.0 ok"),
            (">", "MAIL FROM:<alice@example.test>"),
            ("<", "250 OK"),
            (">", "RCPT TO:<x@gmail.test>"),
            ("<", "250 OK"),
            (">", "DATA"),
            ("<", "354 go"),
            ("<", "250 2.6.0 queued"),
            (">", "QUIT"),
            ("-", "Remote"),
        ],
    );
    let log = raw_log(&e, Role::Hub, Kind::Send);
    assert!(log.contains("#Log-type: SMTP Send Protocol Log"));
    for secret in ["s3cret-pw".to_owned(), "relayuser".to_owned(), b64("relayuser"), b64("s3cret-pw"), b64("\0relayuser\0s3cret-pw"), "the outbound body".to_owned()] {
        assert!(!log.contains(&secret), "{secret} is in the log:\n{log}");
    }
    let name = &files(&e, Role::Hub, Kind::Send)[0].0;
    assert!(name.starts_with("SEND") && name.ends_with("-1.LOG"), "{name}");
}

#[tokio::test]
async fn auth_login_to_a_smart_host_logs_binary_data_not_the_credential() {
    let e = env().await;
    let gw = gateway(true).await;
    send_one(&e, gw, |c| {
        c.protocol_logging_verbose = true;
        c.smart_host_auth = AuthMechanism::BasicAuthRequireTLS;
        c.user = Some("relayuser".into());
        c.password = Some("s3cret-pw".into());
    })
    .await;
    ended(&e, Role::Hub, Kind::Send).await;
    let rows = rows_of(&e, Role::Hub, Kind::Send);
    in_order(&rows, &[(">", "AUTH LOGIN"), ("<", "334 <authentication information>"), (">", "<Binary Data>"), ("<", "334 <authentication information>"), (">", "<Binary Data>"), ("<", "235 2.7.0 ok"), (">", "MAIL FROM:")]);
    let log = raw_log(&e, Role::Hub, Kind::Send);
    for secret in ["s3cret-pw".to_owned(), "relayuser".to_owned(), b64("relayuser"), b64("s3cret-pw"), "VXNlcm5hbWU6".to_owned(), "UGFzc3dvcmQ6".to_owned()] {
        assert!(!log.contains(&secret), "{secret} is in the log:\n{log}");
    }
}

#[tokio::test]
async fn a_send_connector_at_none_writes_nothing_and_the_level_is_a_cmdlet_parameter() {
    let e = env().await;
    let gw = gateway(false).await;
    send_one(&e, gw, |_| {}).await;
    assert!(!protocollog::default_dir(&e.state.config.data_dir, Role::Hub, Kind::Send).exists());
    // `ProtocolLoggingLevel` of New-/Set-/Get-SendConnector (default None).
    let out = shell(&e, &["Get-SendConnector", "-Identity", "Gateway", "--fl", "ProtocolLoggingLevel"]).await;
    assert!(out.contains("None"), "{out}");
    shell(&e, &["Set-SendConnector", "-Identity", "Gateway", "-ProtocolLoggingLevel", "Verbose"]).await;
    let out = shell(&e, &["Get-SendConnector", "-Identity", "Gateway", "--fl", "ProtocolLoggingLevel"]).await;
    assert!(out.contains("Verbose"), "{out}");
    shell(&e, &["New-SendConnector", "-Name", "Other", "-AddressSpaces", "other.test", "-DNSRoutingEnabled", "$false", "-SmartHosts", "[127.0.0.1]", "-ProtocolLoggingLevel", "Verbose"]).await;
    let out = shell(&e, &["Get-SendConnector", "-Identity", "Other", "--fl", "ProtocolLoggingLevel"]).await;
    assert!(out.contains("Verbose"), "{out}");
}
