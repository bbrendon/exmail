//! Focused / Other at delivery (`crate::focused`).

use super::*;

async fn send(e: &Env, from: &str, subject: &str, extra: &str) {
    let raw = format!("From: {from}\r\nTo: alice@example.test\r\nSubject: {subject}\r\n{extra}Message-ID: <f{}@x>\r\n\r\nhello\r\n", rand_id());
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    let sender = from.rsplit(['<', ' ']).next().unwrap_or(from).trim_end_matches('>').to_owned();
    delivery::deliver(&e.state, &inb, &sender, None, &[delivery::Rcpt::new("alice@example.test")], raw.as_bytes()).await.unwrap();
}

async fn classes(e: &Env, acct: i64) -> Vec<(String, bool)> {
    let f = e.state.store.folder_by_role(acct, FolderRole::Inbox).await.unwrap();
    let mut v: Vec<_> = e.state.store.items(acct, f.id).await.unwrap().into_iter().filter(|i| !i.flags.contains(ex_store::Flags::ASSOCIATED)).map(|i| (i.subject.clone(), ex_store::focused::is_other(&i))).collect();
    v.sort();
    v
}

#[tokio::test]
async fn delivery_sorts_bulk_mail_into_other_unless_the_sender_is_known() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let bulk = "List-Unsubscribe: <mailto:u@shop.example>\r\n";

    // The user wrote to this address before: Focused whatever the headers say.
    let sent = s.folder_by_role(alice, FolderRole::SentItems).await.unwrap();
    s.append_message(alice, sent.id, b"From: alice@example.test\r\nTo: friend@elsewhere.example\r\nSubject: hi\r\n\r\nx\r\n", ex_store::Flags::SEEN, &[], None).await.unwrap();
    // An override decides first.
    s.set_classification_override(alice, "pinned@shop.example", Some(false)).await.unwrap();
    s.set_classification_override(alice, "friend2@elsewhere.example", Some(true)).await.unwrap();

    // Only the exact address counts: "joann@..." is not "ann@...".
    s.append_message(alice, sent.id, b"From: alice@example.test\r\nTo: Ann <ann@elsewhere.example>\r\nSubject: hi\r\n\r\nx\r\n", ex_store::Flags::SEEN, &[], None).await.unwrap();
    send(&e, "joann@elsewhere.example", "not ann", bulk).await;
    send(&e, "ann@elsewhere.example", "ann", bulk).await;
    send(&e, "friend@elsewhere.example", "known sender", bulk).await;
    send(&e, "colleague@example.test", "same org", bulk).await;
    send(&e, "pinned@shop.example", "override focused", bulk).await;
    send(&e, "friend2@elsewhere.example", "override other", "").await;
    send(&e, "deals@shop.example", "newsletter", bulk).await;
    send(&e, "noreply@service.example", "receipt", "").await;
    send(&e, "stranger@elsewhere.example", "plain", "").await;

    assert_eq!(
        classes(&e, alice).await,
        [
            ("ann", false),
            ("known sender", false),
            ("newsletter", true),
            ("not ann", true),
            ("override focused", false),
            ("override other", true),
            ("plain", false),
            ("receipt", true),
            ("same org", false),
        ]
        .map(|(s, o)| (s.to_owned(), o))
    );
}
