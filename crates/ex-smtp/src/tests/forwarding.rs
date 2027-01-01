//! Mailbox forwarding over real sockets: `ForwardingSmtpAddress` (the Redirection Agent) and `ForwardingAddress`
//! (the categorizer's ForwardableItem), with `DeliverToMailboxAndForward` and loops. The expected headers and
//! outcomes come from the lab capture analysis/live/smtp-forwarding-lab.txt (Exchange 15.2.2562.57).

use super::*;

async fn user(e: &Env, address: &str) -> i64 {
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account(address, address.split('@').next().unwrap(), Some(&hash)).await.unwrap().id
}

fn shell_env(e: &Env) -> ex_directory::shell::Env {
    ex_directory::shell::Env {
        hostname: e.state.config.hostname.clone(),
        domains: e.state.config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}

/// Runs one cmdlet (`Set-Mailbox bob -ForwardingSmtpAddress ...`): its output, or the error text.
async fn cmdlet(e: &Env, line: &[&str]) -> Result<String, String> {
    let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &shell_env(e), &args, &mut out, &mut err).await.map_err(|x| x.to_string())?;
    Ok(String::from_utf8(out).unwrap())
}

async fn set(e: &Env, line: &[&str]) {
    cmdlet(e, line).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
}

/// alice submits a message to `rcpts` on 587.
async fn send_from_alice(e: &Env, rcpts: &[&str], subject: &str) {
    let addr = start(e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    for r in rcpts {
        c.expect(&format!("RCPT TO:<{r}>"), 250).await;
    }
    c.expect("DATA", 354).await;
    c.raw(format!("From: alice@example.test\r\nTo: {}\r\nSubject: {subject}\r\nMessage-ID: <{subject}@client.test>\r\n\r\nbody\r\n.\r\n", rcpts.join(", ")).as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
}

fn text(m: &[u8]) -> String {
    String::from_utf8(m.to_vec()).unwrap()
}

fn header_lines<'a>(m: &'a str, name: &str) -> Vec<&'a str> {
    let head = m.split_once("\r\n\r\n").map_or(m, |(h, _)| h);
    head.lines().filter(|l| l.len() > name.len() && l[..name.len()].eq_ignore_ascii_case(name) && l.as_bytes()[name.len()] == b':').collect()
}

fn queued(e: &Env) -> Vec<(queue::Entry, String)> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(queue::queue_dir(&e.state)) {
        for f in rd.filter_map(Result::ok).filter(|f| f.path().extension().is_some_and(|x| x == "json")) {
            let entry: queue::Entry = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
            let eml = std::fs::read_to_string(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap();
            out.push((entry, eml));
        }
    }
    out
}

/// Lab T1: the mailbox gets nothing, the target gets the message with the loop header naming the mailbox; the
/// envelope sender and the headers stay the sender's (an internal target takes no Resent-From).
#[tokio::test]
async fn forwarding_smtp_address_to_a_local_mailbox() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "smtp:carol@example.test", "-DeliverToMailboxAndForward", "$false"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd1").await;
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    let carol = inbox(&e, "carol@example.test").await;
    assert_eq!(carol.len(), 1);
    let m = text(&carol[0]);
    assert_eq!(header_lines(&m, "X-MS-Exchange-Inbox-Rules-Loop"), ["X-MS-Exchange-Inbox-Rules-Loop: bob@example.test"], "{m}");
    assert!(m.contains("Return-Path: alice@example.test\r\n") && !m.contains("Resent-From"), "{m}");
    // The loop header follows the hub's headers and precedes the Mailbox Transport's.
    let (lp, lat) = (m.find("X-MS-Exchange-Inbox-Rules-Loop").unwrap(), m.find("X-MS-Exchange-Transport-EndToEndLatency").unwrap());
    assert!(m.find("X-MS-Exchange-Organization-AuthAs").unwrap() < lp && lp < lat, "{m}");
    assert!(header_lines(&m, "X-MS-Exchange-Organization-Recipient-P2-Type").is_empty(), "{m}");
    assert!(inbox(&e, "alice@example.test").await.is_empty(), "no report to the sender");
}

/// Lab T2: with DeliverToMailboxAndForward both get the forked copy (loop header on both, one Network-Message-Id).
#[tokio::test]
async fn forwarding_smtp_address_with_deliver_to_mailbox_and_forward() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "carol@example.test", "-DeliverToMailboxAndForward", "$true"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd2").await;
    let (b, c) = (inbox(&e, "bob@example.test").await, inbox(&e, "carol@example.test").await);
    assert_eq!((b.len(), c.len()), (1, 1));
    let (b, c) = (text(&b[0]), text(&c[0]));
    for m in [&b, &c] {
        assert_eq!(header_lines(m, "X-MS-Exchange-Inbox-Rules-Loop"), ["X-MS-Exchange-Inbox-Rules-Loop: bob@example.test"], "{m}");
    }
    let id = |m: &str| header_lines(m, "X-MS-Exchange-Organization-Network-Message-Id")[0].to_owned();
    assert_eq!(id(&b), id(&c));
}

/// Lab T6: the forked copy is auto-forwarded, and the Default remote domain of a new organization does not let
/// auto-forwarded mail out: the external target is dropped without a report (and the mailbox keeps nothing).
/// With `Set-RemoteDomain Default -AutoForwardEnabled $true` it is queued for the outbound queue; from an internal
/// sender the envelope stays the sender's, from an outside sender the mailbox resends it (Resent-From, MAIL FROM).
#[tokio::test]
async fn forwarding_smtp_address_to_an_external_address() {
    let e = env().await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "far@remote.test"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd3").await;
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    assert!(queued(&e).is_empty(), "dropped: AutoForwardEnabled is off");
    assert!(inbox(&e, "alice@example.test").await.is_empty(), "no report");

    set(&e, &["Set-RemoteDomain", "Default", "-AutoForwardEnabled", "$true"]).await;
    let out = cmdlet(&e, &["Get-RemoteDomain", "--fl"]).await.unwrap();
    // Format-list rows (`Name   : value`, the names padded to the longest one).
    let line = |out: &str, k: &str, v: &str| out.lines().any(|l| l.starts_with(&format!("{k} ")) && l.ends_with(&format!(": {v}")));
    assert!(line(&out, "AutoForwardEnabled", "True") && line(&out, "AutoReplyEnabled", "False"), "{out}");
    set(&e, &["Set-RemoteDomain", "Default", "-AutoReplyEnabled", "$true"]).await;
    let out = cmdlet(&e, &["Get-RemoteDomain", "--fl"]).await.unwrap();
    assert!(line(&out, "AutoReplyEnabled", "True") && line(&out, "AutoForwardEnabled", "True"), "{out}");
    send_from_alice(&e, &["bob@example.test"], "fwd3b").await;
    let q = queued(&e);
    assert_eq!(q.len(), 1);
    let (entry, eml) = &q[0];
    assert_eq!(entry.rcpts, ["far@remote.test"]);
    assert_eq!(entry.sender, "alice@example.test");
    assert_eq!(header_lines(eml, "X-MS-Exchange-Inbox-Rules-Loop"), ["X-MS-Exchange-Inbox-Rules-Loop: bob@example.test"], "{eml}");
    assert!(!eml.contains("Resent-From"), "{eml}");

    // From outside: anonymous on port 25.
    let e = env().await;
    set(&e, &["Set-RemoteDomain", "Default", "-AutoForwardEnabled", "$true"]).await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "far@remote.test"]).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO other.test", 250).await;
    c.expect("MAIL FROM:<someone@other.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: someone@other.test\r\nTo: bob@example.test\r\nSubject: fwd4\r\n\r\nbody\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    let q = queued(&e);
    assert_eq!(q.len(), 1);
    let (entry, eml) = &q[0];
    assert_eq!((entry.rcpts.as_slice(), entry.sender.as_str()), (["far@remote.test".to_owned()].as_slice(), "bob@example.test"));
    assert!(eml.starts_with("Resent-From: <bob@example.test>\r\nReceived: "), "{eml}");
    assert_eq!(header_lines(eml, "X-MS-Exchange-Inbox-Rules-Loop").len(), 1, "{eml}");
}

/// Lab T7: ForwardingAddress wins when the mailbox keeps no copy (the agent only sees mailboxes still delivered);
/// with DeliverToMailboxAndForward both apply.
#[tokio::test]
async fn forwarding_address_takes_precedence_over_forwarding_smtp_address() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    user(&e, "dave@example.test").await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingAddress", "carol", "-ForwardingSmtpAddress", "dave@example.test", "-Force"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd9").await;
    let n = |who: &'static str| {
        let e = &e;
        async move { inbox(e, who).await.len() }
    };
    assert_eq!((n("bob@example.test").await, n("carol@example.test").await, n("dave@example.test").await), (0, 1, 0));
    set(&e, &["Set-Mailbox", "bob", "-DeliverToMailboxAndForward", "$true"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd10").await;
    assert_eq!((n("bob@example.test").await, n("carol@example.test").await, n("dave@example.test").await), (1, 2, 1));
}

/// A plain forward reports success (NOTIFY=SUCCESS) for the target under the ORCPT of the mailbox; the mailbox
/// itself reports nothing (RESOLVER.FWD.Forwarded is acknowledged without a DSN).
#[tokio::test]
async fn forwarding_address_hands_the_dsn_request_to_the_target() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingAddress", "carol"]).await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test> NOTIFY=SUCCESS", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: alice@example.test\r\nTo: bob@example.test\r\nSubject: fwd11\r\n\r\nbody\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1);
    let a = inbox(&e, "alice@example.test").await;
    assert_eq!(a.len(), 1, "one delivery report");
    let r = text(&a[0]).replace("=\r\n", "");
    assert!(r.contains("Original-Recipient: rfc822;bob@example.test"), "{r}");
    assert!(r.contains("Final-Recipient: rfc822;carol@example.test"), "{r}");
}

/// Lab T4 / T3: ForwardingAddress (a directory recipient) is the categorizer's; the forwarded copy carries the
/// recipient type, the mailbox keeps a copy only with DeliverToMailboxAndForward.
#[tokio::test]
async fn forwarding_address_to_a_mailbox() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingAddress", "carol"]).await;
    let out = cmdlet(&e, &["Get-Mailbox", "bob", "--fl", "ForwardingAddress,ForwardingSmtpAddress,DeliverToMailboxAndForward"]).await.unwrap();
    assert!(out.contains("ForwardingAddress          : example.test/Users/carol"), "{out}");
    send_from_alice(&e, &["bob@example.test"], "fwd5").await;
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    let c = inbox(&e, "carol@example.test").await;
    assert_eq!(c.len(), 1);
    let m = text(&c[0]);
    assert_eq!(header_lines(&m, "X-MS-Exchange-Organization-Recipient-P2-Type"), ["X-MS-Exchange-Organization-Recipient-P2-Type: To"], "{m}");
    assert!(header_lines(&m, "X-MS-Exchange-Inbox-Rules-Loop").is_empty(), "{m}");
    assert!(header_lines(&m, "X-MS-Exchange-Organization-History").is_empty(), "{m}");

    set(&e, &["Set-Mailbox", "bob", "-DeliverToMailboxAndForward", "$true"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd6").await;
    let (b, c) = (inbox(&e, "bob@example.test").await, inbox(&e, "carol@example.test").await);
    assert_eq!((b.len(), c.len()), (1, 2));
    assert!(header_lines(&text(&b[0]), "X-MS-Exchange-Organization-Recipient-P2-Type").is_empty());

    // `$null` clears it; an unknown recipient is refused.
    set(&e, &["Set-Mailbox", "bob", "-ForwardingAddress", "$null"]).await;
    let out = cmdlet(&e, &["Get-Mailbox", "bob", "--fl", "ForwardingAddress"]).await.unwrap();
    assert!(!out.contains("carol"), "{out}");
    let err = cmdlet(&e, &["Set-Mailbox", "bob", "-ForwardingAddress", "nobody"]).await.unwrap_err();
    assert!(err.contains("Couldn't find object \"nobody\""), "{err}");
}

/// Lab T3: two mailboxes forwarding to each other through ForwardingAddress: the mailbox reached a second time
/// fails with 5.4.6 and the sender gets the report; nobody gets the message.
#[tokio::test]
async fn forwarding_address_loop_is_reported() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingAddress", "carol"]).await;
    set(&e, &["Set-Mailbox", "carol", "-ForwardingAddress", "bob"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd7").await;
    assert!(inbox(&e, "bob@example.test").await.is_empty() && inbox(&e, "carol@example.test").await.is_empty());
    let a = inbox(&e, "alice@example.test").await;
    assert_eq!(a.len(), 1);
    let ndr = text(&a[0]).replace("=\r\n", "");
    assert!(ndr.contains("bob@example.test") && ndr.contains("5.4.6"), "{ndr}");
}

/// Lab T5: the same loop through ForwardingSmtpAddress ends silently in the first mailbox: the loop headers stop
/// the agent there and the mailbox gets the copy.
#[tokio::test]
async fn forwarding_smtp_address_loop_ends_in_the_first_mailbox() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "carol@example.test"]).await;
    set(&e, &["Set-Mailbox", "carol", "-ForwardingSmtpAddress", "bob@example.test"]).await;
    send_from_alice(&e, &["bob@example.test"], "fwd8").await;
    assert!(inbox(&e, "carol@example.test").await.is_empty());
    let b = inbox(&e, "bob@example.test").await;
    assert_eq!(b.len(), 1);
    let m = text(&b[0]);
    assert_eq!(
        header_lines(&m, "X-MS-Exchange-Inbox-Rules-Loop"),
        ["X-MS-Exchange-Inbox-Rules-Loop: bob@example.test", "X-MS-Exchange-Inbox-Rules-Loop: carol@example.test"],
        "{m}"
    );
    assert!(inbox(&e, "alice@example.test").await.is_empty(), "no report");
}

/// Reports go through the categorizer like any message: an NDR for a
/// sender whose mailbox forwards reaches the forwarding target, and the stored report is stamped like the lab's
/// (dsn-lab.txt: only the Mailbox Transport hop, AuthMechanism 05, `Return-Path: <>`, MIME-Version last).
#[tokio::test]
async fn reports_to_a_forwarding_mailbox_are_forwarded() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "alice", "-ForwardingAddress", "carol"]).await;
    send_from_alice(&e, &["nobody@example.test"], "rep1").await;
    assert!(inbox(&e, "alice@example.test").await.is_empty());
    let c = inbox(&e, "carol@example.test").await;
    assert_eq!(c.len(), 1);
    let m = text(&c[0]);
    assert!(m.contains("Subject: Undeliverable: rep1\r\n") && m.contains("nobody@example.test"), "{m}");
    let head = m.split_once("\r\n\r\n").unwrap().0;
    assert_eq!(head.matches("Received: ").count(), 1, "{head}");
    assert!(head.starts_with("Received: from ") && head.replace("\r\n ", " ").contains("via Mailbox Transport;"), "{head}");
    let order = [
        "Auto-Submitted: auto-replied\r\n",
        "X-MS-Exchange-Organization-AuthSource: ",
        "X-MS-Exchange-Organization-AuthAs: Internal\r\nX-MS-Exchange-Organization-AuthMechanism: 05\r\n",
        "X-MS-Exchange-Organization-Network-Message-Id: ",
        "Return-Path: <>\r\n",
        "X-MS-Exchange-Processed-By-BccFoldering: ",
        "MIME-Version: 1.0",
    ];
    let pos: Vec<usize> = order.iter().map(|h| head.find(h).unwrap_or_else(|| panic!("{h}: {head}"))).collect();
    assert!(pos.windows(2).all(|w| w[0] < w[1]), "{head}");
    assert_eq!(head.matches("Return-Path").count(), 1, "{head}");
    assert!(head.contains("X-MS-Exchange-Organization-SCL: -1\r\n") && !head.contains("X-Originating-IP"), "{head}");

    // ForwardingSmtpAddress (the Redirection Agent): the report reaches the target with the loop header; the null
    // sender is not rewritten.
    let e = env().await;
    user(&e, "carol@example.test").await;
    set(&e, &["Set-Mailbox", "alice", "-ForwardingSmtpAddress", "carol@example.test"]).await;
    send_from_alice(&e, &["nobody@example.test"], "rep2").await;
    assert!(inbox(&e, "alice@example.test").await.is_empty());
    let c = inbox(&e, "carol@example.test").await;
    assert_eq!(c.len(), 1);
    let m = text(&c[0]);
    assert!(m.contains("Subject: Undeliverable: rep2\r\n"), "{m}");
    assert_eq!(header_lines(&m, "X-MS-Exchange-Inbox-Rules-Loop"), ["X-MS-Exchange-Inbox-Rules-Loop: alice@example.test"], "{m}");
    assert_eq!(header_lines(&m, "Return-Path"), ["Return-Path: <>"], "{m}");
}

/// Lab T3 with the sender in the loop: alice and bob forward to each other through ForwardingAddress. The message
/// fails with 5.4.6, the NDR to alice loops in turn and, from the null sender, is not reported (BADMAIL): nobody
/// gets anything and delivery ends.
#[tokio::test]
async fn a_report_caught_in_a_forwarding_loop_is_badmailed() {
    let e = env().await;
    set(&e, &["Set-Mailbox", "alice", "-ForwardingAddress", "bob"]).await;
    set(&e, &["Set-Mailbox", "bob", "-ForwardingAddress", "alice"]).await;
    send_from_alice(&e, &["bob@example.test"], "rep3").await;
    assert!(inbox(&e, "alice@example.test").await.is_empty() && inbox(&e, "bob@example.test").await.is_empty());
    use ex_directory::transport::tracking::{Log, Query};
    let log = Log::new(Log::default_dir(&e.state.config.data_dir));
    let of = |id: &str| log.search(&Query { event_id: Some(id.into()), ..Query::default() });
    assert_eq!(of("DSN").len(), 1, "one report, none about the report");
    let bad = of("BADMAIL");
    assert_eq!(bad.len(), 1);
    assert_eq!((bad[0].source.as_str(), bad[0].message_subject.as_str()), ("DSN", "Undeliverable: rep3"));
    assert!(bad[0].source_context.is_empty() && bad[0].custom_data.starts_with("S:BadmailReason="), "{bad:?}");
}

/// An inbox rule of the addressee applies to a report too (the store driver's rules agent sees it like any message).
#[tokio::test]
async fn reports_are_delivered_through_the_addressees_inbox_rules() {
    use ex_rules::rule::{self, RuleAction, op, state};
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox_id = s.folder_by_role(alice, ex_store::FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, ex_store::FolderRole::Archive).await.unwrap().id;
    let row = ex_store::RuleRow {
        sequence: 10,
        state: state::ENABLED,
        name: "everything to Archive".into(),
        provider: "RuleOrganizer".into(),
        condition: None,
        actions: Some(rule::encode_actions(&[RuleAction::to_folder(op::MOVE, archive)])),
        ..Default::default()
    };
    s.apply_rules(alice, inbox_id, false, &[row], &[]).await.unwrap();
    send_from_alice(&e, &["nobody@example.test"], "rep4").await;
    assert!(inbox(&e, "alice@example.test").await.is_empty());
    let moved: Vec<String> = s.items(alice, archive).await.unwrap().into_iter().map(|i| i.subject).collect();
    assert_eq!(moved, ["Undeliverable: rep4"]);
}
