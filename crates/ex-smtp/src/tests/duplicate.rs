//! A message that reaches a mailbox twice is stored once.

use super::tracking::events;
use super::*;
use ex_store::{Member, NewGroup, Source};

/// One SMTP session with one recipient, as a sender that sends each recipient a message of their own.
async fn copy_to(addr: SocketAddr, rcpt: &str, rcpt_args: &str) {
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO sender.remote.test", 250).await;
    c.expect("MAIL FROM:<billing@remote.test>", 250).await;
    c.expect(&format!("RCPT TO:<{rcpt}>{rcpt_args}"), 250).await;
    c.expect("DATA", 354).await;
    let date = chrono::Utc::now().format("%a, %d %b %Y 00:00:00 +0000");
    c.raw(format!("Received: from ops.remote.test for <{rcpt}>\r\nMessage-ID: <1.2@remote.test>\r\nDate: {date}\r\nFrom: billing@remote.test\r\nTo: staff@example.test, alice@example.test\r\nSubject: prices\r\n\r\nbody\r\n.\r\n").as_bytes()).await;
    assert_eq!(c.reply().await.0, 250, "the sender sees a success for every copy");
    c.expect("QUIT", 221).await;
}

#[tokio::test]
async fn a_message_sent_to_a_user_and_their_group_arrives_once() {
    let e = env().await;
    let s = &e.state.store;
    let staff = s.create_group(NewGroup { name: "Staff".into(), address: Some("staff@example.test".into()), display_name: "Staff".into(), ..Default::default() }).await.unwrap().id;
    for m in ["alice@example.test", "bob@example.test"] {
        let id = s.account_by_address(m).await.unwrap().unwrap().id;
        s.add_group_member(staff, Member::Account(id), Source::Local).await.unwrap();
    }
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    copy_to(addr, "alice@example.test", "").await;
    copy_to(addr, "staff@example.test", " NOTIFY=SUCCESS").await;
    assert_eq!(inbox(&e, "alice@example.test").await.len(), 1);
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    let rows: Vec<(String, String)> = events(&e).into_iter().filter(|x| x.source == "STOREDRIVER").map(|x| (x.event_id, x.recipients.join(","))).collect();
    let of = |who: &str| rows.iter().filter(|r| r.1 == who).map(|r| r.0.as_str()).collect::<Vec<_>>();
    assert_eq!(of("alice@example.test"), ["DELIVER", "DUPLICATEDELIVER"]);
    assert_eq!(of("bob@example.test"), ["DELIVER"]);
}
