//! The Receive connector settings that the listeners honour (banner, `SIZE`, recipient limit, authentication
//! mechanisms, permission groups, enabled).

use super::*;
use ex_directory::transport::receive::{self, ReceiveConnector, auth, perm};

/// The connectors a fresh server has, with `change` applied to the one named `<prefix> MAIL`.
async fn configure(e: &Env, prefix: &str, change: impl FnOnce(&mut ReceiveConnector)) {
    let mut all = receive::load(&e.state.store, &e.state.config.hostname).await.unwrap();
    let c = all.iter_mut().find(|c| c.name == format!("{prefix} MAIL")).expect("default connector");
    change(c);
    c.tarpit_interval = 0; // keep the suite fast
    receive::save(&e.state.store, &all).await.unwrap();
}

#[tokio::test]
async fn banner_size_extension_and_recipient_limit_come_from_the_default_frontend_connector() {
    let e = env().await;
    configure(&e, "Default Frontend", |c| {
        c.banner = "220 mail.example.test ready for you".into();
        c.max_message_size = 100_000;
        c.max_recipients_per_message = 1;
        c.size_enabled = 2;
    })
    .await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    assert_eq!(c.reply().await, (220, vec!["mail.example.test ready for you".to_string()]));
    c.send("EHLO x.test").await;
    let (_, lines) = c.reply().await;
    assert!(lines.contains(&"SIZE".to_string()), "{lines:?}");
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    assert_eq!(c.expect("RCPT TO:<alice@example.test>", 452).await, "4.5.3 Too many recipients");
    // The message size limit of the connector is the one the DATA command enforces.
    c.expect("DATA", 354).await;
    c.raw(format!("Subject: big\r\n\r\n{}\r\n.\r\n", "x".repeat(200_000)).as_bytes()).await;
    assert_eq!(c.reply().await.0, 552);
}

#[tokio::test]
async fn size_disabled_hides_the_size_extension_and_a_value_shows_the_limit() {
    let e = env().await;
    configure(&e, "Default Frontend", |c| c.size_enabled = 0).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    assert!(!c.reply().await.1.iter().any(|l| l.starts_with("SIZE")));
    configure(&e, "Default Frontend", |c| {
        c.size_enabled = 1;
        c.max_message_size = 1_000_000;
    })
    .await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    assert!(c.reply().await.1.contains(&"SIZE 1000000".to_string()));
}

#[tokio::test]
async fn auth_mechanisms_of_the_connector_decide_what_is_offered() {
    let e = env().await;
    // Client Frontend without Integrated: no NTLM; BasicAuth only: LOGIN after STARTTLS.
    configure(&e, "Client Frontend", |c| c.auth_mechanism = auth::TLS | auth::BASIC_AUTH).await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    let (_, lines) = c.reply().await;
    assert!(lines.contains(&"STARTTLS".to_string()) && !lines.iter().any(|l| l.starts_with("AUTH")), "{lines:?}");
    c.starttls().await;
    c.send("EHLO x.test").await;
    let (_, lines) = c.reply().await;
    assert!(lines.contains(&"AUTH LOGIN".to_string()), "{lines:?}");
    assert_eq!(c.expect("AUTH NTLM", 504).await, "5.7.4 Unrecognized authentication type");
    // Without Tls: no STARTTLS.
    configure(&e, "Client Frontend", |c| {
        c.auth_mechanism = auth::INTEGRATED;
        c.enable_auth_gssapi = false;
    })
    .await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    let (_, lines) = c.reply().await;
    assert!(!lines.contains(&"STARTTLS".to_string()) && lines.contains(&"AUTH NTLM".to_string()), "{lines:?}");
    // EnableAuthGSSAPI puts GSSAPI in front of NTLM, with Integrated authentication only.
    configure(&e, "Client Frontend", |c| c.enable_auth_gssapi = true).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    assert!(c.reply().await.1.contains(&"AUTH GSSAPI NTLM".to_string()));
    assert_eq!(c.expect("AUTH GSSAPI", 504).await, "5.7.4 Unrecognized authentication type");
    configure(&e, "Client Frontend", |c| c.auth_mechanism = auth::TLS | auth::BASIC_AUTH).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.send("EHLO x.test").await;
    assert!(!c.reply().await.1.iter().any(|l| l.starts_with("AUTH")));
}

#[tokio::test]
async fn permission_groups_decide_who_may_send_anonymously_and_disabled_connectors_do_not_answer() {
    let e = env().await;
    configure(&e, "Default Frontend", |c| c.permission_groups = perm::EXCHANGE_SERVERS).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    assert_eq!(c.expect("MAIL FROM:<a@remote.test>", 530).await, "5.7.57 SMTP; Client was not authenticated to send anonymous mail during MAIL FROM");
    configure(&e, "Default Frontend", |c| c.permission_groups = perm::ANONYMOUS_USERS).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<a@remote.test>", 250).await;
    // Enabled: false: the connection is closed without a banner.
    configure(&e, "Default Frontend", |c| c.enabled = false).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut buf = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await.unwrap().unwrap();
    assert_eq!(n, 0, "{:?}", String::from_utf8_lossy(&buf));
}

#[tokio::test]
async fn transport_config_max_send_size_limits_submitted_messages() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let msg = |n: usize| format!("From: alice@example.test\r\nTo: bob@example.test\r\nSubject: s\r\n\r\n{}\r\n", "x".repeat(n)).into_bytes();
    assert!(matches!(submit(&e.state, &alice, &msg(11 * 1024 * 1024), &[]).await, Err(SubmitError::MessageTooLarge)));
    let mut c = ex_directory::transport::config::load(&e.state.store).await.unwrap();
    c.max_send_size = Some(100_000);
    ex_directory::transport::config::save(&e.state.store, &c).await.unwrap();
    assert!(matches!(submit(&e.state, &alice, &msg(200_000), &[]).await, Err(SubmitError::MessageTooLarge)));
    submit(&e.state, &alice, &msg(1000), &[]).await.unwrap();
    c.max_send_size = None;
    ex_directory::transport::config::save(&e.state.store, &c).await.unwrap();
    submit(&e.state, &alice, &msg(200_000), &[]).await.unwrap();
}
