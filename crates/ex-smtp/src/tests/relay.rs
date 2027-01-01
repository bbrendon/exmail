//! Anonymous relay through a Receive connector scoped to an application server's address: the two ways Exchange admins
//! set it up, over real sockets, with the cmdlets an administrator runs.
//! (a) `-PermissionGroups AnonymousUsers` plus `Add-ADPermission ... -User "NT AUTHORITY\ANONYMOUS LOGON"
//!     -ExtendedRights ms-Exch-SMTP-Accept-Any-Recipient`;
//! (b) `-AuthMechanism ExternalAuthoritative -PermissionGroups ExchangeServers` (externally secured).

use super::*;
use ex_directory::transport::tracking::{Event, Log, Query};
use ex_directory::transport::{AddressSpace, SendConnector, connector};

/// The application server; every other test client is 127.0.0.1.
const APP: &str = "127.0.0.2";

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

/// Runs a cmdlet; returns its output and warnings.
async fn shell(e: &Env, line: &[&str]) -> (String, String) {
    let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &shell_env(e), &args, &mut out, &mut err)
        .await
        .unwrap_or_else(|x| panic!("{line:?}: {x}"));
    (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// No tarpit on the connectors, to keep the rejections fast.
async fn no_tarpit(e: &Env) {
    for c in ["Default Frontend MAIL", "Relay"] {
        let all = ex_directory::transport::receive::load(&e.state.store, &e.state.config.hostname).await.unwrap();
        if all.iter().any(|x| x.name == c) {
            shell(e, &["Set-ReceiveConnector", "-Identity", c, "-TarpitInterval", "00:00:00"]).await;
        }
    }
}

async fn connect_from(addr: SocketAddr, source: &str) -> Client {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind(SocketAddr::new(source.parse().unwrap(), 0)).unwrap();
    let tcp = s.connect(addr).await.unwrap();
    let mut c = Client { c: BufReader::new(Box::new(tcp)) };
    assert_eq!(c.reply().await.0, 220);
    c.expect("EHLO bluecurl.example.test", 250).await;
    c
}

/// The reply to `RCPT TO` an external address, after an anonymous `MAIL FROM` in our domain.
async fn rcpt_external(addr: SocketAddr, source: &str) -> (u16, String) {
    let mut c = connect_from(addr, source).await;
    c.expect("MAIL FROM:<help@example.test>", 250).await;
    c.send("RCPT TO:<someone@gmail.test>").await;
    let (code, l) = c.reply().await;
    (code, l.join("\n"))
}

const DENIED: (u16, &str) = (550, "5.7.54 SMTP; Unable to relay recipient in non-accepted domain");

fn denied() -> (u16, String) {
    (DENIED.0, DENIED.1.to_owned())
}

fn events(e: &Env) -> Vec<Event> {
    Log::new(Log::default_dir(&e.state.config.data_dir)).search(&Query::default())
}

/// Sends one message from the application server to an external and an internal recipient, lets the queue hand the
/// external one to a smart host, and checks the message tracking events.
async fn relays_through_the_queue(e: &Env, addr: SocketAddr) {
    let gw = fake_server(false, None, None).await;
    let mut sc = SendConnector::new("Gateway");
    sc.address_spaces = vec![AddressSpace::parse("*").unwrap()];
    sc.dns_routing_enabled = false;
    sc.smart_hosts = vec!["[127.0.0.1]".into()];
    sc.port = gw.addr.port();
    connector::save(&e.state.store, &[sc]).await.unwrap();
    let mut o = QueueOptions::new(Router::system().unwrap());
    o.poll_interval = Duration::from_millis(50);
    o.backoff = vec![Duration::from_millis(100)];
    let w = tokio::spawn(run_queue_with(e.state.clone(), o));

    let mut c = connect_from(addr, APP).await;
    c.expect("MAIL FROM:<help@example.test>", 250).await;
    c.expect("RCPT TO:<someone@gmail.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: help@example.test\r\nTo: someone@gmail.test, bob@example.test\r\nSubject: ticket 42\r\n\r\nupdated\r\n.\r\n").await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 250, "{l:?}");
    c.expect("QUIT", 221).await;

    wait_for("the relayed message", || !gw.got.lock().unwrap().is_empty()).await;
    let got = gw.got.lock().unwrap().clone();
    assert_eq!((got[0].0.as_str(), got[0].1.clone()), ("help@example.test", vec!["someone@gmail.test".to_owned()]));
    assert!(got[0].2.contains("Subject: ticket 42"), "{}", got[0].2);
    assert_eq!(inbox(e, "bob@example.test").await.len(), 1);
    wait_for("a send event", || events(e).iter().any(|x| x.event_id == "SEND")).await;
    w.abort();
    let list = events(e);
    let recv = list.iter().find(|x| x.event_id == "RECEIVE").expect("RECEIVE");
    assert_eq!((recv.source.as_str(), recv.client_ip.as_str()), ("SMTP", APP));
    assert_eq!(recv.recipients, ["someone@gmail.test", "bob@example.test"]);
    let send = list.iter().find(|x| x.event_id == "SEND").unwrap();
    assert_eq!((send.source.as_str(), send.connector_id.as_str()), ("SMTP", "Gateway"));
    assert_eq!(send.recipients, ["someone@gmail.test"]);
    assert_eq!(send.internal_message_id, recv.internal_message_id);
}

/// (a): AnonymousUsers on a connector for the application server, plus the Accept-Any-Recipient right for anonymous
/// sessions. The anti-spam agents still run for it (no Bypass-Anti-Spam).
#[tokio::test]
async fn anonymous_relay_with_the_accept_any_recipient_right() {
    let e = env_with("[antispam]\nenabled = true\n[antispam.sender_id]\nenabled = false\n").await;
    shell(&e, &["New-ReceiveConnector", "-Name", "Relay", "-TransportRole", "FrontendTransport", "-Bindings", "0.0.0.0:25", "-RemoteIPRanges", APP, "-PermissionGroups", "AnonymousUsers"]).await;
    no_tarpit(&e).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    // The permission group alone does not relay.
    assert_eq!(rcpt_external(addr, APP).await, denied());

    let (out, warn) = shell(&e, &["Add-ADPermission", "-Identity", "MAIL\\Relay", "-User", "NT AUTHORITY\\ANONYMOUS LOGON", "-ExtendedRights", "ms-Exch-SMTP-Accept-Any-Recipient"]).await;
    assert!(warn.is_empty(), "{warn}");
    assert!(out.contains("MAIL\\Relay") && out.contains("NT AUTHORITY\\ANONYMOUS LOGON"), "{out}");
    // Once more: the entry is there already.
    let (out, warn) = shell(&e, &["Add-ADPermission", "-Identity", "Relay", "-User", "NT AUTHORITY\\ANONYMOUS LOGON", "-ExtendedRights", "ms-Exch-SMTP-Accept-Any-Recipient"]).await;
    assert!(out.trim().is_empty() && warn.contains("already present"), "{out}{warn}");
    let (out, _) = shell(&e, &["Get-ADPermission", "-Identity", "MAIL\\Relay", "-User", "NT AUTHORITY\\ANONYMOUS LOGON", "--fl", "ExtendedRights"]).await;
    for r in ["ms-Exch-SMTP-Submit", "ms-Exch-SMTP-Accept-Any-Sender", "ms-Exch-SMTP-Accept-Authoritative-Domain-Sender", "ms-Exch-Accept-Headers-Routing", "ms-Exch-SMTP-Accept-Any-Recipient"] {
        assert!(out.contains(r), "{r} missing: {out}");
    }
    // Rights beyond the group's make it Custom.
    let (out, _) = shell(&e, &["Get-ReceiveConnector", "-Identity", "Relay", "--fl", "PermissionGroups"]).await;
    assert!(out.contains("AnonymousUsers, Custom"), "{out}");

    // Other clients still get the Default Frontend connector: no relay.
    assert_eq!(rcpt_external(addr, "127.0.0.1").await, denied());
    relays_through_the_queue(&e, addr).await;

    // Without the right again, the application server cannot relay.
    shell(&e, &["Remove-ADPermission", "-Identity", "MAIL\\Relay", "-User", "NT AUTHORITY\\ANONYMOUS LOGON", "-ExtendedRights", "ms-Exch-SMTP-Accept-Any-Recipient"]).await;
    assert_eq!(rcpt_external(addr, APP).await, denied());
    let (out, _) = shell(&e, &["Get-ReceiveConnector", "-Identity", "Relay", "--fl", "PermissionGroups"]).await;
    assert!(out.contains("AnonymousUsers") && !out.contains("Custom"), "{out}");
}

/// (b): the connector treats its clients as externally secured servers.
#[tokio::test]
async fn externally_secured_relay() {
    let e = env().await;
    shell(&e, &["New-ReceiveConnector", "-Name", "Relay", "-TransportRole", "FrontendTransport", "-Bindings", "0.0.0.0:25", "-RemoteIPRanges", APP, "-AuthMechanism", "ExternalAuthoritative", "-PermissionGroups", "ExchangeServers"]).await;
    no_tarpit(&e).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(rcpt_external(addr, "127.0.0.1").await, denied());
    let (code, _) = rcpt_external(addr, APP).await;
    assert_eq!(code, 250);
    relays_through_the_queue(&e, addr).await;
}

/// The same address without a relay connector (or with the connector disabled): the Default Frontend connector answers.
#[tokio::test]
async fn without_the_connector_the_application_server_cannot_relay() {
    let e = env().await;
    no_tarpit(&e).await;
    shell(&e, &["Set-ReceiveConnector", "-Identity", "Default Frontend MAIL", "-TarpitInterval", "00:00:00"]).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(rcpt_external(addr, APP).await, denied());
    assert_eq!(rcpt_external(addr, "127.0.0.1").await, denied());
    shell(&e, &["New-ReceiveConnector", "-Name", "Relay", "-TransportRole", "FrontendTransport", "-Bindings", "0.0.0.0:25", "-RemoteIPRanges", APP, "-AuthMechanism", "ExternalAuthoritative", "-PermissionGroups", "ExchangeServers"]).await;
    no_tarpit(&e).await;
    assert_eq!(rcpt_external(addr, APP).await.0, 250);
    shell(&e, &["Set-ReceiveConnector", "-Identity", "Relay", "-Enabled", "$false"]).await;
    assert_eq!(rcpt_external(addr, APP).await, denied());
    shell(&e, &["Remove-ReceiveConnector", "-Identity", "Relay"]).await;
    assert_eq!(rcpt_external(addr, APP).await, denied());
}
