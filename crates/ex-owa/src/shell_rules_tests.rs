//! The Inbox rule cmdlets on the real backend: a rule made with `New-InboxRule` is the one EWS and OWA list and delivery runs.

use super::*;
use ex_directory::shell::{self, Env as ShellEnv};
use crate::actions::Answer;
use crate::options_rules;
use ex_store::{FolderRole, NewMessage};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn smtp_deliver(addr: std::net::SocketAddr, subject: &str) {
    let s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (r, mut w) = s.into_split();
    let mut r = BufReader::new(r);
    let mut line = String::new();
    for cmd in [
        None,
        Some("EHLO t".to_owned()),
        Some("MAIL FROM:<x@elsewhere.test>".to_owned()),
        Some("RCPT TO:<alice@example.test>".to_owned()),
        Some("DATA".to_owned()),
        Some(format!("From: x@elsewhere.test\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\n\r\nbody\r\n.")),
        Some("QUIT".to_owned()),
    ] {
        if let Some(c) = cmd {
            w.write_all(format!("{c}\r\n").as_bytes()).await.unwrap();
        }
        loop {
            line.clear();
            assert!(r.read_line(&mut line).await.unwrap() > 0);
            if line.as_bytes().get(3) != Some(&b'-') {
                break;
            }
        }
    }
}

fn shell_env(e: &Env) -> ShellEnv {
    ShellEnv {
        hostname: "mail.example.test".into(),
        domains: vec!["example.test".into()],
        hash_password: Box::new(|p| p.to_owned()),
        nt_hash: Box::new(|_| [0; 16]),
        data_dir: e.dir.path().to_path_buf(),
        devices: None,
        inbox_rules: Some(Arc::new(crate::ShellInboxRules::new(e.state.clone()))),
        dkim: None,
        certificates: None,
    }
}

async fn run(e: &Env, line: &str) -> Result<(String, String), String> {
    let args: Vec<String> = line.split(' ').map(|s| s.replace('_', " ")).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    shell::run(&e.state.store, &shell_env(e), &args, &mut out, &mut err).await.map_err(|x| x.0)?;
    Ok((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
}

async fn ok(e: &Env, line: &str) -> String {
    run(e, line).await.unwrap_or_else(|x| panic!("{line}: {x}")).0
}

async fn err(e: &Env, line: &str) -> String {
    run(e, line).await.expect_err(line)
}

#[tokio::test]
async fn new_inbox_rule_is_listed_everywhere_and_runs_at_delivery() {
    let e = env().await;
    let out = ok(&e, "New-InboxRule -Mailbox alice@example.test -Name sort -SubjectContainsWords invoice -MarkAsRead $true -MarkImportance High -StopProcessingRules $true").await;
    assert!(out.contains("sort") && out.contains("True") && out.contains("1"), "{out}");

    // OWA (and so EWS GetInboxRules) lists the same rule.
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let v = options_rules::get(&e.state, &alice).await;
    let Answer::Json(v) = v else { panic!("not json") };
    let rules = v["InboxRuleCollection"]["InboxRules"].as_array().unwrap();
    assert_eq!((rules.len(), rules[0]["Name"].clone(), rules[0]["Priority"].clone()), (1, json!("sort"), json!(1)));

    // Get-InboxRule: the table, the full list with Exchange's description, the identity forms.
    let t = ok(&e, "Get-InboxRule -Mailbox alice@example.test").await;
    assert!(t.contains("Name") && t.contains("RuleIdentity") && t.contains("sort"), "{t}");
    let full = ok(&e, "Get-InboxRule -Mailbox alice@example.test --fl Description,Identity,InError,StopProcessingRules").await;
    assert!(full.contains("the message includes specific words in the subject 'invoice'") && full.contains("mark the message as Read"), "{full}");
    let number = rules[0]["Identity"]["RawIdentity"].as_str().unwrap().rsplit('\\').next().unwrap().to_owned();
    assert!(ok(&e, &format!("Get-InboxRule alice@example.test\\{number}")).await.contains("sort"));
    assert!(ok(&e, "Get-InboxRule alice@example.test\\sort").await.contains("sort"));
    assert_eq!(err(&e, "Get-InboxRule -Mailbox alice@example.test -Identity nosuch").await, "The operation couldn't be performed because 'nosuch' couldn't be found.");
    assert_eq!(err(&e, "Get-InboxRule -Identity alice@example.test\\1 -Mailbox alice@example.test").await, "You can't use both the Identity and Mailbox parameters to specify a mailbox.");
    assert_eq!(err(&e, "Get-InboxRule -Mailbox nobody@example.test").await, "The specified mailbox \"nobody@example.test\" doesn't exist.");

    // The rule runs at delivery: the message is marked read with High importance (Exchange keeps it in the Inbox).
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(ex_smtp::serve(l, e.state.clone(), ex_smtp::Mode::Relay));
    smtp_deliver(addr, "invoice 7").await;
    smtp_deliver(addr, "hello").await;
    let st = &e.state.store;
    let inbox = st.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let items = st.items(alice.id, inbox.id).await.unwrap();
    assert_eq!(items.len(), 2);
    let read: Vec<bool> = items.iter().filter(|i| i.subject.contains("invoice")).map(|i| i.flags.0 & 1 != 0).collect();
    assert_eq!(read, [true], "the rule marked the invoice read");
    assert!(items.iter().filter(|i| i.subject == "hello").all(|i| !(i.flags.0 & 1 != 0)));

    // Disable, set, remove.
    ok(&e, &format!("Disable-InboxRule alice@example.test\\{number}")).await;
    assert!(ok(&e, "Get-InboxRule -Mailbox alice@example.test --fl Enabled").await.contains("False"));
    ok(&e, &format!("Enable-InboxRule alice@example.test\\{number}")).await;
    ok(&e, "Set-InboxRule alice@example.test\\sort -MarkAsRead $false -DeleteMessage $true -Name renamed").await;
    assert!(ok(&e, "Get-InboxRule -Mailbox alice@example.test").await.contains("renamed"));
    assert!(err(&e, "New-InboxRule -Mailbox alice@example.test -Name noaction -SubjectContainsWords x").await.contains("An Inbox rule must include at least one action."));
    ok(&e, "Remove-InboxRule alice@example.test\\renamed").await;
    assert!(!ok(&e, "Get-InboxRule -Mailbox alice@example.test").await.contains("renamed"));
}

#[tokio::test]
async fn flag_type_recipient_and_date_conditions_round_trip_and_run_at_delivery() {
    let e = env().await;
    ok(&e, "New-InboxRule -Mailbox alice@example.test -Name mine -RecipientAddressContainsWords ALICE@ -ReceivedAfterDate 2000-01-01 -ReceivedBeforeDate 2999-01-01 -MarkAsRead $true").await;
    ok(&e, "New-InboxRule -Mailbox alice@example.test -Name never -ReceivedBeforeDate 2000-01-01 -DeleteMessage $true").await;
    ok(&e, "New-InboxRule -Mailbox alice@example.test -Name flagged -FlaggedForAction ReplyToAll -MessageTypeMatches Voicemail -ExceptIfMessageTypeMatches NonDeliveryReport -MarkAsRead $true").await;

    // Get-InboxRule: the members in the cmdlet's own forms.
    let full = ok(&e, "Get-InboxRule -Mailbox alice@example.test --fl Name,FlaggedForAction,MessageTypeMatches,ExceptIfMessageTypeMatches,ReceivedAfterDate,ReceivedBeforeDate,RecipientAddressContainsWords,Description").await;
    for want in [
        "Reply All",
        "Voicemail",
        "NonDeliveryReport",
        "1/1/2000 12:00:00 AM",
        "1/1/2999 12:00:00 AM",
        "alice@",
        "the message was received between Sat, 01 Jan 2000 00:00 AM and Tue, 01 Jan 2999 00:00 AM",
        "a recipient address contains the words 'alice@'",
        "the sender requested you to Reply All",
        "the message is Voice Mail.",
    ] {
        assert!(full.contains(want), "{want}: {full}");
    }
    // A bad date and an unknown action are refused; the date range must be in order.
    assert!(err(&e, "New-InboxRule -Mailbox alice@example.test -Name d -MarkAsRead $true -ReceivedAfterDate nonsense").await.contains("Cannot process argument transformation on parameter 'ReceivedAfterDate'"));
    let m = err(&e, "New-InboxRule -Mailbox alice@example.test -Name d -MarkAsRead $true -ReceivedAfterDate 2030-01-01 -ReceivedBeforeDate 2029-01-01").await;
    assert!(m.contains("rangeLow cannot be > rangeHigh"), "{m}");
    // The switches of Get-InboxRule: hidden rules include the Inbox rules; the sweep rules (none here) end the list.
    let hidden = ok(&e, "Get-InboxRule -Mailbox alice@example.test -IncludeHidden").await;
    assert!(hidden.contains("mine") && hidden.contains("never") && hidden.contains("flagged"), "{hidden}");
    assert!(ok(&e, "Get-InboxRule -Mailbox alice@example.test -SweepRules").await.trim().is_empty());

    // Delivery: the recipient words and the date range match the message (it was received now); the rule dated in the past does not fire.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(ex_smtp::serve(l, e.state.clone(), ex_smtp::Mode::Relay));
    smtp_deliver(addr, "plain").await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = st.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let items = st.items(alice.id, inbox.id).await.unwrap();
    assert_eq!(items.len(), 1, "the past-dated delete rule must not fire");
    assert!(items[0].flags.0 & 1 != 0, "the recipient and date conditions matched: the message is read");
}

#[tokio::test]
async fn outlook_rule_blob_needs_force_or_the_always_delete_choice() {
    let e = env().await;
    let alice = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    e.state.store.create_message(alice.id, inbox.id, NewMessage { item_class: "IPM.RuleOrganizer".into(), associated: true, ..Default::default() }).await.unwrap();
    let line = |n: &str| format!("New-InboxRule -Mailbox alice@example.test -Name {n} -MarkAsRead $true");
    let m = err(&e, &line("r")).await;
    assert!(m.contains("Using Outlook Web App or Windows PowerShell to modify your rules will delete any rules"), "{m}");
    ok(&e, &format!("{} -Force", line("r1"))).await;
    assert!(!ex_ews::outlook_blob_exists(&e.state.store, alice.id).await.unwrap(), "the blob is deleted with the save");

    // The choice is remembered in the user options (NewEnabledPonts |= 0x10): the next blob no longer asks.
    e.state.store.create_message(alice.id, inbox.id, NewMessage { item_class: "IPM.RuleOrganizer".into(), associated: true, ..Default::default() }).await.unwrap();
    ok(&e, &format!("{} -AlwaysDeleteOutlookRulesBlob", line("r2"))).await;
    e.state.store.create_message(alice.id, inbox.id, NewMessage { item_class: "IPM.RuleOrganizer".into(), associated: true, ..Default::default() }).await.unwrap();
    ok(&e, &line("r3")).await;
    assert!(!ex_ews::outlook_blob_exists(&e.state.store, alice.id).await.unwrap());
}

#[tokio::test]
async fn junk_email_configuration_round_trips_and_decides_delivery() {
    let e = env().await;
    ok(&e, "Set-MailboxJunkEmailConfiguration alice@example.test -BlockedSendersAndDomains x@elsewhere.test -Enabled $true -ContactsTrusted $false").await;
    let g = ok(&e, "Get-MailboxJunkEmailConfiguration alice@example.test --fl Enabled,ContactsTrusted,BlockedSendersAndDomains").await;
    assert!(g.contains("{x@elsewhere.test}") && g.contains("ContactsTrusted"), "{g}");
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(ex_smtp::serve(l, e.state.clone(), ex_smtp::Mode::Relay));
    smtp_deliver(addr, "from a blocked sender").await;
    let st = &e.state.store;
    let alice = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let junk = st.folder_by_role(alice.id, FolderRole::JunkEmail).await.unwrap();
    let inbox = st.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    assert_eq!((st.items(alice.id, junk.id).await.unwrap().len(), st.items(alice.id, inbox.id).await.unwrap().len()), (1, 0));
    ok(&e, "Set-MailboxJunkEmailConfiguration alice@example.test -BlockedSendersAndDomains $null").await;
    smtp_deliver(addr, "now allowed").await;
    assert_eq!(st.items(alice.id, inbox.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn conditions_without_a_stored_form_are_refused_and_bad_values_have_exchange_texts() {
    let e = env().await;
    let m = "New-InboxRule -Mailbox alice@example.test -Name r -MarkAsRead $true";
    for extra in ["-PinMessage $true", "-ApplySystemCategory x"] {
        let r = err(&e, &format!("{m} {extra}")).await;
        assert!(!r.is_empty(), "{extra}");
    }
    // No message classification exists (`ResolveClassifications` finds none).
    assert!(err(&e, &format!("{m} -HasClassification x")).await.contains("couldn't be found"));
    assert!(err(&e, &format!("{m} -Priority -1")).await.contains("is out of range. The valid range is from 0 to 2147483637."));
    assert!(err(&e, &format!("{m} -WithinSizeRangeMinimum 2MB -WithinSizeRangeMaximum 1MB")).await.contains("the minimum size must be smaller than the maximum size"));
    assert!(err(&e, &format!("{m} -ForwardTo nobody@@x")).await.contains("wasn't found or is invalid"));
    assert!(err(&e, "Remove-InboxRule alice@example.test\\nosuch").await.contains("couldn't be found"));
    assert!(err(&e, "Enable-InboxRule alice@example.test\\99").await.contains("couldn't be found"));
    assert!(ok(&e, "Get-InboxRule -Mailbox alice@example.test").await.is_empty());
}
