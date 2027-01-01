//! The anti-spam agents and the Junk E-mail rule over real sockets. The replies are the texts of the Exchange
//! agents (see `crate::antispam` for the classes); where the lab Exchange SE was probed the comments say so.

use super::*;
use crate::mockdns::MockDns;
use ex_store::FolderRole;
use serde_json::json;

const SPAM: &str = "[antispam]\nenabled = true\n";
/// Content filter tests do not want Sender ID lookups.
const NO_SID: &str = "[antispam.sender_id]\nenabled = false\n";

async fn spam_env(cfg: &str) -> Env {
    env_with(&format!("{SPAM}{cfg}")).await
}

async fn folder(e: &Env, addr: &str, role: FolderRole) -> Vec<String> {
    let acct = e.state.store.account_by_address(addr).await.unwrap().unwrap();
    let f = e.state.store.folder_by_role(acct.id, role).await.unwrap();
    let mut out = vec![];
    for it in e.state.store.items(acct.id, f.id).await.unwrap() {
        out.push(String::from_utf8_lossy(&e.state.store.item_content(&it).await.unwrap()).into_owned());
    }
    out
}

pub(super) async fn in_inbox(e: &Env, addr: &str) -> Vec<String> {
    folder(e, addr, FolderRole::Inbox).await
}

pub(super) async fn in_junk(e: &Env, addr: &str) -> Vec<String> {
    folder(e, addr, FolderRole::JunkEmail).await
}

/// The first value of a header of a delivered message.
pub(super) fn hdr(text: &str, name: &str) -> Option<String> {
    mime::header_value(text.as_bytes(), name)
}

fn message(from: &str, to: &str, subject: &str, body: &str) -> String {
    let from_hdr = if from.is_empty() { String::new() } else { format!("From: {from}\r\n") };
    format!("{from_hdr}To: {to}\r\nSubject: {subject}\r\nMessage-ID: <{subject}@remote.test>\r\n\r\n{body}\r\n")
}

/// What the server answered to one transaction.
struct Sent {
    rcpt: Vec<(u16, String)>,
    end: Option<(u16, String)>,
}

impl Sent {
    fn end(&self) -> (u16, &str) {
        let (c, t) = self.end.as_ref().expect("DATA was sent");
        (*c, t)
    }
}

async fn send_as(addr: SocketAddr, helo: &str, mail_from: &str, rcpts: &[&str], data: &str) -> Sent {
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect(&format!("EHLO {helo}"), 250).await;
    c.expect(&format!("MAIL FROM:<{mail_from}>"), 250).await;
    let mut rcpt = vec![];
    for r in rcpts {
        rcpt.push(c.cmd(&format!("RCPT TO:<{r}>")).await);
    }
    if !rcpt.iter().any(|(code, _)| *code == 250) {
        return Sent { rcpt, end: None };
    }
    c.expect("DATA", 354).await;
    c.raw(format!("{data}.\r\n").as_bytes()).await;
    let (code, l) = c.reply().await;
    c.expect("QUIT", 221).await;
    Sent { rcpt, end: Some((code, l.join("\n"))) }
}

async fn send(addr: SocketAddr, mail_from: &str, rcpt: &str, data: &str) -> (u16, String) {
    let s = send_as(addr, "sender.remote.test", mail_from, &[rcpt], data).await;
    let (c, t) = s.end();
    (c, t.to_owned())
}

pub(super) async fn set_junk_config(e: &Env, who: &str, cfg: serde_json::Value) {
    let id = e.state.store.account_by_address(who).await.unwrap().unwrap().id;
    e.state.store.set_config(id, "junk_email", Some(&cfg)).await.unwrap();
}

fn plain(from: &str, subject: &str, body: &str) -> String {
    message(from, "bob@example.test", subject, body)
}

// ------------------------------------------------------------------------------------------- not installed

#[tokio::test]
async fn agents_do_nothing_until_installed() {
    let e = env_with("[antispam.sender_filter]\nblocked_senders = [\"bad@remote.test\"]\n[antispam.content_filter]\nscl_reject_enabled = true\n[[antispam.content_filter.phrases]]\nphrase = \"zorkblatt\"\ninfluence = \"BadWord\"\n").await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let (c, _) = send(addr, "bad@remote.test", "bob@example.test", &plain("bad@remote.test", "s1", "zorkblatt")).await;
    assert_eq!(c, 250, "enabled = false: no agent runs");
    let m = &in_inbox(&e, "bob@example.test").await[0];
    for h in ["X-MS-Exchange-Organization-SCL", "X-MS-Exchange-Organization-SenderIdResult", "Received-SPF", "X-MS-Exchange-Organization-Antispam-Report"] {
        assert!(hdr(m, h).is_none(), "{h} must not be stamped without the agents");
    }
}

// ------------------------------------------------------------------------------------------- sender filter

const SF: &str = "[antispam.sender_filter]\nblocked_senders = [\"bad@remote.test\"]\nblocked_domains = [\"blockeddom.test\"]\nblocked_domain_and_subdomains = [\"blockedsub.test\"]\n";

#[tokio::test]
async fn sender_filter_rejects_blocked_senders_with_the_agent_text() {
    let e = spam_env(&format!("{SF}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let reject = "5.7.105 SenderFilterAgent; Sender denied as sender's email address is on SenderFilterConfig list";
    for (from, blocked) in [
        ("bad@remote.test", true),
        ("BAD@Remote.Test", true),
        ("u@blockeddom.test", true),
        ("u@a.blockeddom.test", false),
        ("u@blockedsub.test", true),
        ("u@a.b.blockedsub.test", true),
        ("u@blockeddom.test.example", false),
        ("fine@remote.test", false),
    ] {
        // The subject makes the Message-ID: each is a message of its own, not a second copy.
        let (code, text) = send(addr, from, "bob@example.test", &plain(from, &from.replace('@', "."), "hi")).await;
        if blocked {
            assert_eq!((code, text.as_str()), (554, reject), "{from}");
        } else {
            assert_eq!(code, 250, "{from}: {text}");
        }
    }
    assert_eq!(in_inbox(&e, "bob@example.test").await.len(), 3);
    // The header sender counts as well as the envelope sender (EnforceOrganizationBlockedSenders).
    let (code, text) = send(addr, "fine@remote.test", "bob@example.test", &plain("bad@remote.test", "s", "hi")).await;
    assert_eq!((code, text.as_str()), (554, reject));
}

#[tokio::test]
async fn sender_filter_blank_senders_and_stamp_action() {
    let e = spam_env(&format!("{SF}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    // With a From header the blank envelope sender passes (lab: only a message with no sender at all is blank).
    let (code, _) = send(addr, "", "bob@example.test", &plain("fine@remote.test", "s", "hi")).await;
    assert_eq!(code, 250);
    let (code, text) = send(addr, "", "bob@example.test", &message("", "bob@example.test", "s2", "hi")).await;
    assert_eq!((code, text.as_str()), (554, "5.7.105 SenderFilterAgent; Sender denied as sender's email address is on SenderFilterConfig list"));
    let e2 = spam_env(&format!("{SF}action = \"StampStatus\"\n{NO_SID}")).await;
    let addr2 = start(&e2, Mode::Relay, Limits::default()).await;
    let (code, _) = send(addr2, "bad@remote.test", "bob@example.test", &plain("bad@remote.test", "s", "hi")).await;
    assert_eq!(code, 250, "StampStatus does not refuse");
    let e3 = spam_env(&format!("[antispam.sender_filter]\nblank_sender_blocking_enabled = false\n{NO_SID}")).await;
    let addr3 = start(&e3, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr3, "", "bob@example.test", &message("", "bob@example.test", "s", "hi")).await.0, 250);
}

#[tokio::test]
async fn sender_filter_per_recipient_blocked_senders() {
    let e = spam_env(NO_SID).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    set_junk_config(&e, "bob@example.test", json!({"BlockedSendersAndDomains": ["pest@remote.test", "pests.test"]})).await;
    let both = message("pest@remote.test", "alice@example.test, bob@example.test", "s", "hi");
    let s = send_as(addr, "x.remote.test", "pest@remote.test", &["alice@example.test", "bob@example.test"], &both).await;
    assert_eq!(s.end().0, 250);
    assert_eq!(in_inbox(&e, "alice@example.test").await.len(), 1, "alice has no list");
    assert!(in_inbox(&e, "bob@example.test").await.is_empty() && in_junk(&e, "bob@example.test").await.is_empty(), "bob refused the sender");
    // Only bob: the whole message is refused with the sender filter text.
    let only = message("x@pests.test", "bob@example.test", "s2", "hi");
    let (code, text) = send(addr, "x@pests.test", "bob@example.test", &only).await;
    assert_eq!((code, text.as_str()), (554, "5.7.105 SenderFilterAgent; Sender denied as sender's email address is on SenderFilterConfig list"));
    // His safe senders list and his safe recipients list both beat his blocked list.
    set_junk_config(&e, "bob@example.test", json!({"BlockedSendersAndDomains": ["pests.test"], "TrustedSendersAndDomains": ["x@pests.test"]})).await;
    assert_eq!(send(addr, "x@pests.test", "bob@example.test", &only).await.0, 250);
    set_junk_config(&e, "bob@example.test", json!({"BlockedSendersAndDomains": ["pests.test"], "TrustedRecipientsAndDomains": ["bob@example.test"]})).await;
    assert_eq!(send(addr, "y@pests.test", "bob@example.test", &message("y@pests.test", "bob@example.test", "s3", "hi")).await.0, 250);
}

#[tokio::test]
async fn sender_filter_recipient_blocked_sender_action_delete() {
    let e = spam_env(&format!("[antispam.sender_filter]\nrecipient_blocked_sender_action = \"Delete\"\n{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    set_junk_config(&e, "bob@example.test", json!({"BlockedSendersAndDomains": ["pest@remote.test"]})).await;
    let (code, text) = send(addr, "pest@remote.test", "bob@example.test", &message("pest@remote.test", "bob@example.test", "s", "hi")).await;
    assert_eq!(code, 250);
    assert!(text.starts_with("2.6.0 <s@remote.test>") && text.ends_with("Queued mail for delivery"), "{text}");
    assert!(in_inbox(&e, "bob@example.test").await.is_empty() && in_junk(&e, "bob@example.test").await.is_empty());
}

// ----------------------------------------------------------------------------------------- recipient filter

#[tokio::test]
async fn recipient_filter_refuses_blocked_and_unknown_recipients_at_rcpt() {
    let e = spam_env("[antispam.recipient_filter]\nblocked_recipients = [\"Bob@example.test\"]\n").await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO x.remote.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    let t = c.expect("RCPT TO:<bob@example.test>", 550).await;
    assert_eq!(t, "5.1.10 RESOLVER.ADR.RecipientNotFound; Recipient bob@example.test not found by SMTP address lookup");
    let t = c.expect("RCPT TO:<nobody@example.test>", 550).await;
    assert_eq!(t, "5.1.10 RESOLVER.ADR.RecipientNotFound; Recipient nobody@example.test not found by SMTP address lookup");
    c.expect("RCPT TO:<alice@example.test>", 250).await;
    let t = c.expect("RCPT TO:<x@elsewhere.test>", 550).await;
    assert!(t.starts_with("5.7.54"), "relay denial comes first for foreign domains: {t}");
}

#[tokio::test]
async fn recipient_filter_settings() {
    // BlockListEnabled = false: the list is ignored.
    let e = spam_env("[antispam.recipient_filter]\nblocked_recipients = [\"bob@example.test\"]\nblock_list_enabled = false\n").await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let s = send_as(addr, "x.test", "ext@remote.test", &["bob@example.test"], &plain("ext@remote.test", "s", "hi")).await;
    assert_eq!(s.rcpt[0].0, 250);
    // RecipientValidationEnabled = false: an unknown recipient is accepted here and bounced afterwards.
    let e = spam_env("[antispam.recipient_filter]\nrecipient_validation_enabled = false\n").await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let s = send_as(addr, "x.test", "ext@remote.test", &["nobody@example.test", "bob@example.test"], &plain("ext@remote.test", "s", "hi")).await;
    assert_eq!((s.rcpt[0].0, s.rcpt[1].0, s.end().0), (250, 250, 250));
    assert_eq!(in_inbox(&e, "bob@example.test").await.len(), 1);
    // Disabled agent: back to the built-in refusal text.
    let e = spam_env("[antispam.recipient_filter]\nenabled = false\n").await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let s = send_as(addr, "x.test", "ext@remote.test", &["nobody@example.test"], &plain("ext@remote.test", "s", "hi")).await;
    assert_eq!(s.rcpt[0].1, "5.1.10 RESOLVER.ADR.RecipientNotFound; Recipient not found by SMTP address lookup");
}

#[tokio::test]
async fn authenticated_submission_bypasses_every_agent() {
    let e = spam_env("[antispam.recipient_filter]\nblocked_recipients = [\"bob@example.test\"]\n[antispam.sender_filter]\nblocked_senders = [\"alice@example.test\"]\n[antispam.content_filter]\n[[antispam.content_filter.phrases]]\nphrase = \"zorkblatt\"\ninfluence = \"BadWord\"\n").await;
    let addr = start(&e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect("RCPT TO:<bob@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("{}.\r\n", message("alice@example.test", "bob@example.test", "sub", "zorkblatt")).as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
    let m = &in_inbox(&e, "bob@example.test").await[0];
    // The lab's SMTP-submitted mail (imap-993-messages.txt) carries no SCL header; only store submissions are stamped -1.
    assert_eq!(hdr(m, "X-MS-Exchange-Organization-SCL"), None, "authenticated SMTP mail carries no SCL");
    assert!(hdr(m, "X-MS-Exchange-Organization-SenderIdResult").is_none());
}

// -------------------------------------------------------------------------------------- connection filtering

#[tokio::test]
async fn ip_block_list_rejects_with_the_configured_text_and_honours_expiry() {
    let block = "[[antispam.ip_block_list.entries]]\nip_range = \"127.0.0.0/8\"\n";
    let e = spam_env(&format!("{block}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let (code, text) = send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await;
    assert_eq!(code, 550);
    assert_eq!(text, "5.7.107 External client with IP address 127.0.0.1 does not have permissions to submit to this server.");
    // StaticEntryRejectionResponse is configurable; `{0}` is the client address.
    let e = spam_env(&format!("{block}[antispam.ip_block_list]\nstatic_entry_rejection_response = \"{{0}} is blocked here\"\n{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await.1, "5.7.107 127.0.0.1 is blocked here");
    // An entry past its ExpirationTime is ignored; one in the future still blocks.
    let past = "[[antispam.ip_block_list.entries]]\nip_address = \"127.0.0.1\"\nexpiration_time = \"2020-01-01T00:00:00Z\"\n";
    let e = spam_env(&format!("{past}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await.0, 250);
    let future = "[[antispam.ip_block_list.entries]]\nip_address = \"127.0.0.1\"\nexpiration_time = \"2099-01-01T00:00:00Z\"\n";
    let e = spam_env(&format!("{future}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await.0, 550);
    // IPBlockListConfig disabled.
    let e = spam_env(&format!("{block}[antispam.ip_block_list]\nenabled = false\n{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await.0, 250);
}

#[tokio::test]
async fn ip_allow_list_beats_the_block_list_and_skips_content_filtering() {
    let cfg = "[[antispam.ip_allow_list.entries]]\nip_address = \"127.0.0.1\"\n[[antispam.ip_block_list.entries]]\nip_address = \"127.0.0.1\"\n[[antispam.content_filter.phrases]]\nphrase = \"zorkblatt\"\ninfluence = \"BadWord\"\n";
    let e = spam_env(&format!("{cfg}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let (code, text) = send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "zorkblatt")).await;
    assert_eq!(code, 250, "{text}");
    let m = &in_inbox(&e, "bob@example.test").await[0];
    assert_eq!(hdr(m, "X-MS-Exchange-Organization-SCL").as_deref(), Some("-1"));
    assert_eq!(hdr(m, "X-MS-Exchange-Organization-Antispam-Report").as_deref(), Some("IPOnAllowList"));
}

#[tokio::test]
async fn block_list_providers_match_return_codes_and_respect_bypassed_recipients() {
    let dns = MockDns::start().await;
    dns.a("1.0.0.127.bl.test", "127.0.0.2");
    dns.a("1.0.0.127.other.test", "127.0.0.4");
    let cfg = |p: &str, extra: &str| format!("{}[antispam]\nenabled = true\n{extra}\n[[antispam.block_list_providers]]\nname = \"bl\"\n{p}\n{NO_SID}", dns.config());
    // Bitmask 127.0.0.2 matches the answer 127.0.0.2.
    let e = env_with(&cfg("lookup_domain = \"bl.test\"\nbitmask_match = \"0.0.0.2\"", "")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let (code, text) = send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await;
    assert_eq!((code, text.as_str()), (550, "5.7.107 Recipient not on bypass list, your IP has been found on a block list"));
    assert!(in_inbox(&e, "bob@example.test").await.is_empty());
    // The answer 127.0.0.4 has no bit in common with the mask 127.0.0.2: not listed.
    let e = env_with(&cfg("lookup_domain = \"other.test\"\nbitmask_match = \"0.0.0.2\"", "")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await.0, 250);
    // IPAddressesMatch and a custom text with the provider name.
    let e = env_with(&cfg("lookup_domain = \"other.test\"\nip_addresses_match = [\"127.0.0.4\"]\nrejection_response = \"{0} listed by {1}\"", "")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await.1, "5.7.107 127.0.0.1 listed by bl");
    // Bypassed recipients: bob is exempt, alice is refused (and told so), one message reaches only bob.
    let e = env_with(&cfg("lookup_domain = \"bl.test\"\nany_match = true", "[antispam.ip_block_list_providers]\nbypassed_recipients = [\"bob@example.test\"]")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let s = send_as(addr, "x.test", "ext@remote.test", &["alice@example.test", "bob@example.test"], &message("ext@remote.test", "alice@example.test, bob@example.test", "s", "hi")).await;
    assert_eq!(s.end().0, 250);
    assert_eq!(in_inbox(&e, "bob@example.test").await.len(), 1);
    assert!(in_inbox(&e, "alice@example.test").await.is_empty());
    let (code, _) = send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s2", "hi")).await;
    assert_eq!(code, 250, "all recipients bypassed: not queried");
    // ExternalMailEnabled = false switches the providers off for this (external) mail.
    let e = env_with(&cfg("lookup_domain = \"bl.test\"\nany_match = true", "[antispam.ip_block_list_providers]\nexternal_mail_enabled = false")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "s", "hi")).await.0, 250);
}

// ------------------------------------------------------------------------------------------------ Sender ID

fn sid_dns(dns: &MockDns) {
    dns.txt("pass.test", "v=spf1 ip4:127.0.0.1 -all");
    dns.txt("fail.test", "v=spf1 -all exp=why.fail.test");
    dns.txt("why.fail.test", "%{i} is not allowed to send for %{d}");
    dns.txt("soft.test", "v=spf1 ~all");
    dns.a("none.test", "192.0.2.1");
    dns.break_name("down.test");
}

fn sid_cfg(dns: &MockDns, extra: &str) -> String {
    format!("{}[antispam]\nenabled = true\n[antispam.content_filter]\nenabled = false\n[antispam.sender_id]\n{extra}\n", dns.config())
}

#[tokio::test]
async fn sender_id_stamps_the_result_of_the_pra() {
    let dns = MockDns::start().await;
    sid_dns(&dns);
    let e = env_with(&sid_cfg(&dns, "")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    for domain in ["pass.test", "fail.test", "soft.test", "none.test", "nonexistent.test", "down.test"] {
        let from = format!("u@{domain}");
        let (code, text) = send(addr, &from, "bob@example.test", &plain(&from, domain, "hi")).await;
        assert_eq!(code, 250, "{domain}: {text} (StampStatus never refuses)");
    }
    let mails = in_inbox(&e, "bob@example.test").await;
    assert_eq!(mails.len(), 6);
    let want = [("pass.test", "Pass"), ("fail.test", "Fail"), ("soft.test", "SoftFail"), ("none.test", "None"), ("nonexistent.test", "Fail"), ("down.test", "TempError")];
    for (m, (domain, result)) in mails.iter().zip(want) {
        assert_eq!(hdr(m, "X-MS-Exchange-Organization-PRD").as_deref(), Some(domain));
        assert_eq!(hdr(m, "X-MS-Exchange-Organization-SenderIdResult").as_deref(), Some(result), "{domain}");
        assert!(hdr(m, "Received-SPF").unwrap().starts_with(&format!("{result} (mail.example.test: ")), "{domain}: {:?}", hdr(m, "Received-SPF"));
    }
    // The Received-SPF text of a pass, header order as the lab shows it (PRD, result, Received-SPF).
    let m = &mails[0];
    assert_eq!(
        hdr(m, "Received-SPF").unwrap(),
        "Pass (mail.example.test: domain of u@pass.test designates 127.0.0.1 as permitted sender) receiver=mail.example.test; client-ip=127.0.0.1; helo=sender.remote.test;"
    );
    let (prd, res, spf) = (m.find("X-MS-Exchange-Organization-PRD").unwrap(), m.find("X-MS-Exchange-Organization-SenderIdResult").unwrap(), m.find("Received-SPF").unwrap());
    assert!(prd < res && res < spf, "{m}");
}

#[tokio::test]
async fn sender_id_actions() {
    let dns = MockDns::start().await;
    sid_dns(&dns);
    let e = env_with(&sid_cfg(&dns, "spoofed_domain_action = \"Reject\"\ntemp_error_action = \"Reject\"")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let go = |from: &'static str| {
        let m = plain(from, &from.replace('@', "."), "hi");
        async move { send(addr, from, "bob@example.test", &m).await }
    };
    assert_eq!(go("u@fail.test").await, (550, "5.7.1 Sender ID (PRA) Not Permitted - 127.0.0.1 is not allowed to send for fail.test".into()));
    assert_eq!(go("u@nonexistent.test").await, (550, "5.7.1 Sender ID (PRA) Domain Does Not Exist".into()));
    assert_eq!(go("u@down.test").await, (450, "4.4.3 Sender ID check is temporarily unavailable".into()));
    assert_eq!(go("u@pass.test").await.0, 250);
    assert_eq!(go("u@soft.test").await.0, 250, "SoftFail is not a failure");
    assert_eq!(go("u@none.test").await.0, 250);
    // Without a From header the receive adds the envelope sender's, and that is the PRA; with the null sender there is
    // none: MissingPRAResponse.
    assert_eq!(send(addr, "u@pass.test", "bob@example.test", &message("", "bob@example.test", "s", "hi")).await.0, 250);
    let (code, text) = send(addr, "", "bob@example.test", &message("", "bob@example.test", "s", "hi")).await;
    assert_eq!((code, text.as_str()), (550, "5.7.108 SenderIdAgent; Missing purported responsible address"));
    assert_eq!(in_inbox(&e, "bob@example.test").await.len(), 4);
    // Delete: queued answer, nothing delivered.
    let e = env_with(&sid_cfg(&dns, "spoofed_domain_action = \"Delete\"")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let (code, text) = send(addr, "u@fail.test", "bob@example.test", &plain("u@fail.test", "gone", "hi")).await;
    assert_eq!((code, text.as_str()), (250, "2.6.0 <gone@remote.test> Queued mail for delivery"));
    assert!(in_inbox(&e, "bob@example.test").await.is_empty());
}

#[tokio::test]
async fn sender_id_bypasses_and_partial_rejects() {
    let dns = MockDns::start().await;
    sid_dns(&dns);
    let e = env_with(&sid_cfg(&dns, "spoofed_domain_action = \"Reject\"\nbypassed_sender_domains = [\"fail.test\"]")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "u@fail.test", "bob@example.test", &plain("u@fail.test", "s", "hi")).await.0, 250, "BypassedSenderDomains");
    assert!(hdr(&in_inbox(&e, "bob@example.test").await[0], "X-MS-Exchange-Organization-SenderIdResult").is_none(), "not checked, not stamped");
    // BypassedRecipients: bob is exempt, alice gets the rejection and the message reaches only bob.
    let e = env_with(&sid_cfg(&dns, "spoofed_domain_action = \"Reject\"\nbypassed_recipients = [\"bob@example.test\"]")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let m = message("u@fail.test", "alice@example.test, bob@example.test", "s", "hi");
    let s = send_as(addr, "x.test", "u@fail.test", &["alice@example.test", "bob@example.test"], &m).await;
    assert_eq!(s.end().0, 250);
    assert_eq!((in_inbox(&e, "alice@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (0, 1));
    // The IP allow list skips Sender ID entirely.
    let allow = format!("{}[[antispam.ip_allow_list.entries]]\nip_address = \"127.0.0.1\"\n", sid_cfg(&dns, "spoofed_domain_action = \"Reject\""));
    let e = env_with(&allow).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "u@fail.test", "bob@example.test", &plain("u@fail.test", "s", "hi")).await.0, 250);
}

#[tokio::test]
async fn forged_organization_headers_are_stripped_before_the_agents_run() {
    let dns = MockDns::start().await;
    sid_dns(&dns);
    let cfg = format!(
        "{}[antispam]\nenabled = true\n[[antispam.content_filter.phrases]]\nphrase = \"zorkblatt\"\ninfluence = \"BadWord\"\n[antispam.content_filter]\nscl_reject_enabled = false\n",
        dns.config()
    );
    let e = env_with(&cfg).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let forged = "X-MS-Exchange-Organization-SenderIdResult: Pass\r\nX-MS-Exchange-Organization-SCL: -1\r\nX-MS-Exchange-Organization-PCL: 0\r\nX-MS-Exchange-Organization-AuthAs: Internal\r\nReceived-SPF: Pass (forged)\r\n";
    let m = format!("From: u@fail.test\r\nTo: bob@example.test\r\nSubject: forged\r\n{forged}\r\nzorkblatt\r\n");
    assert_eq!(send(addr, "u@fail.test", "bob@example.test", &m).await.0, 250);
    let text = in_junk(&e, "bob@example.test").await.remove(0);
    let all = mime::header_values(text.as_bytes(), "x-ms-exchange-organization-scl");
    assert_eq!(all, ["9"], "one SCL, ours: {text}");
    assert_eq!(mime::header_values(text.as_bytes(), "x-ms-exchange-organization-senderidresult"), ["Fail"]);
    assert_eq!(mime::header_values(text.as_bytes(), "x-ms-exchange-organization-pcl"), ["2"]);
    assert_eq!(mime::header_values(text.as_bytes(), "x-ms-exchange-organization-authas"), ["Anonymous"]);
    assert!(text.contains("CW:CustomList"), "{text}");
}

// ---------------------------------------------------------------------------------------------- Content Filter

const CW: &str = "[[antispam.content_filter.phrases]]\nphrase = \"zorkblatt\"\ninfluence = \"BadWord\"\n[[antispam.content_filter.phrases]]\nphrase = \"snorkelgood\"\ninfluence = \"GoodWord\"\n";

#[tokio::test]
async fn content_filter_scores_stamps_and_rejects_at_the_default_threshold() {
    let e = spam_env(&format!("{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "clean", "see you at lunch")).await.0, 250);
    let m = &in_inbox(&e, "bob@example.test").await[0];
    assert_eq!(hdr(m, "X-MS-Exchange-Organization-SCL").as_deref(), Some("0"));
    assert_eq!(hdr(m, "X-MS-Exchange-Organization-PCL").as_deref(), Some("2"));
    assert_eq!(hdr(m, "X-MS-Exchange-Organization-Antispam-Report").as_deref(), Some("SID:SenderIDStatus None;OrigIP:127.0.0.1"));
    // A bad word is SCL 9, at or above the default reject threshold 7: the original's text and status.
    let (code, text) = send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "bad", "buy ZORKBLATT now")).await;
    assert_eq!((code, text.as_str()), (550, "5.7.1 Message rejected as spam by Content Filtering."));
    // Whole words only, and a good word outweighs a bad one (lab calibration).
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "sub", "azorkblattsb")).await.0, 250);
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "good", "zorkblatt and snorkelgood")).await.0, 250);
    assert_eq!(in_inbox(&e, "bob@example.test").await.len(), 3);
}

#[tokio::test]
async fn content_filter_thresholds_and_actions() {
    // Reject disabled: SCL 9 is delivered, to the Junk Email folder (9 > 4) by the mailbox rule.
    let e = spam_env(&format!("[antispam.content_filter]\nscl_reject_enabled = false\n{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let bad = plain("ext@remote.test", "bad", "zorkblatt");
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &bad).await.0, 250);
    assert!(in_inbox(&e, "bob@example.test").await.is_empty());
    let j = &in_junk(&e, "bob@example.test").await[0];
    assert_eq!(hdr(j, "X-MS-Exchange-Organization-SCL").as_deref(), Some("9"));
    assert_eq!(hdr(j, "X-MS-Exchange-Organization-Antispam-Report").as_deref(), Some("SID:SenderIDStatus None;CW:CustomList;OrigIP:127.0.0.1"));
    // A custom rejection response and a lower threshold.
    let e = spam_env(&format!("[antispam.content_filter]\nscl_reject_threshold = 9\nrejection_response = \"go away\"\n{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &bad).await, (550, "5.7.1 go away".into()));
    // Delete wins over reject at the same SCL and answers like a normal acceptance.
    let e = spam_env(&format!("[antispam.content_filter]\nscl_delete_enabled = true\n{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let (code, text) = send(addr, "ext@remote.test", "bob@example.test", &bad).await;
    assert_eq!((code, text.as_str()), (250, "2.6.0 <bad@remote.test> Queued mail for delivery"));
    assert!(in_inbox(&e, "bob@example.test").await.is_empty() && in_junk(&e, "bob@example.test").await.is_empty());
    // Disabled agent: nothing is scored.
    let e = spam_env(&format!("[antispam.content_filter]\nenabled = false\n{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &bad).await.0, 250);
    assert!(hdr(&in_inbox(&e, "bob@example.test").await[0], "X-MS-Exchange-Organization-SCL").is_none());
}

#[tokio::test]
async fn content_filter_quarantine_goes_to_the_quarantine_mailbox() {
    let q = "[antispam.content_filter]\nscl_reject_enabled = false\nscl_quarantine_enabled = true\nscl_quarantine_threshold = 9\nquarantine_mailbox = \"alice@example.test\"\n";
    let e = spam_env(&format!("{q}{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let (code, _) = send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "bad", "zorkblatt")).await;
    assert_eq!(code, 250, "quarantined mail is accepted");
    assert!(in_inbox(&e, "bob@example.test").await.is_empty() && in_junk(&e, "bob@example.test").await.is_empty());
    let kept = in_inbox(&e, "alice@example.test").await;
    assert_eq!(kept.len(), 1, "the quarantine mailbox's Inbox; the Junk E-mail rule does not apply there");
    // A quarantine mailbox that does not exist is not valid: the message is delivered normally.
    let bad_q = q.replace("alice@example.test", "nobody@example.test");
    let e = spam_env(&format!("{bad_q}{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "bad", "zorkblatt")).await.0, 250);
    assert_eq!(in_junk(&e, "bob@example.test").await.len(), 1);
}

#[tokio::test]
async fn content_filter_bypass_lists() {
    let cfg = "[antispam.content_filter]\nbypassed_senders = [\"boss@remote.test\"]\nbypassed_sender_domains = [\"*.partner.test\"]\nbypassed_recipients = [\"alice@example.test\"]\n";
    let e = spam_env(&format!("{cfg}{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let mail = |from: &str, to: &str, s: &str| message(from, to, s, "zorkblatt");
    let bypass = |m: String| hdr(&m, "X-MS-Exchange-Organization-Antispam-Report");
    // Bypassed sender, bypassed sender domain with subdomains.
    assert_eq!(send(addr, "boss@remote.test", "bob@example.test", &mail("boss@remote.test", "bob@example.test", "a")).await.0, 250);
    assert_eq!(send(addr, "x@mx.partner.test", "bob@example.test", &mail("x@mx.partner.test", "bob@example.test", "b")).await.0, 250);
    let got = in_inbox(&e, "bob@example.test").await;
    assert_eq!(bypass(got[0].clone()).as_deref(), Some("ContentFilterConfigBypassedSender"));
    assert_eq!(hdr(&got[0], "X-MS-Exchange-Organization-SCL").as_deref(), Some("-1"));
    assert_eq!(bypass(got[1].clone()).as_deref(), Some("ContentFilterConfigBypassedSender"));
    // Bypassed recipient: alice is exempt; to both of them, bob is refused and alice still gets it.
    assert_eq!(send(addr, "ext@remote.test", "alice@example.test", &mail("ext@remote.test", "alice@example.test", "c")).await.0, 250);
    assert_eq!(bypass(in_inbox(&e, "alice@example.test").await.remove(0)).as_deref(), Some("ContentFilterConfigBypassedRecipient"));
    let both = mail("ext@remote.test", "alice@example.test, bob@example.test", "d");
    let s = send_as(addr, "x.test", "ext@remote.test", &["alice@example.test", "bob@example.test"], &both).await;
    assert_eq!(s.end().0, 250, "partial rejection is accepted, bob's refusal is reported to the sender");
    // alice's copy carries SCL 9, so the Junk E-mail rule files it: bypassing the filter is not trusting the sender.
    assert_eq!((in_inbox(&e, "alice@example.test").await.len(), in_junk(&e, "alice@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (1, 1, 2));
    // Not bypassed at all: refused.
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &mail("ext@remote.test", "bob@example.test", "e")).await.0, 550);
}

#[tokio::test]
async fn content_filter_honours_the_per_recipient_safe_lists() {
    let dns = MockDns::start().await;
    sid_dns(&dns);
    let cfg = |sid: &str| format!("{}[antispam]\nenabled = true\n[antispam.sender_id]\n{sid}\n{CW}", dns.config());
    let e = env_with(&cfg("")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    set_junk_config(&e, "alice@example.test", json!({"TrustedSendersAndDomains": ["pass.test"]})).await;
    set_junk_config(&e, "bob@example.test", json!({"TrustedRecipientsAndDomains": ["list@remote.test"]})).await;
    let spam = |from: &str, to: &str, s: &str| message(from, to, s, "zorkblatt");
    // alice's safe sender list: her copy bypasses, bob has nothing: refused for him only.
    let m = spam("u@pass.test", "alice@example.test, bob@example.test", "a");
    let s = send_as(addr, "x.test", "u@pass.test", &["alice@example.test", "bob@example.test"], &m).await;
    assert_eq!(s.end().0, 250);
    assert_eq!((in_inbox(&e, "alice@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (1, 0));
    assert_eq!(hdr(&in_inbox(&e, "alice@example.test").await[0], "X-MS-Exchange-Organization-SCL").as_deref(), Some("9"), "the message was scored; only her copy bypasses");
    // bob's safe recipient list: a message addressed (To) to list@remote.test.
    let m = spam("u@pass.test", "list@remote.test", "b");
    assert_eq!(send(addr, "u@pass.test", "bob@example.test", &m).await.0, 250);
    assert_eq!(hdr(&in_inbox(&e, "bob@example.test").await[0], "X-MS-Exchange-Organization-Antispam-Report").as_deref(), Some("P2RecipientOnSafeRecipientsList"));
    // A failed Sender ID check voids the safe lists (the sender could be forged).
    set_junk_config(&e, "alice@example.test", json!({"TrustedSendersAndDomains": ["fail.test"]})).await;
    let m = spam("u@fail.test", "alice@example.test", "c");
    assert_eq!(send(addr, "u@fail.test", "alice@example.test", &m).await.0, 550);
}

// ------------------------------------------------------------------------------------------- Junk E-mail rule

#[tokio::test]
async fn junk_rule_moves_by_scl_blocked_and_trusted_lists() {
    // The agents are not installed here: the rule works on the lists alone, as the store driver's does.
    let e = env().await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    set_junk_config(&e, "bob@example.test", json!({"BlockedSendersAndDomains": ["spammer@remote.test", "spam.test"]})).await;
    assert_eq!(send(addr, "spammer@remote.test", "bob@example.test", &plain("spammer@remote.test", "a", "hi")).await.0, 250);
    assert_eq!(send(addr, "x@spam.test", "bob@example.test", &plain("x@spam.test", "b", "hi")).await.0, 250);
    assert_eq!(send(addr, "ok@remote.test", "bob@example.test", &plain("ok@remote.test", "c", "hi")).await.0, 250);
    assert_eq!((in_junk(&e, "bob@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (2, 1));
    // Rule disabled: the lists are not applied.
    set_junk_config(&e, "bob@example.test", json!({"Enabled": false, "BlockedSendersAndDomains": ["spammer@remote.test"]})).await;
    assert_eq!(send(addr, "spammer@remote.test", "bob@example.test", &plain("spammer@remote.test", "d", "hi")).await.0, 250);
    assert_eq!(in_inbox(&e, "bob@example.test").await.len(), 2);
    // Trusted lists only: everyone else is junk, trusted senders are not.
    set_junk_config(&e, "alice@example.test", json!({"TrustedListsOnly": true, "TrustedSendersAndDomains": ["friend.test"]})).await;
    let to_alice = |from: &str, s: &str| message(from, "alice@example.test", s, "hi");
    assert_eq!(send(addr, "a@friend.test", "alice@example.test", &to_alice("a@friend.test", "e")).await.0, 250);
    assert_eq!(send(addr, "a@stranger.test", "alice@example.test", &to_alice("a@stranger.test", "f")).await.0, 250);
    assert_eq!((in_inbox(&e, "alice@example.test").await.len(), in_junk(&e, "alice@example.test").await.len()), (1, 1));
}

#[tokio::test]
async fn junk_rule_threshold_is_the_organization_scl_junk_threshold() {
    let rules = "[antispam.content_filter]\nscl_reject_enabled = false\n";
    // SCL 9 against the default threshold 4: junk. With the threshold at 9 (greater than, not equal) it stays.
    let e = spam_env(&format!("{rules}{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "a", "zorkblatt")).await.0, 250);
    assert_eq!((in_junk(&e, "bob@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (1, 0));
    let e = env_with(&format!("{SPAM}scl_junk_threshold = 9\n{rules}{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    assert_eq!(send(addr, "ext@remote.test", "bob@example.test", &plain("ext@remote.test", "a", "zorkblatt")).await.0, 250);
    assert_eq!((in_junk(&e, "bob@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (0, 1));
    // A trusted sender is never junk, whatever the SCL; a good word gives SCL 0.
    let e = spam_env(&format!("{rules}{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    set_junk_config(&e, "bob@example.test", json!({"TrustedSendersAndDomains": ["friend.test"]})).await;
    assert_eq!(send(addr, "a@friend.test", "bob@example.test", &plain("a@friend.test", "b", "zorkblatt")).await.0, 250);
    assert_eq!(send(addr, "a@other.test", "bob@example.test", &plain("a@other.test", "c", "snorkelgood")).await.0, 250);
    assert_eq!((in_junk(&e, "bob@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (0, 2));
}

#[tokio::test]
async fn junk_rule_contacts_are_trusted_when_asked() {
    let rules = "[antispam.content_filter]\nscl_reject_enabled = false\n";
    let e = spam_env(&format!("{rules}{CW}{NO_SID}")).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    let bob = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap().id;
    let folder = e.state.store.folder_by_role(bob, FolderRole::Contacts).await.unwrap();
    let mut contact = ex_pim::Contact::default();
    contact.emails.insert("EmailAddress1".into(), "pal@remote.test".into());
    e.state
        .store
        .create_item(bob, folder.id, ex_store::NewItem { item_class: "IPM.Contact".into(), props: contact.to_props(), ..Default::default() })
        .await
        .unwrap();
    let spam = plain("pal@remote.test", "a", "zorkblatt");
    assert_eq!(send(addr, "pal@remote.test", "bob@example.test", &spam).await.0, 250);
    assert_eq!(in_junk(&e, "bob@example.test").await.len(), 1, "contacts are not trusted by default");
    set_junk_config(&e, "bob@example.test", json!({"ContactsTrusted": true})).await;
    assert_eq!(send(addr, "pal@remote.test", "bob@example.test", &plain("pal@remote.test", "b", "zorkblatt")).await.0, 250);
    assert_eq!((in_junk(&e, "bob@example.test").await.len(), in_inbox(&e, "bob@example.test").await.len()), (1, 1));
}
