//! Outbound routing by Send connector: smart hosts, address space selection, the Unreachable queue, TLS and
//! authentication of a smart host connector.

use super::*;
use ex_directory::transport::{AddressSpace, AuthMechanism, SendConnector, connector};

/// What a smart host received.
#[derive(Default)]
struct Seen {
    /// `(MAIL FROM, RCPT TO list)` per accepted message.
    messages: Vec<(String, Vec<String>)>,
    /// Decoded `AUTH PLAIN` credential (`user`, `password`), and whether TLS was active at that point.
    auth: Vec<(String, String, bool)>,
    /// Number of connections.
    connections: usize,
    /// When set, the reply to every RCPT TO (a refusing smart host).
    rcpt_reply: Option<String>,
}

struct Smart {
    addr: SocketAddr,
    seen: Arc<Mutex<Seen>>,
}

/// A smart host that offers AUTH PLAIN and (when `tls`) STARTTLS, and requires AUTH when `need_auth`.
async fn smart_host(tls: Option<TlsAcceptor>, need_auth: bool) -> Smart {
    use base64::Engine;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let sn = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = l.accept().await else { return };
            let (sn, tls) = (sn.clone(), tls.clone());
            tokio::spawn(async move {
                sn.lock().unwrap().connections += 1;
                let mut io = BufReader::new(Box::new(sock) as BoxIo);
                io.get_mut().write_all(b"220 gateway.test ESMTP\r\n").await.unwrap();
                let (mut from, mut rcpts, mut authed, mut secure) = (String::new(), vec![], false, false);
                loop {
                    let mut line = String::new();
                    if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let up = line.trim_end().to_ascii_uppercase();
                    let refusal = sn.lock().unwrap().rcpt_reply.clone();
                    let w = io.get_mut();
                    if up.starts_with("EHLO") {
                        let mut r = String::from("250-gateway.test\r\n250-SIZE 10000000\r\n");
                        if tls.is_some() && !secure {
                            r.push_str("250-STARTTLS\r\n");
                        }
                        r.push_str("250 AUTH PLAIN LOGIN\r\n");
                        w.write_all(r.as_bytes()).await.unwrap();
                    } else if up == "STARTTLS" {
                        w.write_all(b"220 go ahead\r\n").await.unwrap();
                        let t = tls.as_ref().unwrap().accept(io.into_inner()).await.unwrap();
                        secure = true;
                        io = BufReader::new(Box::new(t) as BoxIo);
                    } else if let Some(b64) = up.strip_prefix("AUTH PLAIN ") {
                        let raw = base64::engine::general_purpose::STANDARD.decode(&line.trim_end().as_bytes()["AUTH PLAIN ".len()..]).unwrap_or_default();
                        let _ = b64;
                        let parts: Vec<String> = raw.split(|b| *b == 0).map(|p| String::from_utf8_lossy(p).into_owned()).collect();
                        sn.lock().unwrap().auth.push((parts[1].clone(), parts[2].clone(), secure));
                        authed = true;
                        w.write_all(b"235 2.7.0 ok\r\n").await.unwrap();
                    } else if up.starts_with("MAIL FROM:") {
                        if need_auth && !authed {
                            w.write_all(b"530 5.7.0 Authentication required\r\n").await.unwrap();
                        } else {
                            from = line.trim_end()[10..].split_whitespace().next().unwrap_or("").trim_matches(['<', '>']).to_owned();
                            w.write_all(b"250 OK\r\n").await.unwrap();
                        }
                    } else if let (true, Some(r)) = (up.starts_with("RCPT TO:"), refusal) {
                        w.write_all(format!("{r}\r\n").as_bytes()).await.unwrap();
                    } else if up.starts_with("RCPT TO:") {
                        rcpts.push(line.trim_end()[8..].split_whitespace().next().unwrap_or("").trim_matches(['<', '>']).to_owned());
                        w.write_all(b"250 OK\r\n").await.unwrap();
                    } else if up == "DATA" {
                        w.write_all(b"354 go\r\n").await.unwrap();
                        loop {
                            let mut l = String::new();
                            io.read_line(&mut l).await.unwrap();
                            if l == ".\r\n" {
                                break;
                            }
                        }
                        sn.lock().unwrap().messages.push((from.clone(), std::mem::take(&mut rcpts)));
                        io.get_mut().write_all(b"250 2.6.0 queued\r\n").await.unwrap();
                    } else if up == "QUIT" {
                        let _ = w.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        w.write_all(b"250 OK\r\n").await.unwrap();
                    }
                }
            });
        }
    });
    Smart { addr, seen }
}

fn system_opts() -> QueueOptions {
    let mut o = QueueOptions::new(Router::system().unwrap());
    o.poll_interval = Duration::from_millis(50);
    o.backoff = vec![Duration::from_millis(100)];
    o
}

/// A connector for `spaces` that sends to `[127.0.0.1]` on the port of the fake smart host.
fn via(name: &str, spaces: &[&str], host: &Smart) -> SendConnector {
    let mut c = SendConnector::new(name);
    c.address_spaces = spaces.iter().map(|s| AddressSpace::parse(s).unwrap()).collect();
    c.dns_routing_enabled = false;
    c.smart_hosts = vec!["[127.0.0.1]".into()];
    c.port = host.addr.port();
    c
}

fn entry_of(e: &Env) -> queue::Entry {
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap();
    serde_json::from_slice(&std::fs::read(json.path()).unwrap()).unwrap()
}

const MSG: &[u8] = b"From: alice@example.test\r\nSubject: out\r\n\r\nx\r\n";

#[tokio::test]
async fn no_matching_connector_leaves_the_message_in_the_unreachable_queue_until_one_exists() {
    let e = env().await;
    queue::enqueue(&e.state, "alice@example.test", None, "gmail.test", vec!["x@gmail.test".into()], MSG).await.unwrap();
    let w = tokio::spawn(run_queue_with(e.state.clone(), system_opts()));
    tokio::time::sleep(Duration::from_millis(400)).await;
    // Nothing is sent, nothing fails, the message waits and says why.
    assert_eq!(queue_files(&e, "json"), 1);
    let entry = entry_of(&e);
    let key = entry.queue.clone().unwrap();
    assert_eq!((key.delivery_type.as_str(), key.next_hop.as_str()), ("Unreachable", "Unreachable Domain"));
    assert_eq!(entry.last_error.as_deref(), Some("A matching connector cannot be found to route the external recipient"));
    assert_eq!(entry.attempts, 0, "no delivery attempt was made");
    assert!(inbox(&e, "alice@example.test").await.is_empty(), "no NDR yet");
    // An administrator creates the connector: the message is routed (resubmitted) and goes out through the smart host.
    let gw = smart_host(None, false).await;
    connector::save(&e.state.store, &[via("Gateway", &["*"], &gw)]).await.unwrap();
    wait_for("delivery through the smart host", || queue_files(&e, "json") == 0).await;
    w.abort();
    let seen = gw.seen.lock().unwrap();
    assert_eq!(seen.messages, [("alice@example.test".to_owned(), vec!["x@gmail.test".to_owned()])]);
}

/// A 4xx to RCPT TO from the smart host defers the recipient: the message stays queued with the reply as its last
/// error and goes out when the host accepts it.
#[tokio::test]
async fn smart_host_4xx_at_rcpt_defers_and_keeps_the_message_queued() {
    let e = env().await;
    let gw = smart_host(None, false).await;
    gw.seen.lock().unwrap().rcpt_reply = Some("450 4.7.25 Client host rejected: cannot find your hostname".into());
    connector::save(&e.state.store, &[via("Gateway", &["*"], &gw)]).await.unwrap();
    queue::enqueue(&e.state, "alice@example.test", None, "gmail.test", vec!["x@gmail.test".into()], MSG).await.unwrap();
    let w = tokio::spawn(run_queue_with(e.state.clone(), system_opts()));
    wait_for("a retry", || gw.seen.lock().unwrap().connections >= 2).await;
    assert_eq!(queue_files(&e, "json"), 1, "nothing is lost");
    let entry = entry_of(&e);
    assert!(entry.last_error.as_deref().is_some_and(|l| l.contains("4.7.25 Client host rejected")), "{:?}", entry.last_error);
    assert!(inbox(&e, "alice@example.test").await.is_empty(), "no NDR for a 4xx");
    // The administrator of the smart host fixes it: the next retry delivers.
    gw.seen.lock().unwrap().rcpt_reply = None;
    wait_for("delivery", || queue_files(&e, "json") == 0).await;
    w.abort();
    assert_eq!(gw.seen.lock().unwrap().messages.len(), 1);
}

#[tokio::test]
async fn unreachable_message_expires_with_the_unreachable_queue_ndr() {
    let e = env().await;
    queue::enqueue(&e.state, "alice@example.test", None, "gmail.test", vec!["x@gmail.test".into()], MSG).await.unwrap();
    let mut o = system_opts();
    o.max_age = Duration::ZERO;
    let w = tokio::spawn(run_queue_with(e.state.clone(), o));
    wait_for("expiry", || queue_files(&e, "json") == 0).await;
    w.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let ndr = String::from_utf8(inbox(&e, "alice@example.test").await.remove(0)).unwrap();
    assert!(ndr.contains("Status: 4.4.7") && ndr.contains("QUEUE.Expired; message expired in unreachable destination queue. Reason: A matching connector cannot be found to route the external recipient"), "{ndr}");
}

#[tokio::test]
async fn the_most_specific_address_space_picks_the_connector_and_a_disabled_one_is_ignored() {
    let e = env().await;
    let (all, partner, off) = (smart_host(None, false).await, smart_host(None, false).await, smart_host(None, false).await);
    let mut disabled = via("Disabled", &["partner.test;1"], &off);
    disabled.enabled = false;
    connector::save(&e.state.store, &[via("Internet", &["*"], &all), via("Partner", &["*.partner.test"], &partner), disabled]).await.unwrap();
    for (d, who) in [("partner.test", "p1"), ("mail.partner.test", "p2"), ("other.test", "o1")] {
        queue::enqueue(&e.state, "alice@example.test", None, d, vec![format!("{who}@{d}")], MSG).await.unwrap();
    }
    let w = tokio::spawn(run_queue_with(e.state.clone(), system_opts()));
    wait_for("delivery", || queue_files(&e, "json") == 0).await;
    w.abort();
    let rcpts = |s: &Smart| -> Vec<String> { let mut v: Vec<String> = s.seen.lock().unwrap().messages.iter().flat_map(|m| m.1.clone()).collect(); v.sort(); v };
    assert_eq!(rcpts(&all), ["o1@other.test"]);
    assert_eq!(rcpts(&partner), ["p1@partner.test", "p2@mail.partner.test"]);
    assert!(rcpts(&off).is_empty());
}

#[tokio::test]
async fn smart_host_basic_auth_over_tls() {
    let e = env().await;
    let gw = smart_host(Some(acceptor()), true).await;
    let mut c = via("Gateway", &["*"], &gw);
    c.smart_host_auth = AuthMechanism::BasicAuthRequireTLS;
    c.user = Some("relayuser".into());
    c.password = Some("s3cret".into());
    connector::save(&e.state.store, &[c]).await.unwrap();
    queue::enqueue(&e.state, "alice@example.test", None, "gmail.test", vec!["x@gmail.test".into()], MSG).await.unwrap();
    let w = tokio::spawn(run_queue_with(e.state.clone(), system_opts()));
    wait_for("delivery", || queue_files(&e, "json") == 0).await;
    w.abort();
    let seen = gw.seen.lock().unwrap();
    assert_eq!(seen.auth, [("relayuser".to_owned(), "s3cret".to_owned(), true)], "AUTH PLAIN after STARTTLS");
    assert_eq!(seen.messages.len(), 1);
}

#[tokio::test]
async fn require_tls_and_basic_auth_over_tls_refuse_a_plain_connection() {
    let e = env().await;
    let gw = smart_host(None, false).await; // no STARTTLS
    let mut c = via("Gateway", &["*"], &gw);
    c.require_tls = true;
    connector::save(&e.state.store, &[c.clone()]).await.unwrap();
    queue::enqueue(&e.state, "alice@example.test", None, "gmail.test", vec!["x@gmail.test".into()], MSG).await.unwrap();
    let w = tokio::spawn(run_queue_with(e.state.clone(), system_opts()));
    wait_for("a deferral", || entry_of(&e).attempts >= 1).await;
    assert!(entry_of(&e).last_error.unwrap().contains("Recipient organization requires TLS"));
    // The same for the credential: it is never sent in the clear.
    c.require_tls = false;
    c.smart_host_auth = AuthMechanism::BasicAuthRequireTLS;
    c.user = Some("u".into());
    c.password = Some("p".into());
    connector::save(&e.state.store, &[c]).await.unwrap();
    let before = entry_of(&e).attempts;
    wait_for("another deferral", || entry_of(&e).attempts > before).await;
    w.abort();
    let seen = gw.seen.lock().unwrap();
    assert!(seen.auth.is_empty() && seen.messages.is_empty());
    assert!(entry_of(&e).last_error.unwrap().contains("STARTTLS is required to authenticate"));
}

#[tokio::test]
async fn a_message_larger_than_the_connector_allows_is_not_deliverable() {
    let e = env().await;
    let gw = smart_host(None, false).await;
    let mut c = via("Gateway", &["*"], &gw);
    c.max_message_size = Some(10);
    connector::save(&e.state.store, &[c]).await.unwrap();
    queue::enqueue(&e.state, "alice@example.test", None, "gmail.test", vec!["x@gmail.test".into()], MSG).await.unwrap();
    let w = tokio::spawn(run_queue_with(e.state.clone(), system_opts()));
    wait_for("NDR", || queue_files(&e, "json") == 0).await;
    w.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let ndr = String::from_utf8(inbox(&e, "alice@example.test").await.remove(0)).unwrap();
    assert!(ndr.contains("Status: 5.3.4") && ndr.contains("ROUTING.SizeLimit; message size exceeds fixed maximum size for route"), "{ndr}");
    assert_eq!(gw.seen.lock().unwrap().connections, 0);
}
