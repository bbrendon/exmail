//! DSN parameters, success / delay / relay reports and read receipts.

use super::*;

/// Submits one message from alice with the given RCPT arguments and returns the SMTP replies of MAIL and the recipients.
async fn submit_with(e: &Env, mail_args: &str, rcpts: &[(&str, &str)], subject: &str) -> Vec<(u16, String)> {
    submit_with_headers(e, mail_args, rcpts, "", subject).await
}

/// [`submit_with`] with extra headers of the original message (each line ending in CRLF).
async fn submit_with_headers(e: &Env, mail_args: &str, rcpts: &[(&str, &str)], headers: &str, subject: &str) -> Vec<(u16, String)> {
    let addr = start(e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    let mut replies = vec![c.cmd(&format!("MAIL FROM:<alice@example.test>{mail_args}")).await];
    for (r, args) in rcpts {
        replies.push(c.cmd(&format!("RCPT TO:<{r}>{args}")).await);
    }
    c.expect("DATA", 354).await;
    c.raw(format!("From: alice@example.test\r\nTo: bob@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}@client.test>\r\n{headers}\r\nbody\r\n.\r\n").as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
    replies
}

/// The message with the quoted-printable soft line breaks and escapes of the text parts undone.
fn unqp(m: &str) -> String {
    let joined = m.replace("=\r\n", "");
    let mut out = String::new();
    let b = joined.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' && i + 2 < b.len() && (b[i + 1].is_ascii_digit() || (b'A'..=b'F').contains(&b[i + 1])) && (b[i + 2].is_ascii_digit() || (b'A'..=b'F').contains(&b[i + 2])) {
            out.push(u8::from_str_radix(&joined[i + 1..i + 3], 16).unwrap() as char);
            i += 3;
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}

async fn text_of(e: &Env, who: &str) -> Vec<String> {
    for _ in 0..40 {
        let v = inbox(e, who).await;
        if !v.is_empty() {
            return v.into_iter().map(|b| unqp(&String::from_utf8(b).unwrap())).collect();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    vec![]
}

#[tokio::test]
async fn dsn_parameters_are_validated_like_exchange() {
    let e = env().await;
    // Many protocol errors in one session: lift the MaxProtocolErrors limit.
    let addr = start(&e, Mode::Submission, Limits { max_protocol_errors: 0, ..Limits::default() }).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    let ehlo = c.cmd("EHLO again.test").await;
    assert!(ehlo.1.contains("DSN"), "{ehlo:?}");
    // Live capture (Exchange 15.2.2562.57): every malformed DSN parameter is `501 5.5.4 Invalid arguments`.
    let bad_mail = ["RET=BAD", "RET=", "ENVID=", "ENVID=a+ZZ", "ENVID=a+2", &format!("ENVID={}", "x".repeat(101))];
    for p in bad_mail {
        let r = c.cmd(&format!("MAIL FROM:<alice@example.test> {p}")).await;
        assert_eq!(r, (501, "5.5.4 Invalid arguments".into()), "{p}");
    }
    for p in ["RET=HDRS RET=FULL", "ENVID=a ENVID=b"] {
        let r = c.cmd(&format!("MAIL FROM:<alice@example.test> {p}")).await;
        assert_eq!(r.0, 501, "{p}");
    }
    assert_eq!(c.cmd("MAIL FROM:<alice@example.test> ret=hdrs envid=ok+2Bx").await.0, 250);
    for p in ["NOTIFY=NEVER,SUCCESS", "NOTIFY=FOO", "NOTIFY=SUCCESS,", "NOTIFY=", "NOTIFY=SUCCESS NOTIFY=FAILURE", "ORCPT=foo", "ORCPT=rfc822;", "ORCPT=;x", "ORCPT=rfc822;a ORCPT=rfc822;b"] {
        let r = c.cmd(&format!("RCPT TO:<bob@example.test> {p}")).await;
        assert_eq!(r, (501, "5.5.4 Invalid arguments".into()), "{p}");
    }
    for p in ["NOTIFY=never", "NOTIFY=success,delay,failure ORCPT=rfc822;bob@example.test"] {
        assert_eq!(c.cmd(&format!("RCPT TO:<bob@example.test> {p}")).await.0, 250, "{p}");
    }
}

#[tokio::test]
async fn delivered_report_for_notify_success_with_envid_and_orcpt() {
    let e = env().await;
    let r = submit_with(&e, " RET=HDRS ENVID=dsn+2Dtest+3D1", &[("bob@example.test", " NOTIFY=SUCCESS,FAILURE,DELAY ORCPT=rfc822;bob@example.test")], "hdrs").await;
    assert!(r.iter().all(|x| x.0 == 250), "{r:?}");
    let m = text_of(&e, "alice@example.test").await.remove(0);
    // Layout and texts of the live capture.
    assert!(m.contains("Subject: Delivered: hdrs\r\n"), "{m}");
    assert!(m.contains("From: Microsoft Outlook <MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@example.test>"), "{m}");
    assert!(m.contains("report-type=delivery-status"), "{m}");
    assert!(m.contains("In-Reply-To: <hdrs@client.test>"), "{m}");
    assert!(m.contains("Your message has been delivered to the following recipients:"), "{m}");
    assert!(m.contains("bob@example.test<mailto:bob@example.test>"), "{m}");
    assert!(m.contains("Content-Type: message/delivery-status\r\n\r\nOriginal-Envelope-Id: dsn-test=1\r\nReporting-MTA: dns;mail.example.test\r\n"), "{m}");
    assert!(m.contains("Received-From-MTA: dns;client.test\r\nArrival-Date: "), "{m}");
    assert!(m.contains("Original-Recipient: rfc822;bob@example.test\r\nFinal-Recipient: rfc822;bob@example.test\r\nAction: delivered\r\nStatus: 2.1.5\r\nDiagnostic-Code: smtp;250 2.1.5 Recipient OK\r\nRemote-MTA: dns;mail.example.test\r\n"), "{m}");
    // RET=HDRS: only the headers of the original.
    assert!(m.contains("Content-Type: text/rfc822-headers\r\n"), "{m}");
    assert!(!m.contains("message/rfc822"), "{m}");
    assert!(!m.contains("\r\nbody\r\n"), "{m}");
    // Bob still got the message.
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
}

#[tokio::test]
async fn delivered_report_returns_the_whole_message_by_default_and_with_ret_full() {
    let e = env().await;
    submit_with(&e, " RET=FULL", &[("bob@example.test", " NOTIFY=SUCCESS")], "full").await;
    let m = text_of(&e, "alice@example.test").await.remove(0);
    assert!(m.contains("Content-Type: message/rfc822\r\n"), "{m}");
    assert!(m.contains("\r\nbody\r\n"), "{m}");
    assert!(!m.contains("Original-Envelope-Id"), "{m}");
    assert!(!m.contains("Original-Recipient"), "{m}");
}

#[tokio::test]
async fn a_dropped_duplicate_gets_no_delivered_report() {
    let e = env().await;
    let date = format!("Date: {}\r\n", chrono::Utc::now().to_rfc2822());
    for _ in 0..2 {
        submit_with_headers(&e, " RET=HDRS", &[("bob@example.test", " NOTIFY=SUCCESS")], &date, "twice").await;
    }
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    assert_eq!(inbox(&e, "alice@example.test").await.len(), 1, "one report, for the copy that was stored");
}

#[tokio::test]
async fn report_references_continue_the_original_thread() {
    let e = env().await;
    submit_with_headers(&e, " RET=HDRS", &[("bob@example.test", " NOTIFY=SUCCESS")], "References: <root@client.test>\r\n", "threaded").await;
    let m = text_of(&e, "alice@example.test").await.remove(0);
    assert!(m.contains("In-Reply-To: <threaded@client.test>\r\n"), "{m}");
    assert!(m.contains("References: <root@client.test> <threaded@client.test>\r\n"), "{m}");
}

#[tokio::test]
async fn no_report_without_notify_success_or_with_never() {
    let e = env().await;
    submit_with(&e, "", &[("bob@example.test", "")], "plain").await;
    submit_with(&e, "", &[("bob@example.test", " NOTIFY=NEVER")], "never").await;
    submit_with(&e, "", &[("bob@example.test", " NOTIFY=FAILURE,DELAY")], "fd").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(inbox(&e, "alice@example.test").await.is_empty());
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 3);
}

#[tokio::test]
async fn failure_report_honours_notify_never_and_carries_envid_and_orcpt() {
    let e = env().await;
    let fake = fake_server(true, None, None).await;
    submit_with(&e, " ENVID=env1", &[("ghost@remote.test", " NOTIFY=FAILURE ORCPT=rfc822;ghost@remote.test"), ("nobody@remote.test", " NOTIFY=NEVER")], "doomed").await;
    let w = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[("remote.test", fake.addr)])));
    wait_for("queue drained", || queue_files(&e, "json") == 0).await;
    let m = text_of(&e, "alice@example.test").await.remove(0);
    w.abort();
    assert!(m.contains("Subject: Undeliverable: doomed"), "{m}");
    assert!(m.contains("X-MS-Exchange-Message-Is-Ndr:"), "{m}");
    assert!(m.contains("Original-Envelope-Id: env1"), "{m}");
    assert!(m.contains("Original-Recipient: rfc822;ghost@remote.test\r\nFinal-Recipient: rfc822;ghost@remote.test\r\nAction: failed\r\nStatus: 5.1.1\r\n"), "{m}");
    assert!(!m.contains("nobody@remote.test"), "NOTIFY=NEVER recipient is not reported: {m}");
    // Failure reports return the whole (small) message unless RET=HDRS.
    assert!(m.contains("Content-Type: message/rfc822\r\n"), "{m}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(inbox(&e, "alice@example.test").await.len(), 1);
}

/// The entries of the outbound queue.
fn queue_entries(e: &Env) -> Vec<queue::Entry> {
    std::fs::read_dir(queue::queue_dir(&e.state))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|f| f.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|f| serde_json::from_slice(&std::fs::read(f.path()).ok()?).ok())
        .collect()
}

#[tokio::test]
async fn delay_report_once_for_recipients_that_want_it() {
    let e = env().await;
    submit_with(&e, "", &[("late@remote.test", " NOTIFY=DELAY"), ("quiet@remote.test", " NOTIFY=FAILURE"), ("dflt@remote.test", "")], "slow").await;
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let mut o = fast_opts(&[("remote.test", dead)]);
    o.delay_after = Duration::ZERO;
    let w = tokio::spawn(run_queue_with(e.state.clone(), o));
    let m = text_of(&e, "alice@example.test").await.remove(0);
    // Several delivery attempts after the report must not produce a second one. Wait for the attempts themselves
    // (the queue entry counts them) instead of a fixed time, so a loaded machine only makes the test slower.
    wait_for("three more attempts", || {
        queue_entries(&e).iter().any(|x| x.delay_sent && x.attempts >= 4)
    })
    .await;
    w.abort();
    assert_eq!(inbox(&e, "alice@example.test").await.len(), 1);
    assert!(m.contains("Subject: Delivery delayed:slow"), "{m}");
    assert!(m.contains("Delivery is delayed to these recipients or groups:"), "{m}");
    assert!(m.contains("This message hasn't been delivered yet. Delivery will continue to be attempted."), "{m}");
    // The rest of the two days, in whole minutes: one less when the first attempt was not in the second of the submission.
    let next = |t: &str| m.contains(&format!("The server will keep trying to deliver this message for the next {t}"));
    assert!(next("2 days, 0 hours and 0 minutes") || next("1 days, 23 hours and 59 minutes"), "{m}");
    assert!(m.contains("Action: delayed\r\nStatus: 4.4.7\r\nDiagnostic-Code: smtp;400 4.4.7 Message delayed\r\nWill-Retry-Until: "), "{m}");
    assert!(m.contains("late@remote.test") && m.contains("dflt@remote.test"), "{m}");
    assert!(!m.contains("quiet@remote.test"), "{m}");
    assert!(m.contains("Content-Type: text/rfc822-headers\r\n"), "{m}");
}

#[tokio::test]
async fn relayed_report_when_the_next_hop_has_no_dsn_and_parameters_pass_through_when_it_has() {
    let e = env().await;
    // No DSN extension at the next hop: this server reports the relay.
    let plain = fake_server(false, None, None).await;
    submit_with(&e, " ENVID=r1", &[("far@remote.test", " NOTIFY=SUCCESS ORCPT=rfc822;far@remote.test"), ("other@remote.test", "")], "relay").await;
    let w = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[("remote.test", plain.addr)])));
    let m = text_of(&e, "alice@example.test").await.remove(0);
    w.abort();
    assert!(m.contains("Subject: Relayed: relay"), "{m}");
    assert!(m.contains("Delivery to these recipients or groups is complete, but no delivery notification was sent by the destination server:"), "{m}");
    assert!(m.contains("Original-Envelope-Id: r1"), "{m}");
    assert!(m.contains("Action: relayed\r\nStatus: 2.6.0\r\nDiagnostic-Code: smtp;250 2.6.0 queued\r\n"), "{m}");
    assert!(m.contains("far@remote.test") && !m.contains("other@remote.test"), "{m}");
    assert!(plain.cmds.lock().unwrap().iter().all(|c| !c.contains("NOTIFY") && !c.contains("ENVID")), "no DSN parameters to a server without DSN");

    // With the extension the parameters go on and no report is made here.
    let e2 = env().await;
    let dsn = fake_server_dsn(false, None, None, true).await;
    submit_with(&e2, " RET=HDRS ENVID=r+2B2", &[("far@remote.test", " NOTIFY=SUCCESS,DELAY ORCPT=rfc822;far@remote.test")], "pass").await;
    let w = tokio::spawn(run_queue_with(e2.state.clone(), fast_opts(&[("remote.test", dsn.addr)])));
    wait_for("delivery", || queue_files(&e2, "json") == 0).await;
    w.abort();
    let cmds = dsn.cmds.lock().unwrap().clone();
    assert!(cmds[0].contains(" RET=HDRS ENVID=r+2B2"), "{cmds:?}");
    assert!(cmds[1].contains(" ORCPT=rfc822;far@remote.test NOTIFY=SUCCESS,DELAY"), "{cmds:?}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(inbox(&e2, "alice@example.test").await.is_empty());
}

// ------------------------------------------------------------------------------------------ read receipts

async fn deliver_with_receipt_request(e: &Env, rcpt_is_bob: bool) -> ex_store::Item {
    let _ = rcpt_is_bob;
    let raw = "From: alice@example.test\r\nTo: bob@example.test\r\nSubject: please confirm\r\nDate: Sat, 05 Dec 2026 11:40:00 -0800\r\nMessage-ID: <rr1@client.test>\r\nDisposition-Notification-To: alice@example.test\r\n\r\nhi\r\n";
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    delivery::deliver_item(&e.state, bob.id, FolderRole::Inbox, raw.as_bytes()).await.unwrap()
}

#[tokio::test]
async fn reading_a_message_with_disposition_notification_to_sends_a_read_receipt_once() {
    let e = env().await;
    let w = tokio::spawn(receipts::watch(e.state.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let item = deliver_with_receipt_request(&e, true).await;
    assert!(item.flags.contains(ex_store::Flags::READ_RECEIPT_PENDING) && item.flags.contains(ex_store::Flags::NOT_READ_RECEIPT_PENDING));
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    // Any protocol ends here: IMAP \Seen, MAPI SetReadFlags, EWS, EAS.
    e.state.store.set_flags(bob.id, item.id, item.flags.with(ex_store::Flags::SEEN), None).await.unwrap();
    let m = text_of(&e, "alice@example.test").await.remove(0);
    assert!(m.contains("From: Bob <bob@example.test>"), "{m}");
    assert!(m.contains("To: Alice <alice@example.test>"), "{m}");
    assert!(m.contains("Subject: Read: please confirm\r\n"), "{m}");
    assert!(m.contains("report-type=disposition-notification"), "{m}");
    assert!(m.contains("Content-Type: message/disposition-notification\r\n\r\nFinal-recipient: RFC822; bob@example.test\r\nDisposition: automatic-action/MDN-sent-automatically; displayed\r\n"), "{m}");
    assert!(m.contains("Original-Message-ID: <rr1@client.test>\r\nX-Display-Name: Bob\r\n"), "{m}");
    assert!(m.contains("Your message") && m.contains("&nbsp;&nbsp; Subject: please confirm") && m.contains("&nbsp;&nbsp; Sent: Saturday, December 5, 2026 7:40:00 PM"), "{m}");
    assert!(m.contains("was read on "), "{m}");
    // Marking it unread and read again does not answer twice.
    let it = e.state.store.item(bob.id, item.id).await.unwrap();
    assert!(!it.flags.contains(ex_store::Flags::READ_RECEIPT_PENDING));
    e.state.store.set_flags(bob.id, item.id, it.flags.without(ex_store::Flags::SEEN), None).await.unwrap();
    e.state.store.set_flags(bob.id, item.id, it.flags.with(ex_store::Flags::SEEN), None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(inbox(&e, "alice@example.test").await.len(), 1);
    w.abort();
}

#[tokio::test]
async fn suppressed_read_sends_nothing_and_unread_delete_sends_not_read() {
    let e = env().await;
    let w = tokio::spawn(receipts::watch(e.state.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let item = deliver_with_receipt_request(&e, true).await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    // MAPI rfSuppressReceipt: the pending bits go in the same write as \Seen.
    let flags = item.flags.with(ex_store::Flags::SEEN).without(ex_store::Flags::READ_RECEIPT_PENDING).without(ex_store::Flags::NOT_READ_RECEIPT_PENDING);
    e.state.store.set_flags(bob.id, item.id, flags, None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(inbox(&e, "alice@example.test").await.is_empty());
    // An unread message deleted by its owner: "Not read".
    let item2 = deliver_with_receipt_request(&e, true).await;
    receipts::send_not_read_report(&e.state, bob.id, &item2).await.unwrap();
    let m = text_of(&e, "alice@example.test").await.remove(0);
    assert!(m.contains("Subject: Not read: please confirm\r\n"), "{m}");
    assert!(m.contains("Disposition: automatic-action/MDN-sent-automatically; deleted\r\n"), "{m}");
    assert!(m.contains("was deleted without being read on "), "{m}");
    w.abort();
}

// ------------------------------------------------------------------------------------------ stored report classes

/// The classes of the items in the Inbox of `who`, once there are `n` of them.
async fn classes_of(e: &Env, who: &str, n: usize) -> Vec<String> {
    let acct = e.state.store.account_by_address(who).await.unwrap().unwrap();
    let f = e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    for _ in 0..60 {
        let items = e.state.store.items(acct.id, f.id).await.unwrap();
        if items.len() >= n {
            return items.into_iter().map(|i| i.item_class).collect();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    vec![]
}

/// The store driver stores a delivery report as `REPORT.IPM.Note.NDR`
/// (failed) / `REPORT.IPM.Note.DR` (delivered), with the original's class in the middle.
#[tokio::test]
async fn own_reports_are_stored_with_their_report_class() {
    let e = env().await;
    // Unknown recipient of our own domain: accepted on submission, then the NDR (5.1.10) to the sender.
    let r = submit_with(&e, "", &[("ghost@example.test", "")], "test2").await;
    assert!(r.iter().all(|x| x.0 == 250), "{r:?}");
    let m = text_of(&e, "alice@example.test").await.remove(0);
    assert!(m.contains("Subject: Undeliverable: test2") && m.contains("Action: failed"), "{m}");
    assert_eq!(classes_of(&e, "alice@example.test", 1).await, vec!["REPORT.IPM.Note.NDR"]);
    // A delivery report.
    submit_with(&e, " RET=HDRS", &[("bob@example.test", " NOTIFY=SUCCESS")], "dr").await;
    assert_eq!(classes_of(&e, "alice@example.test", 2).await[1], "REPORT.IPM.Note.DR");
    // Bob's copy of the message itself stays a note.
    assert_eq!(classes_of(&e, "bob@example.test", 1).await, vec!["IPM.Note"]);
}

/// A read receipt is `REPORT.IPM.Note.IPNRN`, a not-read report `REPORT.IPM.Note.IPNNRN`.
#[tokio::test]
async fn read_receipts_are_stored_with_their_report_class() {
    let e = env().await;
    let w = tokio::spawn(receipts::watch(e.state.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let item = deliver_with_receipt_request(&e, true).await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    e.state.store.set_flags(bob.id, item.id, item.flags.with(ex_store::Flags::SEEN), None).await.unwrap();
    assert_eq!(classes_of(&e, "alice@example.test", 1).await, vec!["REPORT.IPM.Note.IPNRN"]);
    let item2 = deliver_with_receipt_request(&e, true).await;
    receipts::send_not_read_report(&e.state, bob.id, &item2).await.unwrap();
    assert_eq!(classes_of(&e, "alice@example.test", 2).await[1], "REPORT.IPM.Note.IPNNRN");
    w.abort();
}

/// A report from another server arriving over SMTP: the class names the returned original (`REPORT.IPM.Note.SMIME.MultipartSigned.NDR`
/// for a signed message); a `multipart/report` of another report type is a plain note.
#[tokio::test]
async fn inbound_reports_over_smtp() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let signed = "From: bob@example.test\r\nTo: x@remote.test\r\nSubject: s\r\nContent-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=s\r\n\r\n--s\r\nContent-Type: text/plain\r\n\r\nhi\r\n--s\r\nContent-Type: application/pkcs7-signature\r\n\r\nxx\r\n--s--\r\n";
    let ndr = format!(
        "From: postmaster@remote.test\r\nTo: bob@example.test\r\nSubject: Undeliverable: s\r\nMIME-Version: 1.0\r\nContent-Type: multipart/report; report-type=delivery-status; boundary=b\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nfailed\r\n--b\r\nContent-Type: message/delivery-status\r\n\r\nReporting-MTA: dns; mx.remote.test\r\n\r\n\
Final-Recipient: rfc822; x@remote.test\r\nAction: failed\r\nStatus: 5.1.1\r\n\r\n--b\r\nContent-Type: message/rfc822\r\n\r\n{signed}\r\n--b--\r\n"
    );
    let feedback = ndr.replace("report-type=delivery-status", "report-type=feedback-report");
    for raw in [&ndr, &feedback] {
        let mut c = Client::connect(addr).await;
        c.reply().await;
        c.expect("EHLO x.test", 250).await;
        c.expect("MAIL FROM:<>", 250).await;
        c.expect("RCPT TO:<bob@example.test>", 250).await;
        c.expect("DATA", 354).await;
        c.raw(format!("{raw}.\r\n").as_bytes()).await;
        assert_eq!(c.reply().await.0, 250);
    }
    assert_eq!(classes_of(&e, "bob@example.test", 2).await, vec!["REPORT.IPM.Note.SMIME.MultipartSigned.NDR", "IPM.Note"]);
}
