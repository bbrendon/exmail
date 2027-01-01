//! Remote domains in the transport: the per-domain message type and out-of-office restrictions
//! (`MsgTypeRestriction`, `OofRestriction`), the NDR diagnostics and the most specific domain. Lab capture of the
//! default behaviour: analysis/live/smtp-forwarding-lab.txt (T6); the rest follows the decompiled categorizer.

use super::*;
use crate::dsn::{DsnRcpt, Envelope, Kind, Report};

async fn cmd(e: &Env, line: &[&str]) {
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
    assert!(err.is_empty(), "{line:?}: {}", String::from_utf8_lossy(&err));
}

/// The outbound queue's entries: (recipients, message).
fn queued(e: &Env) -> Vec<(Vec<String>, String)> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(queue::queue_dir(&e.state)) {
        for f in rd.filter_map(Result::ok).filter(|f| f.path().extension().is_some_and(|x| x == "json")) {
            let entry: queue::Entry = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
            let eml = std::fs::read_to_string(queue::queue_dir(&e.state).join(format!("{}.eml", entry.id))).unwrap();
            out.push((entry.rcpts, eml));
        }
    }
    out
}

/// A report of `kind` about a message of `to`, sent to `to`.
async fn report(e: &Env, kind: Kind, to: &str) {
    let original = format!("From: {to}\r\nTo: nobody@elsewhere.test\r\nSubject: s\r\nMessage-ID: <m@x>\r\n\r\nbody\r\n");
    let rcpts = [DsnRcpt::new("nobody@elsewhere.test", None, "550 5.1.1 User unknown")];
    let env = Envelope::default();
    let r = Report { kind, to, env: &env, rcpts: &rcpts, original: original.as_bytes(), remote_mta: Some("mx.test"), expiry: None };
    crate::dsn::send(&e.state, None, &r).await;
}

/// Reports to an external sender follow NDREnabled / DeliveryReportEnabled of the sender's best matching remote
/// domain: an exact entry beats `*.` entries of longer suffixes, which beat `Default`.
#[tokio::test]
async fn reports_to_external_senders_follow_the_best_matching_remote_domain() {
    let e = env().await;
    let to = |q: &[(Vec<String>, String)]| q.iter().flat_map(|(r, _)| r.clone()).collect::<Vec<_>>();
    // A new organization lets both reports out.
    report(&e, Kind::Failed, "a@remote.test").await;
    report(&e, Kind::Delivered, "a@remote.test").await;
    assert_eq!(to(&queued(&e)), ["a@remote.test", "a@remote.test"]);
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }

    cmd(&e, &["New-RemoteDomain", "Remote", "-DomainName", "remote.test"]).await;
    cmd(&e, &["Set-RemoteDomain", "Remote", "-NDREnabled", "$false", "-DeliveryReportEnabled", "$false"]).await;
    cmd(&e, &["New-RemoteDomain", "Eu", "-DomainName", "*.eu.remote.test"]).await;
    report(&e, Kind::Failed, "a@remote.test").await;
    report(&e, Kind::Delivered, "a@remote.test").await;
    assert!(queued(&e).is_empty(), "remote.test blocks NDRs and DRs");
    // The relayed report has a type of its own, no remote domain restricts it.
    report(&e, Kind::Relayed, "a@remote.test").await;
    assert_eq!(queued(&e).len(), 1);
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    // A subdomain falls to the `*.eu.remote.test` entry (more specific), another one to Default.
    report(&e, Kind::Failed, "a@x.eu.remote.test").await;
    report(&e, Kind::Failed, "a@other.test").await;
    let mut got = to(&queued(&e));
    got.sort();
    assert_eq!(got, ["a@other.test", "a@x.eu.remote.test"]);
    // Default turned off blocks the rest.
    cmd(&e, &["Set-RemoteDomain", "Default", "-NDREnabled", "$false"]).await;
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    report(&e, Kind::Failed, "a@other.test").await;
    report(&e, Kind::Failed, "a@y.eu.remote.test").await;
    assert_eq!(to(&queued(&e)), ["a@y.eu.remote.test"]);
}

/// The NDR's "Diagnostic information for administrators" needs NDRDiagnosticInfoEnabled of the sender's domain.
#[tokio::test]
async fn ndr_diagnostics_follow_the_senders_remote_domain() {
    let e = env().await;
    cmd(&e, &["New-RemoteDomain", "Quiet", "-DomainName", "quiet.test"]).await;
    cmd(&e, &["Set-RemoteDomain", "Quiet", "-NDRDiagnosticInfoEnabled", "$false"]).await;
    report(&e, Kind::Failed, "a@quiet.test").await;
    report(&e, Kind::Failed, "a@loud.test").await;
    let q = queued(&e);
    let find = |who: &str| q.iter().find(|(r, _)| r[0] == who).map(|(_, m)| m.clone()).unwrap();
    assert!(!find("a@quiet.test").contains("Diagnostic information for administrators"));
    assert!(find("a@loud.test").contains("Diagnostic information for administrators"));
}

/// An auto-forwarded copy goes only to the domains that have AutoForwardEnabled.
#[tokio::test]
async fn auto_forwarded_mail_follows_the_domain_of_the_target() {
    let e = env().await;
    cmd(&e, &["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "far@remote.test"]).await;
    cmd(&e, &["New-RemoteDomain", "Remote", "-DomainName", "remote.test"]).await;
    // Default is off, the new domain has the schema default (on).
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: alice@example.test\r\nTo: bob@example.test\r\nSubject: f1\r\nMessage-ID: <f1@client.test>\r\n\r\nbody\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    assert_eq!(queued(&e).iter().flat_map(|(r, _)| r.clone()).collect::<Vec<_>>(), ["far@remote.test"]);
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    cmd(&e, &["Set-RemoteDomain", "Remote", "-AutoForwardEnabled", "$false"]).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(b"From: alice@example.test\r\nTo: bob@example.test\r\nSubject: f2\r\nMessage-ID: <f2@client.test>\r\n\r\nbody\r\n.\r\n").await;
    assert_eq!(c.reply().await.0, 250);
    assert!(queued(&e).is_empty());
}

/// Alice is out of office with replies for internal and external senders; a message from an outside sender is
/// answered with the external reply when the sender's remote domain allows `External` OOFs.
#[tokio::test]
async fn out_of_office_replies_to_external_senders_follow_allowed_oof_type() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let mut oof = ex_pim::Oof { state: ex_pim::OofState::Enabled, internal_reply: "<p>away inside</p>".into(), external_reply: "<p>away outside</p>".into(), external_audience: ex_pim::Audience::All, ..Default::default() };
    oof.save(s, alice).await.unwrap();
    let inb = || delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    let send = |from: &'static str, n: u32| {
        let e = &e;
        let inb = inb();
        async move {
            let raw = format!("From: {from}\r\nTo: alice@example.test\r\nSubject: hi {n}\r\nMessage-ID: <o{n}@x>\r\n\r\nhello\r\n");
            delivery::deliver(&e.state, &inb, from, None, &[delivery::Rcpt::new("alice@example.test")], raw.as_bytes()).await.unwrap();
        }
    };
    let clear = || {
        for f in std::fs::read_dir(queue::queue_dir(&e.state)).into_iter().flatten() {
            std::fs::remove_file(f.unwrap().path()).unwrap();
        }
    };
    // The replies to external recipients that carry `text` (the bodies are base64).
    let replies_with = |text: &str| {
        queued(&e)
            .iter()
            .filter(|(_, m)| mail_parser::MessageParser::default().parse(m.as_bytes()).and_then(|p| p.body_html(0).map(|b| b.contains(text))).unwrap_or(false))
            .count()
    };
    let replies = || replies_with("away outside");
    send("x@remote.test", 1).await;
    assert_eq!(replies(), 1, "External is the default AllowedOOFType");
    // None blocks every OOF type for the domain; the sender is not told.
    clear();
    cmd(&e, &["New-RemoteDomain", "Remote", "-DomainName", "remote.test"]).await;
    cmd(&e, &["Set-RemoteDomain", "Remote", "-AllowedOOFType", "None"]).await;
    // (a second sender: the first one is already in the OOF history)
    send("y@remote.test", 2).await;
    assert_eq!(replies(), 0);
    // ExternalLegacy lets the external reply through; InternalLegacy (an internal domain) suppresses it and takes the
    // internal reply instead (the internal OOF rule answers every sender, the transport decides who gets it).
    cmd(&e, &["Set-RemoteDomain", "Remote", "-AllowedOOFType", "ExternalLegacy"]).await;
    send("z@remote.test", 3).await;
    assert_eq!(replies(), 1, "ExternalLegacy lets the external reply through");
    clear();
    cmd(&e, &["Set-RemoteDomain", "Remote", "-AllowedOOFType", "InternalLegacy"]).await;
    send("w@remote.test", 4).await;
    assert_eq!((replies(), replies_with("away inside")), (0, 1), "an internal domain gets the internal OOF, not the external one");
    // Another domain follows Default (External): the external reply only.
    clear();
    send("v@other.test", 5).await;
    assert_eq!((replies(), replies_with("away inside")), (1, 0));
}

/// `Set-Mailbox -ExternalOofOptions InternalOnly` keeps the mailbox's out-of-office replies from external recipients,
/// whatever the remote domain allows.
#[tokio::test]
async fn external_oof_options_of_the_mailbox_block_external_replies() {
    let e = env().await;
    let s = &e.state.store;
    let alice = s.account_by_address("alice@example.test").await.unwrap().unwrap().id;
    let mut oof = ex_pim::Oof { state: ex_pim::OofState::Enabled, internal_reply: "<p>away inside</p>".into(), external_reply: "<p>away outside</p>".into(), external_audience: ex_pim::Audience::All, ..Default::default() };
    oof.save(s, alice).await.unwrap();
    let inb = delivery::Inbound { helo: "t".into(), peer: None, local: None, tls: None, auth_as: None, stamps: String::new(), refused: vec![], quarantine: false, dsn: Default::default(), arrived: None, client_proxied: false, store_submit: false, submission_hop: false, system: false, rule_history: vec![], forwarding: Default::default() };
    let send = |from: &str, n: u32| {
        let (e, inb, from) = (&e, &inb, from.to_owned());
        async move {
            let raw = format!("From: {from}\r\nTo: alice@example.test\r\nSubject: hi {n}\r\nMessage-ID: <x{n}@x>\r\n\r\nhello\r\n");
            delivery::deliver(&e.state, inb, &from, None, &[delivery::Rcpt::new("alice@example.test")], raw.as_bytes()).await.unwrap();
        }
    };
    let replies = || {
        queued(&e)
            .iter()
            .filter(|(_, m)| mail_parser::MessageParser::default().parse(m.as_bytes()).and_then(|p| p.body_html(0).map(|b| b.contains("away "))).unwrap_or(false))
            .count()
    };
    cmd(&e, &["Set-Mailbox", "alice@example.test", "-ExternalOofOptions", "InternalOnly"]).await;
    send("x@remote.test", 1).await;
    assert_eq!(replies(), 0, "InternalOnly: no reply to an external sender");
    cmd(&e, &["Set-Mailbox", "alice@example.test", "-ExternalOofOptions", "External"]).await;
    send("y@remote.test", 2).await;
    assert_eq!(replies(), 1, "External: the reply goes out");
}

/// A report about `original` to `to` (an external address, so it lands in the outbound queue).
async fn report_of(e: &Env, kind: Kind, to: &str, original: &str, rcpts: &[DsnRcpt]) {
    let env = Envelope::default();
    let r = Report { kind, to, env: &env, rcpts, original: original.as_bytes(), remote_mta: Some("mx.test"), expiry: Some(chrono::Utc::now().timestamp() + 3600) };
    crate::dsn::send(&e.state, None, &r).await;
}

/// The DSN suppressors that apply on premises: control flow messages get no report at all, and a failure report for a
/// message classified as spam leaves out the recipients whose code is 5.1.10 or 5.2.2.
#[tokio::test]
async fn dsn_suppressors_for_control_flow_and_spam_failures() {
    let e = env().await;
    let base = "From: a@remote.test\r\nTo: nobody@elsewhere.test\r\nSubject: s\r\nMessage-ID: <m@x>\r\n";
    let rc = [DsnRcpt::new("gone@elsewhere.test", None, "550 5.1.10 RESOLVER.ADR.RecipientNotFound"), DsnRcpt::new("other@elsewhere.test", None, "550 5.1.1 User unknown")];
    // Control flow: no report of any kind.
    let cf = format!("{base}X-MS-Exchange-Organization-TransportTrafficType: ControlFlow\r\n\r\nb\r\n");
    report_of(&e, Kind::Failed, "a@remote.test", &cf, &rc).await;
    report_of(&e, Kind::Delivered, "a@remote.test", &cf, &rc).await;
    assert!(queued(&e).is_empty());
    // Ordinary mail is reported for both recipients.
    report_of(&e, Kind::Failed, "a@remote.test", &format!("{base}\r\nb\r\n"), &rc).await;
    let q = queued(&e);
    assert!(q.len() == 1 && q[0].1.contains("gone@elsewhere.test") && q[0].1.contains("other@elsewhere.test"));
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    // Spam: the 5.1.10 recipient is not reported, the other one is; a delivery report is not affected.
    let spam = format!("{base}X-Forefront-AntiSpam-Report: CIP:1.2.3.4;SFV: SPM;SCL:9\r\n\r\nb\r\n");
    report_of(&e, Kind::Failed, "a@remote.test", &spam, &rc).await;
    let q = queued(&e);
    assert!(q.len() == 1 && !q[0].1.contains("gone@elsewhere.test") && q[0].1.contains("other@elsewhere.test"), "{q:?}");
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    report_of(&e, Kind::Failed, "a@remote.test", &spam, &rc[..1]).await;
    assert!(queued(&e).is_empty(), "every recipient suppressed");
    report_of(&e, Kind::Delivered, "a@remote.test", &spam, &rc[..1]).await;
    assert_eq!(queued(&e).len(), 1);
    // A header that is present but not SPM decides (the Untrusted one is not looked at).
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    let ham = format!("{base}X-Forefront-AntiSpam-Report: SFV:NSPM\r\nX-Forefront-AntiSpam-Report-Untrusted: SFV:SPM\r\n\r\nb\r\n");
    report_of(&e, Kind::Failed, "a@remote.test", &ham, &rc[..1]).await;
    assert_eq!(queued(&e).len(), 1);
}

/// The original headers in a report go through the header firewall: the organization and forest headers never, the
/// MTA headers (Received, Resent-*) only with NDRDiagnosticInfoEnabled, cross premises headers are replaced by a marker.
/// A delay report carries the diagnostics like a failure report.
#[tokio::test]
async fn report_original_headers_pass_the_header_firewall() {
    let e = env().await;
    cmd(&e, &["New-RemoteDomain", "Quiet", "-DomainName", "quiet.test"]).await;
    cmd(&e, &["Set-RemoteDomain", "Quiet", "-NDRDiagnosticInfoEnabled", "$false"]).await;
    let original = "Received: from x by y; Sun, 13 Dec 2026 10:00:00 -0800\r\nX-MS-Exchange-Organization-SCL: 1\r\nX-MS-Exchange-Forest-Foo: 1\r\nX-MS-Exchange-CrossPremises-Bar: 1\r\nResent-From: r@x.test\r\nFrom: a@remote.test\r\nTo: nobody@elsewhere.test\r\nSubject: s\r\n folded\r\nMessage-ID: <m@x>\r\n\r\nbody\r\n";
    let rc = [DsnRcpt::new("other@elsewhere.test", None, "550 5.1.1 User unknown")];
    for kind in [Kind::Failed, Kind::Delayed] {
        for (who, mta) in [("a@loud.test", true), ("a@quiet.test", false)] {
            report_of(&e, kind, who, original, &rc).await;
            let m = queued(&e).into_iter().find(|(r, _)| r[0] == who).map(|(_, m)| m).unwrap();
            let tail = &m[m.find("text/rfc822-headers").or_else(|| m.find("message/rfc822")).unwrap()..];
            assert_eq!(tail.contains("Received: from x by y"), mta, "{kind:?} {who}: {tail}");
            assert_eq!(tail.contains("Resent-From: r@x.test"), mta, "{kind:?} {who}");
            assert!(!tail.contains("X-MS-Exchange-Organization-SCL") && !tail.contains("X-MS-Exchange-Forest-Foo") && !tail.contains("X-MS-Exchange-CrossPremises-Bar"), "{tail}");
            assert!(tail.contains("X-CrossPremisesHeadersFilteredByDsnGenerator: "), "{tail}");
            assert!(tail.contains("Subject: s\r\n folded\r\n"), "{tail}");
            // The Delay report carries diagnostics like the failure one.
            assert_eq!(m.contains("Diagnostic information for administrators"), mta, "{kind:?} {who}");
        }
    }
}

/// The diagnostic block of a report: retry count and last transient error of a delayed recipient, the receiving
/// server, and the original headers that survived the header firewall.
#[tokio::test]
async fn diagnostic_block_lists_retries_last_error_and_filtered_headers() {
    let e = env().await;
    let original = "X-MS-Exchange-Organization-SCL: 1\r\nFrom: a@loud.test\r\nTo: nobody@elsewhere.test\r\nSubject: s\r\nMessage-ID: <m@x>\r\n\r\nbody\r\n";
    let mut c = DsnRcpt::new("nobody@elsewhere.test", None, "400 4.4.7 Message delayed");
    c.retry_count = 3;
    c.last_transient = "Server at mx.test (192.0.2.1) returned '451 4.4.0 Try later'".into();
    c.receiving_server = "mx.test (192.0.2.1)".into();
    report_of(&e, Kind::Delayed, "a@loud.test", original, &[c]).await;
    let m = queued(&e).into_iter().find(|(r, _)| r[0] == "a@loud.test").map(|(_, m)| m).unwrap();
    let flat = m.replace("=\r\n", "");
    for want in ["Receiving server: mx.test (192.0.2.1)", "Total retry attempts: 3", "returned '451 4.4.0 Try later'", "Original message headers:", "Message-ID: <m@x>"] {
        assert!(flat.contains(want), "{want}: {m}");
    }
    // The organization header is filtered in the diagnostic copy, too.
    assert_eq!(flat.matches("X-MS-Exchange-Organization-SCL: 1").count(), 0, "{m}");
}
