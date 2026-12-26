//! A disabled or removed mailbox is no recipient and no sender (analysis/124).

use ex_store::Disconnect;

use super::*;

#[tokio::test]
async fn a_disconnected_mailbox_takes_no_mail_and_signs_nobody_in() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    e.state.store.disconnect_mailbox(alice, Disconnect::Disable).await.unwrap();

    let relay = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(relay).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    for a in ["alice@example.test", "ally@example.test"] {
        // Lab: as any unknown address.
        let t = c.expect(&format!("RCPT TO:<{a}>"), 550).await;
        assert!(t.starts_with("5.1.10 RESOLVER.ADR.RecipientNotFound"), "{t}");
    }

    let submission = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::connect(submission).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c.starttls().await;
    c.expect("EHLO x.test", 250).await;
    assert_eq!(c.auth_plain("alice@example.test", PW).await.0, 535, "the kept password signs nobody in");

    // Mail from inside: the sender gets Exchange's non-delivery report.
    let queue = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[])));
    let mut c = Client::submission_session(submission, "bob@example.test").await;
    send_message(&mut c, "bob@example.test", &["alice@example.test"]).await;
    let mut all = String::new();
    for _ in 0..600 {
        all = inbox(&e, "bob@example.test").await.iter().map(|m| String::from_utf8_lossy(m).into_owned()).collect();
        if !all.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    queue.abort();
    assert!(all.contains("Subject: Undeliverable: hello") && all.contains("5.1.10"), "{all}");
    // Nothing was delivered to the disconnected mailbox.
    assert_eq!(e.state.store.disconnected_mailboxes().await.unwrap()[0].items, 0);
}
