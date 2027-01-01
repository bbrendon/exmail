//! Message moderation end to end: hold, approval request, decision, rejection, expiry. The expected behaviour is
//! the trace in analysis/96-moderation-trace.md (ApprovalProcessingAgent, ApprovalAssistant, ModeratedDLApplication).

use super::*;
use crate::moderation;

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

/// bob is moderated by carol; alice is the sender.
async fn lab(extra: &[&str]) -> Env {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    cmdlet(&e, &["Set-Mailbox", "bob", "-ModerationEnabled", "$true", "-ModeratedBy", "carol@example.test"]).await;
    if !extra.is_empty() {
        cmdlet(&e, extra).await;
    }
    e
}

async fn account(e: &Env, a: &str) -> ex_store::Account {
    e.state.store.account_by_address(a).await.unwrap().unwrap()
}

/// (id, class) of every item in Deleted Items.
async fn deleted(e: &Env, addr: &str) -> Vec<(i64, String)> {
    let acct = account(e, addr).await;
    let f = e.state.store.folder_by_role(acct.id, FolderRole::DeletedItems).await.unwrap();
    e.state.store.items(acct.id, f.id).await.unwrap().into_iter().map(|i| (i.id, i.item_class)).collect()
}

/// (class, raw) of every item in the Inbox.
async fn items(e: &Env, addr: &str) -> Vec<(String, String)> {
    let acct = account(e, addr).await;
    let f = e.state.store.folder_by_role(acct.id, FolderRole::Inbox).await.unwrap();
    let mut out = vec![];
    for it in e.state.store.items(acct.id, f.id).await.unwrap() {
        let raw = e.state.store.item_content(&it).await.unwrap();
        // The raw message plus its decoded text (the notices are base64 HTML).
        let mut text = String::from_utf8_lossy(&raw).into_owned();
        if let Some(m) = mail_parser::MessageParser::default().parse(&raw) {
            for i in 0..m.html_body().count() {
                text.push('\n');
                text.push_str(&m.body_html(i).unwrap_or_default());
            }
        }
        out.push((it.item_class.clone(), text));
    }
    out
}

async fn send(e: &Env, from: &str, to: &str, subject: &str, extra: &str) {
    let a = account(e, from).await;
    let raw = format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <{subject}@client.test>\r\n{extra}\r\nbody of {subject}\r\n");
    submit(&e.state, &a, raw.as_bytes(), &[]).await.unwrap();
}

fn request_id(m: &str) -> String {
    m.lines().find_map(|l| l.strip_prefix("Message-ID: ")).unwrap().trim().to_owned()
}

/// carol's vote: a reply to the arbitration mailbox with `PidLidVerbResponse` and the `PidTagReportTag` of the request
/// she answers (what Outlook's MAPI submission carries).
async fn vote(e: &Env, who: &str, button: &str, req: &str, comment: &str) {
    let tag = moderation::load_all(&e.state).into_iter().find(|p| p.request_id == req).map(|p| p.correlation).unwrap_or_default();
    vote_tagged(e, who, button, tag, comment).await;
}

async fn vote_tagged(e: &Env, who: &str, button: &str, report_tag: Vec<u8>, comment: &str) {
    let a = account(e, who).await;
    let arb = moderation::arbitration_address(&e.state);
    let raw = format!("From: {who}\r\nTo: {arb}\r\nSubject: {button}: Hello\r\n\r\n{comment}\r\n");
    let forwarding = crate::delivery::Forwarding { vote: Some(crate::delivery::Vote { response: button.to_owned(), report_tag }), ..Default::default() };
    crate::delivery::submit_with_history(&e.state, &a, raw.as_bytes(), &[], Vec::new(), forwarding).await.unwrap();
}

#[tokio::test]
async fn a_moderated_recipient_is_held_and_the_moderator_gets_a_request() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    assert!(items(&e, "bob@example.test").await.is_empty(), "no copy for the recipient");
    let c = items(&e, "carol@example.test").await;
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].0, "IPM.Note.Microsoft.Approval.Request");
    let m = &c[0].1;
    assert!(m.contains("Subject: Approval requested:Hello"), "{m}");
    assert!(m.contains("From: \"Alice\" <alice@example.test>") || m.contains("alice@example.test"), "{m}");
    assert!(m.contains(&format!("Reply-To: {}", moderation::arbitration_address(&e.state))), "{m}");
    assert!(m.contains("message/rfc822") && m.contains("body of Hello"), "the original is attached: {m}");
    assert_eq!(moderation::load_all(&e.state).len(), 1);
    // The pending item expires after two days.
    let p = &moderation::load_all(&e.state)[0];
    assert_eq!(p.expires - p.created, 2 * 86_400);
}

#[tokio::test]
async fn exempt_senders_are_delivered_directly() {
    let e = lab(&[]).await;
    // The moderator herself.
    send(&e, "carol@example.test", "bob@example.test", "Direct", "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
    assert!(moderation::load_all(&e.state).is_empty());
    // A bypass entry.
    cmdlet(&e, &["Set-Mailbox", "bob", "-BypassModerationFromSendersOrMembers", "alice@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "Bypass", "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 2);
    assert!(moderation::load_all(&e.state).is_empty());
}

#[tokio::test]
async fn a_forged_approval_header_does_not_release_the_message() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Forged", "X-MS-Exchange-Organization-Approval-Approved: bob@example.test\r\nX-MS-Exchange-Organization-Approval-Initiator: ModeratedTransport\r\n").await;
    assert!(items(&e, "bob@example.test").await.is_empty());
    assert_eq!(moderation::load_all(&e.state).len(), 1);
    // And from the network (anonymous relay).
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO t.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: ext@remote.test\r\nTo: bob@example.test\r\nSubject: Net\r\nX-MS-Exchange-Organization-Approval-Approved: bob@example.test\r\n\r\nx\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    assert!(items(&e, "bob@example.test").await.is_empty());
    assert_eq!(moderation::load_all(&e.state).len(), 2);
}

#[tokio::test]
async fn approving_releases_the_message_once_and_recalls_the_request() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let req = request_id(&items(&e, "carol@example.test").await[0].1);
    vote(&e, "carol@example.test", "Approve", &req, "").await;
    let bob = items(&e, "bob@example.test").await;
    assert_eq!(bob.len(), 1, "released");
    assert!(bob[0].1.contains("body of Hello") && bob[0].1.contains("alice@example.test"));
    // The recall is consumed (no "Decision processed" item in the Inbox); the request is
    // stamped and moved to Deleted Items (lab 2026-12-22).
    let carol = items(&e, "carol@example.test").await;
    assert!(carol.iter().all(|(c, _)| c != "IPM.Note.Microsoft.Approval.Request" && c != "IPM.Note.Microsoft.Approval.Request.Recall"), "{carol:?}");
    let moved = deleted(&e, "carol@example.test").await;
    assert_eq!(moved.len(), 1, "{moved:?}");
    let carol_acct = account(&e, "carol@example.test").await;
    let d = crate::item_decision(&e.state, carol_acct.id, moved[0].0).await.expect("the decision is stamped");
    assert_eq!((d.decision, d.maker.as_deref()), (1, Some("Carol")), "the maker is the display name, as the lab stamps it");
    assert!(d.time.is_some_and(|t| (chrono::Utc::now().timestamp() - t).abs() < 120));
    // A second vote is told the decision made, and nothing is delivered twice.
    vote(&e, "carol@example.test", "Reject", &req, "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
    let carol = items(&e, "carol@example.test").await;
    assert!(carol.iter().any(|(_, m)| m.contains("Decision reply that can&#39;t") || m.contains("Decision reply that can't be processed:")), "{carol:?}");
    assert!(carol.iter().any(|(_, m)| m.contains("has already replied with 'Approve'")), "{carol:?}");
}

#[tokio::test]
async fn a_moderated_group_is_expanded_after_approval() {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    cmdlet(&e, &["New-DistributionGroup", "-Name", "sales", "-PrimarySmtpAddress", "sales@example.test"]).await;
    cmdlet(&e, &["Add-DistributionGroupMember", "-Identity", "sales", "-Member", "bob@example.test"]).await;
    cmdlet(&e, &["Set-DistributionGroup", "sales", "-RequireSenderAuthenticationEnabled", "$false", "-ModerationEnabled", "$true", "-ModeratedBy", "carol@example.test"]).await;
    send(&e, "alice@example.test", "sales@example.test", "Hello", "").await;
    assert!(items(&e, "bob@example.test").await.is_empty());
    let req = request_id(&items(&e, "carol@example.test").await[0].1);
    vote(&e, "carol@example.test", "Approve", &req, "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
}

#[tokio::test]
async fn rejecting_tells_the_sender_with_the_comments() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let req = request_id(&items(&e, "carol@example.test").await[0].1);
    vote(&e, "carol@example.test", "Reject", &req, "Not this quarter").await;
    assert!(items(&e, "bob@example.test").await.is_empty());
    let alice = items(&e, "alice@example.test").await;
    let n = alice.iter().find(|(c, _)| c == "IPM.Note.Microsoft.Approval.Reply.Reject").unwrap_or_else(|| panic!("{alice:?}"));
    assert!(n.1.contains("Subject: Rejected: Hello") && n.1.contains("Your message was rejected by a moderator for these recipients."), "{}", n.1);
    assert!(n.1.contains("Moderator comments:") && n.1.contains("Not this quarter"), "{}", n.1);
}

#[tokio::test]
async fn no_notices_when_notifications_are_never() {
    let e = lab(&["Set-Mailbox", "bob", "-SendModerationNotifications", "Never"]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let req = request_id(&items(&e, "carol@example.test").await[0].1);
    vote(&e, "carol@example.test", "Reject", &req, "").await;
    assert!(items(&e, "alice@example.test").await.iter().all(|(c, _)| !c.starts_with("IPM.Note.Microsoft.Approval")));
}

#[tokio::test]
async fn only_a_moderator_may_decide() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let req = request_id(&items(&e, "carol@example.test").await[0].1);
    // alice (the sender) votes for herself: refused with 5.7.126 in a report, nothing released.
    vote(&e, "alice@example.test", "Approve", &req, "").await;
    assert!(items(&e, "bob@example.test").await.is_empty());
    let alice = items(&e, "alice@example.test").await;
    assert!(alice.iter().any(|(_, m)| m.contains("APPROVAL.NotAuthorized")), "{alice:?}");
    assert_eq!(moderation::load_all(&e.state)[0].status, moderation::Status::Unhandled);
}

#[tokio::test]
async fn an_undecided_request_expires_and_everybody_is_told() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    moderation::expire_due(&e.state, chrono::Utc::now().timestamp() + 3 * 86_400).await;
    assert!(moderation::load_all(&e.state).is_empty());
    let alice = items(&e, "alice@example.test").await;
    assert!(alice.iter().any(|(_, m)| m.contains("Subject: Expired: Hello") && m.contains("Your message has expired without any moderator decision for the following recipients.")), "{alice:?}");
    // The expiry recall is consumed as well: the request leaves the Inbox (ExpiryTime stamped, moved to Deleted Items).
    let carol = items(&e, "carol@example.test").await;
    assert!(carol.is_empty(), "{carol:?}");
    assert_eq!(deleted(&e, "carol@example.test").await.len(), 1);
    // Not before.
    send(&e, "alice@example.test", "bob@example.test", "Again", "").await;
    moderation::expire_due(&e.state, chrono::Utc::now().timestamp() + 86_400).await;
    assert_eq!(moderation::load_all(&e.state).len(), 1);
}

/// What `VotingInfo.AddOption` stamps on the request, read from the overlay the MAPI download path serves.
#[tokio::test]
async fn the_request_carries_the_voting_properties() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let carol = account(&e, "carol@example.test").await;
    let f = e.state.store.folder_by_role(carol.id, FolderRole::Inbox).await.unwrap();
    let item = e.state.store.items(carol.id, f.id).await.unwrap().remove(0);
    let overlay = e.state.store.item_overlay(carol.id, item.id).await.unwrap();
    let find = |tag: u32| overlay.iter().find(|b| b.tag == tag).unwrap_or_else(|| panic!("tag {tag:08X} missing in {overlay:?}"));
    let p = &moderation::load_all(&e.state)[0];
    assert_eq!(p.correlation.len(), 16);
    // ReportTag: u16 length (NSPI style u32?) then the GUID: the blob ends with the correlation.
    assert!(find(0x0031_0102).value.ends_with(&p.correlation));
    find(0x0C17_000B);
    find(0x0063_000B);
    // The verb stream is a named property of carol's mailbox: PSETID_Common 0x8520.
    let key = ex_store::NamedPropKey::Lid { guid: uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046), lid: 0x8520 };
    let id = e.state.store.named_property_ids(carol.id, &[key], false).await.unwrap()[0].expect("allocated");
    let stream = find(u32::from(id) << 16 | 0x0102);
    assert!(stream.value.windows(7).any(|w| w == b"Approve"), "the Approve button is in the stream");
    // The request references the original and the initiation: what a moderator's NDR or out-of-office reply repeats.
    let m = &items(&e, "carol@example.test").await[0].1;
    assert!(m.contains(&format!("References: <Hello@client.test> {}", p.init_id)), "{m}");
    assert!(m.contains(&format!("X-MS-Exchange-Moderation-Loop: {}", moderation::arbitration_address(&e.state))), "{m}");
}

#[tokio::test]
async fn a_vote_needs_its_properties() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    // The subject alone decides nothing (Exchange reads PidLidVerbResponse only): the reply is invalid mail.
    let a = account(&e, "carol@example.test").await;
    let arb = moderation::arbitration_address(&e.state);
    let raw = format!("From: carol@example.test\r\nTo: {arb}\r\nSubject: Approve: Hello\r\n\r\nyes\r\n");
    submit(&e.state, &a, raw.as_bytes(), &[]).await.unwrap();
    assert!(items(&e, "bob@example.test").await.is_empty());
    assert_eq!(moderation::load_all(&e.state)[0].status, moderation::Status::Unhandled);
    assert!(items(&e, "carol@example.test").await.iter().any(|(_, m)| m.contains("APPROVAL.InvalidContent")));
    // A report tag that matches no request: the decision does not apply.
    vote_tagged(&e, "carol@example.test", "Approve", vec![7; 16], "").await;
    assert!(items(&e, "bob@example.test").await.is_empty());
    assert!(items(&e, "carol@example.test").await.iter().any(|(_, m)| m.contains("Your decision does not apply.")));
    // An oversized tag never matches either.
    vote_tagged(&e, "carol@example.test", "Approve", vec![1; 300], "").await;
    assert_eq!(moderation::load_all(&e.state)[0].status, moderation::Status::Unhandled);
    // Any text but the approve text rejects.
    let tag = moderation::load_all(&e.state)[0].correlation.clone();
    vote_tagged(&e, "carol@example.test", "Nope", tag, "").await;
    assert_eq!(moderation::load_all(&e.state)[0].status, moderation::Status::Rejected);
}

/// carol's report or out-of-office reply to the request in her Inbox (`kind` is what the transport knows it to be).
async fn answer_request(e: &Env, who: &str, kind: crate::delivery::MsgType) {
    let inbox = items(e, who).await;
    let req = inbox.iter().find(|(c, _)| c == "IPM.Note.Microsoft.Approval.Request").unwrap().1.clone();
    answer_given_request(e, who, kind, &req).await;
}

/// [`answer_request`] for a request that was read earlier (a decision moves it out of the Inbox).
async fn answer_given_request(e: &Env, who: &str, kind: crate::delivery::MsgType, req: &str) {
    let a = account(e, who).await;
    let refs = req.lines().find_map(|l| l.strip_prefix("References: ")).unwrap().trim().to_owned();
    let id = request_id(req);
    let arb = moderation::arbitration_address(&e.state);
    let raw = format!("From: {who}\r\nTo: {arb}\r\nSubject: Automatic reply: Hello\r\nReferences: {refs} {id}\r\n\r\nout\r\nFinal-Recipient: rfc822;{who}\r\n");
    let forwarding = crate::delivery::Forwarding { msg_type: Some(kind), ..Default::default() };
    crate::delivery::submit_with_history(&e.state, &a, raw.as_bytes(), &[], Vec::new(), forwarding).await.unwrap();
}

async fn two_moderators() -> Env {
    let e = lab(&[]).await;
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("dave@example.test", "Dave", Some(&hash)).await.unwrap();
    cmdlet(&e, &["Set-Mailbox", "bob", "-ModeratedBy", "carol@example.test,dave@example.test"]).await;
    e
}

fn notices(items: &[(String, String)], prefix: &str) -> usize {
    items.iter().filter(|(c, m)| c == "IPM.Note.Microsoft.Approval.Reply" && m.contains(&format!("Subject: {prefix}"))).count()
}

#[tokio::test]
async fn when_every_moderator_returns_a_report_the_sender_is_told_once() {
    let e = two_moderators().await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    answer_request(&e, "carol@example.test", crate::delivery::MsgType::Ndr).await;
    assert_eq!(notices(&items(&e, "alice@example.test").await, "Moderators"), 0, "one of two is not enough");
    answer_request(&e, "dave@example.test", crate::delivery::MsgType::Ndr).await;
    let alice = items(&e, "alice@example.test").await;
    assert_eq!(notices(&alice, "Moderators cannot be reached: Hello"), 1, "{alice:?}");
    assert!(alice.iter().any(|(_, m)| m.contains("Your message won't be delivered to the following recipients because moderators can't be reached.")));
    // Still pending: a decision after the notice works (the request is not recalled).
    let p = moderation::load_all(&e.state).remove(0);
    assert!(p.ndr_oof_handled && p.status == moderation::Status::Unhandled);
    vote_tagged(&e, "carol@example.test", "Approve", p.correlation.clone(), "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
}

#[tokio::test]
async fn away_moderators_get_their_own_notice() {
    let e = two_moderators().await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    answer_request(&e, "carol@example.test", crate::delivery::MsgType::Ndr).await;
    answer_request(&e, "dave@example.test", crate::delivery::MsgType::InternalOof).await;
    let alice = items(&e, "alice@example.test").await;
    assert_eq!(notices(&alice, "Moderators are Away:  Hello"), 1, "{alice:?}");
    assert!(alice.iter().any(|(_, m)| m.contains("because moderators are not available or are away for an extended period.")));
}

#[tokio::test]
async fn a_report_after_a_decision_or_without_references_changes_nothing() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let req_text = items(&e, "carol@example.test").await[0].1.clone();
    let req = request_id(&req_text);
    // No References: ignored.
    let a = account(&e, "carol@example.test").await;
    let arb = moderation::arbitration_address(&e.state);
    let raw = format!("From: carol@example.test\r\nTo: {arb}\r\nSubject: Automatic reply: Hello\r\n\r\nout\r\n");
    let forwarding = crate::delivery::Forwarding { msg_type: Some(crate::delivery::MsgType::InternalOof), ..Default::default() };
    crate::delivery::submit_with_history(&e.state, &a, raw.as_bytes(), &[], Vec::new(), forwarding).await.unwrap();
    assert_eq!(moderation::load_all(&e.state)[0].oofed, 0);
    vote(&e, "carol@example.test", "Reject", &req, "").await;
    answer_given_request(&e, "carol@example.test", crate::delivery::MsgType::Ndr, &req_text).await;
    let alice = items(&e, "alice@example.test").await;
    assert_eq!(notices(&alice, "Moderators"), 0, "{alice:?}");
}

#[tokio::test]
async fn no_unreachable_notice_when_notifications_are_never() {
    let e = lab(&["Set-Mailbox", "bob", "-SendModerationNotifications", "Never"]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    answer_request(&e, "carol@example.test", crate::delivery::MsgType::Ndr).await;
    assert_eq!(notices(&items(&e, "alice@example.test").await, "Moderators"), 0);
}

#[tokio::test]
async fn a_message_with_the_loop_header_is_not_moderated_again_and_nobody_is_told() {
    let e = lab(&[]).await;
    let arb = moderation::arbitration_address(&e.state);
    send(&e, "alice@example.test", "bob@example.test", "Looped", &format!("X-MS-Exchange-Moderation-Loop: {arb}\r\n")).await;
    assert!(moderation::load_all(&e.state).is_empty());
    assert!(items(&e, "bob@example.test").await.is_empty());
    assert!(items(&e, "carol@example.test").await.is_empty());
    assert!(items(&e, "alice@example.test").await.is_empty(), "no report (DsnRequested Never)");
    // Any value counts (ModXLoopMaximumCount = 1).
    send(&e, "alice@example.test", "bob@example.test", "Looped2", "X-MS-Exchange-Moderation-Loop: other@example.test\r\n").await;
    assert!(moderation::load_all(&e.state).is_empty());
}

#[tokio::test]
async fn a_transport_rule_holds_the_message_for_all_its_recipients_and_approval_releases_it_once() {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    e.state.store.create_account("dave@example.test", "Dave", Some(&hash)).await.unwrap();
    cmdlet(&e, &["New-TransportRule", "-Name", "Budget", "-SubjectContainsWords", "Budget", "-ModerateMessageByUser", "carol@example.test"]).await;
    // A message the rule does not match goes straight through.
    send(&e, "alice@example.test", "bob@example.test", "Lunch", "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
    // The matching one is held: nothing for bob or dave, one request, no report to the sender.
    send(&e, "alice@example.test", "bob@example.test, dave@example.test", "Budget", "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
    assert!(items(&e, "dave@example.test").await.is_empty());
    let pending = moderation::load_all(&e.state);
    assert_eq!(pending.len(), 1, "one initiation for the whole envelope");
    assert_eq!(pending[0].rcpts(), ["bob@example.test", "dave@example.test"]);
    let carol = items(&e, "carol@example.test").await;
    assert_eq!(carol.len(), 1);
    assert_eq!(carol[0].0, "IPM.Note.Microsoft.Approval.Request");
    assert!(carol[0].1.contains("Subject: Approval requested:Budget") && carol[0].1.contains("Bob") && carol[0].1.contains("Dave"), "{}", carol[0].1);
    assert!(items(&e, "alice@example.test").await.is_empty());
    // Approve: both get it, once, and the rule does not hold it again.
    let req = request_id(&carol[0].1);
    vote(&e, "carol@example.test", "Approve", &req, "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 2);
    assert_eq!(items(&e, "dave@example.test").await.len(), 1);
    assert_eq!(moderation::load_all(&e.state).iter().filter(|p| p.status == moderation::Status::Unhandled).count(), 0);
    // Reject tells the sender.
    send(&e, "alice@example.test", "bob@example.test", "Budget again", "").await;
    let req = request_id(&items(&e, "carol@example.test").await.iter().find(|(_, m)| m.contains("Approval requested:Budget again")).unwrap().1);
    vote(&e, "carol@example.test", "Reject", &req, "").await;
    assert!(items(&e, "alice@example.test").await.iter().any(|(c, m)| c == "IPM.Note.Microsoft.Approval.Reply.Reject" && m.contains("Rejected: Budget again")));
}

#[tokio::test]
async fn moderation_by_the_senders_manager_needs_a_manager() {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    cmdlet(&e, &["New-TransportRule", "-Name", "Boss", "-SubjectContainsWords", "Budget", "-ModerateMessageByManager", "$true"]).await;
    // No manager: nothing happens.
    send(&e, "alice@example.test", "bob@example.test", "Budget", "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
    assert!(moderation::load_all(&e.state).is_empty());
    cmdlet(&e, &["Set-User", "alice", "-Manager", "carol@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "Budget", "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1, "held now");
    assert_eq!(moderation::load_all(&e.state).len(), 1);
    assert_eq!(moderation::load_all(&e.state)[0].moderators, ["carol@example.test"]);
    // A loop (a header it already carries) drops the message without a report.
    let arb = moderation::arbitration_address(&e.state);
    send(&e, "alice@example.test", "bob@example.test", "Budget", &format!("X-MS-Exchange-Moderation-Loop: {arb}\r\n")).await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
    assert_eq!(moderation::load_all(&e.state).len(), 1);
}

#[tokio::test]
async fn the_moderation_messages_are_not_journaled_but_the_released_message_is() {
    let e = env().await;
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    cmdlet(&e, &["New-JournalRule", "-Name", "all", "-JournalEmailAddress", "carol@example.test", "-Enabled", "$true"]).await;
    cmdlet(&e, &["New-TransportRule", "-Name", "Budget", "-SubjectContainsWords", "Budget", "-ModerateMessageByUser", "carol@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "Budget", "").await;
    let carol = items(&e, "carol@example.test").await;
    // Only the approval request reached the moderator (carol also journals): no journal report yet.
    assert!(carol.iter().all(|(c, _)| c == "IPM.Note.Microsoft.Approval.Request"), "{carol:?}");
    let req = request_id(&carol[0].1);
    vote(&e, "carol@example.test", "Approve", &req, "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1);
    let carol = items(&e, "carol@example.test").await;
    assert_eq!(carol.iter().filter(|(_, m)| m.contains("X-MS-Journal-Report")).count(), 1, "{carol:?}");
}

/// carol's reply as plain MIME (no in-process vote): the two properties are in a `winmail.dat` part, the way a client that
/// writes the vote into the message itself (EWS `MimeContent`, ActiveSync `SendMail`) carries them.
async fn tnef_vote(e: &Env, who: &str, button: &str, tag: &[u8]) {
    use base64::Engine;
    let a = account(e, who).await;
    let arb = moderation::arbitration_address(&e.state);
    let tnef = base64::engine::general_purpose::STANDARD.encode(crate::tnef::encode_vote(button, tag));
    let raw = format!(
        "From: {who}\r\nTo: {arb}\r\nSubject: {button}: Hello\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nno comment\r\n\
         --b1\r\nContent-Type: application/ms-tnef; name=\"winmail.dat\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{tnef}\r\n--b1--\r\n"
    );
    submit(&e.state, &a, raw.as_bytes(), &[]).await.unwrap();
}

#[tokio::test]
async fn a_vote_in_a_tnef_part_decides_like_the_mapi_one() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let tag = moderation::load_all(&e.state)[0].correlation.clone();
    tnef_vote(&e, "carol@example.test", "Approve", &tag).await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1, "approved: delivered");
    send(&e, "alice@example.test", "bob@example.test", "Second", "").await;
    let tag = moderation::load_all(&e.state).into_iter().find(|p| p.subject.contains("Second")).unwrap().correlation;
    tnef_vote(&e, "carol@example.test", "Reject", &tag).await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1, "rejected: nothing more delivered");
    assert!(items(&e, "alice@example.test").await.iter().any(|(c, _)| c == "IPM.Note.Microsoft.Approval.Reply.Reject"), "the sender is told");
}

#[tokio::test]
async fn a_tnef_vote_of_a_stranger_or_without_the_part_decides_nothing() {
    let e = lab(&[]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let tag = moderation::load_all(&e.state)[0].correlation.clone();
    // alice is not a moderator: the arbitration mailbox refuses (550 5.7.126).
    let a = account(&e, "alice@example.test").await;
    let arb = moderation::arbitration_address(&e.state);
    use base64::Engine;
    let tnef = base64::engine::general_purpose::STANDARD.encode(crate::tnef::encode_vote("Approve", &tag));
    let raw = format!("From: alice@example.test\r\nTo: {arb}\r\nSubject: x\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: application/ms-tnef\r\nContent-Transfer-Encoding: base64\r\n\r\n{tnef}\r\n--b--\r\n");
    let _ = submit(&e.state, &a, raw.as_bytes(), &[]).await;
    assert!(items(&e, "bob@example.test").await.is_empty());
    // A reply saying "Approve" with no properties is not a vote.
    let c = account(&e, "carol@example.test").await;
    let raw = format!("From: carol@example.test\r\nTo: {arb}\r\nSubject: Approve\r\n\r\nApprove\r\n");
    let _ = submit(&e.state, &c, raw.as_bytes(), &[]).await;
    assert!(items(&e, "bob@example.test").await.is_empty());
    assert_eq!(moderation::load_all(&e.state).len(), 1);
}

/// Delivery restrictions and moderation: the approval request reaches a moderator whose mailbox is restricted (the
/// arbitration mailbox puts it there, no transport recipient check), and the released message is judged by its own sender.
#[tokio::test]
async fn delivery_restrictions_do_not_stop_the_moderation_messages() {
    let e = lab(&["Set-Mailbox", "carol", "-AcceptMessagesOnlyFrom", "bob@example.test"]).await;
    cmdlet(&e, &["Set-Mailbox", "bob", "-AcceptMessagesOnlyFrom", "alice@example.test", "-RequireSenderAuthenticationEnabled", "$true"]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    let c = items(&e, "carol@example.test").await;
    assert_eq!(c.len(), 1, "{c:?}");
    let req = request_id(&c[0].1);
    vote(&e, "carol@example.test", "Approve", &req, "").await;
    assert_eq!(items(&e, "bob@example.test").await.len(), 1, "released");
}

/// Exchange checks the permission before moderation: a sender the lists refuse is not sent to the moderators.
#[tokio::test]
async fn a_refused_sender_is_not_moderated() {
    let e = lab(&["Set-Mailbox", "bob", "-AcceptMessagesOnlyFrom", "carol@example.test"]).await;
    send(&e, "alice@example.test", "bob@example.test", "Hello", "").await;
    assert!(items(&e, "bob@example.test").await.is_empty() && moderation::load_all(&e.state).is_empty());
    let alice = items(&e, "alice@example.test").await;
    assert!(alice.iter().any(|(_, m)| m.contains("5.7.129")), "{alice:?}");
}
