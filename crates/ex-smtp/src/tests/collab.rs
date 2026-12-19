//! Shared mailboxes, rooms, groups, contacts, mail-enabled public folders, delivery restrictions, Send As and
//! Send on Behalf over real sockets. The reference for the replies is the lab Exchange (see the comments).

use super::*;
use ex_store::{
    AccountKind, FolderRole, GroupUpdate, Member, NewGroup, Source, Trustee, folder_rights, mailbox_rights,
};

async fn user(e: &Env, address: &str) -> i64 {
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account(address, address.split('@').next().unwrap(), Some(&hash)).await.unwrap().id
}

async fn id_of(e: &Env, address: &str) -> i64 {
    e.state.store.account_by_address(address).await.unwrap().unwrap().id
}

async fn group(e: &Env, name: &str, address: Option<&str>) -> i64 {
    e.state
        .store
        .create_group(NewGroup { name: name.into(), address: address.map(Into::into), display_name: name.into(), ..Default::default() })
        .await
        .unwrap()
        .id
}

async fn member(e: &Env, group: i64, m: Member) {
    e.state.store.add_group_member(group, m, Source::Local).await.unwrap();
}

async fn count(e: &Env, addr: &str) -> usize {
    inbox(e, addr).await.len()
}

fn queued_rcpts(e: &Env) -> Vec<String> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(queue::queue_dir(&e.state)) {
        for f in rd.filter_map(Result::ok).filter(|f| f.path().extension().is_some_and(|x| x == "json")) {
            let entry: queue::Entry = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
            out.extend(entry.rcpts);
        }
    }
    out.sort();
    out
}

/// One message over `c` (already past EHLO/AUTH when needed); returns the reply to the end of DATA.
async fn mail(c: &mut Client, from: &str, rcpts: &[&str], headers: &str) -> (u16, String) {
    c.expect(&format!("MAIL FROM:<{from}>"), 250).await;
    for r in rcpts {
        c.expect(&format!("RCPT TO:<{r}>"), 250).await;
    }
    c.expect("DATA", 354).await;
    c.raw(format!("{headers}Subject: s\r\n\r\nbody\r\n.\r\n").as_bytes()).await;
    let (code, l) = c.reply().await;
    (code, l.join("\n"))
}

async fn relay(e: &Env) -> Client {
    let addr = start(e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.test", 250).await;
    c
}

// ------------------------------------------------------------------------------------------ groups

#[tokio::test]
async fn nested_dynamic_and_cyclic_groups_deliver_one_copy_per_mailbox() {
    let e = env().await;
    let (alice, bob) = (id_of(&e, "alice@example.test").await, id_of(&e, "bob@example.test").await);
    let carol = user(&e, "carol@example.test").await;
    let dave = user(&e, "dave@example.test").await;
    user(&e, "erin@example.test").await;
    e.state.store.set_attr(dave, "department", "Sales", Source::Local).await.unwrap();
    // all -> {alice, staff}; staff -> {bob, carol, all (cycle), alice (duplicate)}; sales (dynamic) -> dave
    let all = group(&e, "all", Some("all@example.test")).await;
    let staff = group(&e, "staff", None).await;
    let sales = e
        .state
        .store
        .create_group(NewGroup {
            name: "sales".into(),
            address: Some("sales@example.test".into()),
            display_name: "sales".into(),
            filter: Some("Department -eq 'Sales'".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    member(&e, all, Member::Account(alice)).await;
    member(&e, all, Member::Group(staff)).await;
    member(&e, all, Member::Group(sales)).await;
    for m in [Member::Account(bob), Member::Account(carol), Member::Group(all), Member::Account(alice)] {
        member(&e, staff, m).await;
    }
    let mut c = relay(&e).await;
    // The group, a member again by its own address, the group again with another spelling: still one copy each.
    let (code, t) = mail(&mut c, "ext@remote.test", &["all@example.test", "BOB@example.test", "ALL@example.test"], "From: ext@remote.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    for who in ["alice", "bob", "carol", "dave"] {
        assert_eq!(count(&e, &format!("{who}@example.test")).await, 1, "{who}");
    }
    assert_eq!(count(&e, "erin@example.test").await, 0);
    // The dynamic group alone reaches only its filter's members.
    let (code, _) = mail(&mut c, "ext@remote.test", &["sales@example.test"], "From: ext@remote.test\r\n").await;
    assert_eq!(code, 250);
    assert_eq!((count(&e, "dave@example.test").await, count(&e, "alice@example.test").await), (2, 1));
}

#[tokio::test]
async fn groups_refuse_senders_like_exchange() {
    let e = env().await;
    let (alice, bob) = (id_of(&e, "alice@example.test").await, id_of(&e, "bob@example.test").await);
    let carol = user(&e, "carol@example.test").await;
    // "board": members alice, bob; require sender authentication (Exchange's default for new groups).
    let board = group(&e, "board", Some("board@example.test")).await;
    member(&e, board, Member::Account(alice)).await;
    member(&e, board, Member::Account(bob)).await;
    e.state.store.update_group(board, GroupUpdate { internal_only: Some(true), ..Default::default() }).await.unwrap();
    // "friends": anybody authenticated or not, but only alice may send.
    let friends = group(&e, "friends", Some("friends@example.test")).await;
    member(&e, friends, Member::Account(bob)).await;
    e.state.store.add_group_sender(friends, Trustee::Account(alice)).await.unwrap();

    // Anonymous mail from the outside: refused with the code and text of the original (a live capture of the NDR).
    let mut c = relay(&e).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    let t = c.expect("RCPT TO:<board@example.test>", 550).await;
    assert_eq!(
        t,
        "5.7.133 RESOLVER.RST.SenderNotAuthenticatedForGroup; authentication required; Delivery restriction check failed because the sender was not authenticated when sending to this group"
    );
    let t = c.expect("RCPT TO:<friends@example.test>", 550).await;
    assert!(t.starts_with("5.7.124 RESOLVER.RST.RestrictedToGroupPermission; not authorized to send to the distribution list"), "{t}");
    // An unauthenticated sender whose address is alice's is on the sender list (Exchange resolves P1 as is),
    // but "require authentication" still stops it.
    c.expect("RSET", 250).await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<friends@example.test>", 250).await;
    c.expect("RCPT TO:<board@example.test>", 550).await;
    c.expect("QUIT", 221).await;

    // Authenticated members of the sender list: delivered. Others: accepted at RCPT, bounced after DATA.
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    let (code, t) = mail(&mut c, "alice@example.test", &["board@example.test", "friends@example.test"], "From: alice@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(count(&e, "bob@example.test").await, 1, "both groups reach bob: one copy");
    let mut c = Client::submission_session(addr, "carol@example.test").await;
    let (code, t) = mail(&mut c, "carol@example.test", &["friends@example.test", "bob@example.test"], "From: carol@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(count(&e, "bob@example.test").await, 2, "only the direct copy arrived");
    let carols = inbox(&e, "carol@example.test").await;
    assert_eq!(carols.len(), 1, "one NDR");
    let ndr = String::from_utf8(carols[0].clone()).unwrap().replace("=\r\n", "");
    assert!(ndr.contains("friends@example.test") && ndr.contains("Status: 5.7.124"), "{ndr}");
    assert!(ndr.contains("you don't have permission to send to this distribution list"), "{ndr}");
    let _ = carol;
}

#[tokio::test]
async fn a_nested_group_that_refuses_fails_alone() {
    let e = env().await;
    let alice = id_of(&e, "alice@example.test").await;
    let bob = id_of(&e, "bob@example.test").await;
    let carol = user(&e, "carol@example.test").await;
    let outer = group(&e, "outer", Some("outer@example.test")).await;
    let inner = group(&e, "inner", Some("inner@example.test")).await;
    member(&e, outer, Member::Account(bob)).await;
    member(&e, outer, Member::Group(inner)).await;
    member(&e, inner, Member::Account(alice)).await;
    e.state.store.add_group_sender(inner, Trustee::Account(bob)).await.unwrap();
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "carol@example.test").await;
    let (code, t) = mail(&mut c, "carol@example.test", &["outer@example.test"], "From: carol@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!((count(&e, "bob@example.test").await, count(&e, "alice@example.test").await), (1, 0));
    let ndr = String::from_utf8(inbox(&e, "carol@example.test").await.remove(0)).unwrap();
    assert!(ndr.contains("inner@example.test") && ndr.contains("5.7.124"), "{ndr}");
    let _ = carol;
}

#[tokio::test]
async fn contacts_forward_to_their_external_address() {
    let e = env().await;
    e.state.store.create_contact("partner@elsewhere.test", "Partner").await.unwrap();
    let contact = e.state.store.contacts().await.unwrap()[0].id;
    let team = group(&e, "team", Some("team@example.test")).await;
    member(&e, team, Member::Contact(contact)).await;
    member(&e, team, Member::Account(id_of(&e, "bob@example.test").await)).await;
    let mut c = relay(&e).await;
    let (code, t) = mail(&mut c, "ext@remote.test", &["partner@elsewhere.test", "team@example.test"], "From: ext@remote.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(queued_rcpts(&e), ["partner@elsewhere.test"], "one queued copy however often the contact was reached");
    assert_eq!(count(&e, "bob@example.test").await, 1);
}

// ------------------------------------------------------------------------------------------ rooms, shared, folders

#[tokio::test]
async fn shared_room_and_equipment_mailboxes_receive_mail() {
    let e = env().await;
    for (a, k) in [("help@example.test", AccountKind::Shared), ("room1@example.test", AccountKind::Room), ("projector@example.test", AccountKind::Equipment)] {
        e.state.store.create_account_kind(a, a, k, None).await.unwrap();
    }
    let mut c = relay(&e).await;
    let (code, t) = mail(&mut c, "ext@remote.test", &["help@example.test", "room1@example.test", "projector@example.test"], "From: ext@remote.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(count(&e, "help@example.test").await, 1);
    // New rooms and equipment only auto-update (as in Exchange), so the Resource Booking Attendant does not
    // run and plain mail stays; with AutoAccept it is deleted (DeleteNonCalendarItems): see tests/meeting.rs.
    for a in ["room1@example.test", "projector@example.test"] {
        assert_eq!(count(&e, a).await, 1, "{a}");
    }
}

#[tokio::test]
async fn mail_enabled_public_folder_follows_the_create_permission() {
    let e = env().await;
    let store = &e.state.store;
    let root = store.public_root().await.unwrap();
    let open = store.create_public_folder(root.id, "Intake", "IPF.Note").await.unwrap();
    let closed = store.create_public_folder(root.id, "Internal", "IPF.Note").await.unwrap();
    store.add_public_folder_address(open.id, "intake@example.test").await.unwrap();
    store.add_public_folder_address(closed.id, "internal@example.test").await.unwrap();
    store.set_folder_ace(open.id, Trustee::Anonymous, folder_rights::CREATE).await.unwrap();
    store.set_folder_ace(closed.id, Trustee::Default, folder_rights::CREATE).await.unwrap();
    store.set_folder_ace(closed.id, Trustee::Anonymous, 0).await.unwrap();
    let public = store.public_account().await.unwrap().id;
    let mut c = relay(&e).await;
    let (code, t) = mail(&mut c, "ext@remote.test", &["intake@example.test"], "From: ext@remote.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(store.items(public, open.id).await.unwrap().len(), 1);
    // Outsiders may not post to the other folder: the reply of the original's store driver.
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    let t = c.expect("RCPT TO:<internal@example.test>", 550).await;
    assert!(t.starts_with("5.7.13 STOREDRV.AuthenticationRequiredForPublicFolder;"), "{t}");
    c.expect("QUIT", 221).await;
    // An authenticated user holds the Default entry.
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    let (code, t) = mail(&mut c, "alice@example.test", &["internal@example.test"], "From: alice@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(store.items(public, closed.id).await.unwrap().len(), 1);
}

// ------------------------------------------------------------------------------------------ send as / on behalf

/// Shared mailbox `help@` with: alice SendAs (direct), bob SendAs through the group `support`, carol SendOnBehalf.
async fn shared_env() -> Env {
    let e = env().await;
    let store = &e.state.store;
    let help = store.create_account_kind("help@example.test", "Help", AccountKind::Shared, None).await.unwrap().id;
    let (alice, bob) = (id_of(&e, "alice@example.test").await, id_of(&e, "bob@example.test").await);
    let carol = user(&e, "carol@example.test").await;
    user(&e, "dave@example.test").await;
    let support = group(&e, "support", None).await;
    member(&e, support, Member::Account(bob)).await;
    store.grant_mailbox_rights(help, Trustee::Account(alice), mailbox_rights::SEND_AS, None).await.unwrap();
    store.grant_mailbox_rights(help, Trustee::Group(support), mailbox_rights::SEND_AS, None).await.unwrap();
    store.grant_mailbox_rights(help, Trustee::Account(carol), mailbox_rights::SEND_ON_BEHALF, None).await.unwrap();
    e
}

async fn submit_as(addr: SocketAddr, who: &str, headers: &str) -> (u16, String) {
    let mut c = Client::submission_session(addr, who).await;
    mail(&mut c, who, &["dave@example.test"], headers).await
}

#[tokio::test]
async fn send_as_and_on_behalf_over_submission() {
    let e = shared_env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    // Live captures (lab Exchange): the check is after DATA.
    for who in ["alice@example.test", "bob@example.test"] {
        let (code, t) = submit_as(addr, who, "From: help@example.test\r\n").await;
        assert_eq!(code, 250, "{who}: {t}");
    }
    let got = String::from_utf8(inbox(&e, "dave@example.test").await.remove(0)).unwrap();
    assert!(got.contains("From: help@example.test") && !got.contains("Sender:"), "{got}");
    // Group grants count; no grant means no.
    let (code, t) = submit_as(addr, "dave@example.test", "From: help@example.test\r\n").await;
    assert_eq!((code, t.as_str()), (550, "5.7.60 SMTP; Client does not have permissions to send as this sender"));
    // SendOnBehalf only: needs the Sender header; without it, SendAs is missing.
    let (code, t) = submit_as(addr, "carol@example.test", "From: help@example.test\r\n").await;
    assert_eq!((code, t.as_str()), (550, "5.7.60 SMTP; Client does not have permissions to send as this sender"));
    let (code, t) = submit_as(addr, "carol@example.test", "From: help@example.test\r\nSender: carol@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    // Sender and From differ, but alice holds SendAs only: on behalf is a right of its own.
    let (code, t) = submit_as(addr, "alice@example.test", "From: help@example.test\r\nSender: alice@example.test\r\n").await;
    assert_eq!((code, t.as_str()), (550, "5.7.62 SMTP; Client does not have permissions to send on behalf of the from address"));
    // A Sender that is somebody else's address needs SendAs on it as well.
    let (code, _) = submit_as(addr, "dave@example.test", "From: help@example.test\r\nSender: carol@example.test\r\n").await;
    assert_eq!(code, 550);
    // A group address is not a mailbox to send as.
    let (code, t) = submit_as(addr, "alice@example.test", "From: support@example.test\r\n").await;
    assert_eq!((code, t.as_str()), (550, "5.7.60 SMTP; Client does not have permissions to send as this sender"));
    // The envelope sender needs the right too.
    let mut c = Client::submission_session(addr, "dave@example.test").await;
    let (code, t) = mail(&mut c, "help@example.test", &["bob@example.test"], "From: dave@example.test\r\n").await;
    assert_eq!((code, t.as_str()), (550, "5.7.60 SMTP; Client does not have permissions to send as this sender"));
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    let (code, _) = mail(&mut c, "help@example.test", &["bob@example.test"], "From: help@example.test\r\n").await;
    assert_eq!(code, 250);
}

#[tokio::test]
async fn submit_api_sets_sender_for_send_on_behalf_and_copies_to_the_shared_mailbox_on_request() {
    let e = shared_env().await;
    let help = id_of(&e, "help@example.test").await;
    let sent_items = |e: &Env| {
        let st = e.state.store.clone();
        async move {
            let f = st.folder_by_role(help, FolderRole::SentItems).await.unwrap();
            st.items(help, f.id).await.unwrap().len()
        }
    };
    let get = |e: &Env, a: &str| {
        let st = e.state.store.clone();
        let a = a.to_owned();
        async move { st.account_by_address(&a).await.unwrap().unwrap() }
    };
    let (alice, carol, dave) = (get(&e, "alice@example.test").await, get(&e, "carol@example.test").await, get(&e, "dave@example.test").await);
    let msg = b"From: Help <help@example.test>\r\nTo: bob@example.test\r\nSubject: via api\r\n\r\nhi\r\n";
    // SendAs: From unchanged, no Sender header; no copy while the options are off (the Exchange default).
    let kept = String::from_utf8(submit(&e.state, &alice, msg, &[]).await.unwrap()).unwrap();
    assert!(!kept.contains("Sender:"), "{kept}");
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("From: Help <help@example.test>") && !got.contains("Sender:"), "{got}");
    assert_eq!(sent_items(&e).await, 0);
    // SendOnBehalf: the Sender header names the user.
    let kept = String::from_utf8(submit(&e.state, &carol, msg, &[]).await.unwrap()).unwrap();
    assert!(kept.contains("Sender: carol <carol@example.test>"), "{kept}");
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(1)).unwrap();
    assert!(got.contains("Sender: carol <carol@example.test>") && got.contains("X-MS-Exchange-MessageSentRepresentingType: 2") && got.contains("From: Help <help@example.test>"), "{got}");
    assert_eq!(sent_items(&e).await, 0);
    // No right at all.
    assert_eq!(submit(&e.state, &dave, msg, &[]).await.unwrap_err(), SubmitError::SendAsDenied);
    // Copies, each switch on its own (MessageCopyForSentAsEnabled / MessageCopyForSendOnBehalfEnabled).
    e.state.store.set_attr(help, ex_directory::MESSAGE_COPY_FOR_SENT_AS, "true", Source::Local).await.unwrap();
    submit(&e.state, &carol, msg, &[]).await.unwrap();
    assert_eq!(sent_items(&e).await, 0, "send on behalf has its own switch");
    submit(&e.state, &alice, msg, &[]).await.unwrap();
    assert_eq!(sent_items(&e).await, 1);
    e.state.store.set_attr(help, ex_directory::MESSAGE_COPY_FOR_SEND_ON_BEHALF, "true", Source::Local).await.unwrap();
    submit(&e.state, &carol, msg, &[]).await.unwrap();
    assert_eq!(sent_items(&e).await, 2);
}

// ------------------------------------------------------------------------------------------ Bcc, NDR

#[tokio::test]
async fn bcc_header_of_a_submitted_message_is_left_alone_like_exchange() {
    // Live capture (lab Exchange 15.2.2562.57): a message with a Bcc header sent on port 587 reaches the local
    // recipient with the BCC header intact. Only the store submission path (EWS, ActiveSync, MAPI) has no Bcc
    // header to transmit; `submit` strips it there.
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    let (code, t) = mail(&mut c, "alice@example.test", &["bob@example.test"], "From: alice@example.test\r\nTo: bob@example.test\r\nBcc: alice@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    let got = String::from_utf8(inbox(&e, "bob@example.test").await.remove(0)).unwrap();
    assert!(got.contains("Bcc: alice@example.test"), "{got}");
}

#[tokio::test]
async fn unknown_address_of_our_domain_gets_an_ndr_on_submission() {
    let e = env().await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    let (code, t) = mail(&mut c, "alice@example.test", &["nobody@example.test", "bob@example.test"], "From: alice@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(count(&e, "bob@example.test").await, 1);
    let ndr = String::from_utf8(inbox(&e, "alice@example.test").await.remove(0)).unwrap();
    assert!(ndr.contains("nobody@example.test") && ndr.contains("Status: 5.1.10") && ndr.contains("RESOLVER.ADR.RecipientNotFound"), "{ndr}");
    assert!(queued_rcpts(&e).is_empty(), "nothing queued for our own domain");
}

/// Delivery to a mailbox over ProhibitSendReceiveQuota fails with 5.2.2 "mailbox full" and the sender
/// gets the NDR (live capture: texch, MapiExceptionShutoffQuotaExceeded).
#[tokio::test]
async fn delivery_over_the_receive_quota_bounces_with_mailbox_full() {
    let e = shared_env().await;
    let store = &e.state.store;
    let dave = id_of(&e, "dave@example.test").await;
    store.set_attr(dave, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    store.set_attr(dave, "quota.prohibit_send_receive", "100", ex_store::Source::Local).await.unwrap();
    let inbox_id = store.folder_by_role(dave, ex_store::FolderRole::Inbox).await.unwrap().id;
    store.append_message(dave, inbox_id, format!("Subject: big\r\n\r\n{}\r\n", "x".repeat(500)).as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let (code, t) = submit_as(addr, "alice@example.test", "From: alice@example.test\r\n").await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(inbox(&e, "dave@example.test").await.len(), 1, "the message must not be delivered");
    let ndr = String::from_utf8(inbox(&e, "alice@example.test").await.pop().unwrap()).unwrap();
    assert!(ndr.contains("Undeliverable") && ndr.contains("Status: 5.2.2") && ndr.contains("The recipient's mailbox is full"), "{ndr}");
}

#[tokio::test]
async fn the_message_that_crosses_the_receive_quota_is_delivered_and_the_next_one_refused() {
    let e = shared_env().await;
    let store = &e.state.store;
    let dave = id_of(&e, "dave@example.test").await;
    store.set_attr(dave, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    store.set_attr(dave, "quota.prohibit_send_receive", "300", ex_store::Source::Local).await.unwrap();
    assert!(store.usage(dave).await.unwrap().size <= 300);
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let big = format!("From: alice@example.test\r\nSubject: big\r\n\r\n{}\r\n", "x".repeat(600));
    let (code, t) = submit_as(addr, "alice@example.test", &big).await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(inbox(&e, "dave@example.test").await.len(), 1, "the first message crosses the limit and is delivered");
    assert!(store.usage(dave).await.unwrap().size > 300);
    let (code, t) = submit_as(addr, "alice@example.test", &big).await;
    assert_eq!(code, 250, "{t}");
    assert_eq!(inbox(&e, "dave@example.test").await.len(), 1, "the second one is refused");
    let ndr = String::from_utf8(inbox(&e, "alice@example.test").await.pop().unwrap()).unwrap();
    assert!(ndr.contains("Status: 5.2.2") && ndr.contains("The recipient's mailbox is full"), "{ndr}");
}

#[test]
fn delivery_kinds_and_the_report_allowance() {
    use ex_store::quota::{DeliveryKind, over_quota};
    let internal = "X-MS-Exchange-Organization-AuthAs: Internal\r\n";
    let dsn = format!("{internal}Content-Type: multipart/report; report-type=delivery-status; boundary=b\r\n\r\n");
    assert_eq!(crate::delivery::delivery_kind(dsn.as_bytes()), DeliveryKind::Report);
    let quota = format!("{internal}X-MS-Exchange-Organization-StorageQuota: Send\r\nSubject: x\r\n\r\n");
    assert_eq!(crate::delivery::delivery_kind(quota.as_bytes()), DeliveryKind::Quota);
    // Mail from outside is always ordinary mail, whatever it claims to be.
    let outside = "X-MS-Exchange-Organization-AuthAs: Anonymous\r\nContent-Type: multipart/report; report-type=delivery-status\r\n\r\n";
    assert_eq!(crate::delivery::delivery_kind(outside.as_bytes()), DeliveryKind::Normal);
    assert_eq!(crate::delivery::delivery_kind(format!("{internal}Subject: hi\r\n\r\n").as_bytes()), DeliveryKind::Normal);
    // 10% of 1 GB is above 50 MB; of 100 MB it is below, so 50 MB is added.
    let gb = 1u64 << 30;
    assert!(!over_quota(gb, gb, false) && over_quota(gb + 1, gb, false));
    assert!(!over_quota(gb + gb / 10, gb, true) && over_quota(gb * 110 / 100 + 1, gb, true));
    let mb100 = 100u64 << 20;
    assert!(!over_quota(mb100 + (50 << 20), mb100, true) && over_quota(mb100 + (50 << 20) + 1, mb100, true));
}
