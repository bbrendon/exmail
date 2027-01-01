//! Who a message a signed-in user submits is from: the From (or, over ActiveSync, the Sender) checked for the right to
//! send as it, never a Sender header the client wrote next to it. Lab captures of 2026-12-24.

use super::*;
use ex_directory::transport::tracking::{Log, Query};

async fn account(e: &Env, a: &str) -> ex_store::Account {
    e.state.store.account_by_address(a).await.unwrap().unwrap()
}

async fn cmdlet(e: &Env, line: &[&str]) {
    let env = ex_directory::shell::Env {
        hostname: e.state.config.hostname.clone(),
        domains: e.state.config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &env, &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
}

/// alice (the submitter), bob (the target), carol and dave (whom she is not).
async fn four() -> Env {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    for a in ["carol", "dave"] {
        e.state.store.create_account(&format!("{a}@example.test"), a, Some(&hash)).await.unwrap();
    }
    e
}

/// Submits as alice; how many messages that added to bob's Inbox.
async fn to_bob(e: &Env, to: &str, headers: &str) -> usize {
    let before = inbox(e, "bob@example.test").await.len();
    let raw = format!("{headers}To: {to}\r\nSubject: forged\r\n\r\nx\r\n");
    submit(&e.state, &account(e, "alice@example.test").await, raw.as_bytes(), &[]).await.unwrap();
    inbox(e, "bob@example.test").await.len() - before
}

const FORGED: [&str; 4] = [
    "From: alice@example.test\r\nSender: dave@example.test\r\n",
    "From: alice@example.test\r\nSender : dave@example.test\r\n",
    "Sender: dave@example.test\r\nFrom: alice@example.test\r\n",
    "From: alice@example.test\r\nSENDER: <dave@example.test>\r\nSender: alice@example.test\r\n",
];

#[tokio::test]
async fn a_forged_sender_opens_no_restricted_mailbox_or_group_and_avoids_no_reject_list() {
    let e = four().await;
    cmdlet(&e, &["Set-Mailbox", "bob", "-AcceptMessagesOnlyFromSendersOrMembers", "dave@example.test"]).await;
    for h in FORGED {
        assert_eq!(to_bob(&e, "bob@example.test", h).await, 0, "{h:?}");
    }
    cmdlet(&e, &["Set-Mailbox", "bob", "-AcceptMessagesOnlyFromSendersOrMembers", "$null"]).await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "club", "-PrimarySmtpAddress", "club@example.test", "-Members", "bob"]).await;
    cmdlet(&e, &["Set-DistributionGroup", "club", "-RequireSenderAuthenticationEnabled", "$false", "-AcceptMessagesOnlyFromSendersOrMembers", "dave@example.test"]).await;
    for h in FORGED {
        assert_eq!(to_bob(&e, "club@example.test", h).await, 0, "{h:?}");
    }
    cmdlet(&e, &["Set-Mailbox", "bob", "-RejectMessagesFromSendersOrMembers", "alice@example.test"]).await;
    for h in FORGED {
        assert_eq!(to_bob(&e, "bob@example.test", h).await, 0, "{h:?}");
    }
}

#[tokio::test]
async fn a_forged_sender_does_not_bypass_moderation() {
    let e = four().await;
    cmdlet(&e, &["Set-Mailbox", "bob", "-ModerationEnabled", "$true", "-ModeratedBy", "carol@example.test", "-BypassModerationFromSendersOrMembers", "dave@example.test"]).await;
    for who in ["carol", "dave"] {
        let h = format!("From: alice@example.test\r\nSender: {who}@example.test\r\n");
        assert_eq!(to_bob(&e, "bob@example.test", &h).await, 0, "{who}");
    }
    assert_eq!(crate::moderation::load_all(&e.state).len(), 2, "both are held");
}

#[tokio::test]
async fn the_delivered_message_and_the_tracking_rows_name_the_checked_from_only() {
    let e = four().await;
    assert_eq!(to_bob(&e, "bob@example.test", "From: alice@example.test\r\nSender: dave@example.test\r\n").await, 1);
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("From: Alice <alice@example.test>") && !got.to_ascii_lowercase().contains("sender:") && !got.contains("dave"), "{got}");
    let rows = Log::new(Log::default_dir(&e.state.config.data_dir)).search(&Query::default());
    assert!(rows.iter().any(|r| r.event_id == "SUBMIT"), "{rows:?}");
    assert!(rows.iter().all(|r| !format!("{r:?}").contains("dave")), "{rows:?}");
}

#[tokio::test]
async fn one_from_the_last_header_and_its_first_address() {
    let e = four().await;
    let alice = account(&e, "alice@example.test").await;
    let raw = |h: &str| format!("{h}To: bob@example.test\r\nSubject: f\r\n\r\nx\r\n").into_bytes();
    // The last From header counts: somebody else's there is refused, whatever comes first.
    for h in ["From: alice@example.test\r\nFrom: dave@example.test\r\n", "From: alice@example.test\r\nFrom : dave@example.test\r\n", "Sender: dave@example.test\r\n"] {
        assert_eq!(submit(&e.state, &alice, &raw(h), &[]).await.unwrap_err(), SubmitError::SendAsDenied, "{h:?}");
    }
    // Only the first address of the header is taken, and only it is written.
    for h in ["From: dave@example.test\r\nFrom: alice@example.test\r\n", "From: alice@example.test, dave@example.test\r\n", "Sender: alice@example.test\r\n"] {
        let sent = String::from_utf8(submit(&e.state, &alice, &raw(h), &[]).await.unwrap()).unwrap();
        assert!(sent.contains("From: Alice <alice@example.test>") && !sent.contains("dave") && !sent.contains("Sender:"), "{h:?}: {sent}");
    }
}

#[tokio::test]
async fn send_as_and_on_behalf_keep_their_sender() {
    let e = four().await;
    let store = &e.state.store;
    let (alice, dave) = (account(&e, "alice@example.test").await, account(&e, "dave@example.test").await);
    store.grant_mailbox_rights(dave.id, ex_store::Trustee::Account(alice.id), ex_store::mailbox_rights::SEND_ON_BEHALF, None).await.unwrap();
    // On behalf: whatever Sender the client wrote, the store names the submitting user.
    assert_eq!(to_bob(&e, "bob@example.test", "From: dave@example.test\r\nSender: carol@example.test\r\n").await, 1);
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("From: dave <dave@example.test>") && got.contains("Sender: Alice <alice@example.test>") && !got.contains("carol"), "{got}");
    store.grant_mailbox_rights(dave.id, ex_store::Trustee::Account(alice.id), ex_store::mailbox_rights::SEND_AS, None).await.unwrap();
    assert_eq!(to_bob(&e, "bob@example.test", "From: dave@example.test\r\nSender: carol@example.test\r\n").await, 1);
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(1)).unwrap();
    assert!(got.contains("From: dave <dave@example.test>") && !got.contains("Sender:"), "{got}");
}

#[test]
fn over_activesync_a_sender_header_says_who_the_message_is_from() {
    let got = |h: &str| String::from_utf8(crate::sender_as_from(format!("{h}To: b@x.test\r\n\r\nx\r\n").as_bytes())).unwrap();
    assert_eq!(got("From: a@x.test\r\nSender: s@x.test\r\n"), "From: s@x.test\r\nTo: b@x.test\r\n\r\nx\r\n");
    assert_eq!(got("From: a@x.test\r\n"), "From: a@x.test\r\nTo: b@x.test\r\n\r\nx\r\n");
}

/// Lab (2026-12-24): two From headers are one `From: a, b` once received, and of two Subject headers the second stays.
#[test]
fn repeated_headers_are_merged_or_dropped_as_received() {
    let n = |s: &str| String::from_utf8(mime::normalize_headers(s.as_bytes().to_vec())).unwrap();
    assert_eq!(
        n("From: a@x.test\r\nSubject: one\r\nX-My: 1\r\nFrom: b@x.test\r\nSubject: two\r\nX-My: 2\r\nTo:\r\nTO : c@x.test\r\n\r\nFrom: body\r\n"),
        "From: a@x.test,\r\n b@x.test\r\nX-My: 1\r\nSubject: two\r\nX-My: 2\r\nTo:\r\n c@x.test\r\n\r\nFrom: body\r\n"
    );
    let single = "From: a@x.test\r\nSubject: s\r\nReceived: 1\r\nReceived: 2\r\n\r\nx\r\n";
    assert_eq!(n(single), single);

    let several = |h: &str| mime::multiple_from_without_sender(format!("{h}\r\n\r\nx\r\n").as_bytes());
    assert!(several("From: a@x.test, b@x.test"));
    assert!(!several("From: \"b, a\" <a@x.test>"));
    assert!(!several("From: a@x.test, b@x.test\r\nSender: a@x.test"));
}

/// A mailbox does not take a message with two From addresses and no Sender: the recipient fails with 5.1.20.
/// Lab (2026-12-24): `250` at submission, then the report to the sender.
#[tokio::test]
async fn several_from_addresses_without_a_sender_are_not_delivered() {
    let e = four().await;
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: Some("alice@example.test".into()), stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    let alice = account(&e, "alice@example.test").await;
    let deliver = |headers: &'static str| {
        let (e, inb, alice) = (&e, &inb, &alice);
        async move {
            let raw = mime::normalize_headers(format!("{headers}To: bob@example.test\r\nSubject: two\r\n\r\nx\r\n").into_bytes());
            delivery::deliver(&e.state, inb, "alice@example.test", Some(alice.id), &[delivery::Rcpt::new("bob@example.test")], &raw).await.unwrap();
            inbox(e, "bob@example.test").await.len()
        }
    };
    assert_eq!(deliver("From: alice@example.test\r\nFrom: dave@example.test\r\n").await, 0);
    let report = String::from_utf8_lossy(&inbox(&e, "alice@example.test").await[0]).into_owned();
    assert!(report.contains("550 5.1.20 SMTP; Multiple From addresses are not allowed without a Sender address"), "{report}");
    assert!(report.contains("The following organization rejected your message: "), "{report}");
    assert!(!report.contains("{server}"), "{report}");
    assert_eq!(deliver("From: alice@example.test, dave@example.test\r\nSender: alice@example.test\r\n").await, 1);
}

/// Lab (2026-12-24): what a message received over SMTP without these headers is given.
#[test]
fn a_received_message_is_given_its_missing_headers() {
    let p = |s: &str, sender: &str| String::from_utf8(mime::patch_received(s.as_bytes().to_vec(), sender, "mail.x.test")).unwrap();
    let out = p("Subject: s\r\n\r\nbody\r\n", "a@x.test");
    let id = mime::header_value(out.as_bytes(), "message-id").unwrap();
    assert!(id.starts_with('<') && id.ends_with("@mail.x.test>") && id.matches('-').count() == 4, "{id}");
    assert_eq!(out, format!("Subject: s\r\nMessage-ID: {id}\r\nFrom: <a@x.test>\r\nTo: Undisclosed recipients:;\r\n\r\nbody\r\n"));
    // A blank one is filled in where it stands.
    let out = p("From: a@x.test\r\nMessage-ID:\r\n \r\nCc: b@x.test\r\n\r\nx\r\n", "a@x.test");
    let id = mime::header_value(out.as_bytes(), "message-id").unwrap();
    assert_eq!(out, format!("From: a@x.test\r\nMessage-ID: {id}\r\nCc: b@x.test\r\n\r\nx\r\n"));
    // Any sender header keeps the envelope's out, and the null sender adds no From.
    let kept = "Message-ID: <k@x>\r\nReply-To: r@x.test\r\nBcc: b@x.test\r\n\r\nx\r\n";
    assert_eq!(p(kept, "a@x.test"), kept);
    assert!(!p("Subject: s\r\n\r\nx\r\n", "").contains("From:"));
}
