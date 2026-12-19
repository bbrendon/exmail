//! Message tracking: the events the transport writes where Exchange writes them.

use super::*;
use ex_directory::transport::tracking::{Event, Log, Query};
use ex_directory::transport::{AddressSpace, SendConnector, connector};

fn events(e: &Env) -> Vec<Event> {
    Log::new(Log::default_dir(&e.state.config.data_dir)).search(&Query::default())
}

fn ids(list: &[Event], event: &str) -> Vec<String> {
    list.iter().filter(|x| x.event_id == event).map(|x| x.internal_message_id.clone()).collect()
}

fn count(e: &Env, event: &str) -> usize {
    Log::new(Log::default_dir(&e.state.config.data_dir)).search(&Query { event_id: Some(event.into()), ..Query::default() }).len()
}

async fn gateway(e: &Env, port: u16) {
    let mut c = SendConnector::new("Gateway");
    c.address_spaces = vec![AddressSpace::parse("*").unwrap()];
    c.dns_routing_enabled = false;
    c.smart_hosts = vec!["[127.0.0.1]".into()];
    c.port = port;
    connector::save(&e.state.store, &[c]).await.unwrap();
}

fn run(e: &Env) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let mut o = QueueOptions::new(Router::system().unwrap());
    o.poll_interval = Duration::from_millis(50);
    o.backoff = vec![Duration::from_millis(100)];
    tokio::spawn(run_queue_with(e.state.clone(), o))
}

const OUT: &[u8] = b"From: alice@example.test\r\nTo: far@remote.test\r\nSubject: out\r\n\r\nx\r\n";

#[tokio::test]
async fn inbound_mail_is_tracked_as_receive_then_deliver_with_the_same_ids() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO sender.remote.test", 250).await;
    send_message(&mut c, "ext@remote.test", &["alice@example.test", "bob@example.test"]).await;
    c.expect("QUIT", 221).await;
    let list = events(&e);
    let recv: Vec<&Event> = list.iter().filter(|x| x.event_id == "RECEIVE").collect();
    assert_eq!(recv.len(), 1, "{list:?}");
    assert_eq!((recv[0].source.as_str(), recv[0].sender.as_str()), ("SMTP", "ext@remote.test"));
    assert_eq!(recv[0].recipients, ["alice@example.test", "bob@example.test"]);
    assert_eq!(recv[0].client_ip, "127.0.0.1");
    let delivered: Vec<&Event> = list.iter().filter(|x| x.event_id == "DELIVER").collect();
    let mut who: Vec<&str> = delivered.iter().map(|x| x.recipients[0].as_str()).collect();
    who.sort();
    assert_eq!(who, ["alice@example.test", "bob@example.test"]);
    assert!(delivered.iter().all(|d| d.source == "STOREDRIVER" && d.internal_message_id == recv[0].internal_message_id && d.network_message_id == recv[0].network_message_id));
    assert_eq!(recv[0].message_subject, "hello");
}

#[tokio::test]
async fn submitted_mail_is_tracked_as_submit_and_deliver() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    submit(&e.state, &alice, b"From: alice@example.test\r\nTo: bob@example.test\r\nSubject: hi\r\n\r\nx\r\n", &[]).await.unwrap();
    let list = events(&e);
    assert_eq!(ids(&list, "SUBMIT").len(), 1, "{list:?}");
    assert_eq!(ids(&list, "SUBMIT"), ids(&list, "DELIVER"));
    let s = list.iter().find(|x| x.event_id == "SUBMIT").unwrap();
    assert_eq!((s.source.as_str(), s.sender.as_str(), s.message_subject.as_str()), ("STOREDRIVER", "alice@example.test", "hi"));
    assert_eq!(s.recipients, ["bob@example.test"]);
}

/// No connector: deferred by ROUTING; then a connector exists and the recipient is sent, with the same ids.
#[tokio::test]
async fn outbound_mail_is_tracked_as_defer_while_unroutable_then_send_with_the_same_ids() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    submit(&e.state, &alice, OUT, &[]).await.unwrap();
    let w = run(&e);
    wait_for("a deferral", || count(&e, "DEFER") >= 1).await;
    let gw = fake_server(false, None, None).await;
    gateway(&e, gw.addr.port()).await;
    wait_for("a send", || count(&e, "SEND") >= 1).await;
    w.abort();
    let list = events(&e);
    let defer = list.iter().find(|x| x.event_id == "DEFER").unwrap();
    assert_eq!((defer.source.as_str(), defer.directionality.as_str()), ("ROUTING", "Outgoing"));
    assert!(defer.recipient_status[0].contains("A matching connector cannot be found"), "{defer:?}");
    let send = list.iter().find(|x| x.event_id == "SEND").unwrap();
    assert_eq!((send.source.as_str(), send.connector_id.as_str(), send.source_context.as_str()), ("SMTP", "Gateway", "[127.0.0.1]"));
    assert_eq!(send.recipients, ["far@remote.test"]);
    assert_eq!(send.internal_message_id, ids(&list, "SUBMIT")[0], "the queue keeps the ids of the message");
    assert_eq!(send.internal_message_id, defer.internal_message_id);
}

/// A permanent refusal by the next hop: FAIL, then the report to the sender (DSN).
#[tokio::test]
async fn a_refused_recipient_is_tracked_as_fail_and_the_report_as_dsn() {
    let e = env().await;
    let gw = fake_server(true, None, None).await;
    gateway(&e, gw.addr.port()).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    submit(&e.state, &alice, OUT, &[]).await.unwrap();
    let w = run(&e);
    wait_for("a failure", || count(&e, "FAIL") >= 1 && count(&e, "DSN") >= 1).await;
    w.abort();
    let list = events(&e);
    let fail = list.iter().find(|x| x.event_id == "FAIL").unwrap();
    assert_eq!(fail.recipients, ["far@remote.test"]);
    assert!(fail.recipient_status[0].contains("5.1.1 User unknown"), "{fail:?}");
    let dsn = list.iter().find(|x| x.event_id == "DSN").unwrap();
    assert_eq!((dsn.source.as_str(), dsn.recipients.clone()), ("DSN", vec!["alice@example.test".to_owned()]));
}

/// `Remove-Message -WithNDR $true` marks the entry; the queue fails it with the administrator's NDR.
#[tokio::test]
async fn a_message_removed_with_ndr_is_failed_by_the_queue_with_the_admin_text() {
    let e = env().await;
    queue::enqueue(&e.state, "alice@example.test", None, "remote.test", vec!["far@remote.test".into()], OUT).await.unwrap();
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap().path();
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    v["remove_with_ndr"] = true.into();
    v["suspended"] = false.into();
    std::fs::write(&json, serde_json::to_vec(&v).unwrap()).unwrap();
    let w = run(&e);
    wait_for("removal", || queue_files(&e, "json") == 0).await;
    w.abort();
    wait_for("the NDR", || count(&e, "DSN") >= 1).await;
    let ndr = String::from_utf8(inbox(&e, "alice@example.test").await.remove(0)).unwrap();
    assert!(ndr.contains("QUEUE.Admin; message deleted by administrative action"), "{ndr}");
    assert_eq!(count(&e, "FAIL"), 1);
}
