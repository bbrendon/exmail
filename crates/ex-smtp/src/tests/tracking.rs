//! Message tracking: the events the transport writes where Exchange writes them.

use super::*;
use ex_directory::transport::tracking::{Event, Log, Query};
use ex_directory::transport::{AddressSpace, SendConnector, connector};

pub(super) fn events(e: &Env) -> Vec<Event> {
    Log::new(Log::default_dir(&e.state.config.data_dir)).search(&Query::default())
}

fn ids(list: &[Event], event: &str) -> Vec<String> {
    list.iter().filter(|x| x.event_id == event).map(|x| x.internal_message_id.clone()).collect()
}

fn count(e: &Env, event: &str) -> usize {
    Log::new(Log::default_dir(&e.state.config.data_dir)).search(&Query { event_id: Some(event.into()), ..Query::default() }).len()
}

async fn gateway(e: &Env, port: u16) {
    let mut c = SendConnector::new("Gateway");
    c.address_spaces = vec![AddressSpace::parse("*").unwrap()];
    c.dns_routing_enabled = false;
    c.smart_hosts = vec!["[127.0.0.1]".into()];
    c.port = port;
    connector::save(&e.state.store, &[c]).await.unwrap();
}

fn run(e: &Env) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let mut o = QueueOptions::new(Router::system().unwrap());
    o.poll_interval = Duration::from_millis(50);
    o.backoff = vec![Duration::from_millis(100)];
    tokio::spawn(run_queue_with(e.state.clone(), o))
}

const OUT: &[u8] = b"From: alice@example.test\r\nTo: far@remote.test\r\nSubject: out\r\n\r\nx\r\n";

#[tokio::test]
async fn inbound_mail_is_tracked_as_receive_then_deliver_with_the_same_ids() {
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO sender.remote.test", 250).await;
    send_message(&mut c, "ext@remote.test", &["alice@example.test", "bob@example.test"]).await;
    c.expect("QUIT", 221).await;
    let list = events(&e);
    let recv: Vec<&Event> = list.iter().filter(|x| x.event_id == "RECEIVE").collect();
    assert_eq!(recv.len(), 1, "{list:?}");
    assert_eq!((recv[0].source.as_str(), recv[0].sender.as_str()), ("SMTP", "ext@remote.test"));
    assert_eq!(recv[0].recipients, ["alice@example.test", "bob@example.test"]);
    assert_eq!(recv[0].client_ip, "127.0.0.1");
    assert!(list.iter().all(|x| x.directionality == "Incoming"), "{list:?}");
    let delivered: Vec<&Event> = list.iter().filter(|x| x.event_id == "DELIVER").collect();
    let mut who: Vec<&str> = delivered.iter().map(|x| x.recipients[0].as_str()).collect();
    who.sort();
    assert_eq!(who, ["alice@example.test", "bob@example.test"]);
    assert!(delivered.iter().all(|d| d.source == "STOREDRIVER" && d.internal_message_id == recv[0].internal_message_id && d.network_message_id == recv[0].network_message_id));
    assert_eq!(recv[0].message_subject, "hello");
}

#[tokio::test]
async fn submitted_mail_is_tracked_as_submit_and_deliver() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    submit(&e.state, &alice, b"From: alice@example.test\r\nTo: bob@example.test\r\nSubject: hi\r\n\r\nx\r\n", &[]).await.unwrap();
    let list = events(&e);
    assert_eq!(ids(&list, "SUBMIT"), [""], "the store driver's row has no internal id: {list:?}");
    assert_eq!(ids(&list, "RECEIVE"), ids(&list, "DELIVER"));
    let s = list.iter().find(|x| x.event_id == "SUBMIT").unwrap();
    assert_eq!((s.source.as_str(), s.sender.as_str(), s.message_subject.as_str()), ("STOREDRIVER", "alice@example.test", "hi"));
    assert_eq!(s.recipients, ["bob@example.test"]);
    // The MailItem of a mailbox's submission is Originating, on every row (lab rows).
    assert!(list.iter().all(|x| x.directionality == "Originating"), "{list:?}");
}

/// No connector: deferred by ROUTING; then a connector exists and the recipient is sent, with the same ids.
#[tokio::test]
async fn outbound_mail_is_tracked_as_defer_while_unroutable_then_send_with_the_same_ids() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    submit(&e.state, &alice, OUT, &[]).await.unwrap();
    let w = run(&e);
    wait_for("a deferral", || count(&e, "DEFER") >= 1).await;
    let gw = fake_server(false, None, None).await;
    gateway(&e, gw.addr.port()).await;
    wait_for("a send", || count(&e, "SEND") >= 1).await;
    w.abort();
    let list = events(&e);
    let defer = list.iter().find(|x| x.event_id == "DEFER").unwrap();
    assert_eq!((defer.source.as_str(), defer.directionality.as_str()), ("ROUTING", "Originating"));
    assert!(defer.recipient_status[0].contains("A matching connector cannot be found"), "{defer:?}");
    let send = list.iter().find(|x| x.event_id == "SEND").unwrap();
    assert_eq!((send.source.as_str(), send.connector_id.as_str(), send.source_context.as_str()), ("SMTP", "Gateway", "[127.0.0.1]"));
    assert_eq!(send.recipients, ["far@remote.test"]);
    assert_eq!(send.internal_message_id, ids(&list, "RECEIVE")[0], "the queue keeps the ids of the message");
    assert_eq!(send.internal_message_id, defer.internal_message_id);
}

/// A permanent refusal by the next hop: FAIL, then the report to the sender (DSN).
#[tokio::test]
async fn a_refused_recipient_is_tracked_as_fail_and_the_report_as_dsn() {
    let e = env().await;
    let gw = fake_server(true, None, None).await;
    gateway(&e, gw.addr.port()).await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    submit(&e.state, &alice, OUT, &[]).await.unwrap();
    let w = run(&e);
    wait_for("a failure", || count(&e, "FAIL") >= 1 && count(&e, "DSN") >= 1).await;
    w.abort();
    let list = events(&e);
    let fail = list.iter().find(|x| x.event_id == "FAIL").unwrap();
    assert_eq!(fail.recipients, ["far@remote.test"]);
    assert!(fail.recipient_status[0].contains("5.1.1 User unknown"), "{fail:?}");
    let dsn = list.iter().find(|x| x.event_id == "DSN").unwrap();
    assert_eq!((dsn.source.as_str(), dsn.recipients.clone()), ("DSN", vec!["alice@example.test".to_owned()]));
    // `TrackDSN`: the flags as source context, the original as reference, the recipients and their responses.
    assert_eq!((dsn.source_context.as_str(), dsn.reference.clone()), ("Failure", vec![fail.message_id.clone()]));
    assert!(dsn.message_info.starts_with("<far@remote.test>:<") && dsn.message_info.contains("User unknown"), "{dsn:?}");
}

/// `Remove-Message -WithNDR $true` marks the entry; the queue fails it with the administrator's NDR.
#[tokio::test]
async fn a_message_removed_with_ndr_is_failed_by_the_queue_with_the_admin_text() {
    let e = env().await;
    queue::enqueue(&e.state, "alice@example.test", None, "remote.test", vec!["far@remote.test".into()], OUT).await.unwrap();
    let json = std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().unwrap() == "json").unwrap().path();
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    v["remove_with_ndr"] = true.into();
    v["suspended"] = false.into();
    std::fs::write(&json, serde_json::to_vec(&v).unwrap()).unwrap();
    let w = run(&e);
    wait_for("removal", || queue_files(&e, "json") == 0).await;
    w.abort();
    wait_for("the NDR", || count(&e, "DSN") >= 1).await;
    let ndr = String::from_utf8(inbox(&e, "alice@example.test").await.remove(0)).unwrap();
    assert!(ndr.contains("QUEUE.Admin; message deleted by administrative action"), "{ndr}");
    assert_eq!(count(&e, "FAIL"), 1);
}

// ------------------------------------------------------------------------- delivery reports (Search/Get-MessageTrackingReport)

mod reports {
    use super::*;
    use ex_directory::rbac_model::Rbac;
    use ex_directory::rbac_query::RbacContext;
    use ex_directory::shell::invoke::{Invocation, Object, invoke, invoke_as};
    use ex_directory::shell::{Env as Shell, Value};
    use ex_directory::{Directory, Options};

    fn shell(e: &Env) -> Shell {
        Shell {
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

    async fn lab() -> Env {
        let e = env().await;
        let hash = ex_auth::hash_password(PW);
        e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
        e
    }

    async fn op(e: &Env, cmdlet: &str, p: &[(&str, Value)]) -> Invocation {
        invoke(&e.state.store, &shell(e), cmdlet, p).await.unwrap_or_else(|x| panic!("{cmdlet} {p:?}: {}", x.record.message))
    }

    async fn ctx(e: &Env, who: &str) -> RbacContext {
        let snap = Directory::with_options(e.state.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let id = e.state.store.account_by_address(who).await.unwrap().unwrap().id;
        RbacContext::load(&Rbac::load(&e.state.store).await.unwrap(), &snap, id)
    }

    /// The cmdlet as the mailbox user `who` (no admin roles): the output, or the error text.
    async fn as_user(e: &Env, who: &str, cmdlet: &str, p: &[(&str, Value)]) -> Result<Invocation, String> {
        let c = ctx(e, who).await;
        invoke_as(&e.state.store, &shell(e), &c, cmdlet, p).await.map_err(|x| x.record.message)
    }

    fn s(v: &str) -> Value {
        Value::Str(v.into())
    }

    fn text(o: &Object, name: &str) -> String {
        match o.get(name) {
            Some(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| format!("{v:?}")),
            None => panic!("no {name}"),
        }
    }

    fn list(o: &Object, name: &str) -> Vec<String> {
        match o.get(name) {
            Some(ex_directory::shell::invoke::Typed::List(v)) => v.clone(),
            Some(ex_directory::shell::invoke::Typed::Str(v)) => vec![v.clone()],
            _ => vec![],
        }
    }

    fn count_of(o: &Object, name: &str) -> i64 {
        match o.get(name) {
            Some(ex_directory::shell::invoke::Typed::Int(v)) => *v,
            other => panic!("{name}: {other:?}"),
        }
    }

    /// `(recipient, event)` of the report lines.
    fn lines(r: &Invocation) -> Vec<(String, String)> {
        r.objects
            .iter()
            .flat_map(|o| list(o, "RecipientTrackingEvents"))
            .map(|l| {
                let mut c = l.split(',');
                (c.next().unwrap().to_owned(), c.next().unwrap().to_owned())
            })
            .collect()
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
    }

    async fn send(e: &Env, from: &str, headers: &str, subject: &str) {
        let a = e.state.store.account_by_address(from).await.unwrap().unwrap();
        let raw = format!("From: {from}\r\n{headers}\r\nSubject: {subject}\r\nMessage-ID: <{}@example.test>\r\n\r\nx\r\n", uuid::Uuid::new_v4().simple());
        submit(&e.state, &a, raw.as_bytes(), &[]).await.unwrap();
    }

    async fn report_id(e: &Env, mailbox: &str, subject: &str) -> String {
        let r = op(e, "Search-MessageTrackingReport", &[("Identity", s(mailbox)), ("Subject", s(subject)), ("BypassDelegateChecking", Value::Bool(true))]).await;
        assert_eq!(r.objects.len(), 1, "{mailbox} {subject}");
        text(&r.objects[0], "MessageTrackingReportId")
    }

    async fn get(e: &Env, id: &str, more: &[(&str, Value)]) -> Invocation {
        let mut p = vec![("Identity", s(id)), ("BypassDelegateChecking", Value::Bool(true))];
        p.extend(more.iter().cloned());
        op(e, "Get-MessageTrackingReport", &p).await
    }

    async fn path(e: &Env, id: &str, who: &str) -> Invocation {
        get(e, id, &[("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s(who))]).await
    }

    fn counts(r: &Invocation) -> [i64; 4] {
        let o = &r.objects[0];
        ["DeliveredCount", "PendingCount", "UnsuccessfulCount", "TransferredCount"].map(|n| count_of(o, n))
    }

    #[tokio::test]
    async fn delivered_group_and_failed_recipients() {
        let e = lab().await;
        op(&e, "New-DistributionGroup", &[("Name", s("sales")), ("PrimarySmtpAddress", s("sales@example.test"))]).await;
        for m in ["bob@example.test", "carol@example.test"] {
            op(&e, "Add-DistributionGroupMember", &[("Identity", s("sales")), ("Member", s(m))]).await;
        }
        send(&e, "alice@example.test", "To: bob@example.test", "plain one").await;
        send(&e, "alice@example.test", "To: sales@example.test", "to the group").await;
        send(&e, "alice@example.test", "To: nosuch@example.test", "to nobody").await;

        let id = report_id(&e, "alice", "plain").await;
        assert!(id.contains(",Internal-Id=0,Sender="), "{id}");
        let r = get(&e, &id, &[]).await;
        assert_eq!(counts(&r), [1, 0, 0, 0]);
        assert_eq!(lines(&r), pairs(&[("bob@example.test", "Delivered")]));
        let r = path(&e, &id, "bob@example.test").await;
        assert_eq!(lines(&r), pairs(&[("bob@example.test", "Submitted"), ("bob@example.test", "Delivered")]));
        let r = get(&e, &id, &[("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s("bob@example.test")), ("DetailLevel", s("Verbose"))]).await;
        assert_eq!(
            lines(&r),
            pairs(&[("bob@example.test", "Submitted"), ("bob@example.test", "SmtpReceive"), ("bob@example.test", "SmtpSend"), ("bob@example.test", "Delivered")])
        );

        let id = report_id(&e, "alice", "group").await;
        let r = get(&e, &id, &[]).await;
        assert_eq!(counts(&r), [2, 0, 0, 0]);
        assert_eq!(list(&r.objects[0], "RecipientAddresses"), ["sales@example.test"]);
        let mut who: Vec<String> = lines(&r).into_iter().map(|(a, _)| a).collect();
        who.sort();
        assert_eq!(who, ["bob@example.test", "carol@example.test"]);
        let r = path(&e, &id, "carol@example.test").await;
        assert_eq!(
            lines(&r),
            pairs(&[("sales@example.test", "Submitted"), ("carol@example.test", "Expanded"), ("carol@example.test", "Delivered")])
        );
        assert!(list(&r.objects[0], "RecipientTrackingEvents")[1].ends_with(",Data=sales@example.test;sales"), "{r:?}");

        let id = report_id(&e, "alice", "nobody").await;
        let r = get(&e, &id, &[]).await;
        assert_eq!(counts(&r), [0, 0, 1, 0]);
        assert_eq!(lines(&r), pairs(&[("nosuch@example.test", "FailedGeneral")]));
    }

    #[tokio::test]
    async fn external_mail_is_pending_until_handed_off() {
        let e = lab().await;
        send(&e, "alice@example.test", "To: far@remote.test", "outside").await;
        let id = report_id(&e, "alice", "outside").await;
        let r = get(&e, &id, &[]).await;
        assert_eq!(counts(&r), [0, 1, 0, 0]);
        let gw = fake_server(false, None, None).await;
        gateway(&e, gw.addr.port()).await;
        let w = run(&e);
        wait_for("a send", || count(&e, "SEND") >= 1).await;
        w.abort();
        let r = get(&e, &id, &[]).await;
        assert_eq!(counts(&r), [0, 0, 0, 1], "{r:?}");
        assert_eq!(lines(&r), pairs(&[("far@remote.test", "TransferredToForeignOrg")]));
        // The server of the event is this one, not the next hop it sent to.
        let r = get(&e, &id, &[("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s("far@remote.test")), ("DetailLevel", s("Verbose"))]).await;
        let line = list(&r.objects[0], "RecipientTrackingEvents").into_iter().find(|l| l.contains(",TransferredToForeignOrg,")).unwrap();
        assert_eq!(line.split(',').nth(2), Some(e.state.config.hostname.as_str()), "{line}");
    }

    /// Message-Id with two of `= , +` is listed by the search and cannot be opened (lab: the same, "no longer available").
    #[tokio::test]
    async fn a_message_id_with_two_special_characters_is_listed_and_cannot_be_opened() {
        let e = lab().await;
        let a = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
        let raw = "From: alice@example.test\r\nTo: bob@example.test\r\nSubject: twice\r\nMessage-ID: <a+x=y@example.test>\r\n\r\nx\r\n";
        submit(&e.state, &a, raw.as_bytes(), &[]).await.unwrap();
        let id = report_id(&e, "alice", "twice").await;
        assert!(id.starts_with("Message-Id=<a+2bx+3dy@example.test>,"), "{id}");
        let r = invoke(&e.state.store, &shell(&e), "Get-MessageTrackingReport", &[("Identity", s(&id)), ("BypassDelegateChecking", Value::Bool(true))]).await;
        let said = match r {
            Ok(r) => {
                assert!(r.objects.is_empty(), "{r:?}");
                format!("{r:?}")
            }
            Err(x) => x.record.message,
        };
        assert!(said.contains("Delivery report information for this message is no longer available."), "{said}");
    }

    #[tokio::test]
    async fn a_message_an_inbox_rule_moved_and_one_held_for_a_moderator() {
        use ex_rules::rule::{self, RuleAction, op as rop, state};
        let e = lab().await;
        let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
        let inbox = e.state.store.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
        let drafts = e.state.store.folder_by_role(bob, FolderRole::Drafts).await.unwrap().id;
        let row = ex_store::RuleRow {
            sequence: 10,
            state: state::ENABLED,
            name: "move".into(),
            provider: "RuleOrganizer".into(),
            actions: Some(rule::encode_actions(&[RuleAction::to_folder(rop::MOVE, drafts)])),
            ..Default::default()
        };
        e.state.store.apply_rules(bob, inbox, false, &[row], &[]).await.unwrap();
        send(&e, "alice@example.test", "To: bob@example.test", "ruled").await;
        let id = report_id(&e, "alice", "ruled").await;
        let r = path(&e, &id, "bob@example.test").await;
        assert_eq!(
            lines(&r),
            pairs(&[("bob@example.test", "Submitted"), ("bob@example.test", "Delivered"), ("bob@example.test", "MovedToFolderByInboxRule")])
        );
        // The sender does not learn what the recipient's rule did.
        let r = as_user(&e, "alice@example.test", "Get-MessageTrackingReport", &[("Identity", s(&id)), ("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s("bob@example.test"))]).await.unwrap();
        assert!(!lines(&r).iter().any(|(_, d)| d == "MovedToFolderByInboxRule"), "{r:?}");

        op(&e, "Set-Mailbox", &[("Identity", s("carol")), ("ModerationEnabled", Value::Bool(true)), ("ModeratedBy", s("bob@example.test"))]).await;
        send(&e, "alice@example.test", "To: carol@example.test", "held").await;
        let id = report_id(&e, "alice", "held").await;
        let r = get(&e, &id, &[]).await;
        assert_eq!(counts(&r), [0, 0, 1, 0]);
        let r = path(&e, &id, "carol@example.test").await;
        assert_eq!(
            lines(&r),
            pairs(&[("carol@example.test", "Submitted"), ("carol@example.test", "PendingModeration"), ("carol@example.test", "FailedGeneral")])
        );
    }

    #[tokio::test]
    async fn a_moderators_decision_is_logged_and_the_senders_report_stays_as_on_the_lab() {
        for (button, event) in [("Approve", "MODERATORAPPROVE"), ("Reject", "MODERATORREJECT")] {
            let e = lab().await;
            op(&e, "Set-Mailbox", &[("Identity", s("carol")), ("ModerationEnabled", Value::Bool(true)), ("ModeratedBy", s("bob@example.test"))]).await;
            send(&e, "alice@example.test", "To: carol@example.test", "decide me").await;
            let id = report_id(&e, "alice", "decide me").await;
            let tag = crate::moderation::load_all(&e.state)[0].correlation.clone();
            let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
            let arbitration = crate::moderation::arbitration_address(&e.state);
            let raw = format!("From: bob@example.test\r\nTo: {arbitration}\r\nSubject: {button}\r\n\r\nx\r\n");
            let forwarding = crate::delivery::Forwarding { vote: Some(crate::delivery::Vote { response: button.to_owned(), report_tag: tag }), ..Default::default() };
            crate::delivery::submit_with_history(&e.state, &bob, raw.as_bytes(), &[], Vec::new(), forwarding).await.unwrap();
            let list = events(&e);
            let held = list.iter().find(|x| x.event_id == "INITMESSAGECREATED").unwrap();
            let decision = list.iter().find(|x| x.event_id == event).unwrap();
            assert_eq!((decision.source.as_str(), decision.message_id.as_str(), decision.reference.clone()), ("APPROVAL", held.reference[0].as_str(), vec![held.message_id.clone()]));
            let released = list.iter().any(|x| x.event_id == "RECEIVE" && x.source == "APPROVAL" && x.source_context == "bob@example.test" && x.reference == [held.reference[0].clone()]);
            assert_eq!(released, button == "Approve", "{list:?}");
            assert_eq!(counts(&get(&e, &id, &[]).await), [0, 0, 1, 0]);
            let r = path(&e, &id, "carol@example.test").await;
            assert_eq!(lines(&r), pairs(&[("carol@example.test", "Submitted"), ("carol@example.test", "PendingModeration"), ("carol@example.test", "FailedGeneral")]));
        }
    }

    #[tokio::test]
    async fn a_user_sees_only_what_is_theirs() {
        let e = lab().await;
        send(&e, "alice@example.test", "To: bob@example.test\r\nBcc: carol@example.test", "secret").await;
        let id = report_id(&e, "alice", "secret").await;
        let search = |p: Vec<(&'static str, Value)>| p;

        // Another user's mailbox, and the admin-only parameters.
        let other = as_user(&e, "bob@example.test", "Search-MessageTrackingReport", &search(vec![("Identity", s("alice@example.test"))])).await;
        assert!(other.is_err(), "{other:?}");
        let bypass = as_user(&e, "bob@example.test", "Search-MessageTrackingReport", &search(vec![("Identity", s("alice@example.test")), ("BypassDelegateChecking", Value::Bool(true))])).await;
        assert!(bypass.is_err(), "{bypass:?}");
        for extra in [("BypassDelegateChecking", Value::Bool(true)), ("DetailLevel", s("Verbose"))] {
            let r = as_user(&e, "bob@example.test", "Get-MessageTrackingReport", &[("Identity", s(&id)), extra.clone()]).await;
            assert!(r.is_err(), "{extra:?} {r:?}");
        }
        // Alice's report id in Bob's hands.
        let r = as_user(&e, "bob@example.test", "Get-MessageTrackingReport", &[("Identity", s(&id))]).await;
        assert!(r.unwrap_err().starts_with("You aren't authorized to perform the search."));
        // A sender id with Bob's own guid for a message Bob did not send.
        let bob_guid = ex_core::ids::mailbox_guid("bob@example.test").to_string();
        let alice_guid = ex_core::ids::mailbox_guid("alice@example.test").to_string();
        let forged = id.replace(&alice_guid, &bob_guid);
        let r = as_user(&e, "bob@example.test", "Get-MessageTrackingReport", &[("Identity", s(&forged))]).await;
        assert_eq!(r.unwrap_err(), "Delivery report information for this message is no longer available.");

        // Bob received it: his report names only himself, and says nothing of the Bcc.
        let mine = as_user(&e, "bob@example.test", "Search-MessageTrackingReport", &[("Identity", s("bob@example.test")), ("Sender", s("alice@example.test"))]).await.unwrap();
        assert_eq!(mine.objects.len(), 1, "{mine:?}");
        assert_eq!(list(&mine.objects[0], "RecipientAddresses"), ["bob@example.test"]);
        let rid = text(&mine.objects[0], "MessageTrackingReportId");
        assert!(rid.contains("Recipient="), "{rid}");
        let r = as_user(&e, "bob@example.test", "Get-MessageTrackingReport", &[("Identity", s(&rid))]).await.unwrap();
        assert_eq!(lines(&r), pairs(&[("bob@example.test", "Delivered")]));
        assert_eq!(list(&r.objects[0], "RecipientAddresses"), ["bob@example.test"]);
        assert!(!format!("{r:?}").contains("carol"), "{r:?}");
        let r = as_user(&e, "bob@example.test", "Get-MessageTrackingReport", &[("Identity", s(&rid)), ("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s("carol@example.test"))]).await;
        assert_eq!(r.unwrap_err(), "Only user 'bob@example.test' is authorized to be a recipient for the RecipientPath parameter.");
        // The sender sees both.
        let r = as_user(&e, "alice@example.test", "Get-MessageTrackingReport", &[("Identity", s(&id))]).await.unwrap();
        assert_eq!(counts(&r), [2, 0, 0, 0]);

        // A recipient report id of a message that never reached that mailbox.
        send(&e, "alice@example.test", "To: bob@example.test", "not for carol").await;
        let id = report_id(&e, "alice", "not for carol").await;
        let carol = ex_core::ids::mailbox_guid("carol@example.test").to_string();
        let forged = id.replace(&format!("Sender={alice_guid}"), &format!("Recipient={carol}"));
        let r = as_user(&e, "carol@example.test", "Get-MessageTrackingReport", &[("Identity", s(&forged))]).await;
        assert_eq!(r.unwrap_err(), "Delivery report information for this message isn't available.");
        let r = as_user(&e, "carol@example.test", "Search-MessageTrackingReport", &[("Identity", s("carol@example.test")), ("Sender", s("alice@example.test"))]).await.unwrap();
        assert_eq!(r.objects.len(), 1, "only the message she was Bcc'd on: {r:?}");

        // Garbage and oversized ids.
        for bad in ["garbage", &"x".repeat(100_000)] {
            let r = as_user(&e, "alice@example.test", "Get-MessageTrackingReport", &[("Identity", s(bad))]).await;
            assert!(r.is_err());
        }
    }

    /// A submission with a Message-Id of the sender's choosing.
    async fn send_as(e: &Env, from: &str, headers: &str, subject: &str, message_id: &str) {
        let a = e.state.store.account_by_address(from).await.unwrap().unwrap();
        let raw = format!("From: {from}\r\n{headers}\r\nSubject: {subject}\r\nMessage-ID: <{message_id}>\r\n\r\nx\r\n");
        submit(&e.state, &a, raw.as_bytes(), &[]).await.unwrap();
    }

    /// Everything carol can ask about the messages with the reused Message-Id, as the text of the answers.
    async fn carol_sees(e: &Env) -> String {
        let me = ("Identity", s("carol@example.test"));
        let mut seen = String::new();
        for p in [vec![me.clone()], vec![me.clone(), ("Sender", s("carol@example.test"))], vec![me.clone(), ("Subject", s("Initech"))]] {
            let found = as_user(e, "carol@example.test", "Search-MessageTrackingReport", &p).await.unwrap();
            for o in &found.objects {
                let id = ("Identity", s(&text(o, "MessageTrackingReportId")));
                let summary = as_user(e, "carol@example.test", "Get-MessageTrackingReport", std::slice::from_ref(&id)).await;
                let path = as_user(e, "carol@example.test", "Get-MessageTrackingReport", &[id, ("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s("carol@example.test"))]).await;
                seen.push_str(&format!("{o:?}\n{summary:?}\n{path:?}\n"));
            }
        }
        seen
    }

    #[tokio::test]
    async fn a_reused_message_id_shows_nothing_of_the_other_message() {
        let e = lab().await;
        // The victim sends first; the attacker then submits to herself under the same Message-Id.
        send_as(&e, "alice@example.test", "To: bob@example.test", "merger with Initech", "shared@example.test").await;
        send_as(&e, "carol@example.test", "To: carol@example.test", "bait", "shared@example.test").await;
        let seen = carol_sees(&e).await;
        assert!(seen.contains("bait"), "{seen}");
        for leak in ["Initech", "alice@", "bob@"] {
            assert!(!seen.contains(leak), "{leak}: {seen}");
        }

        // The attacker submits first: the victim's report is still of the victim's own message.
        send_as(&e, "carol@example.test", "To: carol@example.test", "planted", "early@example.test").await;
        send_as(&e, "alice@example.test", "To: bob@example.test", "real one", "early@example.test").await;
        let id = report_id(&e, "alice", "real one").await;
        let r = as_user(&e, "alice@example.test", "Get-MessageTrackingReport", &[("Identity", s(&id))]).await.unwrap();
        assert_eq!(text(&r.objects[0], "Subject"), "real one");
        assert_eq!(lines(&r), pairs(&[("bob@example.test", "Delivered")]));
        assert!(!format!("{r:?}").contains("carol"), "{r:?}");
    }

    /// The report of `subject` as alice reads it: the summary and the path to `of`.
    async fn alice_sees(e: &Env, subject: &str, of: &str) -> (String, Result<Invocation, String>) {
        let id = report_id(e, "alice", subject).await;
        let summary = as_user(e, "alice@example.test", "Get-MessageTrackingReport", &[("Identity", s(&id))]).await;
        let path = as_user(e, "alice@example.test", "Get-MessageTrackingReport", &[("Identity", s(&id)), ("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s(of))]).await;
        (format!("{summary:?}"), path)
    }

    #[tokio::test]
    async fn recipients_a_transport_rule_blind_copies_are_hidden_from_the_sender() {
        let e = lab().await;
        op(&e, "New-TransportRule", &[("Name", s("watch")), ("SubjectContainsWords", s("watched")), ("BlindCopyTo", s("carol@example.test"))]).await;
        op(&e, "New-TransportRule", &[("Name", s("outside")), ("SubjectContainsWords", s("watched")), ("BlindCopyTo", s("auditor@remote.test"))]).await;
        let gw = fake_server(false, None, None).await;
        gateway(&e, gw.addr.port()).await;
        let w = run(&e);
        send(&e, "alice@example.test", "To: bob@example.test", "watched").await;
        wait_for("a send to the auditor", || events(&e).iter().any(|r| r.event_id == "SEND" && r.recipients == ["auditor@remote.test"])).await;
        w.abort();

        let added: Vec<Event> = events(&e).into_iter().filter(|r| r.event_id == "RECEIVE" && r.source == "AGENT").collect();
        assert_eq!(added.len(), 2, "{added:?}");
        assert!(added.iter().all(|r| r.source_context == "Transport Rule Agent" && r.custom_data == "S:RecipientType=Bcc"), "{added:?}");

        for hidden in ["carol@example.test", "auditor@remote.test"] {
            let (summary, path) = alice_sees(&e, "watched", hidden).await;
            assert!(summary.contains("bob@example.test"), "{summary}");
            assert!(!summary.contains("carol") && !summary.contains("auditor"), "{summary}");
            let path = format!("{path:?}");
            assert!(!path.contains("Delivered") && !path.contains("TransferredToForeignOrg") && !path.contains("RulesCc"), "{path}");
        }
        // The help desk sees them.
        let id = report_id(&e, "alice", "watched").await;
        let r = get(&e, &id, &[("DetailLevel", s("Verbose"))]).await;
        assert!(format!("{r:?}").contains("auditor@remote.test"), "{r:?}");
    }

    #[tokio::test]
    async fn a_recipient_a_transport_rule_copies_is_shown() {
        let e = lab().await;
        op(&e, "New-TransportRule", &[("Name", s("copy")), ("SubjectContainsWords", s("watched")), ("CopyTo", s("carol@example.test"))]).await;
        send(&e, "alice@example.test", "To: bob@example.test", "watched").await;
        let id = report_id(&e, "alice", "watched").await;
        let r = get(&e, &id, &[]).await;
        let mut who = lines(&r);
        who.sort();
        assert_eq!(who, pairs(&[("bob@example.test", "Delivered"), ("carol@example.test", "Delivered")]));
    }

    /// A recipient already on the message is not added again, also when the message names an alias.
    #[tokio::test]
    async fn a_transport_rule_does_not_add_a_recipient_the_message_has_under_another_address() {
        let e = lab().await;
        let carol = e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap().id;
        e.state.store.add_address(carol, "cc.alias@example.test").await.unwrap();
        op(&e, "New-TransportRule", &[("Name", s("copy")), ("SubjectContainsWords", s("watched")), ("CopyTo", s("carol@example.test"))]).await;
        send(&e, "alice@example.test", "To: cc.alias@example.test", "watched").await;
        let list = events(&e);
        assert!(!list.iter().any(|x| x.event_id == "RECEIVE" && x.source == "AGENT"), "{list:?}");
        assert_eq!(list.iter().filter(|x| x.event_id == "DELIVER").count(), 1, "{list:?}");
    }

    /// Delivery restrictions judged by the categorizer: the refusal is a `FAIL` row of `ROUTING`, and the report explains its
    /// status code (`RecipientTrackingEvent.FailedGeneralDelegate`, `DsnShortMessages`).
    #[tokio::test]
    async fn a_delivery_restriction_refusal_is_a_failed_recipient_of_the_report() {
        let e = lab().await;
        op(&e, "Set-Mailbox", &[("Identity", s("bob@example.test")), ("AcceptMessagesOnlyFrom", s("carol@example.test"))]).await;
        send(&e, "alice@example.test", "To: bob@example.test", "refused").await;
        let fail: Vec<Event> = events(&e).into_iter().filter(|x| x.event_id == "FAIL").collect();
        assert_eq!(fail.len(), 1, "{fail:?}");
        assert_eq!((fail[0].source.as_str(), fail[0].recipients.as_slice()), ("ROUTING", &["bob@example.test".to_owned()][..]));
        assert!(fail[0].recipient_status[0].contains("550 5.7.129"), "{fail:?}");
        let id = report_id(&e, "alice", "refused").await;
        let r = get(&e, &id, &[]).await;
        assert_eq!(counts(&r), [0, 0, 1, 0], "{r:?}");
        assert_eq!(lines(&r), pairs(&[("bob@example.test", "FailedGeneral")]));
        let r = get(&e, &id, &[("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s("bob@example.test")), ("DetailLevel", s("Verbose"))]).await;
        let line = list(&r.objects[0], "RecipientTrackingEvents").into_iter().find(|l| l.contains(",FailedGeneral,")).unwrap();
        assert!(line.contains("Data=[{LED=550 5.7.129 "), "{line}");
    }

    /// A rule whose action is `AddEnvelopeRecipient` does not fork the message (`EnterRuleActionBlock`), so the
    /// recipient the message already has is not added to the copy of the one the rule matched.
    #[tokio::test]
    async fn a_blind_copy_to_a_recipient_of_the_message_adds_nothing() {
        let e = lab().await;
        op(&e, "New-TransportRule", &[("Name", s("bcc")), ("SentTo", s("bob@example.test")), ("BlindCopyTo", s("carol@example.test"))]).await;
        send(&e, "alice@example.test", "To: bob@example.test, carol@example.test", "both").await;
        let list = events(&e);
        assert!(!list.iter().any(|x| x.event_id == "RECEIVE" && x.source == "AGENT"), "{list:?}");
        let mut who: Vec<String> = list.iter().filter(|x| x.event_id == "DELIVER").map(|x| x.recipients[0].clone()).collect();
        who.sort();
        assert_eq!(who, ["bob@example.test", "carol@example.test"]);
    }

    #[test]
    fn a_custom_data_member_with_the_list_separator_is_quoted() {
        assert_eq!(crate::track::custom_data_member("S:MailBoxFwrdRule=plain"), "S:MailBoxFwrdRule=plain");
        assert_eq!(crate::track::custom_data_member("S:MailBoxFwrdRule=a;b's"), "'S:MailBoxFwrdRule=a;b''s'");
    }

    #[tokio::test]
    async fn the_target_of_a_recipients_redirect_rule_is_not_in_the_senders_report() {
        use ex_rules::props::{PropTag, PropValue, pt};
        use ex_rules::rule::{self, ActionData, RuleAction, op as rop, state};
        let e = lab().await;
        let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
        let inbox = e.state.store.folder_by_role(bob, FolderRole::Inbox).await.unwrap().id;
        let to = ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("carol@example.test".into()))]]);
        let row = ex_store::RuleRow {
            sequence: 10,
            state: state::ENABLED,
            name: "redirect".into(),
            provider: "RuleOrganizer".into(),
            actions: Some(rule::encode_actions(&[RuleAction { kind: rop::FORWARD, flavor: rule::FWD_PRESERVE_SENDER, flags: 0, data: to }])),
            ..Default::default()
        };
        e.state.store.apply_rules(bob, inbox, false, &[row], &[]).await.unwrap();
        send(&e, "alice@example.test", "To: bob@example.test", "passed on").await;
        assert!(events(&e).iter().any(|r| r.event_id == "DELIVER" && r.recipients == ["carol@example.test"]), "redirected");
        // `SmtpSubmissionItem.MessageTrackMailItem`: the rule's message is received from the mailbox rule, not submitted.
        let list = events(&e);
        let ruled: Vec<_> = list.iter().filter(|x| x.source == "MAILBOXRULE").collect();
        assert_eq!(ruled.len(), 1, "{list:?}");
        let original = list.iter().find(|x| x.event_id == "SUBMIT").unwrap().message_id.clone();
        assert_eq!((ruled[0].event_id.as_str(), ruled[0].reference.clone()), ("RECEIVE", vec![original]));
        assert_eq!((ruled[0].recipients.clone(), ruled[0].recipient_status.clone()), (vec!["carol@example.test".to_owned()], vec!["Unknown".to_owned()]));
        assert_eq!(ruled[0].custom_data, "S:MailBoxFwrdRule=redirect");
        assert!(ruled[0].source_context.parse::<u64>().is_ok(), "{ruled:?}");
        assert_eq!(list.iter().filter(|x| x.event_id == "SUBMIT").count(), 1);
        // A forward is a new message with a Message-Id of its own.
        let row = ex_store::RuleRow {
            sequence: 10,
            state: state::ENABLED,
            name: "pass; on".into(),
            provider: "RuleOrganizer".into(),
            actions: Some(rule::encode_actions(&[RuleAction { kind: rop::FORWARD, flavor: 0, flags: 0, data: ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("carol@example.test".into()))]]) }])),
            ..Default::default()
        };
        let carol_side = e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap().id;
        let carol_inbox = e.state.store.folder_by_role(carol_side, FolderRole::Inbox).await.unwrap().id;
        e.state.store.apply_rules(carol_side, carol_inbox, false, &[ex_store::RuleRow { actions: Some(rule::encode_actions(&[RuleAction { kind: rop::FORWARD, flavor: 0, flags: 0, data: ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("bob@example.test".into()))]]) }])), ..row }], &[]).await.unwrap();
        send(&e, "alice@example.test", "To: carol@example.test", "forwarded on").await;
        let list = events(&e);
        let forward = list.iter().find(|x| x.source == "MAILBOXRULE" && x.message_subject.contains("forwarded on")).unwrap();
        assert_eq!((forward.recipient_status.clone(), forward.custom_data.as_str()), (vec!["To".to_owned()], "'S:MailBoxFwrdRule=pass; on'"));
        assert!(!list.iter().any(|x| x.event_id == "SUBMIT" && x.message_id == forward.message_id), "{list:?}");
        let id = report_id(&e, "alice", "passed on").await;
        for more in [vec![], vec![("DetailLevel", s("Verbose"))]] {
            let r = get(&e, &id, &more).await;
            assert!(!format!("{r:?}").contains("carol"), "{r:?}");
        }
    }

    #[tokio::test]
    async fn the_log_and_the_report_carry_the_decoded_subject() {
        let e = lab().await;
        // "Grüße <b>" as an encoded word, and a subject longer than the log keeps.
        send(&e, "alice@example.test", "To: bob@example.test", "=?utf-8?B?R3LDvMOfZSA8Yj4=?=").await;
        let id = report_id(&e, "alice", "Grüße").await;
        let r = get(&e, &id, &[]).await;
        assert_eq!(text(&r.objects[0], "Subject"), "Grüße <b>");
        send(&e, "alice@example.test", "To: bob@example.test", &"long ".repeat(100)).await;
        assert!(events(&e).iter().all(|r| r.message_subject.encode_utf16().count() <= 255), "{:?}", events(&e));
    }

    #[tokio::test]
    async fn a_message_over_the_tracking_budget_is_refused_not_cut() {
        let e = lab().await;
        send(&e, "alice@example.test", "To: bob@example.test", "crowd").await;
        let id = report_id(&e, "alice", "crowd").await;
        // Many later rows: none is dropped from the report.
        let log = ex_directory::transport::tracking::Log::new(ex_directory::transport::tracking::Log::default_dir(&e.state.config.data_dir));
        let mut row = events(&e).into_iter().find(|r| r.event_id == "DELIVER").unwrap();
        row.event_id = "DEFER".into();
        for _ in 0..5000 {
            log.record(&row);
        }
        row.event_id = "DELIVER".into();
        row.recipients = vec!["carol@example.test".into()];
        log.record(&row);
        let r = get(&e, &id, &[]).await;
        assert!(lines(&r).iter().any(|(a, _)| a == "carol@example.test"), "{r:?}");
        // A message with more recipients than one query may read.
        row.recipients = vec!["a".into(); 1_000_000];
        log.record(&row);
        let c = ctx(&e, "alice@example.test").await;
        let r = invoke_as(&e.state.store, &shell(&e), &c, "Get-MessageTrackingReport", &[("Identity", s(&id))]).await;
        assert_eq!(r.unwrap_err().record.message, "This message can't be tracked because it  was sent to too many recipients.");
    }

    async fn found(e: &Env, subject: &str) -> usize {
        op(e, "Search-MessageTrackingReport", &[("Identity", s("alice")), ("Subject", s(subject)), ("BypassDelegateChecking", Value::Bool(true))]).await.objects.len()
    }

    #[tokio::test]
    async fn the_subject_filter_splits_at_quotes_and_ignores_width_and_the_subjects_quotes() {
        let e = lab().await;
        send(&e, "alice@example.test", "To: bob@example.test", "the \"big\" plan for ＱＣ").await;
        for yes in ["big plan", "\"big plan\"", "big\"plan", "QC", "ｑｃ"] {
            assert_eq!(found(&e, yes).await, 1, "{yes}");
        }
        assert_eq!(found(&e, "\"plan big\"").await, 0);
    }

    #[tokio::test]
    async fn status_read_server_and_names_of_the_report() {
        let e = lab().await;
        send(&e, "alice@example.test", "To: bob@example.test, far@remote.test", "names").await;
        let id = report_id(&e, "alice", "names").await;
        let r = op(&e, "Get-MessageTrackingReport", &[("Identity", s(&id)), ("BypassDelegateChecking", Value::Bool(true)), ("Status", s("Read"))]).await;
        assert!(r.objects.is_empty(), "{r:?}");
        let r = get(&e, &id, &[("DoNotResolve", Value::Bool(true))]).await;
        assert_eq!(text(&r.objects[0], "FromDisplayName"), "Alice");
        let mut names = list(&r.objects[0], "RecipientDisplayNames");
        names.sort();
        assert_eq!(names, ["Bob", "far@remote.test"]);
        let r = path(&e, &id, "bob@example.test").await;
        assert_eq!(text(&r.objects[0], "FromDisplayName"), "Null");
        assert!(list(&r.objects[0], "RecipientDisplayNames").is_empty(), "{r:?}");
    }

    #[tokio::test]
    async fn a_recipient_does_not_see_the_expansion_of_a_group_on_a_bcc_path() {
        let e = lab().await;
        op(&e, "New-DistributionGroup", &[("Name", s("sales")), ("PrimarySmtpAddress", s("sales@example.test"))]).await;
        op(&e, "Add-DistributionGroupMember", &[("Identity", s("sales")), ("Member", s("carol@example.test"))]).await;
        send(&e, "alice@example.test", "To: sales@example.test", "group").await;
        let found = as_user(&e, "carol@example.test", "Search-MessageTrackingReport", &[("Identity", s("carol@example.test")), ("Sender", s("alice@example.test"))]).await.unwrap();
        let id = text(&found.objects[0], "MessageTrackingReportId");
        let p = [("Identity", s(&id)), ("ReportTemplate", s("RecipientPath")), ("RecipientPathFilter", s("carol@example.test"))];
        let r = as_user(&e, "carol@example.test", "Get-MessageTrackingReport", &p).await.unwrap();
        assert_eq!(lines(&r), pairs(&[("carol@example.test", "Submitted"), ("carol@example.test", "Delivered")]));
        // (`BypassDelegateChecking` shows it: `EventMeetsCriteriaForPathReport`.)
        let mut all = p.to_vec();
        all.push(("BypassDelegateChecking", Value::Bool(true)));
        let r = op(&e, "Get-MessageTrackingReport", &all).await;
        assert!(lines(&r).iter().any(|(_, d)| d == "Expanded"), "{r:?}");
    }
}
