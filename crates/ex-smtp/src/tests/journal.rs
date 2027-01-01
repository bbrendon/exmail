//! The journal agent end to end. The expected behaviour is analysis/100-journaling-trace.md (JournalAgent,
//! JournalReport.CreateMessage; the report structure is the lab's capture, tests/live/journal_probe.py).

use super::*;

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

async fn cmdlet(e: &Env, line: &[&str]) {
    let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &shell_env(e), &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
}

/// alice and bob (the standard users), carol the journal mailbox, dave a bystander.
async fn lab() -> Env {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    for (a, n) in [("carol@example.test", "Carol"), ("dave@example.test", "Dave"), ("ndr@example.test", "Ndr")] {
        e.state.store.create_account(a, n, Some(&hash)).await.unwrap();
    }
    e
}

async fn rule(e: &Env, name: &str, extra: &[&str]) {
    let mut v = vec!["New-JournalRule", "-Name", name, "-JournalEmailAddress", "carol@example.test", "-Enabled", "$true"];
    v.extend_from_slice(extra);
    cmdlet(e, &v).await;
}

async fn account(e: &Env, a: &str) -> ex_store::Account {
    e.state.store.account_by_address(a).await.unwrap().unwrap()
}

async fn send(e: &Env, from: &str, to: &str, cc: &str, bcc: &[&str], subject: &str) {
    let a = account(e, from).await;
    let mut raw = format!("From: {from}\r\nTo: {to}\r\n");
    if !cc.is_empty() {
        raw.push_str(&format!("Cc: {cc}\r\n"));
    }
    raw.push_str(&format!("Subject: {subject}\r\nMessage-ID: <{}@client.test>\r\n\r\nbody of the message\r\n", subject.replace(' ', "")));
    // `recipients` replaces the header recipients: with a Bcc recipient the list is every addressee.
    let mut rcpts: Vec<String> = vec![];
    if !bcc.is_empty() {
        rcpts.extend([to, cc].iter().filter(|s| !s.is_empty()).map(|s| s.to_string()));
        rcpts.extend(bcc.iter().map(|s| s.to_string()));
    }
    submit(&e.state, &a, raw.as_bytes(), &rcpts).await.unwrap();
}

fn text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

async fn smtp(e: &Env, from: &str, to: &[&str], data: &str) {
    let addr = start(e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO t.test", 250).await;
    c.expect(&format!("MAIL FROM:<{from}>"), 250).await;
    for t in to {
        c.expect(&format!("RCPT TO:<{t}>"), 250).await;
    }
    c.expect("DATA", 354).await;
    c.raw(format!("{data}\r\n.\r\n").as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
}

#[tokio::test]
async fn a_global_rule_journals_every_message_with_the_report_structure() {
    let e = lab().await;
    rule(&e, "all", &[]).await;
    send(&e, "alice@example.test", "bob@example.test", "dave@example.test", &[], "Hello there").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    let j = inbox(&e, "carol@example.test").await;
    assert_eq!(j.len(), 1, "one report");
    let r = text(&j[0]);
    assert!(r.contains("Content-Type: multipart/mixed"), "{r}");
    assert!(r.contains("\r\nSender: <MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@example.test>"), "{r}");
    assert!(r.contains("@journal.report.generator>"), "{r}");
    assert!(r.contains("X-MS-Journal-Report:"), "{r}");
    assert!(r.contains("X-MS-Exchange-Generated-Message-Source: Journal Agent"), "{r}");
    assert!(r.contains("Auto-Submitted: auto-generated"), "{r}");
    assert!(r.contains("X-MS-Exchange-Parent-Message-Id: <Hellothere@client.test>"), "{r}");
    assert!(r.contains("Sender: alice@example.test\r\nSubject: Hello there\r\nMessage-Id: <Hellothere@client.test>\r\nTo: bob@example.test\r\nCc: dave@example.test\r\n"), "{r}");
    assert!(r.contains("Content-Type: message/rfc822") && r.contains("body of the message"), "the original is attached: {r}");
    assert!(inbox(&e, "dave@example.test").await.len() == 1);
}

#[tokio::test]
async fn bcc_recipients_are_typed_and_restored_in_the_attached_copy() {
    let e = lab().await;
    rule(&e, "all", &[]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &["dave@example.test"], "Blind").await;
    let r = text(&inbox(&e, "carol@example.test").await[0]);
    assert!(r.contains("To: bob@example.test\r\nBcc: dave@example.test\r\n"), "{r}");
    assert!(r.contains("BCC: <dave@example.test>"), "{r}");
}

#[tokio::test]
async fn recipients_of_an_unauthenticated_message_are_untyped_and_forged_markers_do_not_hide_it() {
    let e = lab().await;
    rule(&e, "all", &[]).await;
    // A forged report marker from the network: the message is journaled all the same.
    smtp(&e, "ext@remote.test", &["bob@example.test", "dave@example.test"], "From: Ext <ext@remote.test>\r\nSender: Other <other@remote.test>\r\nTo: bob@example.test\r\nSubject: Net\r\nX-MS-Journal-Report: \r\nX-MS-Exchange-Organization-Journal-Report: \r\nX-MS-Exchange-Organization-Do-Not-Journal: Forged\r\n\r\nx").await;
    let j = inbox(&e, "carol@example.test").await;
    assert_eq!(j.len(), 1);
    let r = text(&j[0]);
    // Anonymous SMTP is not a MUA submission, every recipient is `Recipient` (lab); Sender differs from From.
    assert!(r.contains("Sender: other@remote.test\r\nOn-Behalf-Of: ext@remote.test\r\nSubject: Net\r\nMessage-Id: <"), "{r}");
    assert!(r.contains("@mail.example.test>\r\nRecipient: bob@example.test\r\nRecipient: dave@example.test\r\n"), "{r}");
}

#[tokio::test]
async fn scope_internal_and_external() {
    let e = lab().await;
    rule(&e, "int", &["-Scope", "Internal"]).await;
    smtp(&e, "ext@remote.test", &["bob@example.test"], "From: ext@remote.test\r\nTo: bob@example.test\r\nSubject: Outside\r\n\r\nx").await;
    assert!(inbox(&e, "carol@example.test").await.is_empty(), "an external sender is not internal");
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Inside").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1);
    cmdlet(&e, &["Remove-JournalRule", "int"]).await;
    rule(&e, "ext", &["-Scope", "External"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Inside again").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1, "internal only: not external");
    smtp(&e, "ext@remote.test", &["bob@example.test"], "From: ext@remote.test\r\nTo: bob@example.test\r\nSubject: Outside again\r\n\r\nx").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 2);
}

#[tokio::test]
async fn recipient_filter_sender_recipient_and_group_member() {
    let e = lab().await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "sales", "-PrimarySmtpAddress", "sales@example.test"]).await;
    cmdlet(&e, &["Add-DistributionGroupMember", "-Identity", "sales", "-Member", "bob@example.test"]).await;
    rule(&e, "bob", &["-Recipient", "bob@example.test"]).await;
    send(&e, "alice@example.test", "dave@example.test", "", &[], "Not bob").await;
    assert!(inbox(&e, "carol@example.test").await.is_empty());
    send(&e, "alice@example.test", "bob@example.test", "", &[], "To bob").await;
    send(&e, "bob@example.test", "dave@example.test", "", &[], "From bob").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 2);
    // A rule for a group fires for its members.
    cmdlet(&e, &["Remove-JournalRule", "bob"]).await;
    rule(&e, "sales", &["-Recipient", "sales@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Member").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 3);
}

#[tokio::test]
async fn a_group_recipient_is_reported_as_expanded() {
    let e = lab().await;
    cmdlet(&e, &["New-DistributionGroup", "-Name", "sales", "-PrimarySmtpAddress", "sales@example.test"]).await;
    cmdlet(&e, &["Add-DistributionGroupMember", "-Identity", "sales", "-Member", "bob@example.test"]).await;
    rule(&e, "all", &[]).await;
    send(&e, "alice@example.test", "sales@example.test", "", &[], "To the group").await;
    let r = text(&inbox(&e, "carol@example.test").await[0]);
    // Lab: `To: reatest2@contoso.com, Expanded: ZZjrgroup@contoso.com`.
    assert!(r.contains("To: bob@example.test, Expanded: sales@example.test\r\n"), "{r}");
}

#[tokio::test]
async fn disabled_and_missing_rules_journal_nothing_and_reports_are_not_journaled() {
    let e = lab().await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "No rules").await;
    cmdlet(&e, &["New-JournalRule", "-Name", "off", "-JournalEmailAddress", "carol@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Disabled").await;
    assert!(inbox(&e, "carol@example.test").await.is_empty());
    // A second rule journals to dave: the report to carol is not itself journaled (IsJournalReport), no loop.
    cmdlet(&e, &["Enable-JournalRule", "off"]).await;
    cmdlet(&e, &["New-JournalRule", "-Name", "second", "-JournalEmailAddress", "dave@example.test", "-Enabled", "$true"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Two targets").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1);
    assert_eq!(inbox(&e, "dave@example.test").await.len(), 1);
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 3);
}

#[tokio::test]
async fn two_rules_to_one_address_make_one_report() {
    let e = lab().await;
    rule(&e, "a", &[]).await;
    rule(&e, "b", &["-Recipient", "bob@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Once").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1);
}

#[tokio::test]
async fn mail_to_the_ndr_mailbox_alone_is_not_journaled_and_its_sender_gets_no_report() {
    let e = lab().await;
    cmdlet(&e, &["Set-TransportConfig", "-JournalingReportNdrTo", "ndr@example.test"]).await;
    rule(&e, "all", &[]).await;
    send(&e, "alice@example.test", "ndr@example.test", "", &[], "To the NDR box").await;
    assert_eq!(inbox(&e, "ndr@example.test").await.len(), 1);
    assert!(inbox(&e, "carol@example.test").await.is_empty(), "IsDestinationJournalNdrDC");
    // With another recipient it is journaled.
    send(&e, "alice@example.test", "ndr@example.test", "bob@example.test", &[], "Both").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1);
    // The report comes from the NDR address.
    let r = text(&inbox(&e, "carol@example.test").await[0]);
    assert!(r.contains("Return-Path: ndr@example.test"), "{r}");
}

#[tokio::test]
async fn a_report_to_an_unknown_address_fails_to_the_ndr_mailbox_not_to_the_sender() {
    let e = lab().await;
    cmdlet(&e, &["Set-TransportConfig", "-JournalingReportNdrTo", "ndr@example.test"]).await;
    cmdlet(&e, &["New-JournalRule", "-Name", "bad", "-JournalEmailAddress", "nobody@example.test", "-Enabled", "$true"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Lost report").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    // Lab: the DSN (550 5.1.10 RESOLVER.ADR.RecipientNotFound) is delivered to the JournalingReportNdrTo mailbox; the sender gets none.
    let n = inbox(&e, "ndr@example.test").await;
    assert_eq!(n.len(), 1, "an NDR of the report");
    assert!(text(&n[0]).contains("Undeliverable") && text(&n[0]).contains("nobody@example.test"), "{}", text(&n[0]));
    assert!(inbox(&e, "alice@example.test").await.is_empty(), "the sender is not told");
}

#[tokio::test]
async fn a_non_ascii_subject_makes_a_latin1_quoted_printable_text_part() {
    let e = lab().await;
    rule(&e, "all", &[]).await;
    smtp(&e, "ext@remote.test", &["bob@example.test"], "From: ext@remote.test\r\nTo: bob@example.test\r\nSubject: =?utf-8?B?w7xuw68=?=\r\n\r\nx").await;
    let r = text(&inbox(&e, "carol@example.test").await[0]);
    assert!(r.contains("charset=\"iso-8859-1\"") && r.contains("Content-Transfer-Encoding: quoted-printable") && r.contains("Subject: =FCn=EF"), "{r}");
}

#[tokio::test]
async fn a_forwarded_mailbox_is_journaled_once_per_pass_and_marked() {
    let e = lab().await;
    cmdlet(&e, &["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "dave@example.test", "-DeliverToMailboxAndForward", "$true"]).await;
    rule(&e, "all", &[]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Forwarded").await;
    assert_eq!(inbox(&e, "dave@example.test").await.len(), 1);
    let j = inbox(&e, "carol@example.test").await;
    // The resubmitted copy has a new recipient (`CheckRecipientsChanged`), so it is journaled again.
    assert_eq!(j.len(), 2, "{}", j.iter().map(|m| text(m)).collect::<Vec<_>>().join("\n====\n"));
}

#[tokio::test]
async fn the_database_journal_recipient_journals_mailbox_mail_without_a_rule() {
    let e = lab().await;
    cmdlet(&e, &["Set-MailboxDatabase", "Mailbox Database", "-JournalRecipient", "carol@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Premium").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1);
    // Mail between outsiders that is not delivered to a mailbox is not journaled; mail from a mailbox is.
    cmdlet(&e, &["Set-MailboxDatabase", "Mailbox Database", "-JournalRecipient", "$null"]).await;
    send(&e, "alice@example.test", "bob@example.test", "", &[], "Cleared").await;
    assert_eq!(inbox(&e, "carol@example.test").await.len(), 1);
}
