//! Listeners for the bindings of Receive connectors an administrator adds (`serve_connectors`).

use super::*;
use ex_directory::transport::receive::{self, ReceiveConnector, auth, perm};

/// A port nobody listens on right now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The connector manager, polling every 20 ms. The sender keeps it running.
fn manage(e: &Env) -> tokio::sync::watch::Sender<bool> {
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(serve_connectors(e.state.clone(), Duration::from_millis(20), rx));
    tx
}

/// The default connectors plus `extra`.
async fn save_with(e: &Env, extra: Vec<ReceiveConnector>) {
    let mut all = receive::defaults(&e.state.config.hostname);
    all.extend(extra);
    receive::save(&e.state.store, &all).await.unwrap();
}

fn connector(name: &str, bindings: &[String], banner: &str) -> ReceiveConnector {
    let mut c = ReceiveConnector::new(name, "mail.example.test");
    c.bindings = bindings.to_vec();
    c.banner = format!("220 {banner}");
    c.permission_groups = perm::ANONYMOUS_USERS;
    c.tarpit_interval = 0;
    c
}

async fn listening(addr: SocketAddr) -> Client {
    for _ in 0..250 {
        if let Ok(s) = TcpStream::connect(addr).await {
            return Client { c: BufReader::new(Box::new(s)) };
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("nothing listens on {addr}");
}

async fn closed(addr: SocketAddr) {
    for _ in 0..250 {
        if TcpStream::connect(addr).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{addr} still listens");
}

#[tokio::test]
async fn a_connector_on_a_new_port_gets_a_listener_that_follows_its_bindings() {
    let e = env().await;
    let _run = manage(&e);
    let (p1, p2) = (free_port(), free_port());
    let a1: SocketAddr = format!("127.0.0.1:{p1}").parse().unwrap();
    let a2: SocketAddr = format!("127.0.0.1:{p2}").parse().unwrap();
    save_with(&e, vec![connector("Scanners", &[a1.to_string()], "scanners ready")]).await;
    let mut c = listening(a1).await;
    assert_eq!(c.reply().await, (220, vec!["scanners ready".to_string()]));
    // AnonymousUsers: anonymous mail for a local recipient, like the Default Frontend connector.
    c.expect("EHLO x.test", 250).await;
    send_message(&mut c, "a@remote.test", &["bob@example.test"]).await;
    // New bindings: the old one closes, the session already running goes on.
    save_with(&e, vec![connector("Scanners", &[a2.to_string()], "scanners ready")]).await;
    let mut c2 = listening(a2).await;
    assert_eq!(c2.reply().await.0, 220);
    closed(a1).await;
    c.expect("NOOP", 250).await;
    // Disabled: no listener (Util.BindingsFromReceiveConnectors takes enabled connectors only).
    let mut off = connector("Scanners", &[a2.to_string()], "scanners ready");
    off.enabled = false;
    save_with(&e, vec![off]).await;
    closed(a2).await;
    c2.expect("NOOP", 250).await;
    // Enabled again, then removed.
    save_with(&e, vec![connector("Scanners", &[a2.to_string()], "back")]).await;
    assert_eq!(listening(a2).await.reply().await.1, ["back"]);
    save_with(&e, vec![]).await;
    closed(a2).await;
}

#[tokio::test]
async fn connectors_sharing_a_binding_are_chosen_by_the_smallest_remote_range() {
    let e = env().await;
    let _run = manage(&e);
    let addr: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    let wide = connector("Wide", &[format!("0.0.0.0:{}", addr.port())], "wide");
    // Users only, Basic over TLS: no anonymous mail, AUTH LOGIN after STARTTLS.
    let mut narrow = connector("Narrow", &[addr.to_string()], "narrow");
    narrow.remote_ip_ranges = vec!["127.0.0.1".into()];
    narrow.permission_groups = perm::EXCHANGE_USERS;
    narrow.auth_mechanism = auth::TLS | auth::BASIC_AUTH | auth::BASIC_AUTH_REQUIRE_TLS;
    narrow.message_rate_limit = None;
    save_with(&e, vec![wide, narrow]).await;
    let mut c = listening(addr).await;
    assert_eq!(c.reply().await.1, ["narrow"]);
    let (_, lines) = c.cmd("EHLO client.test").await;
    // No ExchangeServer mechanism: no X-ANONYMOUSTLS (SmtpInSessionUtils.ShouldAnonymousTlsBeAdvertised).
    assert!(lines.contains("STARTTLS") && !lines.contains("AUTH") && !lines.contains("X-ANONYMOUSTLS"), "{lines}");
    assert!(c.expect("MAIL FROM:<a@remote.test>", 530).await.starts_with("5.7.57"));
    let mut c = listening(addr).await;
    c.reply().await;
    c.expect("EHLO client.test", 250).await;
    c.starttls().await;
    let (_, lines) = c.cmd("EHLO client.test").await;
    assert!(lines.contains("AUTH LOGIN"), "{lines}");
    assert_eq!(c.auth_plain("alice@example.test", PW).await.0, 235);
    // An authenticated user may send to remote recipients (ExchangeUsers: submit and relay).
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<someone@remote.test>", 250).await;
}

#[tokio::test]
async fn a_binding_that_cannot_be_opened_does_not_stop_the_others() {
    let e = env().await;
    let _run = manage(&e);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap();
    let free: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    save_with(&e, vec![connector("Two", &[busy.to_string(), free.to_string()], "two")]).await;
    assert_eq!(listening(free).await.reply().await.1, ["two"]);
}

#[tokio::test]
async fn a_specific_binding_moving_to_the_wildcard_of_its_port_is_reopened_at_once() {
    let e = env().await;
    let _run = manage(&e);
    let port = free_port();
    let specific: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    save_with(&e, vec![connector("Mover", &[specific.to_string()], "specific")]).await;
    assert_eq!(listening(specific).await.reply().await.1, ["specific"]);
    // One change: the old socket must be closed before the wildcard of the same port is opened.
    save_with(&e, vec![connector("Mover", &[format!("0.0.0.0:{port}")], "wildcard")]).await;
    // 127.0.0.2 reaches only the wildcard socket (the specific one served 127.0.0.1 alone).
    let other: SocketAddr = format!("127.0.0.2:{port}").parse().unwrap();
    for _ in 0..250 {
        if let Ok(s) = TcpStream::connect(other).await {
            let mut c = Client { c: BufReader::new(Box::new(s)) };
            if c.reply().await.1 == ["wildcard"] {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the wildcard binding was not opened");
}

#[test]
fn the_default_connectors_need_no_listener_beyond_listen() {
    let all = receive::defaults("mail.example.test");
    assert!(connector_endpoints(&all, "mail.example.test").is_empty());
}
