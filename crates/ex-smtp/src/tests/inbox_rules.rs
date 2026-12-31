//! Inbox rules at delivery: the outcome of the store driver's mailbox rules agent.

use super::*;
use ex_rules::props::{PropTag, PropValue, Style, pt};
use ex_rules::rule::{self, ActionData, RuleAction, op, state};
use ex_store::RuleRow;

/// `Content(PR_SUBJECT, substring | ignore case)`.
fn subject_has(s: &str) -> Vec<u8> {
    let mut w = ex_rules::wire::Writer::new();
    w.u8(3).u32(0x0001_0001).u32(PropTag::new(0x0037, pt::UNICODE).0).u32(PropTag::new(0x0037, pt::UNICODE).0);
    PropValue::Unicode(s.into()).write(&mut w, Style::Rop);
    w.into_vec()
}

fn rule(name: &str, seq: i32, st: i32, cond: Option<Vec<u8>>, actions: &[RuleAction]) -> RuleRow {
    RuleRow { sequence: seq, state: st, name: name.into(), provider: "RuleOrganizer".into(), condition: cond, actions: Some(rule::encode_actions(actions)), ..Default::default() }
}

async fn send(e: &Env, subject: &str) {
    let raw = format!("From: bob@example.test\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <r{}@x>\r\n\r\nhello\r\n", rand_id());
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    delivery::deliver(&e.state, &inb, "bob@example.test", None, &[delivery::Rcpt::new("alice@example.test")], raw.as_bytes()).await.unwrap();
}

async fn subjects(e: &Env, acct: i64, role: FolderRole) -> Vec<(String, bool)> {
    let f = e.state.store.folder_by_role(acct, role).await.unwrap();
    e.state.store.items(acct, f.id).await.unwrap().into_iter().map(|i| (i.subject, i.flags.contains(ex_store::Flags::SEEN))).collect()
}

#[tokio::test]
async fn rules_move_copy_mark_read_delete_and_stop_processing_at_delivery() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    let deleted = s.folder_by_role(alice, FolderRole::DeletedItems).await.unwrap().id;
    let none = |kind| RuleAction { kind, flavor: 0, flags: 0, data: ActionData::None };
    let on = state::ENABLED;
    let rules = [
        // Evaluated in sequence order, whatever order they were added in.
        rule("copy everything", 30, on, None, &[RuleAction::to_folder(op::COPY, deleted)]),
        rule("invoices", 10, on | state::EXIT_AFTER_EXECUTION, Some(subject_has("INVOICE")), &[RuleAction::to_folder(op::MOVE, archive), none(op::MARK_AS_READ)]),
        rule("junk words", 20, on, Some(subject_has("drop me")), &[none(op::DELETE)]),
        rule("disabled", 5, 0, None, &[none(op::DELETE)]),
    ];
    s.apply_rules(alice, inbox, false, &rules, &[]).await.unwrap();

    send(&e, "Your invoice 42").await;
    // Moved, marked read, and "stop processing" kept the later copy rule from running.
    assert_eq!(subjects(&e, alice, FolderRole::Archive).await, vec![("Your invoice 42".to_owned(), true)]);
    assert!(subjects(&e, alice, FolderRole::Inbox).await.is_empty());
    assert!(subjects(&e, alice, FolderRole::DeletedItems).await.is_empty());

    send(&e, "hello there").await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await, vec![("hello there".to_owned(), false)]);
    assert_eq!(subjects(&e, alice, FolderRole::DeletedItems).await, vec![("hello there".to_owned(), false)]);

    // OP_DELETE stores the message nowhere (the copy rule after it does not run either).
    send(&e, "please drop me").await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await.len(), 1);
    assert_eq!(subjects(&e, alice, FolderRole::DeletedItems).await.len(), 1);

    // A rule whose target folder is gone is marked in error and no longer runs.
    s.apply_rules(alice, inbox, true, &[rule("lost", 1, on, None, &[RuleAction::to_folder(op::MOVE, 999_999)])], &[]).await.unwrap();
    send(&e, "after the lost folder").await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await.len(), 2);
    let st = s.rules(alice, inbox).await.unwrap()[0].state;
    assert_eq!(st & state::ERROR, state::ERROR);
}

#[tokio::test]
async fn a_forward_rule_sends_a_marked_message() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let to = |a: &str| ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode(a.into()))]]);
    let fwd = RuleAction { kind: op::FORWARD, flavor: 0, flags: 0, data: to("far@remote.test") };
    s.apply_rules(alice, inbox, false, &[rule("fwd", 1, state::ENABLED, None, &[fwd])], &[]).await.unwrap();
    // The forward is auto-forwarded: a new organization's Default remote domain drops it for an external target
    send(&e, "forward me").await;
    assert!(queued_entries(&e).is_empty(), "dropped: AutoForwardEnabled is off");
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await.len(), 1);
    allow_remote(&e, true, false).await;
    send(&e, "forward me").await;
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap();
    let entry: queue::Entry = serde_json::from_slice(&std::fs::read(json.path()).unwrap()).unwrap();
    assert_eq!((entry.sender.as_str(), entry.rcpts.clone()), ("alice@example.test", vec!["far@remote.test".to_owned()]));
    let eml = std::fs::read_to_string(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap();
    assert!(eml.contains("Subject: FW: forward me") && eml.contains("\r\nAuto-Submitted: auto-generated\r\nX-MS-Exchange-Generated-Message-Source: Mailbox Rules Agent\r\n") && !eml.contains("auto-forwarded") && eml.contains("X-MS-Exchange-Parent-Message-Id: <r") && eml.contains("X-MS-Exchange-Inbox-Rules-Loop: alice@example.test"), "{eml}");
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await.len(), 2);
}

/// Sets the Default remote domain's AutoForwardEnabled and AutoReplyEnabled.
async fn allow_remote(e: &Env, auto_forward: bool, auto_reply: bool) {
    let d = ex_directory::transport::remotedomain::RemoteDomain { auto_forward_enabled: auto_forward, auto_reply_enabled: auto_reply, ..Default::default() };
    ex_directory::transport::remotedomain::save(&e.state.store, &d).await.unwrap();
}

/// The queued outbound entries: (recipients, envelope sender, message).
fn queued_entries(e: &Env) -> Vec<(Vec<String>, String, String)> {
    let Ok(rd) = std::fs::read_dir(queue::queue_dir(&e.state)) else { return vec![] };
    rd.filter_map(Result::ok)
        .filter(|f| f.path().extension().is_some_and(|x| x == "json"))
        .map(|f| {
            let entry: queue::Entry = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
            let eml = std::fs::read_to_string(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap();
            (entry.rcpts, entry.sender, eml)
        })
        .collect()
}

/// A redirect (forward preserving the sender) and a forward as attachment are auto-forwarded too; a delegate's copy is
/// not.
#[tokio::test]
async fn rule_redirects_and_attachment_forwards_are_auto_forwarded_delegates_are_not() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let to = |a: &str| ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode(a.into()))]]);
    for flavor in [rule::FWD_PRESERVE_SENDER, rule::FWD_AS_ATTACHMENT] {
        let fwd = RuleAction { kind: op::FORWARD, flavor, flags: 0, data: to("far@remote.test") };
        s.apply_rules(alice, inbox, true, &[rule("fwd", 1, state::ENABLED, None, &[fwd])], &[]).await.unwrap();
        send(&e, "auto").await;
        assert!(queued_entries(&e).is_empty(), "flavor {flavor}: dropped");
    }
    let dg = RuleAction { kind: op::DELEGATE, flavor: 0, flags: 0, data: to("far@remote.test") };
    s.apply_rules(alice, inbox, true, &[rule("dg", 1, state::ENABLED, None, &[dg])], &[]).await.unwrap();
    send(&e, "delegated").await;
    let q = queued_entries(&e);
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].0, ["far@remote.test"]);
    // With AutoForwardEnabled the redirect goes out.
    allow_remote(&e, true, false).await;
    let fwd = RuleAction { kind: op::FORWARD, flavor: rule::FWD_PRESERVE_SENDER, flags: 0, data: to("far@remote.test") };
    s.apply_rules(alice, inbox, true, &[rule("fwd", 1, state::ENABLED, None, &[fwd])], &[]).await.unwrap();
    send(&e, "auto").await;
    assert_eq!(queued_entries(&e).len(), 2);
}

/// A rule's reply (template class IPM.Note.Rules.ReplyTemplate.Microsoft) to an outside sender is an automatic reply:
/// dropped unless the Default remote domain has AutoReplyEnabled (off on a new organization); internal senders get it.
#[tokio::test]
async fn a_rule_reply_to_an_outside_sender_follows_auto_reply_enabled() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let t = mapi_template(&e, "Thanks", &[(0x1000, PropValue::Unicode("Got it.".into()))]).await;
    let reply = RuleAction {
        kind: op::REPLY,
        flavor: 0,
        flags: 0,
        data: ActionData::Reply { folder: ex_rules::ids::StoreId::new(1, 0), message: ex_rules::ids::mid_for_item_row(t), guid: uuid::Uuid::nil() },
    };
    s.apply_rules(alice, inbox, true, &[rule("answer", 1, state::ENABLED, Some(subject_has("need a reply")), &[reply])], &[]).await.unwrap();
    let outside = |n: u32| format!("From: ext@remote.test\r\nTo: alice@example.test\r\nSubject: need a reply {n}\r\nMessage-ID: <x{}@remote.test>\r\n\r\nhi\r\n", rand_id()).into_bytes();
    deliver_from(&e, "ext@remote.test", &outside(1)).await;
    assert!(queued_entries(&e).is_empty(), "dropped: AutoReplyEnabled is off");
    // AutoForwardEnabled does not let it out; AutoReplyEnabled does.
    allow_remote(&e, true, false).await;
    deliver_from(&e, "ext@remote.test", &outside(2)).await;
    assert!(queued_entries(&e).is_empty());
    allow_remote(&e, false, true).await;
    deliver_from(&e, "ext@remote.test", &outside(3)).await;
    let q = queued_entries(&e);
    assert_eq!(q.len(), 1);
    assert_eq!((q[0].0.clone(), q[0].1.as_str()), (vec!["ext@remote.test".to_owned()], "alice@example.test"));
    assert_eq!(q[0].2.matches("Auto-Submitted: ").count(), 1, "{}", q[0].2);
    assert!(q[0].2.contains("Auto-Submitted: auto-generated\r\nX-MS-Exchange-Generated-Message-Source: Mailbox Rules Agent\r\n"), "{}", q[0].2);
}

/// The Mailbox Rules Agent generates at most two messages in a row: Bob's redirect of Alice's redirect still goes out,
/// Carol's of Bob's does not. Mail that already has three generating agents behind it is not answered or forwarded.
#[tokio::test]
async fn a_chain_of_generated_messages_ends_at_the_depth_limit() {
    let e = env().await;
    let s = &e.state.store;
    allow_remote(&e, true, false).await;
    let carol = s.create_account("carol@example.test", "Carol", Some(&ex_auth::hash_password("pw"))).await.unwrap();
    let to = |a: &str| ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode(a.into()))]]);
    for (who, next) in [("alice@example.test", "bob@example.test"), ("bob@example.test", "carol@example.test"), ("carol@example.test", "far@remote.test")] {
        let id = s.account_by_address(who).await.unwrap().unwrap().id;
        let inbox = s.folder_by_role(id, FolderRole::Inbox).await.unwrap().id;
        let red = RuleAction { kind: op::FORWARD, flavor: rule::FWD_PRESERVE_SENDER, flags: 0, data: to(next) };
        s.apply_rules(id, inbox, true, &[rule("red", 1, state::ENABLED, None, &[red])], &[]).await.unwrap();
    }
    deliver_from(&e, "ext@remote.test", b"From: ext@remote.test\r\nTo: alice@example.test\r\nSubject: chain\r\nMessage-ID: <c1@remote.test>\r\n\r\nhi\r\n").await;
    let inbox = s.folder_by_role(carol.id, FolderRole::Inbox).await.unwrap().id;
    let got = s.items(carol.id, inbox).await.unwrap();
    assert_eq!(got.len(), 1);
    let raw = String::from_utf8_lossy(&s.item_content(&got[0]).await.unwrap()).into_owned();
    assert_eq!(raw.matches("X-MS-Exchange-Generated-Message-Source: ").count(), 1, "{raw}");
    assert!(raw.contains("X-MS-Exchange-Generated-Message-Source: Mailbox Rules Agent,Mailbox Rules Agent\r\n"), "{raw}");
    assert!(queued_entries(&e).is_empty(), "the third message of the agent is not sent");

    let deep = |n: &str| format!("From: ext@remote.test\r\nTo: carol@example.test\r\nSubject: deep\r\nMessage-ID: <c2-{}@remote.test>\r\nX-MS-Exchange-Generated-Message-Source: {n}\r\n\r\nhi\r\n", n.len());
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    for (chain, sent) in [("A,B,C", 0), ("A,B", 1)] {
        delivery::deliver(&e.state, &inb, "ext@remote.test", None, &[delivery::Rcpt::new("carol@example.test")], deep(chain).as_bytes()).await.unwrap();
        assert_eq!(queued_entries(&e).len(), sent, "{chain}");
    }
}

/// A message from `from` to Alice, delivered through the store driver.
async fn deliver_from(e: &Env, from: &str, raw: &[u8]) {
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    delivery::deliver(&e.state, &inb, from, None, &[delivery::Rcpt::new("alice@example.test")], raw).await.unwrap();
}

fn raw_from(to: &str, subject: &str, extra: &str) -> Vec<u8> {
    format!("From: bob@example.test\r\nTo: {to}\r\nSubject: {subject}\r\nMessage-ID: <r{}@x>\r\n{extra}\r\nhello\r\n", rand_id()).into_bytes()
}

/// Importance, attachment, size and message class are all conditions of one rule.
#[tokio::test]
async fn conditions_on_importance_attachment_size_and_class_gate_the_rule() {
    use ex_rules::restrict::{RELOP_EQ, RELOP_GT, Restriction};
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    // PidTagImportance = high AND PR_MESSAGE_FLAGS has the attachment bit AND class is IPM.Note AND size > 100 bytes.
    let cond = Restriction::And(vec![
        Restriction::Property { op: RELOP_EQ, tag: PropTag::new(0x0017, pt::LONG), value: PropValue::I32(2) },
        Restriction::Bitmask { nez: true, tag: PropTag::new(0x0E07, pt::LONG), mask: 0x10 },
        Restriction::Property { op: RELOP_EQ, tag: PropTag::new(0x001A, pt::UNICODE), value: PropValue::Unicode("IPM.Note".into()) },
        Restriction::Property { op: RELOP_GT, tag: PropTag::new(0x0E08, pt::LONG), value: PropValue::I32(100) },
    ])
    .to_bytes();
    s.apply_rules(alice, inbox, true, &[rule("high with file", 1, state::ENABLED, Some(cond), &[RuleAction::to_folder(op::MOVE, archive)])], &[]).await.unwrap();

    let multipart = |importance: &str| {
        format!(
            "From: bob@example.test\r\nTo: alice@example.test\r\nSubject: big note\r\nImportance: {importance}\r\nMessage-ID: <r{}@x>\r\n\
             MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n\
             --b1\r\nContent-Type: text/plain\r\n\r\nbody text\r\n\
             --b1\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\n\r\n0123456789\r\n--b1--\r\n",
            rand_id()
        )
        .into_bytes()
    };
    deliver_from(&e, "bob@example.test", &multipart("high")).await;
    assert_eq!(subjects(&e, alice, FolderRole::Archive).await.len(), 1);
    assert!(subjects(&e, alice, FolderRole::Inbox).await.is_empty());
    // Normal importance: the same size and attachment do not match.
    deliver_from(&e, "bob@example.test", &multipart("normal")).await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await, vec![("big note".to_owned(), false)]);
}

/// OP_TAG: importance and the follow-up flag are applied to the stored message.
#[tokio::test]
async fn tag_action_sets_importance_and_the_flag() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let tag_importance = RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(PropTag::new(0x0017, pt::LONG), PropValue::I32(2)) };
    // PidTagFlagStatus = follow-up flagged.
    let tag_flag = RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(PropTag::new(0x1090, pt::LONG), PropValue::I32(2)) };
    s.apply_rules(alice, inbox, true, &[rule("tag", 1, state::ENABLED, None, &[tag_importance, tag_flag])], &[]).await.unwrap();
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "tag me", "")).await;
    let items = s.items(alice, inbox).await.unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].flags.contains(ex_store::Flags::FLAGGED), "the rule's flag action marks the item");
    let content = String::from_utf8_lossy(&s.item_content(&items[0]).await.unwrap()).into_owned();
    assert!(content.to_ascii_lowercase().contains("importance: high"), "{content}");
}

/// OP_DELEGATE (redirect) keeps the original sender: the mailbox owner is the envelope sender and the
/// message carries `Resent-From`.
#[tokio::test]
async fn a_delegate_rule_redirects_the_message() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let to = |a: &str| ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode(a.into()))]]);
    let dg = RuleAction { kind: op::DELEGATE, flavor: 0, flags: 0, data: to("far@remote.test") };
    s.apply_rules(alice, inbox, true, &[rule("redirect", 1, state::ENABLED, None, &[dg])], &[]).await.unwrap();
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "redirect me", "")).await;
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap();
    let entry: queue::Entry = serde_json::from_slice(&std::fs::read(json.path()).unwrap()).unwrap();
    assert_eq!((entry.sender.as_str(), entry.rcpts.clone()), ("alice@example.test", vec!["far@remote.test".to_owned()]));
    let eml = std::fs::read_to_string(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap();
    assert!(eml.contains("Resent-From: alice@example.test") && eml.contains("Subject: redirect me"), "{eml}");
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await.len(), 1, "the original stays in the Inbox");
}

/// OP_REPLY: the reply template's subject and body are sent to the original sender.
#[tokio::test]
async fn a_reply_rule_sends_the_template_to_the_sender() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let bob = s.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let drafts = s.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    // Exchange keeps the template as IPM.Note.Rules.ReplyTemplate.Microsoft; only its content matters here.
    let template = s
        .append_message(alice, drafts, b"Subject: Rule template subject\r\nContent-Type: text/plain\r\n\r\nHello from template\r\n", ex_store::Flags::default(), &[], None)
        .await
        .unwrap();
    let reply = RuleAction {
        kind: op::REPLY,
        flavor: 0,
        flags: 0,
        data: ActionData::Reply { folder: ex_rules::ids::StoreId::new(1, 0), message: ex_rules::ids::mid_for_item_row(template.id), guid: uuid::Uuid::nil() },
    };
    s.apply_rules(alice, inbox, true, &[rule("answer", 1, state::ENABLED, Some(subject_has("need a reply")), &[reply])], &[]).await.unwrap();
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "need a reply", "")).await;

    let bob_inbox = s.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
    let items = s.items(bob, bob_inbox).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "Rule template subject");
    let bytes = s.item_content(&items[0]).await.unwrap();
    let body = mail_parser::MessageParser::default().parse(&bytes).and_then(|m| m.body_text(0).map(|b| b.into_owned())).unwrap_or_default();
    assert!(body.contains("Hello from template"), "{body}");
}

/// Stores a reply template the way `ex-mapi` saves an associated message: no MIME blob, the body in the property overlay.
async fn mapi_template(e: &Env, subject: &str, props: &[(u16, PropValue)]) -> i64 {
    mapi_template_with(e, subject, props, None).await
}

/// [`mapi_template`] with the recipient and attachment document ex-mapi stores for an associated message.
async fn mapi_template_with(e: &Env, subject: &str, props: &[(u16, PropValue)], content: Option<&[u8]>) -> i64 {
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let overlay = props
        .iter()
        .map(|(id, v)| {
            let mut w = ex_rules::wire::Writer::new();
            v.write(&mut w, Style::Nspi);
            ex_store::PropBlob { tag: PropTag::new(*id, v.ptype()).0, value: w.into_vec() }
        })
        .collect();
    let props = match content {
        Some(raw) => serde_json::json!({ ex_store::ASSOCIATED_CONTENT_KEY: ex_store::assoc::associated_content_value(raw).unwrap() }),
        None => serde_json::json!({}),
    };
    let new = ex_store::NewMessage { item_class: "IPM.Note.Rules.ReplyTemplate.Microsoft".into(), subject: subject.into(), associated: true, props, overlay, ..Default::default() };
    s.create_message(alice, inbox, new).await.unwrap().id
}

/// Delivers a message that the reply rule answers; returns what bob received.
async fn answered_by(e: &Env, template: i64) -> (String, Vec<u8>) {
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let bob = s.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let reply = RuleAction {
        kind: op::REPLY,
        flavor: 0,
        flags: 0,
        data: ActionData::Reply { folder: ex_rules::ids::StoreId::new(1, 0), message: ex_rules::ids::mid_for_item_row(template), guid: uuid::Uuid::nil() },
    };
    s.apply_rules(alice, inbox, true, &[rule("answer", 1, state::ENABLED, Some(subject_has("need a reply")), &[reply])], &[]).await.unwrap();
    deliver_from(e, "bob@example.test", &raw_from("alice@example.test", "need a reply", "")).await;
    let bob_inbox = s.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
    let items = s.items(bob, bob_inbox).await.unwrap();
    assert_eq!(items.len(), 1, "the reply is delivered");
    (items[0].subject.clone(), s.item_content(&items[0]).await.unwrap())
}

/// A template Outlook saved through MAPI has no MIME blob: the delivery reads subject and plain text body from its properties.
#[tokio::test]
async fn a_reply_rule_reads_a_template_saved_through_mapi() {
    let e = env().await;
    let t = mapi_template(&e, "Away until Monday", &[(0x1000, PropValue::Unicode("I am away \u{e9}t\u{e9}.".into()))]).await;
    let (subject, bytes) = answered_by(&e, t).await;
    assert_eq!(subject, "Away until Monday");
    let body = mail_parser::MessageParser::default().parse(&bytes).and_then(|m| m.body_text(0).map(|b| b.into_owned())).unwrap_or_default();
    assert!(body.contains("I am away \u{e9}t\u{e9}."), "{body}");
}

/// An HTML template stays HTML in the reply (`RuleReplyCreation.BuildBody` copies the template's own body format).
#[tokio::test]
async fn a_reply_rule_keeps_the_html_body_of_a_mapi_template() {
    let e = env().await;
    let t = mapi_template(&e, "Html template", &[(0x1013, PropValue::Binary(b"<html><body><b>Bold hello</b></body></html>".to_vec()))]).await;
    let (_, bytes) = answered_by(&e, t).await;
    let m = mail_parser::MessageParser::default().parse(&bytes).unwrap();
    assert!(m.body_html(0).unwrap().contains("<b>Bold hello</b>"));
    assert!(m.body_text(0).unwrap().contains("Bold hello"));
    assert!(String::from_utf8_lossy(&bytes).contains("Content-Type: text/html"));
}

/// A template saved with an RTF body only (Outlook's default format) is read through the RTF.
#[tokio::test]
async fn a_reply_rule_reads_the_rtf_body_of_a_mapi_template() {
    let e = env().await;
    let rtf = br"{\rtf1\ansi{\fonttbl{\f0 Arial;}}\f0 Rich hello\par Second line}";
    // MS-OXRTFCP uncompressed form: compressed size, raw size, "MELA", CRC 0, the RTF.
    let mut data = Vec::new();
    data.extend_from_slice(&(rtf.len() as u32 + 12).to_le_bytes());
    data.extend_from_slice(&(rtf.len() as u32).to_le_bytes());
    data.extend_from_slice(b"MELA\0\0\0\0");
    data.extend_from_slice(rtf);
    let t = mapi_template(&e, "Rtf template", &[(0x1009, PropValue::Binary(data))]).await;
    let (_, bytes) = answered_by(&e, t).await;
    let body = mail_parser::MessageParser::default().parse(&bytes).and_then(|m| m.body_text(0).map(|b| b.into_owned())).unwrap_or_default();
    assert!(body.contains("Rich hello") && body.contains("Second line"), "{body}");
}

/// OP_DELETE of a message that asked for a read receipt sends a not-read notification to the receipt address.
#[tokio::test]
async fn deleting_a_message_that_asked_for_a_receipt_sends_a_not_read_notification() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let bob = s.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let del = RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None };
    s.apply_rules(alice, inbox, false, &[rule("drop", 1, state::ENABLED, None, &[del])], &[]).await.unwrap();
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "read me", "Disposition-Notification-To: <bob@example.test>\r\n")).await;
    assert!(subjects(&e, alice, FolderRole::Inbox).await.is_empty());
    let got = subjects(&e, bob, FolderRole::Inbox).await;
    assert_eq!(got.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), vec!["Not read: read me"], "{got:?}");
    // Without a receipt request nothing is sent.
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "plain", "")).await;
    assert_eq!(subjects(&e, bob, FolderRole::Inbox).await.len(), 1);
}

/// Mark-as-read applies to every copy (`DeliverAsRead` in `PropertiesForAllMessageCopies`); a copy whose target is
/// the folder the message ends up in is skipped (`CopyWorkItem`).
#[tokio::test]
async fn mark_read_covers_copies_and_a_copy_into_the_final_folder_is_skipped() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    let deleted = s.folder_by_role(alice, FolderRole::DeletedItems).await.unwrap().id;
    let none = |kind| RuleAction { kind, flavor: 0, flags: 0, data: ActionData::None };
    let rules = [
        rule("copy", 1, state::ENABLED, None, &[RuleAction::to_folder(op::COPY, deleted), RuleAction::to_folder(op::COPY, archive)]),
        rule("move", 2, state::ENABLED, None, &[RuleAction::to_folder(op::MOVE, archive), none(op::MARK_AS_READ)]),
    ];
    s.apply_rules(alice, inbox, false, &rules, &[]).await.unwrap();
    send(&e, "both").await;
    assert_eq!(subjects(&e, alice, FolderRole::Archive).await, vec![("both".to_owned(), true)], "one message in the final folder");
    assert_eq!(subjects(&e, alice, FolderRole::DeletedItems).await, vec![("both".to_owned(), true)], "the copy is read too");
    // The message is created and new where it is delivered, and the rule's copy of it is a copied one
    // (CopyWorkItem: Folder.CopyItems of the delivered message).
    use ex_store::events::{COPIED, CREATED, NEW_MAIL};
    let events = s.events_after(alice, 0, 10).await.unwrap();
    assert_eq!(events.iter().map(|e| (e.kind, e.parent_id, e.old_parent_id)).collect::<Vec<_>>(), [(CREATED, archive, None), (NEW_MAIL, archive, None), (COPIED, deleted, Some(archive))]);
}

/// A rule that went into error leaves a deferred error message in the Deferred Action folder.
#[tokio::test]
async fn a_rule_in_error_saves_a_deferred_error_message() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    s.apply_rules(alice, inbox, true, &[rule("lost", 1, state::ENABLED, None, &[RuleAction::to_folder(op::MOVE, 999_999)])], &[]).await.unwrap();
    send(&e, "after the lost folder").await;
    let rule_id = s.rules(alice, inbox).await.unwrap()[0].id;
    let dam = s.special_folder(alice, "deferredaction").await.unwrap();
    let items = s.items_filtered(alice, dam.id, None).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].item_class, ex_rules::limits::DEFERRED_ERROR_CLASS);
    let ov = s.item_overlay(alice, items[0].id).await.unwrap();
    let get = |id: u16| ov.iter().find(|b| (b.tag >> 16) as u16 == id).map(|b| b.value.clone()).unwrap_or_default();
    assert_eq!(get(ex_rules::limits::PID_RULE_ERROR), ex_rules::limits::RuleError::NoFolder.code().to_le_bytes().to_vec());
    assert_eq!(get(rule::RULE_ID), rule_id.to_le_bytes().to_vec());
    assert_eq!(get(ex_rules::limits::PID_RULE_ACTION_TYPE), i32::from(op::MOVE).to_le_bytes().to_vec());
    assert!(get(ex_rules::limits::PID_RULE_FOLDER_ENTRY_ID).len() >= 46);
}

/// A message a rule generated carries the rule history: the rule does not fire on it again, and the history is kept
/// on the stored message.
#[tokio::test]
async fn the_rule_history_stops_a_rule_from_firing_on_its_own_message() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    s.apply_rules(alice, inbox, true, &[rule("to archive", 1, state::ENABLED, None, &[RuleAction::to_folder(op::MOVE, archive)])], &[]).await.unwrap();
    let rule_id = s.rules(alice, inbox).await.unwrap()[0].id;
    let guid = ex_core::ids::mailbox_guid("alice@example.test").to_bytes_le();
    let history = ex_rules::limits::RuleHistory::default().with_rule(&guid, rule_id);
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: history.clone(), forwarding: Default::default() };
    delivery::deliver(&e.state, &inb, "bob@example.test", None, &[delivery::Rcpt::new("alice@example.test")], &raw_from("alice@example.test", "again", "")).await.unwrap();
    assert!(subjects(&e, alice, FolderRole::Archive).await.is_empty());
    let items = s.items(alice, inbox).await.unwrap();
    assert_eq!(items.len(), 1);
    let ov = s.item_overlay(alice, items[0].id).await.unwrap();
    assert!(ov.iter().any(|b| (b.tag >> 16) as u16 == 0x3FF2 && b.value.ends_with(&history)), "{ov:?}");
    // Without the history the same message is moved.
    send(&e, "first time").await;
    assert_eq!(subjects(&e, alice, FolderRole::Archive).await.len(), 1);
}

/// `Property(EQ, tag, Binary(key))`.
fn key_is(tag: u16, key: &[u8]) -> Vec<u8> {
    let t = PropTag::new(tag, pt::BINARY);
    let mut w = ex_rules::wire::Writer::new();
    w.u8(4).u8(ex_rules::restrict::RELOP_EQ).u32(t.0).u32(t.0);
    PropValue::Binary(key.to_vec()).write(&mut w, Style::Rop);
    w.into_vec()
}

fn ex_key(dn: &str) -> Vec<u8> {
    format!("EX:{}\0", dn.to_ascii_uppercase()).into_bytes()
}

#[tokio::test]
async fn a_sender_condition_with_an_address_book_search_key_matches_the_internal_sender() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    let mv = [RuleAction::to_folder(op::MOVE, archive)];
    let on = state::ENABLED;
    // What Outlook puts into a rule against exmail (the address book entry's PidTagSearchKey), a stranger's, and the
    // SMTP form of an external address (unchanged behaviour).
    let bob_dn = ex_core::ids::legacy_dn("bob@example.test");
    let rules = [
        rule("from bob (address book)", 10, on, Some(key_is(0x0C1D, &ex_key(&bob_dn))), &mv),
        rule("from carol (address book)", 20, on, Some(key_is(0x0C1D, &ex_key(&ex_core::ids::legacy_dn("carol@example.test")))), &[RuleAction::to_folder(op::MOVE, 0)]),
        rule("from dave (smtp)", 30, on, Some(key_is(0x0C1D, b"SMTP:DAVE@EXAMPLE.ORG\0")), &[RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None }]),
    ];
    s.apply_rules(alice, inbox, true, &rules, &[]).await.unwrap();
    send(&e, "from the address book").await;
    assert_eq!(subjects(&e, alice, FolderRole::Archive).await, vec![("from the address book".to_owned(), false)]);
    assert!(subjects(&e, alice, FolderRole::Inbox).await.is_empty());
    // Only the matching rule ran; nothing was disabled.
    assert!(s.rules(alice, inbox).await.unwrap().iter().all(|r| r.state & state::ENABLED != 0 && r.state & state::ERROR == 0));
}

#[tokio::test]
async fn a_sender_condition_with_an_unknown_address_book_key_does_not_match() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    let rules = [
        rule("from carol", 10, state::ENABLED, Some(key_is(0x0C1D, &ex_key(&ex_core::ids::legacy_dn("carol@example.test")))), &[RuleAction::to_folder(op::MOVE, archive)]),
        rule("from bob (smtp)", 20, state::ENABLED, Some(key_is(0x0C1D, b"SMTP:BOB@EXAMPLE.TEST\0")), &[RuleAction { kind: op::MARK_AS_READ, flavor: 0, flags: 0, data: ActionData::None }]),
    ];
    s.apply_rules(alice, inbox, true, &rules, &[]).await.unwrap();
    send(&e, "not carol").await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await, vec![("not carol".to_owned(), true)]);
    assert!(subjects(&e, alice, FolderRole::Archive).await.is_empty());
}

/// `Property(RELOP_MEMBER_OF_DL, tag, Binary(group entry id))`.
fn member_of(tag: u16, group_entry_id: &[u8]) -> Vec<u8> {
    let t = PropTag::new(tag, pt::BINARY);
    let mut w = ex_rules::wire::Writer::new();
    w.u8(4).u8(ex_rules::restrict::RELOP_MEMBER_OF_DL).u32(t.0).u32(t.0);
    PropValue::Binary(group_entry_id.to_vec()).write(&mut w, Style::Rop);
    w.into_vec()
}

async fn mail_from(e: &Env, from: &str, subject: &str) {
    let raw = format!("From: {from}\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <m{}@x>\r\n\r\nhello\r\n", rand_id());
    deliver_from(e, from, raw.as_bytes()).await;
}

#[tokio::test]
async fn a_sender_who_is_a_member_of_a_list_directly_or_through_a_nested_list_matches() {
    use ex_store::{Member, NewGroup, Source};
    let e = env().await;
    let s = &e.state.store;
    let hash = ex_auth::hash_password(PW);
    let mut ids = std::collections::HashMap::new();
    for who in ["carol", "dave", "erin"] {
        ids.insert(who, s.create_account(&format!("{who}@example.test"), who, Some(&hash)).await.unwrap().id);
    }
    let mk = |name: &str, addr: &str| NewGroup { name: name.into(), address: Some(addr.into()), display_name: name.into(), ..Default::default() };
    let staff = s.create_group(mk("staff", "staff@example.test")).await.unwrap().id;
    let ops = s.create_group(mk("ops", "ops@example.test")).await.unwrap().id;
    s.add_group_member(staff, Member::Account(ids["carol"]), Source::Local).await.unwrap();
    s.add_group_member(staff, Member::Group(ops), Source::Local).await.unwrap();
    s.add_group_member(ops, Member::Account(ids["dave"]), Source::Local).await.unwrap();
    // A cycle does no harm.
    s.add_group_member(ops, Member::Group(staff), Source::Local).await.unwrap();
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    let group_id = |addr: &str| ex_rules::ids::address_book_entry_id_typed(&ex_core::ids::legacy_dn(addr), 1);
    let rules = [
        rule("staff", 10, state::ENABLED, Some(member_of(0x0C19, &group_id("staff@example.test"))), &[RuleAction::to_folder(op::MOVE, archive)]),
        // A list the directory does not know: no member, and the rule stays enabled.
        rule("ghosts", 20, state::ENABLED, Some(member_of(0x0C19, &group_id("ghosts@example.test"))), &[RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None }]),
    ];
    s.apply_rules(alice, inbox, true, &rules, &[]).await.unwrap();
    for (from, subject) in [("bob@example.test", "from bob"), ("carol@example.test", "from carol"), ("dave@example.test", "from dave"), ("erin@example.test", "from erin"), ("nobody@example.org", "from outside")] {
        mail_from(&e, from, subject).await;
    }
    let mut moved: Vec<String> = subjects(&e, alice, FolderRole::Archive).await.into_iter().map(|(s, _)| s).collect();
    moved.sort();
    assert_eq!(moved, ["from carol", "from dave"]);
    let mut kept: Vec<String> = subjects(&e, alice, FolderRole::Inbox).await.into_iter().map(|(s, _)| s).collect();
    kept.sort();
    assert_eq!(kept, ["from bob", "from erin", "from outside"]);
    assert!(s.rules(alice, inbox).await.unwrap().iter().all(|r| r.state & state::ENABLED != 0 && r.state & state::ERROR == 0));
}

// A recipient entry id of that kind is just no member.
#[tokio::test]
async fn a_list_entry_id_that_is_no_exchange_address_disables_the_rule() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    let bad_list = vec![0u8; 8];
    s.apply_rules(alice, inbox, true, &[rule("bad list", 10, state::ENABLED, Some(member_of(0x0C19, &bad_list)), &[RuleAction::to_folder(op::MOVE, archive)])], &[]).await.unwrap();
    send(&e, "from bob").await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await, vec![("from bob".to_owned(), false)]);
    assert!(s.rules(alice, inbox).await.unwrap().iter().all(|r| r.state & state::ENABLED == 0));
}

/// Whether the one rule `cond` moves the delivered message to the Archive. A fresh message each time.
async fn rule_moves(e: &Env, cond: &ex_rules::restrict::Restriction, raw: Vec<u8>) -> bool {
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let archive = s.folder_by_role(alice, FolderRole::Archive).await.unwrap().id;
    s.apply_rules(alice, inbox, true, &[rule("cond", 1, state::ENABLED, Some(cond.to_bytes()), &[RuleAction::to_folder(op::MOVE, archive)])], &[]).await.unwrap();
    let before = subjects(e, alice, FolderRole::Archive).await.len();
    deliver_from(e, "bob@example.test", &raw).await;
    subjects(e, alice, FolderRole::Archive).await.len() > before
}

/// The conditions of the EWS rule predicates (and Outlook's), as the delivery evaluates them: recipient position,
/// sensitivity, importance headers, size range, message type, signed, flagged, body and header words, and the
/// "exception" form (a NOT around the condition).
#[tokio::test]
async fn message_conditions_see_what_exchange_promotes_at_delivery() {
    use ex_rules::restrict::{RELOP_EQ, RELOP_GT, RELOP_LT, RELOP_NE, Restriction};
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let prop = |op, id, t, v| Restriction::Property { op, tag: PropTag::new(id, t), value: v };
    let text = |fuzzy, id, v: &str| Restriction::Content { fuzzy, tag: PropTag::new(id, pt::UNICODE), value: PropValue::Unicode(v.into()) };
    let note = |headers: &str| format!("From: bob@example.test\r\nTo: carol@example.test\r\nCc: alice@example.test\r\nSubject: S\r\nMessage-ID: <r{}@x>\r\n{headers}\r\nbody about Invoices\r\n", rand_id()).into_bytes();

    // Sent cc me: CcMe and RecipMe true, ToMe false (`Condition.CreateSentCcMe...`).
    let cc_me = Restriction::And(vec![prop(RELOP_EQ, 0x0058, pt::BOOLEAN, PropValue::Bool(true)), prop(RELOP_EQ, 0x0059, pt::BOOLEAN, PropValue::Bool(true)), prop(RELOP_EQ, 0x0057, pt::BOOLEAN, PropValue::Bool(false))]);
    assert!(rule_moves(&e, &cc_me, note("")).await);
    assert!(!rule_moves(&e, &cc_me, raw_from("alice@example.test", "to me", "")).await, "a message to me is not cc me");
    // Sent only to me: ToMe, the display To has no other name, no Cc.
    let only_me = Restriction::And(vec![
        prop(RELOP_EQ, 0x0057, pt::BOOLEAN, PropValue::Bool(true)),
        Restriction::Not(Box::new(text(1, 0x0E04, ";"))),
        prop(RELOP_EQ, 0x0E03, pt::UNICODE, PropValue::Unicode(String::new())),
    ]);
    assert!(rule_moves(&e, &only_me, raw_from("alice@example.test", "just me", "")).await);
    assert!(!rule_moves(&e, &only_me, note("")).await);
    assert!(!rule_moves(&e, &only_me, raw_from("alice@example.test, carol@example.test", "two", "")).await);
    // Not sent to me (a Bcc / list delivery has no recipient the owner is).
    let not_to_me = prop(RELOP_EQ, 0x0057, pt::BOOLEAN, PropValue::Bool(false));
    assert!(rule_moves(&e, &not_to_me, raw_from("carol@example.test", "list", "")).await);
    assert!(!rule_moves(&e, &not_to_me, raw_from("alice@example.test", "mine", "")).await);

    // Sensitivity, and importance from the header chain (Priority beats X-Priority; a "not high" exception).
    let private = prop(RELOP_EQ, 0x0036, pt::LONG, PropValue::I32(2));
    assert!(rule_moves(&e, &private, note("Sensitivity: Private\r\n")).await);
    assert!(!rule_moves(&e, &private, note("Sensitivity: Personal\r\n")).await);
    let high = prop(RELOP_EQ, 0x0017, pt::LONG, PropValue::I32(2));
    assert!(rule_moves(&e, &high, note("X-Priority: 1 (Highest)\r\n")).await);
    assert!(!rule_moves(&e, &high, note("Priority: non-urgent\r\nX-Priority: 1\r\n")).await);
    assert!(rule_moves(&e, &Restriction::Not(Box::new(high.clone())), note("")).await);

    // Size range in KB: more than 0 and less than 2 (exclusive bounds).
    let range = Restriction::And(vec![prop(RELOP_LT, 0x0E08, pt::LONG, PropValue::I32(2048)), prop(RELOP_GT, 0x0E08, pt::LONG, PropValue::I32(0))]);
    assert!(rule_moves(&e, &range, note("")).await);
    let big = Restriction::Property { op: RELOP_GT, tag: PropTag::new(0x0E08, pt::LONG), value: PropValue::I32(200) };
    assert!(!rule_moves(&e, &Restriction::Not(Box::new(big)), note(&format!("X-Pad: {}\r\n", "x".repeat(400)))).await);

    // Message types: meeting request / response by class prefix, signed through the named property.
    let class = |c: &str| Restriction::Content { fuzzy: 0x0005_0002, tag: PropTag::new(0x001A, pt::UNICODE), value: PropValue::Unicode(c.into()) };
    let ical = |method: &str, extra: &str| format!("From: bob@example.test\r\nTo: alice@example.test\r\nSubject: m\r\nMessage-ID: <r{}@x>\r\nContent-Type: text/calendar; charset=utf-8\r\n\r\nBEGIN:VCALENDAR\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n", rand_id()).into_bytes();
    assert!(rule_moves(&e, &class("IPM.Schedule.Meeting.Request"), ical("REQUEST", "")).await);
    assert!(rule_moves(&e, &class("IPM.Schedule.Meeting.Resp.Neg"), ical("REPLY", "ATTENDEE;PARTSTAT=DECLINED:mailto:a@b.c\r\n")).await);
    assert!(!rule_moves(&e, &class("IPM.Schedule.Meeting.Resp.Pos"), ical("REPLY", "ATTENDEE;PARTSTAT=DECLINED:mailto:a@b.c\r\n")).await);
    let signed_id = s.named_property_ids(alice, &[ex_store::NamedPropKey::Name { guid: uuid::Uuid::from_u128(0x41f2_8f13_83f4_4114_a584_eedb_5a6b_0bff), name: "IsSigned".into() }], true).await.unwrap()[0].unwrap();
    let signed = prop(RELOP_EQ, signed_id, pt::BOOLEAN, PropValue::Bool(true));
    let multipart_signed = format!("From: bob@example.test\r\nTo: alice@example.test\r\nSubject: sig\r\nMessage-ID: <r{}@x>\r\nContent-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b\r\nContent-Type: application/pkcs7-signature\r\n\r\nxx\r\n--b--\r\n", rand_id()).into_bytes();
    assert!(rule_moves(&e, &signed, multipart_signed).await);
    assert!(!rule_moves(&e, &signed, note("")).await);

    // Flagged for action: X-Message-Flag sets the flag status; body and header words ignore case.
    let flagged = prop(RELOP_EQ, 0x1090, pt::LONG, PropValue::I32(2));
    assert!(rule_moves(&e, &flagged, note("X-Message-Flag: Follow up\r\n")).await);
    assert!(!rule_moves(&e, &flagged, note("")).await);
    assert!(rule_moves(&e, &text(0x0001_0001, 0x1000, "INVOICES"), note("")).await);
    assert!(rule_moves(&e, &text(0x0001_0001, 0x007D, "x-spam: yes"), note("X-Spam: Yes\r\n")).await);
    assert!(!rule_moves(&e, &text(0x0001_0001, 0x1000, "receipt"), note("")).await);
    // A missing property fails "not equal" in the rule evaluator (`propertyValue != null && ...`).
    assert!(!rule_moves(&e, &prop(RELOP_NE, 0x4076, pt::LONG, PropValue::I32(5)), note("")).await);
}

/// Installs Alice's OOF rule (a template and one OP_OOF_REPLY rule); `oof` turns her out-of-office state on. The settings
/// carry no reply text, so the settings-driven replies of `autoreply::maybe_reply` stay silent.
async fn oof_setup(e: &Env, rule_state: i32, oof: bool) -> (i64, i64) {
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let bob = s.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let t = mapi_template(e, "ignored subject", &[(0x1000, PropValue::Unicode("I am out of the office.".into()))]).await;
    let action = RuleAction {
        kind: op::OOF_REPLY,
        flavor: 0,
        flags: 0,
        data: ActionData::Reply { folder: ex_rules::ids::StoreId::new(1, 0), message: ex_rules::ids::mid_for_item_row(t), guid: uuid::Uuid::nil() },
    };
    s.apply_rules(alice, inbox, true, &[rule("oof", 1, rule_state, None, &[action])], &[]).await.unwrap();
    let cfg = ex_pim::Oof { state: if oof { ex_pim::OofState::Enabled } else { ex_pim::OofState::Disabled }, ..Default::default() };
    s.set_config(alice, ex_pim::OOF_KEY, Some(&cfg.to_props())).await.unwrap();
    (alice, bob)
}

async fn bob_replies(e: &Env, bob: i64) -> Vec<Vec<u8>> {
    let s = &e.state.store;
    let f = s.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
    let mut out = Vec::new();
    for i in s.items(bob, f).await.unwrap() {
        out.push(s.item_content(&i).await.unwrap());
    }
    out
}

/// An OOF rule runs only while the mailbox is out of office (`RuleLoader.CanSkipRule`); it answers a sender once when it
/// keeps the OOF history (`OofReplyWorkItem`), with the reply `OofReplyCreation` builds.
#[tokio::test]
async fn an_oof_rule_answers_once_per_sender_while_the_mailbox_is_oof() {
    let e = env().await;
    let (_, bob) = oof_setup(&e, state::ONLY_WHEN_OOF_EX | state::KEEP_OOF_HISTORY, true).await;
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "Re: need a reply", "")).await;
    let got = bob_replies(&e, bob).await;
    assert_eq!(got.len(), 1, "the first message is answered");
    let text = String::from_utf8_lossy(&got[0]).into_owned();
    let body = mail_parser::MessageParser::default().parse(&got[0]).and_then(|m| m.body_text(0).map(|b| b.into_owned())).unwrap_or_default();
    assert!(text.contains("Subject: Automatic reply: need a reply") && body.contains("I am out of the office."), "{text}");
    assert!(text.to_ascii_lowercase().contains("x-auto-response-suppress: all") && text.contains("X-MS-Exchange-Inbox-Rules-Loop: alice@example.test"), "{text}");
    assert!(text.contains("\r\nAuto-Submitted: auto-generated\r\nX-MS-Exchange-Generated-Message-Source: Mailbox Rules Agent\r\n") && text.contains("X-MS-Exchange-Parent-Message-Id: <r"), "{text}");
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "again", "")).await;
    assert_eq!(bob_replies(&e, bob).await.len(), 1, "the history stops a second reply");
}

#[tokio::test]
async fn an_oof_rule_is_skipped_while_the_mailbox_is_not_oof() {
    let e = env().await;
    let (_, bob) = oof_setup(&e, state::ENABLED | state::ONLY_WHEN_OOF | state::KEEP_OOF_HISTORY, false).await;
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "hello", "")).await;
    assert!(bob_replies(&e, bob).await.is_empty());
}

/// Without `KeepOOFHistory` every message is answered; with it, a mailbox that is not OOF is not stopped by the history
/// (the rule is not an OOF-only rule here, so it runs).
#[tokio::test]
async fn an_oof_reply_without_history_or_outside_oof_is_sent_every_time() {
    let e = env().await;
    let (_, bob) = oof_setup(&e, state::ENABLED, true).await;
    for n in 0..2 {
        deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", &format!("m{n}"), "")).await;
    }
    assert_eq!(bob_replies(&e, bob).await.len(), 2);
    let e = env().await;
    let (_, bob) = oof_setup(&e, state::ENABLED | state::KEEP_OOF_HISTORY, false).await;
    for n in 0..2 {
        deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", &format!("m{n}"), "")).await;
    }
    assert_eq!(bob_replies(&e, bob).await.len(), 2);
}

/// `CreateWorkItemForOofReply` / `OofReplyWorkItem.Execute`: no reply to an OOF-suppressed message, one that already went
/// through three rule mailboxes or has no sender address.
#[tokio::test]
async fn an_oof_rule_does_not_answer_suppressed_or_looping_messages() {
    let e = env().await;
    let (_, bob) = oof_setup(&e, state::ENABLED, true).await;
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "s1", "X-Auto-Response-Suppress: OOF\r\n")).await;
    let looped = "X-MS-Exchange-Inbox-Rules-Loop: a@x.test\r\nX-MS-Exchange-Inbox-Rules-Loop: b@x.test\r\nX-MS-Exchange-Inbox-Rules-Loop: c@x.test\r\n";
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "s2", looped)).await;
    assert!(bob_replies(&e, bob).await.is_empty());
    // One loop header from another mailbox is still answered.
    deliver_from(&e, "bob@example.test", &raw_from("alice@example.test", "s3", "X-MS-Exchange-Inbox-Rules-Loop: a@x.test\r\n")).await;
    assert_eq!(bob_replies(&e, bob).await.len(), 1);
}

/// The reply rule copies the recipients and attachments of a MAPI-saved template.
#[tokio::test]
async fn a_reply_rule_copies_the_recipients_and_attachments_of_a_mapi_template() {
    let e = env().await;
    let doc = b"To: Alice <alice@example.test>\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\n\r\n--b\r\nContent-Type: text/plain; name=\"n.txt\"\r\nContent-Disposition: attachment; filename=\"n.txt\"\r\n\r\nattached text\r\n--b--\r\n";
    let t = mapi_template_with(&e, "With attachment", &[(0x1000, PropValue::Unicode("See file.".into()))], Some(doc)).await;
    let (_, bytes) = answered_by(&e, t).await;
    let m = mail_parser::MessageParser::default().parse(&bytes).unwrap();
    assert_eq!(m.attachments().count(), 1);
    let att = m.attachments().next().unwrap();
    assert_eq!((att.attachment_name(), std::str::from_utf8(&att.decoded()).ok().map(str::trim)), (Some("n.txt"), Some("attached text")));
    assert!(m.body_text(0).is_some_and(|b| b.contains("See file.")));
    // Alice named herself as a template recipient: she gets a copy too (the reply is a message from her to her).
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let n = s.items(alice, inbox).await.unwrap().len();
    assert!(n >= 2, "{n}");
}

/// An ignored conversation: a new message of it is delivered to Deleted Items (unread), the others to the Inbox.
#[tokio::test]
async fn delivery_applies_the_conversation_action_of_an_ignored_conversation() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    send(&e, "Offsite agenda").await;
    let conv = ex_store::conversation::id("Offsite agenda");
    s.set_conversation_always_delete(alice, &conv, "Offsite agenda", true, true).await.unwrap();
    assert!(subjects(&e, alice, FolderRole::Inbox).await.is_empty(), "the message that was there moved");
    send(&e, "Re: Offsite agenda").await;
    send(&e, "Lunch").await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await, vec![("Lunch".to_owned(), false)]);
    let mut deleted = subjects(&e, alice, FolderRole::DeletedItems).await;
    deleted.sort();
    assert_eq!(deleted, vec![("Offsite agenda".to_owned(), false), ("Re: Offsite agenda".to_owned(), false)]);
    // Stop ignoring: they go back, and the next one is delivered to the Inbox.
    s.set_conversation_always_delete(alice, &conv, "Offsite agenda", false, true).await.unwrap();
    send(&e, "Re: Re: Offsite agenda").await;
    assert_eq!(subjects(&e, alice, FolderRole::Inbox).await.len(), 4);
}

const FAR: &str = "far@remote.test";

/// Delivers `raw` from an outside sender to alice, whose only rule forwards to `target`, and returns what is queued.
async fn forwarded(flavor: u32, target: &str, raw: &str) -> Vec<String> {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let root = s.folder_by_role(alice, FolderRole::Root).await.unwrap().id;
    let options = serde_json::json!({"dictionary": [{"key": {"type": "String", "values": ["timezone"]}, "value": {"type": "String", "values": ["Pacific Standard Time"]}}]});
    s.set_config(alice, &format!("userconfig.{root}.OWA.UserOptions"), Some(&options)).await.unwrap();
    allow_remote(&e, true, false).await;
    let to = ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode(target.into()))]]);
    s.apply_rules(alice, inbox, true, &[rule("fwd", 1, state::ENABLED, None, &[RuleAction { kind: op::FORWARD, flavor, flags: 0, data: to }])], &[]).await.unwrap();
    deliver_from(&e, "rene@remote.test", raw.replace('\n', "\r\n").as_bytes()).await;
    queued_entries(&e).into_iter().map(|(_, _, m)| m).collect()
}

const HEAD: &str = "From: =?utf-8?Q?Ren=C3=A9?= <rene@remote.test>\nTo: alice@example.test, Bo <bo@remote.test>\nCc: Carol C <carol@remote.test>\nDate: Tue, 15 Dec 2026 10:05:06 +0000\nMessage-ID: <m1@remote.test>\nMIME-Version: 1.0\n";

/// Lab: tests/live/rule_forward_probe.py.
#[tokio::test]
async fn a_forward_keeps_the_html_the_pictures_and_the_attachments() {
    let raw = format!(
        "{HEAD}Subject: RE: =?utf-8?Q?Caf=C3=A9?=\nImportance: high\nReferences: <p1@remote.test>\nX-MS-Exchange-Inbox-Rules-Loop: first@remote.test\nContent-Type: multipart/mixed; boundary=m\n\n\
         --m\nContent-Type: multipart/related; boundary=r\n\n--r\nContent-Type: text/html; charset=windows-1252\nContent-Transfer-Encoding: quoted-printable\n\n\
         <html><head><style>p{{color:red}}</style></head><body bgcolor=3D\"#ffffee\"><p><b>Bold</b> caf=E9 =80</p><table><tr><td>Qty</td><td>5</td></tr></table><a href=3D\"https://example.com/x\">link</a><img src=3D\"cid:logo@x\"></body></html>\n\
         --r\nContent-Type: image/png; name=logo.png\nContent-ID: <logo@x>\nContent-Disposition: inline; filename=logo.png\nContent-Transfer-Encoding: base64\n\niVBORw0KGgo=\n--r--\n\
         --m\nContent-Type: application/pdf; name=a.pdf\nContent-Disposition: attachment; filename=a.pdf\nContent-Transfer-Encoding: base64\n\nJVBERi0=\n\
         --m\nContent-Type: message/rfc822\n\nFrom: in@remote.test\nSubject: inner\nContent-Type: text/html\n\n<b>inner</b>\n--m--\n"
    );
    let q = forwarded(0, FAR, &raw).await;
    assert_eq!(q.len(), 1);
    let m = mail_parser::MessageParser::default().parse(q[0].as_bytes()).unwrap();
    assert_eq!(m.subject(), Some("FW: Café"));
    assert_eq!(m.from().unwrap().first().unwrap().address(), Some("alice@example.test"));
    let h = |n: &str| crate::mime::header_values(q[0].as_bytes(), n);
    assert_eq!(h("in-reply-to"), ["<m1@remote.test>"]);
    assert_eq!(h("references"), ["<p1@remote.test>,<m1@remote.test>"]);
    assert_eq!(h("importance"), ["high"]);
    assert_eq!(h("x-ms-exchange-inbox-rules-loop"), ["first@remote.test", "alice@example.test"]);
    let html = m.body_html(0).unwrap();
    for part in [
        "<p><b>Bold</b> café €</p><table><tr><td>Qty</td><td>5</td></tr></table><a href=\"https://example.com/x\">link</a><img src=\"cid:logo@x\">",
        "<style>p{color:red}</style>",
        "<body bgcolor=\"#ffffee\">",
        "<b>From:</b> René<br>",
        "<b>Sent:</b> Tuesday, December 15, 2026 2:05:06 AM (UTC-08:00) Pacific Time (US &amp; Canada)<br>",
        "; Bo<br>",
        "<b>Cc:</b> Carol C<br>",
        "<b>Subject:</b> RE: Café<br>",
    ] {
        assert!(html.contains(part), "{part}\n{html}");
    }
    assert!(!html.contains("=?utf-8"));
    let text = m.body_text(0).unwrap();
    assert!(text.contains("From: René\r\n") && text.contains("Bold café €"), "{text}");
    // mixed(related(alternative(plain, html), picture), pdf, message)
    let kinds: Vec<String> = m.root().parts().map(|p| p.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or(""))).unwrap_or_default()).collect();
    assert_eq!(kinds, ["multipart/mixed", "multipart/related", "multipart/alternative", "text/plain", "text/html", "image/png", "application/pdf", "message/rfc822"]);
    let part = |t: &str| m.root().parts().find(|p| p.content_type().is_some_and(|c| c.subtype() == Some(t))).unwrap();
    assert_eq!(part("png").content_id().map(|c| c.trim_matches(['<', '>'])), Some("logo@x"));
    assert_eq!(&*part("png").decoded(), b"\x89PNG\r\n\x1a\n");
    assert_eq!((part("pdf").attachment_name(), &*part("pdf").decoded()), (Some("a.pdf"), &b"%PDF-"[..]));
}

#[tokio::test]
async fn a_plain_text_forward_stays_plain_text() {
    let q = forwarded(0, FAR, &format!("{HEAD}Subject: Re: RE: note\nContent-Type: text/plain; charset=iso-8859-1\nContent-Transfer-Encoding: quoted-printable\n\ncaf=E9 one\n\n  two\n")).await;
    let m = mail_parser::MessageParser::default().parse(q[0].as_bytes()).unwrap();
    assert_eq!(m.subject(), Some("FW: RE: note"));
    assert!(m.content_type().unwrap().subtype() == Some("plain"));
    let text = m.body_text(0).unwrap();
    assert!(text.starts_with(&format!("\r\n\r\n\r\n{}\r\nFrom: René\r\nSent: ", "_".repeat(40))), "{text}");
    assert!(text.contains("Subject: Re: RE: note\r\n\r\ncafé one\r\n\r\n  two\r\n"), "{text}");
}

#[tokio::test]
async fn a_forwarded_meeting_request_is_still_one() {
    let ics = "BEGIN:VCALENDAR\nMETHOD:REQUEST\nVERSION:2.0\nBEGIN:VEVENT\nUID:u1\nDTSTAMP:20261215T100000Z\nDTSTART:20270105T150000Z\nDTEND:20270105T160000Z\nSUMMARY:plan\nORGANIZER:mailto:rene@remote.test\nATTENDEE:mailto:alice@example.test\nEND:VEVENT\nEND:VCALENDAR";
    let q = forwarded(0, FAR, &format!("{HEAD}Subject: plan\nContent-Type: multipart/alternative; boundary=a\n\n--a\nContent-Type: text/html; charset=utf-8\n\n<p>agenda <b>x</b></p>\n--a\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\n\n{ics}\n--a--\n")).await;
    let m = mail_parser::MessageParser::default().parse(q[0].as_bytes()).unwrap();
    assert!(m.content_type().unwrap().subtype() == Some("alternative"));
    assert!(m.body_html(0).unwrap().contains("agenda <b>x</b>"));
    let c = m.root().parts().find(|p| p.content_type().is_some_and(|c| c.subtype() == Some("calendar"))).unwrap();
    assert_eq!(c.content_type().unwrap().attribute("method"), Some("REQUEST"));
    assert!(c.text().unwrap().contains("UID:u1"));
}

#[tokio::test]
async fn a_message_without_a_body_part_is_forwarded_with_its_content() {
    // The one part of the message is an attachment; a message without a date or sender name has no such lines.
    let q = forwarded(0, FAR, "From: rene@remote.test\nTo: alice@example.test\nSubject: scan\nContent-Type: application/pdf; name=s.pdf\nContent-Transfer-Encoding: base64\n\nJVBERi0=\n").await;
    let m = mail_parser::MessageParser::default().parse(q[0].as_bytes()).unwrap();
    assert!(m.body_text(0).unwrap().contains("From: rene@remote.test\r\n"));
    let a = m.attachments().next().unwrap();
    assert_eq!((a.attachment_name(), &*a.decoded()), (Some("s.pdf"), &b"%PDF-"[..]));
}

#[tokio::test]
async fn nothing_is_forwarded_or_redirected_back_to_the_sender() {
    for flavor in [0, rule::FWD_AS_ATTACHMENT, rule::FWD_PRESERVE_SENDER] {
        let raw = format!("{HEAD}Subject: x\n\nhi\n");
        assert!(forwarded(flavor, "Rene@remote.test", &raw).await.is_empty(), "{flavor}");
        assert_eq!(forwarded(flavor, FAR, &raw).await.len(), 1, "{flavor}");
    }
    let resent = format!("Resent-From: {FAR}\n{HEAD}Subject: x\n\nhi\n");
    assert!(forwarded(rule::FWD_PRESERVE_SENDER, FAR, &resent).await.is_empty());
}

#[tokio::test]
async fn a_forward_as_attachment_carries_the_message_unchanged() {
    let q = forwarded(rule::FWD_AS_ATTACHMENT, FAR, &format!("{HEAD}Subject: RE: =?utf-8?Q?Caf=C3=A9?=\nContent-Type: text/html; charset=utf-8\n\n<b>x</b>\n")).await;
    let m = mail_parser::MessageParser::default().parse(q[0].as_bytes()).unwrap();
    assert_eq!(m.subject(), Some("FW: Café"));
    let inner = m.attachments().next().unwrap().nested().unwrap();
    assert_eq!(inner.subject(), Some("RE: Café"));
    assert_eq!(inner.body_html(0).unwrap().trim(), "<b>x</b>");
}

/// An internal forwardee gets the meeting as a request of its organizer, not of the mailbox that forwarded it.
#[tokio::test]
async fn a_meeting_request_forwarded_to_a_mailbox_stays_the_organizers() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let bob = s.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let inbox = s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let to = ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("bob@example.test".into()))]]);
    s.apply_rules(alice, inbox, true, &[rule("fwd", 1, state::ENABLED, None, &[RuleAction { kind: op::FORWARD, flavor: 0, flags: 0, data: to }])], &[]).await.unwrap();
    let ics = "BEGIN:VCALENDAR\nMETHOD:REQUEST\nVERSION:2.0\nBEGIN:VEVENT\nUID:u1\nDTSTAMP:20261215T100000Z\nDTSTART:20300105T150000Z\nDTEND:20300105T160000Z\nSUMMARY:plan\nORGANIZER:mailto:rene@remote.test\nATTENDEE;RSVP=TRUE:mailto:alice@example.test\nEND:VEVENT\nEND:VCALENDAR";
    let raw = format!("{HEAD}Subject: plan\nContent-Type: multipart/alternative; boundary=a\n\n--a\nContent-Type: text/html; charset=utf-8\n\n<p>agenda <b>x</b></p>\n--a\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\n\n{ics}\n--a--\n");
    deliver_from(&e, "rene@remote.test", raw.replace('\n', "\r\n").as_bytes()).await;
    let inbox = s.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
    let got = s.items(bob, inbox).await.unwrap();
    assert_eq!(got.iter().map(|i| (i.item_class.as_str(), i.subject.as_str())).collect::<Vec<_>>(), [("IPM.Schedule.Meeting.Request", "FW: plan")]);
    let calendar = s.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let got = s.items(bob, calendar).await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].props["organizer"]["email"], "rene@remote.test");
    assert!(queued_entries(&e).is_empty(), "nobody is answered for bob");
}

/// The header fields and the body of a redirected message do not change (a DKIM signature of the sender stays valid).
#[tokio::test]
async fn a_redirect_passes_the_message_on_as_it_came() {
    let raw = format!("DKIM-Signature: v=1; a=rsa-sha256; h=from:subject:\n\tmessage-id; b=x\n{HEAD}Subject: RE:  x\nContent-Type: text/html; charset=utf-8\n\n<b>x</b>  \n");
    let q = forwarded(rule::FWD_PRESERVE_SENDER, FAR, &raw).await;
    let (head, body) = q[0].split_once("\r\n\r\n").unwrap();
    assert_eq!(body, "<b>x</b>  \r\n");
    let head = format!("\r\n{head}\r\n");
    let (fields, _) = raw.split_once("\n\n").unwrap();
    for f in fields.replace("\n\t", "\r\n\t").split('\n').filter(|f| !f.ends_with('\r') && !f.starts_with('\t')).chain(["DKIM-Signature: v=1; a=rsa-sha256; h=from:subject:\r\n\tmessage-id; b=x"]) {
        assert_eq!(head.matches(&format!("\r\n{f}\r\n")).count(), 1, "{f}\n{head}");
    }
}
