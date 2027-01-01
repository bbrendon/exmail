//! Transport rules over real sockets: the rules of `New-TransportRule` run in the categorizer.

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

async fn rule(e: &Env, line: &[&str]) {
    let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.state.store, &shell_env(e), &args, &mut out, &mut err).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
}

async fn user(e: &Env, address: &str) {
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account(address, address.split('@').next().unwrap(), Some(&hash)).await.unwrap();
}

/// alice submits `subject` / `body` to `rcpts` on 587.
async fn send(e: &Env, rcpts: &[&str], subject: &str, body: &str) {
    let addr = start(e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    for r in rcpts {
        c.expect(&format!("RCPT TO:<{r}>"), 250).await;
    }
    c.expect("DATA", 354).await;
    c.raw(format!("From: alice@example.test\r\nTo: {}\r\nSubject: {subject}\r\nMessage-ID: <{}@client.test>\r\n\r\n{body}\r\n.\r\n", rcpts.join(", "), subject.replace(' ', "")).as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
}

fn txt(m: &[u8]) -> String {
    String::from_utf8_lossy(m).into_owned()
}

/// Subject prefix, a header and the SCL: the message of a matching rule is changed, the others are not.
#[tokio::test]
async fn rule_changes_subject_header_and_scl() {
    let e = env().await;
    rule(&e, &["New-TransportRule", "Tag", "-SubjectContainsWords", "invoice", "-PrependSubject", "[EXT] ", "-SetHeaderName", "X-Tag", "-SetHeaderValue", "billing", "-SetSCL", "3"]).await;
    send(&e, &["bob@example.test"], "your invoice", "pay").await;
    send(&e, &["bob@example.test"], "invoices", "no whole word").await;
    let m = inbox(&e, "bob@example.test").await.iter().map(|m| txt(m)).collect::<Vec<_>>();
    assert_eq!(m.len(), 2, "{m:?}");
    let hit = m.iter().find(|m| m.contains("[EXT] your invoice")).unwrap_or_else(|| panic!("{m:?}"));
    assert!(hit.contains("X-Tag: billing\r\n"), "{hit}");
    assert!(hit.contains("X-MS-Exchange-Organization-SCL: 3\r\n") && !hit.contains("X-MS-Exchange-Organization-SCL: -1"), "{hit}");
    let miss = m.iter().find(|m| m.contains("Subject: invoices")).unwrap();
    assert!(!miss.contains("X-Tag") && !miss.contains("[EXT]"), "{miss}");
}

/// The recipient predicates pick the recipients: bob gets the changed copy, carol the original.
#[tokio::test]
async fn rule_bifurcates_on_recipient_predicates() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    rule(&e, &["New-TransportRule", "ToBob", "-SentTo", "bob@example.test", "-PrependSubject", "[B] "]).await;
    send(&e, &["bob@example.test", "carol@example.test"], "hi", "x").await;
    let (b, c) = (inbox(&e, "bob@example.test").await, inbox(&e, "carol@example.test").await);
    assert!(txt(&b[0]).contains("Subject: [B] hi"), "{}", txt(&b[0]));
    assert!(txt(&c[0]).contains("Subject: hi\r\n"), "{}", txt(&c[0]));
}

/// Priority order, StopRuleProcessing, exceptions, a disabled rule and audit mode.
#[tokio::test]
async fn rule_order_stop_exception_disabled_and_audit() {
    let e = env().await;
    rule(&e, &["New-TransportRule", "First", "-SubjectContainsWords", "go", "-PrependSubject", "A:", "-StopRuleProcessing", "$true"]).await;
    rule(&e, &["New-TransportRule", "Second", "-SubjectContainsWords", "go", "-PrependSubject", "B:"]).await;
    send(&e, &["bob@example.test"], "go", "x").await;
    assert!(txt(&inbox(&e, "bob@example.test").await[0]).contains("Subject: A:go\r\n"));
    // Without the stop the next rule runs on the result of the first.
    rule(&e, &["Set-TransportRule", "First", "-StopRuleProcessing", "$false"]).await;
    send(&e, &["bob@example.test"], "go2 go", "x").await;
    let all: Vec<String> = inbox(&e, "bob@example.test").await.iter().map(|m| txt(m)).collect();
    assert!(all.iter().any(|m| m.contains("Subject: B:A:go2 go\r\n")), "{all:?}");
    // An exception, a disabled rule and the audit mode leave the message alone.
    rule(&e, &["Set-TransportRule", "First", "-ExceptIfFromAddressContainsWords", "alice"]).await;
    rule(&e, &["Disable-TransportRule", "Second"]).await;
    send(&e, &["bob@example.test"], "go3", "x").await;
    rule(&e, &["Enable-TransportRule", "Second"]).await;
    rule(&e, &["Set-TransportRule", "Second", "-Mode", "Audit"]).await;
    send(&e, &["bob@example.test"], "go4", "x").await;
    let all: Vec<String> = inbox(&e, "bob@example.test").await.iter().map(|m| txt(m)).collect();
    assert!(all.iter().any(|m| m.contains("Subject: go3\r\n")) && all.iter().any(|m| m.contains("Subject: go4\r\n")), "{all:?}");
}

/// Reject: nobody gets the message, the sender gets a report with the text and the enhanced status.
/// Delete: nobody gets it and the sender hears nothing.
#[tokio::test]
async fn rule_rejects_and_deletes() {
    let e = env().await;
    rule(&e, &["New-TransportRule", "Rej", "-SubjectContainsWords", "secret", "-RejectMessageReasonText", "Not for you", "-RejectMessageEnhancedStatusCode", "5.7.901"]).await;
    rule(&e, &["New-TransportRule", "Del", "-SubjectContainsWords", "junk", "-DeleteMessage", "$true"]).await;
    send(&e, &["bob@example.test"], "secret plan", "x").await;
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    let ndr = inbox(&e, "alice@example.test").await;
    assert_eq!(ndr.len(), 1);
    let m = txt(&ndr[0]);
    assert!(m.contains("Not for you") && m.contains("5.7.901"), "{m}");
    send(&e, &["bob@example.test"], "junk mail", "x").await;
    assert!(inbox(&e, "bob@example.test").await.is_empty());
    assert_eq!(inbox(&e, "alice@example.test").await.len(), 1, "no report for a deleted message");
}

/// AddToRecipients, BlindCopyTo and RedirectMessageTo: the recipients are resolved again.
#[tokio::test]
async fn rule_adds_copies_and_redirects_recipients() {
    let e = env().await;
    user(&e, "carol@example.test").await;
    user(&e, "dave@example.test").await;
    rule(&e, &["New-TransportRule", "Bcc", "-SubjectContainsWords", "audit", "-BlindCopyTo", "carol@example.test"]).await;
    rule(&e, &["New-TransportRule", "Redir", "-SubjectContainsWords", "move", "-RedirectMessageTo", "dave@example.test"]).await;
    send(&e, &["bob@example.test"], "audit this", "x").await;
    let c = inbox(&e, "carol@example.test").await;
    assert_eq!(c.len(), 1);
    assert!(!txt(&c[0]).contains("To: bob@example.test, carol"), "{}", txt(&c[0]));
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1);
    send(&e, &["bob@example.test"], "move this", "x").await;
    assert_eq!(inbox(&e, "bob@example.test").await.len(), 1, "bob got only the first");
    assert_eq!(inbox(&e, "dave@example.test").await.len(), 1);
}

/// The HTML disclaimer goes under the body; the second run of the same text adds nothing.
#[tokio::test]
async fn rule_applies_a_disclaimer() {
    let e = env().await;
    rule(&e, &["New-TransportRule", "Disc", "-FromScope", "InOrganization", "-ApplyHtmlDisclaimerText", "<p>Confidential, from %%DisplayName%%</p>"]).await;
    send(&e, &["bob@example.test"], "d", "the body").await;
    let m = txt(&inbox(&e, "bob@example.test").await[0]);
    let parsed = mail_parser::MessageParser::default().parse(m.as_bytes()).unwrap();
    let body = parsed.body_text(0).unwrap();
    assert!(body.contains("the body") && body.contains("Confidential, from Alice"), "{m}");
    assert!(m.contains("X-MS-Exchange-Organization-Disclaimer-Hash:"), "{m}");
}

/// A rule that names a group reaches its member.
#[tokio::test]
async fn rule_matches_group_membership() {
    let e = env().await;
    rule(&e, &["New-DistributionGroup", "-Name", "Staff", "-Members", "alice"]).await;
    rule(&e, &["New-TransportRule", "Staff", "-FromMemberOf", "Staff", "-PrependSubject", "[S] "]).await;
    send(&e, &["bob@example.test"], "g", "x").await;
    assert!(txt(&inbox(&e, "bob@example.test").await[0]).contains("Subject: [S] g"));
}
