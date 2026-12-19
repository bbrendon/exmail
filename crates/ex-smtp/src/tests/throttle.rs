//! Receive connector enforcement: `RequireTLS`, `Fqdn`, connection and message rate limits, `RemoteIPRanges` selection,
//! and the organization limits of `TransportConfig` (`MaxReceiveSize`, `MaxRecipientEnvelopeLimit`).

use super::*;
use ex_directory::transport::receive::{self, ReceiveConnector};

/// Applies `change` to the connector `<prefix> MAIL`; `tarpit` off to keep the suite fast.
async fn configure(e: &Env, prefix: &str, change: impl FnOnce(&mut ReceiveConnector)) {
    let mut all = receive::load(&e.state.store, &e.state.config.hostname).await.unwrap();
    let c = all.iter_mut().find(|c| c.name == format!("{prefix} MAIL")).expect("default connector");
    change(c);
    c.tarpit_interval = 0;
    receive::save(&e.state.store, &all).await.unwrap();
}

async fn banner(addr: SocketAddr) -> (u16, String) {
    let mut c = Client::connect(addr).await;
    let (code, l) = c.reply().await;
    (code, l.join("\n"))
}

#[tokio::test]
async fn require_tls_refuses_mail_from_until_starttls_and_closes() {
    let e = env().await;
    configure(&e, "Default Frontend", |c| c.require_tls = true).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    assert_eq!(c.expect("MAIL FROM:<a@remote.test>", 451).await, "5.7.3 STARTTLS is required to send mail");
    assert!(c.is_closed().await);
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.starttls().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
}

#[tokio::test]
async fn fqdn_names_the_server_in_the_banner_and_the_greeting() {
    let e = env().await;
    configure(&e, "Default Frontend", |c| c.fqdn = "relay.example.test".into()).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 220);
    assert!(l[0].starts_with("relay.example.test Microsoft ESMTP MAIL Service ready at "), "{l:?}");
    c.send("EHLO x.test").await;
    assert_eq!(c.reply().await.1[0], "relay.example.test Hello [127.0.0.1]");
    // A Banner of its own wins over the name.
    configure(&e, "Default Frontend", |c| c.banner = "220 hello".into()).await;
    assert_eq!(banner(addr).await, (220, "hello".to_string()));
}

#[tokio::test]
async fn connection_limits_answer_421_and_free_the_slot_when_the_session_ends() {
    let e = env().await;
    let host = e.state.config.hostname.clone();
    configure(&e, "Default Frontend", |c| {
        c.max_inbound_connection = Some(2);
        c.max_inbound_connection_per_source = None;
        c.max_inbound_connection_percentage_per_source = 100;
    })
    .await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut a = Client::connect(addr).await;
    assert_eq!(a.reply().await.0, 220);
    let mut b = Client::connect(addr).await;
    assert_eq!(b.reply().await.0, 220);
    let mut c = Client::connect(addr).await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 421);
    assert_eq!(l[0], format!("4.3.2 The maximum number of concurrent server connections has exceeded a limit, closing transmission channel ({host})"));
    assert!(c.is_closed().await);
    // The refused connection did not take a slot, and the ended one freed its own.
    a.expect("QUIT", 221).await;
    drop(a);
    let mut again = loop {
        let mut n = Client::connect(addr).await;
        if n.reply().await.0 == 220 {
            break n;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    again.expect("QUIT", 221).await;

    // Per source: the second connection of an address.
    drop((b, again));
    tokio::time::sleep(Duration::from_millis(200)).await;
    configure(&e, "Default Frontend", |c| {
        c.max_inbound_connection = Some(100);
        c.max_inbound_connection_per_source = Some(1);
    })
    .await;
    let mut a = Client::connect(addr).await;
    assert_eq!(a.reply().await.0, 220);
    let mut b = Client::connect(addr).await;
    let (code, l) = b.reply().await;
    assert_eq!(code, 421);
    assert_eq!(l[0], format!("4.3.2 The maximum number of concurrent server connections has exceeded a per-source limit, closing transmission channel ({host})"));

    // Percentage of the free connections per source: 4 of 5 are free, 25% of that is 1.
    configure(&e, "Default Frontend", |c| {
        c.max_inbound_connection = Some(5);
        c.max_inbound_connection_per_source = None;
        c.max_inbound_connection_percentage_per_source = 25;
    })
    .await;
    drop((a, b));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut a = Client::connect(addr).await;
    assert_eq!(a.reply().await.0, 220);
    let mut b = Client::connect(addr).await;
    assert_eq!(b.reply().await.0, 421);
}

#[tokio::test]
async fn message_rate_limit_counts_mail_commands_per_client_address() {
    let e = env().await;
    configure(&e, "Default Frontend", |c| {
        c.message_rate_limit = Some(2);
        c.message_rate_source = 1;
    })
    .await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    c.expect("RSET", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    c.expect("RSET", 250).await;
    assert_eq!(c.expect("MAIL FROM:<a@remote.test>", 421).await, "4.4.2 Message submission rate for this client has exceeded the configured limit");
    assert!(c.is_closed().await);
    // The next connection of the address is over the limit as well, until the minute is over.
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 421).await;
    // Source None: no limit.
    configure(&e, "Default Frontend", |c| c.message_rate_source = 0).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
}

#[tokio::test]
async fn the_default_connectors_throttle_submission_to_five_messages_a_minute() {
    let e = env().await;
    let mut limits = Limits { default_throttling: true, ..Limits::default() };
    // `start` switches the default throttling off for the other tests; serve directly.
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    limits.tarpit = Duration::ZERO;
    tokio::spawn(serve_with(l, e.state.clone(), Mode::Submission, limits));
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.starttls().await;
    c.expect("EHLO x.test", 250).await;
    assert_eq!(c.auth_plain("alice@example.test", PW).await.0, 235);
    for _ in 0..5 {
        c.expect("MAIL FROM:<alice@example.test>", 250).await;
        c.expect("RSET", 250).await;
    }
    assert_eq!(c.expect("MAIL FROM:<alice@example.test>", 421).await, "4.4.2 Message submission rate for this client has exceeded the configured limit");
}

#[tokio::test]
async fn remote_ip_ranges_pick_the_connector_and_no_match_is_service_not_available() {
    let e = env().await;
    // A second connector on port 25 for loopback clients: the smaller range wins.
    let mut all = receive::load(&e.state.store, &e.state.config.hostname).await.unwrap();
    let mut narrow = all.iter().find(|c| c.name.starts_with("Default Frontend ")).unwrap().clone();
    narrow.name = "Loopback".into();
    narrow.remote_ip_ranges = vec!["127.0.0.0/8".into(), "::1".into()];
    narrow.banner = "220 loopback connector".into();
    all.push(narrow);
    receive::save(&e.state.store, &all).await.unwrap();
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(banner(addr).await, (220, "loopback connector".to_string()));
    // Only the other range left on the default connector, and the narrow one disabled: nothing maps.
    for c in &mut all {
        if c.name == "Loopback" {
            c.enabled = false;
        } else if c.name.starts_with("Default Frontend ") {
            c.remote_ip_ranges = vec!["10.0.0.0/8".into()];
        }
    }
    receive::save(&e.state.store, &all).await.unwrap();
    assert_eq!(banner(addr).await, (421, "4.3.2 Service not available".to_string()));
}

async fn set_transport(e: &Env, change: impl FnOnce(&mut ex_directory::transport::config::TransportConfig)) {
    let mut c = ex_directory::transport::config::load(&e.state.store).await.unwrap();
    change(&mut c);
    ex_directory::transport::config::save(&e.state.store, &c).await.unwrap();
}

/// The text of the reports in alice's Inbox (she is the sender).
async fn reports(e: &Env) -> String {
    wait_for("a report", || {
        let s = e.state.clone();
        futures_lite_block(async move {
            let a = s.store.account_by_address("alice@example.test").await.unwrap().unwrap();
            let f = s.store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
            !s.store.items(a.id, f.id).await.unwrap().is_empty()
        })
    })
    .await;
    inbox(e, "alice@example.test").await.into_iter().map(|m| String::from_utf8_lossy(&m).into_owned()).collect()
}

fn futures_lite_block<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

async fn send_big(addr: SocketAddr, rcpts: &[&str], body: usize) {
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    for r in rcpts {
        c.expect(&format!("RCPT TO:<{r}>"), 250).await;
    }
    c.expect("DATA", 354).await;
    c.raw(format!("From: alice@example.test\r\nTo: bob@example.test\r\nSubject: big\r\n\r\n{}\r\n.\r\n", "x".repeat(body)).as_bytes()).await;
    // Accepted at the end of DATA; the categorizer reports later.
    assert_eq!(c.reply().await.0, 250);
}

#[tokio::test(flavor = "multi_thread")]
async fn max_receive_size_fails_every_recipient_after_the_message_was_accepted() {
    let e = env().await;
    set_transport(&e, |c| c.max_receive_size = Some(2048)).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    send_big(addr, &["bob@example.test"], 3000).await;
    let m = reports(&e).await;
    assert!(m.contains("Subject: Undeliverable: big"), "{m}");
    assert!(m.contains("RESOLVER.RST.RecipSizeLimit; message too large for this recipient"), "{m}");
    assert!(m.contains("Status: 5.2.3"), "{m}");
    assert!(inbox(&e, "bob@example.test").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn max_recipient_envelope_limit_fails_all_recipients() {
    let e = env().await;
    set_transport(&e, |c| c.max_recipient_envelope_limit = Some(1)).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    send_big(addr, &["bob@example.test", "alice@example.test"], 100).await;
    let m = reports(&e).await;
    assert!(m.contains("RESOLVER.ADR.RecipLimit; too many recipients") && m.contains("Status: 5.5.3"), "{m}");
    assert!(inbox(&e, "bob@example.test").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_within_the_organization_limits_are_delivered() {
    let e = env().await;
    set_transport(&e, |c| {
        c.max_receive_size = Some(2048);
        c.max_recipient_envelope_limit = Some(2);
    })
    .await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    send_big(addr, &["bob@example.test"], 500).await;
    wait_for("delivery", || futures_lite_block(async { inbox(&e, "bob@example.test").await.len() == 1 })).await;
}
