//! The anti-phish policy: SPF, DKIM and DMARC of anonymous mail over real sockets, with a mock DNS server, messages signed here
//! and the cmdlets that an administrator uses.

use super::{antispam::{hdr, in_inbox, in_junk, set_junk_config}, *};
use crate::mockdns::MockDns;
use base64::Engine;
use mail_auth::{crypto::Ed25519Key, dkim::DkimSigner, headers::HeaderWriter};
use serde_json::json;

const BOB: &str = "bob@example.test";
const AR: &str = "Authentication-Results";
const SPF_OK: &str = "v=spf1 ip4:127.0.0.1 -all";
const SPF_NO: &str = "v=spf1 ip4:192.0.2.1 -all";

/// A server with an enabled anti-phish policy, its DNS and the signing key of every domain (selector `sel`).
struct Lab {
    e: Env,
    dns: MockDns,
    addr: SocketAddr,
    key: Vec<u8>,
}

fn shell_env(e: &Env) -> ex_directory::shell::Env {
    let c = &e.state.config;
    ex_directory::shell::Env {
        hostname: c.hostname.clone(),
        domains: c.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: c.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}

/// `Set-AntiPhishPolicy` with these parameters, separated by blanks.
async fn set_policy(e: &Env, line: &str) {
    let env = shell_env(e);
    let args: Vec<String> = ["Set-AntiPhishPolicy", "AntiPhish Default"].into_iter().chain(line.split(' ')).map(str::to_owned).collect();
    ex_directory::shell::run(&e.state.store, &env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap_or_else(|x| panic!("{line}: {x}"));
}

/// The three usual settings. `stamp`: check only; `enforce`: honor the policies with the default actions; `junk`: honor them,
/// but refuse nothing.
fn setting(name: &str) -> &'static str {
    match name {
        "stamp" => "-Enabled $true",
        "junk" => "-Enabled $true -HonorDmarcPolicy $true -DmarcRejectAction MoveToJmf",
        "enforce" => "-Enabled $true -HonorDmarcPolicy $true",
        other => panic!("{other}"),
    }
}

/// `action` as in [`setting`]; `extra` goes into the configuration file.
async fn lab(action: &str, extra: &str) -> Lab {
    let dns = MockDns::start().await;
    let e = env_with(&format!("{}{extra}", dns.config())).await;
    set_policy(&e, setting(action)).await;
    let addr = start(&e, Mode::Relay, Limits::default()).await;
    Lab { e, dns, addr, key: Ed25519Key::generate_pkcs8().unwrap() }
}

impl Lab {
    fn publish_key(&self, domain: &str) {
        let public = Ed25519Key::from_pkcs8_der(&self.key).unwrap().public_key();
        let p = base64::engine::general_purpose::STANDARD.encode(public);
        self.dns.txt(&format!("sel._domainkey.{domain}"), &format!("v=DKIM1; k=ed25519; p={p}"));
    }

    fn policy(&self, domain: &str, record: &str) {
        self.dns.txt(&format!("_dmarc.{domain}"), record);
    }

    /// `msg` with a signature of `domain` in front.
    fn sign(&self, domain: &str, msg: &str) -> String {
        let s = DkimSigner::from_key(Ed25519Key::from_pkcs8_der(&self.key).unwrap()).domain(domain).selector("sel").headers(["From", "To", "Subject"]);
        format!("{}{msg}", s.sign(msg.as_bytes()).unwrap().to_header())
    }

    async fn send(&self, mail_from: &str, msg: &str) -> (u16, String) {
        send(self.addr, mail_from, msg, false).await
    }

    /// The only message of Bob's Inbox.
    async fn stored(&self) -> String {
        let mut all = in_inbox(&self.e, BOB).await;
        assert_eq!(all.len(), 1, "one message in the Inbox");
        all.remove(0)
    }
}

async fn send(addr: SocketAddr, mail_from: &str, msg: &str, bdat: bool) -> (u16, String) {
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO helo.sender.test", 250).await;
    c.expect(&format!("MAIL FROM:<{mail_from}>"), 250).await;
    c.expect(&format!("RCPT TO:<{BOB}>"), 250).await;
    if bdat {
        // In two chunks, cut in the middle of a line.
        let (a, b) = msg.as_bytes().split_at(msg.len() / 2);
        c.raw(&[format!("BDAT {}\r\n", a.len()).as_bytes(), a].concat()).await;
        assert_eq!(c.reply().await.0, 250);
        c.raw(&[format!("BDAT {} LAST\r\n", b.len()).as_bytes(), b].concat()).await;
    } else {
        c.expect("DATA", 354).await;
        c.raw(format!("{}.\r\n", msg.replace("\r\n.", "\r\n..")).as_bytes()).await;
    }
    let (code, l) = c.reply().await;
    (code, l.join("\n"))
}

fn message(from: &str) -> String {
    format!("From: {from}\r\nTo: {BOB}\r\nSubject: hello\r\nMessage-ID: <m1@remote.test>\r\n\r\nfirst line\r\n.dotted line\r\n\r\nend  \r\n")
}

/// Whether the headers and the body of `msg` are in the stored message byte for byte (the server's own headers go around the
/// headers, some between them and the body).
fn holds(stored: &str, msg: &str) -> bool {
    let (head, body) = msg.split_once("\r\n\r\n").unwrap();
    stored.contains(&format!("{head}\r\n")) && stored.ends_with(&format!("\r\n\r\n{body}"))
}

/// The results of a stored message, unfolded.
fn results(m: &str) -> String {
    hdr(m, AR).expect("Authentication-Results")
}

// ------------------------------------------------------------------------------------------------- the results

#[tokio::test]
async fn dkim_alone_passes_over_data_and_bdat() {
    let l = lab("enforce", "").await;
    l.publish_key("bank.test");
    l.policy("bank.test", "v=DMARC1; p=reject");
    l.dns.txt("list.test", SPF_NO);
    // Dots at the start of a line, blanks at the end of one: what stuffing and rewriting would break.
    let msg = l.sign("bank.test", &message("Bank <news@bank.test>"));
    for bdat in [false, true] {
        let (code, text) = send(l.addr, "bounce@list.test", &msg, bdat).await;
        assert_eq!(code, 250, "{text}");
    }
    for m in in_inbox(&l.e, BOB).await {
        assert_eq!(
            results(&m),
            "mail.example.test; spf=fail (sender IP is 127.0.0.1) smtp.mailfrom=list.test; dkim=pass header.d=bank.test header.s=sel; dmarc=pass (p=reject) header.from=bank.test"
        );
        assert!(holds(&m, &msg), "nothing but whole headers was added");
        assert!(m.find("Received:").unwrap() < m.find(AR).unwrap(), "below the Received headers of this server");
        assert!(hdr(&m, "X-MS-Exchange-Organization-SCL").is_none(), "no SCL for mail that passes");
    }
}

#[tokio::test]
async fn spf_alone_passes_also_from_a_subdomain() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    l.dns.txt("bounce.bank.test", SPF_OK);
    assert_eq!(l.send("x@bounce.bank.test", &message("news@bank.test")).await.0, 250);
    assert_eq!(
        results(&l.stored().await),
        "mail.example.test; spf=pass (sender IP is 127.0.0.1) smtp.mailfrom=bounce.bank.test; dkim=none (message not signed); dmarc=pass (p=reject) header.from=bank.test"
    );
    // Strict alignment refuses the same.
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject; aspf=s");
    l.dns.txt("bounce.bank.test", SPF_OK);
    assert_eq!(l.send("x@bounce.bank.test", &message("news@bank.test")).await.0, 550);
}

#[tokio::test]
async fn the_null_sender_is_checked_by_its_helo_name() {
    let l = lab("enforce", "").await;
    l.policy("sender.test", "v=DMARC1; p=reject");
    l.dns.txt("helo.sender.test", SPF_OK);
    assert_eq!(l.send("", &message("mailer-daemon@sender.test")).await.0, 250);
    let r = results(&l.stored().await);
    assert!(r.contains("spf=pass (sender IP is 127.0.0.1) smtp.helo=helo.sender.test;") && r.contains("dmarc=pass"), "{r}");
}

#[tokio::test]
async fn no_record_is_no_verdict() {
    let l = lab("enforce", "").await;
    assert_eq!(l.send("a@remote.test", &message("a@remote.test")).await.0, 250);
    assert_eq!(
        results(&l.stored().await),
        "mail.example.test; spf=none (sender IP is 127.0.0.1) smtp.mailfrom=remote.test; dkim=none (message not signed); dmarc=none header.from=remote.test"
    );
}

// ------------------------------------------------------------------------------------------------- the actions

/// Sends mail that fails DMARC; returns the reply and whether it reached the Inbox and Junk Email.
async fn failing(l: &Lab) -> (u16, String, usize, usize) {
    l.dns.txt("evil.test", SPF_OK);
    let (code, text) = l.send("x@evil.test", &message("ceo@bank.test")).await;
    (code, text, in_inbox(&l.e, BOB).await.len(), in_junk(&l.e, BOB).await.len())
}

#[tokio::test]
async fn each_action_with_each_policy() {
    for spam in ["", "[antispam]\nenabled = true\n[antispam.sender_id]\nenabled = false\n"] {
        for (action, policy, want) in [
            ("stamp", "none", (250, 1, 0)),
            ("stamp", "quarantine", (250, 1, 0)),
            ("stamp", "reject", (250, 1, 0)),
            ("junk", "none", (250, 1, 0)),
            ("junk", "quarantine", (250, 0, 1)),
            ("junk", "reject", (250, 0, 1)),
            ("enforce", "none", (250, 1, 0)),
            ("enforce", "quarantine", (250, 0, 1)),
            ("enforce", "reject", (550, 0, 0)),
        ] {
            let l = lab(action, spam).await;
            l.policy("bank.test", &format!("v=DMARC1; p={policy}"));
            let (code, text, inbox, junk) = failing(&l).await;
            assert_eq!((code, inbox, junk), want, "{action} {policy} {spam:?}: {text}");
            if code == 550 {
                assert_eq!(text, "5.7.1 Unauthenticated email from bank.test is not accepted due to the domain's DMARC policy");
                continue;
            }
            let m = [in_inbox(&l.e, BOB).await, in_junk(&l.e, BOB).await].concat().remove(0);
            assert!(results(&m).ends_with(&format!("dmarc=fail (p={policy}) header.from=bank.test")), "{m}");
            let scl = hdr(&m, "X-MS-Exchange-Organization-SCL");
            let expected = if junk == 1 { Some("5") } else if spam.is_empty() { None } else { Some("0") };
            assert_eq!(scl.as_deref(), expected, "{action} {policy} {spam:?}");
        }
    }
}

#[tokio::test]
async fn the_subdomain_policy_and_the_test_flag_apply() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject; sp=none");
    assert_eq!(l.send("x@evil.test", &message("a@news.bank.test")).await.0, 250);
    assert!(results(&l.stored().await).ends_with("dmarc=fail (p=none) header.from=news.bank.test"));
    // `t=y` asks for the next weaker policy.
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject; t=y");
    assert_eq!(failing(&l).await.0, 250);
    assert_eq!(in_junk(&l.e, BOB).await.len(), 1);
}

#[tokio::test]
async fn junk_follows_the_mailbox_settings_and_the_threshold() {
    for (config, junk) in [
        (json!({"TrustedSendersAndDomains": ["ceo@bank.test"]}), 0),
        (json!({"TrustedSendersAndDomains": ["bank.test"]}), 0),
        (json!({"Enabled": false}), 0),
        (json!({"TrustedSendersAndDomains": ["other@bank.test"]}), 1),
    ] {
        let l = lab("junk", "").await;
        l.policy("bank.test", "v=DMARC1; p=quarantine");
        set_junk_config(&l.e, BOB, config.clone()).await;
        assert_eq!(failing(&l).await.3, junk, "{config}");
    }
    let l = lab("junk", "[antispam]\nscl_junk_threshold = 7\n").await;
    l.policy("bank.test", "v=DMARC1; p=quarantine");
    assert_eq!(failing(&l).await.3, 1);
    assert_eq!(hdr(&in_junk(&l.e, BOB).await[0], "X-MS-Exchange-Organization-SCL").as_deref(), Some("8"));
}

#[tokio::test]
async fn an_scl_of_the_agents_is_not_lowered() {
    let words = "[antispam]\nenabled = true\n[antispam.sender_id]\nenabled = false\n[antispam.content_filter]\nscl_reject_enabled = false\n[[antispam.content_filter.phrases]]\nphrase = \"dotted\"\ninfluence = \"BadWord\"\n";
    let l = lab("junk", words).await;
    l.policy("bank.test", "v=DMARC1; p=quarantine");
    assert_eq!(failing(&l).await.3, 1);
    let m = &in_junk(&l.e, BOB).await[0];
    assert_eq!(mime::header_values(m.as_bytes(), "X-MS-Exchange-Organization-SCL"), ["9"]);
}

#[tokio::test]
async fn an_address_on_the_ip_allow_list_is_only_stamped() {
    let allow = "[antispam]\nenabled = true\n[[antispam.ip_allow_list.entries]]\nip_address = \"127.0.0.1\"\n";
    let l = lab("enforce", allow).await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    let (code, _, inbox, _) = failing(&l).await;
    assert_eq!((code, inbox), (250, 1));
    let m = l.stored().await;
    assert!(results(&m).contains("dmarc=fail (p=reject)"));
    assert_eq!(hdr(&m, "X-MS-Exchange-Organization-SCL").as_deref(), Some("-1"));
    // The list belongs to the agents: it counts only when they are installed.
    let l = lab("enforce", &allow.replace("true", "false")).await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    assert_eq!(failing(&l).await.0, 550);
}

// ------------------------------------------------------------------------------------------------- the settings

const ALICE: &str = "alice@example.test";

/// How many messages are in Bob's Inbox and in his Junk Email.
async fn places(e: &Env) -> [usize; 2] {
    [in_inbox(e, BOB).await.len(), in_junk(e, BOB).await.len()]
}

/// Every combination of the settings with every policy and result, set one after the other on a server that runs.
#[tokio::test]
async fn every_setting_with_every_policy_and_result() {
    for agents in ["", "[antispam]\nenabled = true\n[antispam.sender_id]\nenabled = false\n"] {
        let l = lab("stamp", agents).await;
        l.dns.txt("evil.test", SPF_OK);
        for p in ["none", "quarantine", "reject"] {
            for (domain, spf) in [(format!("pass.{p}.test"), Some(SPF_OK)), (format!("fail.{p}.test"), Some(SPF_NO)), (format!("temperror.{p}.test"), None)] {
                l.policy(&domain, &format!("v=DMARC1; p={p}"));
                match spf {
                    Some(record) => l.dns.txt(&domain, record),
                    None => l.dns.break_name(&domain),
                }
            }
        }
        let mut n = 0;
        for honor in [true, false] {
            for reject in ["MoveToJmf", "Reject"] {
                set_policy(&l.e, &format!("-HonorDmarcPolicy ${honor} -DmarcQuarantineAction MoveToJmf -DmarcRejectAction {reject}")).await;
                for p in ["none", "quarantine", "reject"] {
                    for result in ["pass", "fail", "temperror"] {
                        let acts = honor && result != "pass";
                        let (code, place) = match p {
                            "reject" if acts && reject == "Reject" => (if result == "fail" { 550 } else { 451 }, None),
                            "quarantine" | "reject" if acts => (250, Some(1)),
                            _ => (250, Some(0)),
                        };
                        let case = format!("{agents:?} honor {honor} {reject}: p={p} {result}");
                        n += 1;
                        let from = format!("ceo@{result}.{p}.test");
                        let mut want = places(&l.e).await;
                        let (got, text) = l.send(&from, &message(&from).replace("<m1@", &format!("<m{n}@"))).await;
                        assert_eq!(got, code, "{case}: {text}");
                        if let Some(i) = place {
                            want[i] += 1;
                        }
                        assert_eq!(places(&l.e).await, want, "{case}");
                        let stored = match place {
                            Some(0) => in_inbox(&l.e, BOB).await,
                            Some(_) => in_junk(&l.e, BOB).await,
                            None => continue,
                        };
                        let m = stored.iter().find(|m| m.contains(&format!("<m{n}@"))).unwrap();
                        assert!(results(m).ends_with(&format!("dmarc={result} (p={p}) header.from={result}.{p}.test")), "{case}: {m}");
                    }
                }
            }
        }
    }
}

/// `exmail Set-AntiPhishPolicy` beside the running server.
#[tokio::test]
async fn a_change_of_another_process_is_seen_within_seconds() {
    let l = lab("stamp", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    let mut server = l.e.state.clone();
    server.store = Store::open(l.e._dir.path()).await.unwrap();
    let running = Env { state: server, _dir: tempfile::tempdir().unwrap() };
    let addr = start(&running, Mode::Relay, Limits::default()).await;
    let task = tokio::spawn(crate::email_auth::follow_policy(running.state.store.clone()));
    assert_eq!(send(addr, "x@evil.test", &message("ceo@bank.test"), false).await.0, 250);
    for (line, code) in [("-HonorDmarcPolicy $true", 550), ("-Enabled $false", 250)] {
        set_policy(&l.e, line).await;
        let changed = std::time::Instant::now();
        while send(addr, "x@evil.test", &message("ceo@bank.test"), false).await.0 != code {
            assert!(changed.elapsed() < Duration::from_secs(8), "{line} not seen");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    task.abort();
}

/// The policy is read once for a message: one that is being checked while the administrator changes it is treated by the old
/// one in everything.
#[tokio::test]
async fn a_change_does_not_reach_a_message_under_way() {
    for (before, after, code) in [(setting("enforce"), "-Enabled $false", 550), (setting("stamp"), "-HonorDmarcPolicy $true", 250)] {
        let l = lab("stamp", "").await;
        set_policy(&l.e, before).await;
        l.policy("bank.test", "v=DMARC1; p=reject");
        // The SPF check waits for this one.
        l.dns.silence("evil.test");
        let (addr, msg) = (l.addr, message("ceo@bank.test"));
        let sent = tokio::spawn(async move { send(addr, "x@evil.test", &msg, false).await });
        wait_for("the check to start", || l.dns.query_count("evil.test") > 0).await;
        set_policy(&l.e, after).await;
        assert!(!sent.is_finished());
        assert_eq!(sent.await.unwrap().0, code, "{after}");
        if code == 250 {
            assert!(results(&l.stored().await).ends_with("dmarc=fail (p=reject) header.from=bank.test"));
        }
    }
}

/// A record that cannot be read: the last known policy stays. A server that never knew one takes no message from outside, as
/// nobody can say whether it was to be checked; the sender's server keeps it. Users go on sending, but the results in this
/// server's name are removed.
#[tokio::test]
async fn a_policy_that_cannot_be_read_does_not_switch_the_checks_off() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    l.e.state.store.set_dir_meta(ex_store::antiphish::KEY, Some("{damaged")).await.unwrap();
    assert!(l.e.state.store.refresh_anti_phish_policy().await.is_err());
    assert_eq!(l.send("x@evil.test", &message("ceo@bank.test")).await.0, 550);
    let mut state = l.e.state.clone();
    state.store = Store::open(l.e._dir.path()).await.unwrap();
    let restarted = Env { state, _dir: tempfile::tempdir().unwrap() };
    let addr = start(&restarted, Mode::Relay, Limits::default()).await;
    let (code, text) = send(addr, "a@remote.test", &message("a@remote.test"), false).await;
    assert_eq!((code, text.as_str()), (451, "4.3.0 Temporary server error. Please try again later."));
    let alice = l.e.state.store.account_by_address(ALICE).await.unwrap().unwrap();
    let mail = format!("{AR}: mail.example.test; dmarc=pass\r\n{AR}: mx.remote.test; dkim=pass\r\nFrom: {ALICE}\r\nTo: {BOB}\r\nSubject: s\r\n\r\nhi\r\n");
    let sent = String::from_utf8(delivery::submit(&restarted.state, &alice, mail.as_bytes(), &[]).await.unwrap()).unwrap();
    assert!(!sent.contains("dmarc=pass"), "Sent Items: {sent}");
    let mut c = Client::submission_session(start(&restarted, Mode::Submission, Limits::default()).await, ALICE).await;
    c.expect(&format!("MAIL FROM:<{ALICE}>"), 250).await;
    c.expect(&format!("RCPT TO:<{BOB}>"), 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("{mail}.\r\n").as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
    let stored = in_inbox(&restarted, BOB).await;
    assert_eq!(stored.len(), 2);
    for m in stored {
        assert!(!m.contains("dmarc=pass") && m.contains("mx.remote.test; dkim=pass"), "{m}");
    }
    // The cmdlet puts it right without a restart.
    set_policy(&restarted, "-Enabled $true").await;
    assert_eq!(send(addr, "a@remote.test", &message("a@remote.test"), false).await.0, 250);
}

/// The poll every few seconds says a thing once.
#[tokio::test]
async fn a_damaged_record_is_logged_once() {
    let l = lab("enforce", "").await;
    let store = &l.e.state.store;
    let mut told = None;
    let good = store.dir_meta(ex_store::antiphish::KEY).await.unwrap().unwrap();
    assert_eq!(crate::email_auth::refresh_policy(store, &mut told).await, None);
    for damaged in ["{damaged", "{\"enabled\":true}"] {
        store.set_dir_meta(ex_store::antiphish::KEY, Some(damaged)).await.unwrap();
        let text = crate::email_auth::refresh_policy(store, &mut told).await.unwrap().unwrap_err();
        assert!(text.contains("after a restart this server accepts no mail from outside until") && text.contains("Set-AntiPhishPolicy"), "{text}");
        for _ in 0..3 {
            assert_eq!(crate::email_auth::refresh_policy(store, &mut told).await, None);
        }
    }
    // A server that started with it has no last known policy.
    let started = Store::open(l.e._dir.path()).await.unwrap();
    let text = crate::email_auth::refresh_policy(&started, &mut None).await.unwrap().unwrap_err();
    assert!(text.contains("This server accepts no mail from outside until"), "{text}");
    store.set_dir_meta(ex_store::antiphish::KEY, Some(&good)).await.unwrap();
    assert!(crate::email_auth::refresh_policy(store, &mut told).await.unwrap().is_ok());
    assert_eq!(crate::email_auth::refresh_policy(store, &mut told).await, None);
}

/// Strangers decide how many messages are put off, so the log counts them.
#[test]
fn the_log_has_one_line_a_minute_about_messages_put_off() {
    let (log, start) = (crate::email_auth::PutOff::new(), std::time::Instant::now());
    let at = |s: u64| log.put_off(start + Duration::from_secs(s));
    assert!(at(0).unwrap().contains("not known: 1."));
    for s in [0, 1, 30, 59] {
        assert_eq!(at(s), None);
    }
    let text = at(60).unwrap();
    assert!(text.contains("not known: 5.") && text.len() < 160, "{text}");
    assert_eq!(at(119), None);
    assert!(at(500).unwrap().contains("not known: 2."));
}

// ------------------------------------------------------------------------------------------------- reports to the sender

/// The envelope sender of the messages below.
const VICTIM: &str = "victim@remote.test";

const AGENTS: &str = "[antispam]\nenabled = true\n[antispam.sender_id]\nenabled = false\n[[antispam.content_filter.phrases]]\nphrase = \"zorkblatt\"\ninfluence = \"BadWord\"\n[antispam.content_filter]\n";

async fn cmd(e: &Env, line: &[&str]) {
    let env = shell_env(e);
    let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    ex_directory::shell::run(&e.state.store, &env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap_or_else(|x| panic!("{line:?}: {x}"));
}

/// Something that makes this server report to the envelope sender.
#[derive(Default)]
struct Trouble<'a> {
    /// For the configuration file.
    extra: &'a str,
    cmds: &'a [&'a [&'a str]],
    /// The `RCPT TO` arguments.
    to: &'a [&'a str],
    /// The recipient that fails. None: the message arrives.
    fails: Option<&'a str>,
}

/// Sends a message that fails DMARC and goes to Junk Email, one that does not fail, and one that fails but whose envelope sender
/// SPF has proven. `then` runs after each. The sender of the first gets no report, those of the others get one; the tracking log
/// has the failed recipient every time.
async fn only_a_forged_sender_gets_no_report(t: Trouble<'_>, then: impl AsyncFn(&Lab)) {
    for (from, spf, reports) in [("ceo@bank.test", SPF_NO, 0), ("ceo@other.test", SPF_NO, 1), ("ceo@bank.test", SPF_OK, 1)] {
        let case = format!("{from}, {spf}");
        let l = lab("junk", t.extra).await;
        l.policy("bank.test", "v=DMARC1; p=quarantine");
        l.dns.txt("remote.test", spf);
        l.e.state.store.create_account("carol@example.test", "Carol", None).await.unwrap();
        l.e.state.store.create_contact("far@gone.test", "Far").await.unwrap();
        for line in t.cmds {
            cmd(&l.e, line).await;
        }
        let mut c = Client::connect(l.addr).await;
        c.reply().await;
        c.expect("EHLO helo.sender.test", 250).await;
        c.expect(&format!("MAIL FROM:<{VICTIM}>"), 250).await;
        for to in t.to {
            c.expect(&format!("RCPT TO:{to}"), 250).await;
        }
        c.expect("DATA", 354).await;
        c.raw(format!("From: {from}\r\nTo: {BOB}\r\nSubject: s\r\nMessage-ID: <m@remote.test>\r\n\r\nzorkblatt {}\r\n.\r\n", "x\r\n".repeat(1000)).as_bytes()).await;
        assert_eq!(c.reply().await.0, 250, "{case}");
        then(&l).await;
        let events = tracking::events(&l.e);
        let sent = events.iter().filter(|x| x.event_id == "DSN" && x.recipients == [VICTIM]).count();
        assert_eq!(sent, reports, "{case}: reports to {VICTIM}");
        let failed: Vec<_> = events.iter().filter(|x| x.event_id == "FAIL" && x.recipients != [VICTIM]).flat_map(|x| x.recipients.clone()).collect();
        assert_eq!(failed, t.fails.map(str::to_owned).into_iter().collect::<Vec<_>>(), "{case}");
    }
}

async fn nothing(_: &Lab) {}

/// Runs the queue until the message to `gone.test` has left it: nobody knows a way there.
async fn queue_gives_up(l: &Lab) {
    let w = tokio::spawn(run_queue_with(l.e.state.clone(), fast_opts(&[])));
    wait_for("the failure", || tracking::events(&l.e).iter().any(|x| x.event_id == "FAIL")).await;
    wait_for("the queue to be empty", || queue_files(&l.e, "json") == 0).await;
    w.abort();
}

#[tokio::test]
async fn no_report_about_a_recipient_the_content_filter_refused() {
    let extra = format!("{AGENTS}bypassed_recipients = [\"bob@example.test\"]\n");
    only_a_forged_sender_gets_no_report(Trouble { extra: &extra, to: &["<bob@example.test>", "<alice@example.test>"], fails: Some(ALICE), ..Default::default() }, async |l: &Lab| {
        assert_eq!(places(&l.e).await, [0, 1]);
    })
    .await;
}

async fn fill(l: &Lab, address: &str) {
    let store = &l.e.state.store;
    let id = store.account_by_address(address).await.unwrap().unwrap().id;
    store.set_attr(id, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    store.set_attr(id, "quota.prohibit_send_receive", "100", ex_store::Source::Local).await.unwrap();
    let inbox = store.folder_by_role(id, FolderRole::Inbox).await.unwrap().id;
    store.append_message(id, inbox, format!("Subject: big\r\n\r\n{}\r\n", "x".repeat(500)).as_bytes(), ex_store::Flags::default(), &[], None).await.unwrap();
}

/// The mailboxes are full before the message comes, so this one sends by itself.
#[tokio::test]
async fn no_report_about_a_full_mailbox_or_quarantine() {
    let quarantine = format!("{AGENTS}scl_reject_enabled = false\nscl_quarantine_enabled = true\nscl_quarantine_threshold = 9\nquarantine_mailbox = \"alice@example.test\"\n");
    for (extra, full) in [("", BOB), (quarantine.as_str(), ALICE)] {
        for (from, spf, reports) in [("ceo@bank.test", SPF_NO, 0), ("ceo@other.test", SPF_NO, 1), ("ceo@bank.test", SPF_OK, 1)] {
            let l = lab("junk", extra).await;
            l.policy("bank.test", "v=DMARC1; p=quarantine");
            l.dns.txt("remote.test", spf);
            fill(&l, full).await;
            assert_eq!(l.send(VICTIM, &message(from).replace("first line", "zorkblatt")).await.0, 250);
            let events = tracking::events(&l.e);
            assert_eq!(events.iter().filter(|x| x.event_id == "DSN" && x.recipients == [VICTIM]).count(), reports, "{full} {from} {spf}");
            let failed: Vec<_> = events.iter().filter(|x| x.event_id == "FAIL").map(|x| x.recipients.clone()).collect();
            assert_eq!(failed, [[full.to_owned()]], "{from} {spf}");
        }
    }
}

#[tokio::test]
async fn no_report_about_a_delivery_restriction() {
    let cmds: &[&[&str]] = &[&["Set-Mailbox", "bob", "-AcceptMessagesOnlyFromSendersOrMembers", "carol@example.test"]];
    only_a_forged_sender_gets_no_report(Trouble { cmds, to: &["<bob@example.test>"], fails: Some(BOB), ..Default::default() }, nothing).await;
}

#[tokio::test]
async fn no_report_about_a_size_limit() {
    let mailbox: &[&[&str]] = &[&["Set-Mailbox", "bob", "-MaxReceiveSize", "1KB"]];
    let organization: &[&[&str]] = &[&["Set-TransportConfig", "-MaxReceiveSize", "1KB"]];
    for cmds in [mailbox, organization] {
        only_a_forged_sender_gets_no_report(Trouble { cmds, to: &["<bob@example.test>"], fails: Some(BOB), ..Default::default() }, nothing).await;
    }
}

#[tokio::test]
async fn no_report_about_a_transport_rule() {
    let cmds: &[&[&str]] = &[&["New-TransportRule", "R", "-SubjectContainsWords", "s", "-RejectMessageReasonText", "no"]];
    only_a_forged_sender_gets_no_report(Trouble { cmds, to: &["<bob@example.test>"], fails: Some(BOB), ..Default::default() }, nothing).await;
}

/// Delivered, and the sender asked to be told.
#[tokio::test]
async fn no_report_about_a_success() {
    only_a_forged_sender_gets_no_report(Trouble { to: &["<bob@example.test> NOTIFY=SUCCESS"], ..Default::default() }, async |l: &Lab| {
        assert_eq!(places(&l.e).await.iter().sum::<usize>(), 1);
    })
    .await;
}

/// The copy for the target of a forwarding, of a transport rule and of a forwarding after that rule fails in the queue later.
/// What the queue knows is on the disk, so a restart changes nothing.
#[tokio::test]
async fn no_report_about_a_copy_that_fails_later() {
    let forwarding: &[&str] = &["Set-Mailbox", "bob", "-ForwardingAddress", "far@gone.test"];
    let redirect: &[&str] = &["New-TransportRule", "R", "-SubjectContainsWords", "s", "-RedirectMessageTo", "far@gone.test"];
    let to_carol: &[&str] = &["New-TransportRule", "R", "-SubjectContainsWords", "s", "-RedirectMessageTo", "bob@example.test"];
    for (cmds, to) in [(&[forwarding][..], "<bob@example.test>"), (&[redirect][..], "<bob@example.test>"), (&[to_carol, forwarding][..], "<carol@example.test> NOTIFY=FAILURE,DELAY")] {
        only_a_forged_sender_gets_no_report(Trouble { cmds, to: &[to], fails: Some("far@gone.test"), ..Default::default() }, queue_gives_up).await;
    }
}

/// The report that a message is late.
#[tokio::test]
async fn no_report_about_a_delay() {
    let cmds: &[&[&str]] = &[&["Set-Mailbox", "bob", "-ForwardingAddress", "far@gone.test"]];
    only_a_forged_sender_gets_no_report(Trouble { cmds, to: &["<bob@example.test>"], ..Default::default() }, async |l: &Lab| {
        let dead = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let mut o = fast_opts(&[("gone.test", dead), ("remote.test", dead)]);
        o.delay_after = Duration::ZERO;
        let w = tokio::spawn(run_queue_with(l.e.state.clone(), o));
        let far = || {
            let all = std::fs::read_dir(queue::queue_dir(&l.e.state)).unwrap().filter_map(Result::ok).filter(|f| f.path().extension().is_some_and(|x| x == "json"));
            all.filter_map(|f| serde_json::from_slice::<queue::Entry>(&std::fs::read(f.path()).ok()?).ok()).any(|e| e.domain == "gone.test" && e.attempts >= 2 && e.delay_sent)
        };
        wait_for("two attempts", far).await;
        w.abort();
    })
    .await;
}

const MODERATED: &[&str] = &["Set-Mailbox", "bob", "-ModerationEnabled", "$true", "-ModeratedBy", "carol@example.test"];

async fn carol_votes(l: &Lab, button: &str) {
    let held = crate::moderation::load_all(&l.e.state).remove(0);
    let raw = format!("From: carol@example.test\r\nTo: {}\r\nSubject: {button}\r\n\r\n\r\n", crate::moderation::arbitration_address(&l.e.state));
    let forwarding = delivery::Forwarding { vote: Some(delivery::Vote { response: button.into(), report_tag: held.correlation }), ..Default::default() };
    let carol = l.e.state.store.account_by_address("carol@example.test").await.unwrap().unwrap();
    delivery::submit_with_history(&l.e.state, &carol, raw.as_bytes(), &[], vec![], forwarding).await.unwrap();
}

/// A moderator approves the message, and it cannot be delivered then.
#[tokio::test]
async fn no_report_about_a_message_a_moderator_released() {
    only_a_forged_sender_gets_no_report(Trouble { cmds: &[MODERATED], to: &["<bob@example.test>"], fails: Some(BOB), ..Default::default() }, async |l: &Lab| {
        fill(l, BOB).await;
        carol_votes(l, "Approve").await;
    })
    .await;
}

/// A moderator rejects the message or lets it expire. The notices about that are ordinary messages to the sender.
#[tokio::test]
async fn no_notice_about_a_moderators_decision() {
    for rejects in [true, false] {
        for (from, notices) in [("ceo@bank.test", 0), ("ceo@other.test", 1)] {
            let l = lab("junk", "").await;
            l.policy("bank.test", "v=DMARC1; p=quarantine");
            l.e.state.store.create_account("carol@example.test", "Carol", None).await.unwrap();
            cmd(&l.e, MODERATED).await;
            assert_eq!(l.send(VICTIM, &message(from)).await.0, 250);
            if rejects {
                carol_votes(&l, "Reject").await;
            } else {
                crate::moderation::expire_due(&l.e.state, chrono::Utc::now().timestamp() + 30 * 86_400).await;
            }
            assert_eq!(queue_files(&l.e, "json"), notices, "{from}, rejected {rejects}: notices to {VICTIM}");
            let failed = tracking::events(&l.e).iter().filter(|x| x.event_id == "FAIL" && x.recipients == [BOB]).count();
            assert_eq!(failed, 1 - notices, "{from}, rejected {rejects}");
        }
    }
}

// ------------------------------------------------------------------------------------------------- signatures

#[tokio::test]
async fn a_valid_signature_of_another_domain_does_not_help() {
    let l = lab("enforce", "").await;
    l.publish_key("evil.test");
    l.policy("bank.test", "v=DMARC1; p=reject");
    let msg = l.sign("evil.test", &message("ceo@bank.test"));
    assert_eq!(l.send("x@evil.test", &msg).await.0, 550);
    let l2 = lab("stamp", "").await;
    l2.policy("bank.test", "v=DMARC1; p=reject");
    let msg = l2.sign("evil.test", &message("ceo@bank.test"));
    l2.publish_key("evil.test");
    l2.send("x@evil.test", &msg).await;
    let r = results(&l2.stored().await);
    assert!(r.contains("dkim=pass header.d=evil.test header.s=sel; dmarc=fail (p=reject)"), "{r}");
}

#[tokio::test]
async fn changed_messages_fail_dkim() {
    for (from, to, why) in [
        ("first line", "other line", "fail (body hash did not verify)"),
        ("Subject: hello", "Subject: other", "fail (signature did not verify)"),
        ("s=sel", "s=gone", "permerror (no key for signature)"),
    ] {
        let l = lab("stamp", "").await;
        l.publish_key("bank.test");
        l.policy("bank.test", "v=DMARC1; p=reject");
        let msg = l.sign("bank.test", &message("news@bank.test")).replacen(from, to, 1);
        l.send("x@evil.test", &msg).await;
        let r = results(&l.stored().await);
        assert!(r.contains(&format!("dkim={why} header.d=bank.test")) && r.contains("dmarc=fail (p=reject)"), "{r}");
    }
}

#[tokio::test]
async fn one_good_signature_among_several_is_enough() {
    let l = lab("enforce", "").await;
    l.publish_key("bank.test");
    l.policy("bank.test", "v=DMARC1; p=reject");
    let good = l.sign("bank.test", &message("news@bank.test"));
    let msg = format!("DKIM-Signature: nonsense\r\n{}", good.replacen("DKIM-Signature:", &format!("DKIM-Signature: v=1; a=rsa-sha256; d=gone.test; s=x; h=from; bh={0}; b={0}\r\nDKIM-Signature:", "AAAA"), 1));
    assert_eq!(l.send("x@evil.test", &msg).await.0, 250);
    let r = results(&l.stored().await);
    assert!(r.contains("dkim=pass header.d=bank.test") && r.contains("header.d=gone.test"), "{r}");
}

// ------------------------------------------------------------------------------------------------- DNS failures

const DEFERRED: &str = "4.7.1 The DMARC policy of bank.test cannot be checked now because of a temporary DNS failure, try again later";

/// Neither the domain nor a parent has a policy that can be read, so it is not known whether anything is asked for.
#[tokio::test]
async fn mail_is_delivered_when_the_policy_itself_cannot_be_read() {
    for action in ["junk", "enforce"] {
        let l = lab(action, "").await;
        l.dns.break_name("_dmarc.bank.test");
        assert_eq!(l.send("ceo@bank.test", &message("ceo@bank.test")).await.0, 250);
        let r = results(&l.stored().await);
        assert!(r.ends_with("dmarc=temperror header.from=bank.test"), "{r}");
    }
}

/// Forges `ceo@dead.bank.test`, whose own policy record cannot be read, for each action and policy of `bank.test`.
async fn forge_from_a_dead_subdomain(silent: bool, cases: &[(&str, &str, (u16, usize, usize))]) {
    for &(action, policy, want) in cases {
        let l = lab(action, "").await;
        l.policy("bank.test", &format!("v=DMARC1; {policy}"));
        l.dns.txt("evil.test", SPF_OK);
        match silent {
            true => l.dns.silence("_dmarc.dead.bank.test"),
            false => l.dns.break_name("_dmarc.dead.bank.test"),
        }
        let started = std::time::Instant::now();
        let (code, text) = l.send("x@evil.test", &message("ceo@dead.bank.test")).await;
        let (inbox, junk) = (in_inbox(&l.e, BOB).await, in_junk(&l.e, BOB).await);
        assert_eq!((code, inbox.len(), junk.len()), want, "{action} {policy}: {text}");
        assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
        match [inbox, junk].concat().first() {
            Some(m) => assert!(results(m).contains("dmarc=temperror (p=") && results(m).ends_with("header.from=dead.bank.test"), "{m}"),
            None => assert_eq!(text, DEFERRED.replace("bank.test", "dead.bank.test")),
        }
    }
}

/// The sender picks the author, and so a subdomain whose zone is out of order: the policy it inherits applies.
#[tokio::test]
async fn a_broken_subdomain_does_not_lift_the_policy_of_its_parent() {
    let cases = [
        ("enforce", "p=reject", (451, 0, 0)),
        ("junk", "p=reject", (250, 0, 1)),
        ("stamp", "p=reject", (250, 1, 0)),
        ("enforce", "p=none; sp=quarantine", (250, 0, 1)),
        ("enforce", "p=reject; sp=none", (250, 1, 0)),
        ("enforce", "p=reject; t=y", (250, 0, 1)),
        // The name has no address either, it does not exist: `np=`.
        ("enforce", "p=reject; sp=none; np=reject", (451, 0, 0)),
    ];
    forge_from_a_dead_subdomain(false, &cases).await;
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject; sp=none; np=reject");
    l.dns.a("dead.bank.test", "192.0.2.1");
    l.dns.break_name("_dmarc.dead.bank.test");
    assert_eq!(l.send("x@evil.test", &message("ceo@dead.bank.test")).await.0, 250, "it exists: `sp=`");
}

#[tokio::test]
async fn a_silent_subdomain_does_not_lift_the_policy_of_its_parent() {
    forge_from_a_dead_subdomain(true, &[("enforce", "p=reject", (451, 0, 0)), ("enforce", "p=reject; sp=none", (250, 1, 0))]).await;
}

/// The organizational domain decides, whatever name on the way does not answer. A record of the author's own that was read
/// is not lost to a failure further up.
#[tokio::test]
async fn any_name_on_the_way_may_fail() {
    for (author, broken, records, code) in [
        ("a.dead.bank.test", "dead.bank.test", &[("bank.test", "p=reject")][..], 451),
        ("dead.mid.bank.test", "dead.mid.bank.test", &[("bank.test", "p=reject"), ("mid.bank.test", "p=none")], 451),
        ("bank.test", "test", &[("bank.test", "p=reject")], 451),
        // Public suffixes: the registry's policy is for organizations without one, and that is known only of the first.
        ("dead.bank.co.test", "dead.bank.co.test", &[("co.test", "p=reject; psd=y")], 451),
        ("bank.co.test", "bank.co.test", &[("co.test", "p=reject; psd=y")], 250),
        ("dead.bank.co.test", "bank.co.test", &[("co.test", "p=reject; psd=y")], 250),
        ("bank.test", "bank.test", &[("test", "p=reject")], 250),
        // A top-level domain may be a registry with a policy too.
        ("dead.bank.test", "dead.bank.test", &[("test", "p=reject; psd=y")], 451),
        ("bank.test", "bank.test", &[("test", "p=reject; psd=y")], 250),
        // What was read below a suffix is not lost with the organization's record: the author's own, an organization's.
        ("a.bank.co.test", "bank.co.test", &[("a.bank.co.test", "p=reject"), ("co.test", "p=none; psd=y")], 451),
        ("dead.unit.bank.co.test", "dead.unit.bank.co.test", &[("unit.bank.co.test", "p=reject; psd=n"), ("co.test", "p=none; psd=y")], 451),
        // Nothing to be found.
        ("dead.bank.test", "dead.bank.test", &[], 250),
        ("dead.bank.test", "dead.bank.test", &[("other.test", "p=reject")], 250),
    ] {
        let l = lab("enforce", "").await;
        l.dns.txt("evil.test", SPF_OK);
        l.dns.break_name(&format!("_dmarc.{broken}"));
        for (name, policy) in records {
            l.policy(name, &format!("v=DMARC1; {policy}"));
        }
        let (got, text) = l.send("x@evil.test", &message(&format!("ceo@{author}"))).await;
        assert_eq!(got, code, "{author} {broken} {records:?}: {text}");
    }
    // Nor when both the subdomain and its parent are out of reach.
    let l = lab("enforce", "").await;
    l.dns.break_name("_dmarc.dead.bank.test");
    l.dns.silence("_dmarc.bank.test");
    assert_eq!(l.send("x@evil.test", &message("ceo@dead.bank.test")).await.0, 250);
    assert!(results(&l.stored().await).ends_with("dmarc=temperror header.from=dead.bank.test"));
}

/// `np=` is for names that do not exist. Whether this one does is asked in the same zone that does not answer.
#[tokio::test]
async fn a_silent_zone_does_not_lift_the_policy_by_its_address_lookup() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject; np=none");
    l.dns.silence("dead.bank.test");
    l.dns.silence("_dmarc.dead.bank.test");
    let started = std::time::Instant::now();
    assert_eq!(l.send("x@evil.test", &message("ceo@dead.bank.test")).await.0, 451, "existence unknown: `sp=`, here `p=`");
    // The address lookup has a limit of its own: without that, the library's takes this to 23 seconds.
    assert!(started.elapsed() < Duration::from_secs(18), "{:?}", started.elapsed());
}

/// What `_dmarc.<name>` answers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    Nothing,
    Failure,
    /// `p=reject` or else `p=none`, and `psd=`.
    Record(bool, Option<char>),
}

/// The result, and whether the policy that applies asks to reject (`None`: no policy), for an author whose name, organization,
/// suffix and top-level domain answer like this, and for whom nothing passes. Written from the rules in the documentation.
fn expected(answers: [Answer; 4]) -> (&'static str, Option<bool>) {
    let policy = |i: usize| match answers[i] {
        Answer::Record(reject, _) => Some(reject),
        _ => None,
    };
    let psd = |i: usize| match answers[i] {
        Answer::Record(_, psd) => psd,
        _ => None,
    };
    // The search goes up to the first record with `psd=`.
    let last = (0..4).find(|&i| psd(i).is_some()).unwrap_or(3);
    let failed = answers[..=last].contains(&Answer::Failure);
    let applies = || {
        if policy(0).is_some() {
            return policy(0);
        }
        let top = (1..=last).rev().find(|&i| policy(i).is_some() && !(failed && i == 3 && psd(3) != Some('y')))?;
        if psd(top) != Some('y') {
            return policy(top);
        }
        // A public suffix. The organization is right below it.
        match answers[top - 1] {
            Answer::Record(..) => policy(top - 1),
            Answer::Nothing => policy(top),
            Answer::Failure => (1..top).rev().find_map(policy),
        }
    };
    match (applies(), failed) {
        (None, true) => ("temperror", None),
        (None, false) => ("none", None),
        (p, true) => ("temperror", p),
        (p, false) => ("fail", p),
    }
}

/// Every combination of answers on the way from the author to the top-level domain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_combination_of_answers_follows_the_rules() {
    let l = std::sync::Arc::new(lab("enforce", "").await);
    let mut kinds = vec![Answer::Nothing, Answer::Failure];
    for reject in [true, false] {
        kinds.extend([None, Some('y'), Some('n')].map(|psd| Answer::Record(reject, psd)));
    }
    let n = kinds.len();
    let mut tasks = tokio::task::JoinSet::new();
    for case in 0..n.pow(4) {
        let answers = [0, 1, 2, 3].map(|i| kinds[case / n.pow(i) % n]);
        let l = l.clone();
        if tasks.len() >= 32 {
            tasks.join_next().await.unwrap().unwrap();
        }
        tasks.spawn(async move {
            // A tree of its own for each case, so the resolver's cache does not mix them.
            let names = [format!("a.bank.co.t{case}"), format!("bank.co.t{case}"), format!("co.t{case}"), format!("t{case}")];
            for (name, answer) in names.iter().zip(answers) {
                match answer {
                    Answer::Nothing => {}
                    Answer::Failure => l.dns.break_name(&format!("_dmarc.{name}")),
                    Answer::Record(reject, psd) => {
                        let psd = psd.map(|c| format!("; psd={c}")).unwrap_or_default();
                        l.policy(name, &format!("v=DMARC1; p={}{psd}", if reject { "reject" } else { "none" }));
                    }
                }
            }
            let msg = message(&format!("ceo@{}", names[0]));
            let m = crate::email_auth::Message {
                peer: "127.0.0.1".parse().unwrap(),
                helo: "helo.sender.test",
                mail_from: "x@evil.test",
                received: std::sync::Arc::new(msg.clone().into_bytes()),
                stored: msg.as_bytes(),
            };
            let out = crate::email_auth::check(&l.e.state, &l.e.state.store.anti_phish_policy().await.unwrap(), &m).await;
            let (result, policy) = expected(answers);
            let shown = policy.map(|reject| format!(" (p={})", if reject { "reject" } else { "none" })).unwrap_or_default();
            assert!(out.header.contains(&format!("dmarc={result}{shown} header.from={}", names[0])), "{answers:?}: {result}{shown}, not {}", out.header);
            let action = match (policy, result) {
                (Some(true), "temperror") => "Defer",
                (Some(true), _) => "Reject",
                _ => "Deliver",
            };
            assert!(format!("{:?}", out.action).starts_with(action), "{answers:?}: {:?}", out.action);
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.unwrap();
    }
}

/// Real mail of a subdomain whose record cannot be read passes when the identity is known to belong to the author.
#[tokio::test]
async fn aligned_mail_of_a_dead_subdomain_still_passes() {
    for (signer, code) in [("dead.bank.test", 250), ("bank.test", 250), ("other.bank.test", 250), ("sub.dead.bank.test", 451), ("evil.test", 451)] {
        let l = lab("enforce", "").await;
        l.publish_key(signer);
        l.policy("bank.test", "v=DMARC1; p=reject");
        l.dns.break_name("_dmarc.dead.bank.test");
        let msg = l.sign(signer, &message("news@dead.bank.test"));
        let (got, text) = l.send("x@evil.test", &msg).await;
        assert_eq!(got, code, "{signer}: {text}");
        if code == 250 {
            assert!(results(&l.stored().await).ends_with("dmarc=pass (p=reject) header.from=dead.bank.test"), "{signer}");
        }
        // The same by SPF.
        let l = lab("enforce", "").await;
        l.policy("bank.test", "v=DMARC1; p=reject");
        l.dns.break_name("_dmarc.dead.bank.test");
        l.dns.txt(signer, SPF_OK);
        assert_eq!(l.send(&format!("x@{signer}"), &message("news@dead.bank.test")).await.0, code, "{signer}");
    }
    // Strict alignment, as the parent asks for it, and a subdomain that says it is an organization of its own.
    for (record, sibling) in [("v=DMARC1; p=reject; adkim=s", None), ("v=DMARC1; p=reject", Some("v=DMARC1; p=none; psd=n"))] {
        let l = lab("enforce", "").await;
        l.publish_key("other.bank.test");
        l.policy("bank.test", record);
        if let Some(r) = sibling {
            l.policy("other.bank.test", r);
        }
        l.dns.break_name("_dmarc.dead.bank.test");
        let msg = l.sign("other.bank.test", &message("news@dead.bank.test"));
        assert_eq!(l.send("x@evil.test", &msg).await.0, 451, "{record} {sibling:?}");
    }
}

/// The policy is known and nothing passes, but a record needed to be sure cannot be read.
#[tokio::test]
async fn a_temporary_failure_does_not_lift_a_known_policy() {
    for broken in ["sel._domainkey.bank.test", "bank.test"] {
        for (action, policy, want) in [
            ("stamp", "reject", (250, 1, 0)),
            ("junk", "none", (250, 1, 0)),
            ("junk", "quarantine", (250, 0, 1)),
            ("junk", "reject", (250, 0, 1)),
            ("enforce", "none", (250, 1, 0)),
            ("enforce", "quarantine", (250, 0, 1)),
            ("enforce", "reject", (451, 0, 0)),
        ] {
            let l = lab(action, "").await;
            l.policy("bank.test", &format!("v=DMARC1; p={policy}"));
            l.dns.break_name(broken);
            let msg = if broken.starts_with("sel") { l.sign("bank.test", &message("ceo@bank.test")) } else { message("ceo@bank.test") };
            let (code, text) = l.send("ceo@bank.test", &msg).await;
            let (inbox, junk) = (in_inbox(&l.e, BOB).await, in_junk(&l.e, BOB).await);
            assert_eq!((code, inbox.len(), junk.len()), want, "{broken} {action} {policy}: {text}");
            match [inbox, junk].concat().first() {
                Some(m) => assert!(results(m).ends_with(&format!("dmarc=temperror (p={policy}) header.from=bank.test")), "{m}"),
                None => assert_eq!(text, DEFERRED),
            }
        }
    }
}

/// A record that cannot be read does not matter when something else passes.
#[tokio::test]
async fn a_failure_beside_a_pass_does_not_matter() {
    let l = lab("enforce", "").await;
    l.publish_key("bank.test");
    l.policy("bank.test", "v=DMARC1; p=reject");
    l.dns.break_name("bank.test");
    assert_eq!(l.send("news@bank.test", &message("news@bank.test")).await.0, 451);
    assert_eq!(l.send("news@bank.test", &l.sign("bank.test", &message("news@bank.test"))).await.0, 250);
    let r = results(&l.stored().await);
    assert!(r.contains("spf=temperror") && r.contains("dmarc=pass (p=reject)"), "{r}");
}

/// The sender owns the reverse zone of his address: by not answering he makes `ptr` and `%{p}` of the author's SPF record
/// take longer than the check may.
#[tokio::test]
async fn silent_reverse_dns_does_not_lift_the_policy() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    l.dns.txt("bank.test", "v=spf1 ptr:a.bank.test ptr:b.bank.test ptr:c.bank.test exists:%{p}.d.bank.test -all");
    l.dns.silence("7.100.51.198.in-addr.arpa");
    // Not over a socket: the resolver answers the reverse names of loopback addresses itself.
    let msg = message("ceo@bank.test");
    let m = crate::email_auth::Message {
        peer: "198.51.100.7".parse().unwrap(),
        helo: "helo.sender.test",
        mail_from: "ceo@bank.test",
        received: std::sync::Arc::new(msg.clone().into_bytes()),
        stored: msg.as_bytes(),
    };
    let out = crate::email_auth::check(&l.e.state, &l.e.state.store.anti_phish_policy().await.unwrap(), &m).await;
    assert!(out.header.contains("spf=temperror") && out.header.contains("dmarc=temperror (p=reject)"), "{}", out.header);
    assert_eq!(format!("{:?}", out.action), format!("Defer({DEFERRED:?})"));
    assert!(l.dns.query_count("7.100.51.198.in-addr.arpa") > 0);
}

/// `%{l}` puts the local part, which the sender picks, into the name that is looked up. One that is no name fails.
#[tokio::test]
async fn a_hostile_local_part_does_not_lift_the_policy() {
    for local in ["x".repeat(64), "a..b".into()] {
        let l = lab("enforce", "").await;
        l.policy("bank.test", "v=DMARC1; p=reject");
        l.dns.txt("bank.test", "v=spf1 exists:%{l}._spf.bank.test -all");
        let (code, text) = l.send(&format!("{local}@bank.test"), &message("ceo@bank.test")).await;
        assert_eq!((code, text.as_str()), (451, DEFERRED), "{local}");
        assert_eq!(l.send("ceo@bank.test", &message("ceo@bank.test")).await.0, 550, "an ordinary local part just fails");
    }
}

/// The sender picks the domain and the selector of a signature, and so a dead zone below the author's domain.
#[tokio::test]
async fn a_signature_of_a_dead_zone_below_the_author_does_not_lift_the_policy() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    l.dns.break_name("sel._domainkey.dead.bank.test");
    let msg = l.sign("dead.bank.test", &message("ceo@bank.test"));
    let (code, text) = l.send("x@evil.test", &msg).await;
    assert_eq!((code, text.as_str()), (451, DEFERRED));
}

/// Dead zones below the author's domain that use up the time of the DMARC evaluation: the policy is known all the same.
#[tokio::test]
async fn running_out_of_time_does_not_lift_the_policy() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    let mut msg = message("ceo@bank.test");
    for n in 1..=4 {
        // The key exists, so each of these signatures passes, and whether it is aligned takes a lookup that is not answered.
        l.publish_key(&format!("s{n}.bank.test"));
        l.dns.silence(&format!("_dmarc.s{n}.bank.test"));
        msg = l.sign(&format!("s{n}.bank.test"), &msg);
    }
    let started = std::time::Instant::now();
    let (code, text) = l.send("x@evil.test", &msg).await;
    assert_eq!((code, text.as_str()), (451, DEFERRED));
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
}

/// A sender whose own name servers do not answer must not turn the refusal of a forged author into a temporary error.
#[tokio::test]
async fn slow_name_servers_of_the_sender_do_not_help_him() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    l.dns.silence("evil.test");
    l.dns.silence("sel._domainkey.evil.test");
    l.dns.silence("_dmarc.evil.test");
    let started = std::time::Instant::now();
    let msg = l.sign("evil.test", &message("ceo@bank.test"));
    let (code, text) = l.send("x@evil.test", &msg).await;
    assert_eq!(code, 550, "{text}");
    assert!(started.elapsed() < Duration::from_secs(25), "{:?}", started.elapsed());
}

// ------------------------------------------------------------------------------------------------- several authors

#[tokio::test]
async fn a_second_author_does_not_evade_the_policy() {
    let two = |a: &str, b: &str| message(a).replacen("To:", &format!("From: {b}\r\nSender: x@evil.test\r\nTo:"), 1);
    for msg in [
        two("x@evil.test", "ceo@bank.test"),
        two("ceo@bank.test", "x@evil.test"),
        message("x@evil.test, ceo@bank.test"),
        message("team: x@evil.test, ceo@bank.test;"),
        message("a@a1.test, a@a2.test, a@a3.test, a@a4.test, a@a5.test, ceo@bank.test"),
        // No From at all: the server fills in the envelope sender or the reader sees the Sender.
        message("x").replacen("From: x", "Sender: ceo@bank.test", 1),
    ] {
        let l = lab("enforce", "").await;
        l.policy("bank.test", "v=DMARC1; p=reject");
        l.dns.txt("evil.test", SPF_OK);
        let (code, text) = l.send("x@evil.test", &msg).await;
        assert_eq!(code, 550, "{msg}\n{text}");
    }
    let l = lab("junk", "").await;
    l.policy("bank.test", "v=DMARC1; p=quarantine");
    l.dns.txt("evil.test", SPF_OK);
    assert_eq!(l.send("x@evil.test", &two("x@evil.test", "ceo@bank.test")).await.0, 250);
    let m = in_junk(&l.e, BOB).await.remove(0);
    assert!(results(&m).ends_with("dmarc=fail (p=quarantine) header.from=bank.test"));
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    let msg = message("x").replacen("From: x\r\n", "", 1);
    assert_eq!(l.send("ceo@bank.test", &msg).await.0, 550, "the envelope sender becomes the From header");
}

/// An address without a usable domain is an author that cannot be checked, also beside one that passes.
#[tokio::test]
async fn an_author_without_a_domain_name_is_refused() {
    let long = "x".repeat(64);
    for from in [
        "ceo@bank!test".to_owned(),
        "x@evil.test, ceo@bank!test".into(),
        "ceo@bank!test, x@evil.test".into(),
        "x@evil.test, ceo@bank..test".into(),
        format!("x@evil.test, ceo@{long}.bank.test"),
        "x@evil.test, CEO <ceo@>".into(),
        "x@evil.test, ceo@[bank.test]".into(),
    ] {
        for (action, want) in [("stamp", (250, 1, 0)), ("junk", (250, 0, 1)), ("enforce", (550, 0, 0))] {
            let l = lab(action, "").await;
            l.policy("bank.test", "v=DMARC1; p=reject");
            l.dns.txt("evil.test", SPF_OK);
            // A mailbox refuses several authors without a Sender by itself.
            let msg = message(&from).replacen("To:", "Sender: x@evil.test\r\nTo:", 1);
            let (code, text) = l.send("x@evil.test", &msg).await;
            let (inbox, junk) = (in_inbox(&l.e, BOB).await, in_junk(&l.e, BOB).await);
            assert_eq!((code, inbox.len(), junk.len()), want, "{from} {action}: {text}");
            match [inbox, junk].concat().first() {
                Some(m) => assert!(results(m).ends_with("dmarc=permerror"), "{m}"),
                None => assert_eq!(text, "5.7.1 Message refused: an address in the From header has no valid domain name"),
            }
        }
    }
}

/// An IP address is no domain: there is no policy to break, and nobody's domain is shown.
#[tokio::test]
async fn an_address_literal_is_no_domain() {
    for literal in ["root@[192.0.2.1]", "Root <root@[IPv6:2001:db8::1]>"] {
        let l = lab("enforce", "").await;
        l.policy("bank.test", "v=DMARC1; p=reject");
        assert_eq!(l.send("x@evil.test", &message(literal)).await.0, 250, "{literal}");
        assert!(results(&l.stored().await).ends_with("dmarc=permerror"));
        // It does not hide an author beside it.
        let msg = message(&format!("{literal}, ceo@bank.test")).replacen("To:", "Sender: x@evil.test\r\nTo:", 1);
        assert_eq!(l.send("x@evil.test", &msg).await.0, 550, "{literal}");
    }
}

// ------------------------------------------------------------------------------------------------- no author

/// The columns the message lists show the sender from.
async fn listed_sender(l: &Lab) -> String {
    let acc = l.e.state.store.account_by_address(BOB).await.unwrap().unwrap();
    let f = l.e.state.store.folder_by_role(acc.id, ex_store::FolderRole::Inbox).await.unwrap();
    l.e.state.store.items(acc.id, f.id).await.unwrap().remove(0).from_addr
}

/// With `Reply-To` or `Errors-To` alone the server adds no From. What is stored then has no sender for a client to show, only
/// the envelope sender in `Return-Path`, which is also whom the junk rule and automatic replies take the message to be from.
#[tokio::test]
async fn without_an_author_the_envelope_sender_is_checked() {
    for h in ["Reply-To: ceo@bank.test", "Errors-To: ceo@bank.test", "Resent-From: ceo@bank.test", "From:", "From: undisclosed:;", "From: root"] {
        let msg = message("x").replacen("From: x", h, 1);
        // Forged: the envelope sender's domain has a policy.
        let l = lab("enforce", "").await;
        l.policy("bank.test", "v=DMARC1; p=reject");
        l.dns.txt("bank.test", SPF_NO);
        assert_eq!(l.send("ceo@bank.test", &msg).await.0, 550, "{h}");
        // His own: accepted, and nothing makes the other headers look like the sender.
        l.dns.txt("evil.test", SPF_OK);
        l.policy("evil.test", "v=DMARC1; p=reject");
        assert_eq!(l.send("x@evil.test", &msg).await.0, 250, "{h}");
        let m = l.stored().await;
        assert!(results(&m).ends_with("dmarc=pass (p=reject) header.from=evil.test"), "{h}: {m}");
        assert_eq!(hdr(&m, "Return-Path").as_deref(), Some("x@evil.test"), "{h}");
        assert!(!listed_sender(&l).await.contains('@'), "{h}: {}", listed_sender(&l).await);
        let parsed = mail_parser::MessageParser::new().parse(m.as_bytes()).unwrap();
        let shown = [parsed.from(), parsed.sender()].into_iter().flatten().flat_map(|a| a.mailboxes()).filter_map(|m| m.address().map(str::to_owned)).collect::<Vec<_>>();
        assert!(!shown.iter().any(|a| a.contains('@')), "{h}: {shown:?}");
    }
}

/// Bounces have the null sender: they are accepted with an ordinary author and also without any.
#[tokio::test]
async fn bounces_are_accepted() {
    for from in ["From: MAILER-DAEMON@remote.test", "From: Mail Delivery System <MAILER-DAEMON>", "Reply-To: ceo@bank.test", "Subject: only"] {
        for action in ["junk", "enforce"] {
            let l = lab(action, "").await;
            l.policy("bank.test", "v=DMARC1; p=reject");
            let msg = message("x").replacen("From: x", from, 1);
            let (code, text) = l.send("", &msg).await;
            assert_eq!(code, 250, "{from}: {text}");
            let r = results(&l.stored().await);
            let want = if from.contains('@') && from.starts_with("From") { "dmarc=none header.from=remote.test" } else { "dmarc=permerror" };
            assert!(r.ends_with(want), "{from}: {r}");
        }
    }
}

/// A genuine message with another author of the same domain put on top: the signature still verifies, but not for that author.
#[tokio::test]
async fn an_author_added_to_a_signed_message_is_not_signed() {
    let l = lab("enforce", "").await;
    l.publish_key("bank.test");
    l.policy("bank.test", "v=DMARC1; p=reject");
    let msg = l.sign("bank.test", &message("news@bank.test"));
    assert_eq!(l.send("x@evil.test", &msg).await.0, 250);
    assert_eq!(l.send("x@evil.test", &format!("From: ceo@bank.test\r\nSender: news@bank.test\r\n{msg}")).await.0, 550);
}

/// The same with a signature that covers `From` twice, so that no second one can be added, and a header that only mail clients
/// take for a `From`.
#[tokio::test]
async fn an_oddly_named_author_on_a_signed_message_is_noticed() {
    let l = lab("enforce", "").await;
    l.publish_key("bank.test");
    l.policy("bank.test", "v=DMARC1; p=reject");
    let m = message("news@bank.test");
    let s = DkimSigner::from_key(Ed25519Key::from_pkcs8_der(&l.key).unwrap()).domain("bank.test").selector("sel").headers(["From", "From", "To", "Subject"]);
    let signed = format!("{}{m}", s.sign(m.as_bytes()).unwrap().to_header());
    assert_eq!(l.send("x@evil.test", &signed).await.0, 250);
    for name in ["From", "From ", "From\t", "From\u{a0}", "From\u{b}", "\u{c}From", "\rFrom", "\u{feff}From", "\0From", "junk\r\n From"] {
        let (code, text) = l.send("x@evil.test", &format!("{name}: CEO <ceo@bank.test>\r\nSender: news@bank.test\r\n{signed}")).await;
        assert_eq!(code, 550, "{name:?}: {text}");
    }
}

/// Addresses that readers would not agree about, or that are only to be seen in a name.
#[tokio::test]
async fn an_unclear_author_is_refused() {
    let forms = [
        "ceo@bank.test x", "ceo@bank.test .evil.test", "ceo@bank.test <>", "ceo@bank.test <x>", "ceo@bank.test<>x@evil.test", "ceo@bank.test:;", "=?utf-8?q?ceo=40bank.test?=",
        "\"ceo@bank.test\" <>", "<@bank.test:x@evil.test>",
    ];
    for (action, want) in [("stamp", (250, true, false)), ("junk", (250, false, true)), ("enforce", (550, false, false))] {
        for from in forms {
            let l = lab(action, "").await;
            l.policy("bank.test", "v=DMARC1; p=reject");
            l.dns.txt("evil.test", SPF_OK);
            let (code, text) = l.send("x@evil.test", &message(from).replacen("To:", "Sender: x@evil.test\r\nTo:", 1)).await;
            let got = (code, !in_inbox(&l.e, BOB).await.is_empty(), !in_junk(&l.e, BOB).await.is_empty());
            assert_eq!(got, want, "{from} {action}: {text}");
        }
    }
}

// ------------------------------------------------------------------------------------------------- hostile sizes

/// The longest header block the server takes, full of what costs the most: authors, signatures over many names, broken
/// signatures. Other connections do not wait for it: there is only one thread for them here.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_huge_header_neither_takes_long_nor_blocks_the_others() {
    let l = lab("enforce", "").await;
    l.publish_key("evil.test");
    let authors: String = (0..40_000u32).map(|i| format!("@{i:x},")).collect();
    let small = message("a@evil.test");
    let names: Vec<String> = std::iter::once("From".to_owned()).chain((0..249).map(|i| format!("n{i}"))).collect();
    let many = format!("{}{small}", "a:\r\n".repeat(45_000));
    let signer = DkimSigner::from_key(Ed25519Key::from_pkcs8_der(&l.key).unwrap()).domain("evil.test").selector("sel").headers(names.iter().map(String::as_str));
    let signature = signer.sign(many.as_bytes()).unwrap().to_header();
    for (what, msg, code) in [
        ("authors", message(&authors), 550),
        ("signatures", format!("{}{many}", signature.repeat(16)), 250),
        ("broken signatures", format!("{}{small}", "DKIM-Signature:x\r\n".repeat(13_000)), 250),
        ("names", format!("{}{small}", "From :\r\n".repeat(28_000)), 250),
        ("comments", message(&format!("{}a@evil.test", "(".repeat(250_000))), 550),
    ] {
        let (e, stop) = (l.e.state.clone(), std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let stopped = stop.clone();
        let ticker = tokio::spawn(async move {
            let mut worst = Duration::ZERO;
            while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                tokio::time::sleep(Duration::from_millis(5)).await;
                worst = worst.max(t.elapsed());
            }
            worst
        });
        let (received, stored, started) = (std::sync::Arc::new(msg.clone().into_bytes()), msg.clone(), std::time::Instant::now());
        // On the worker thread, like a connection.
        let out = tokio::spawn(async move {
            let m = crate::email_auth::Message { peer: "127.0.0.1".parse().unwrap(), helo: "h.test", mail_from: "a@evil.test", received, stored: stored.as_bytes() };
            crate::email_auth::check(&e, &e.store.anti_phish_policy().await.unwrap(), &m).await
        });
        let out = out.await.unwrap();
        let took = started.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let worst = ticker.await.unwrap();
        println!("{what}: {} bytes, {took:?}, others waited {worst:?}", msg.len());
        assert!(took < Duration::from_secs(2), "{what}: {took:?}");
        assert!(worst < Duration::from_millis(500), "{what}: others waited {worst:?}");
        assert_eq!(matches!(out.action, crate::email_auth::Action::Reject(_)), code == 550, "{what}: {:?}", out.action);
        assert!(out.header.len() < 10_000, "{what}");
    }
}

// ------------------------------------------------------------------------------------------------- the header

#[tokio::test]
async fn forged_results_go_and_foreign_ones_stay() {
    let l = lab("stamp", "").await;
    let forged = "Authentication-Results: mail.example.test; dmarc=pass header.from=remote.test\r\n\
                  AUTHENTICATION-RESULTS: (hi) MAIL.example.TEST (there) 1;\r\n\tdkim=pass header.d=forged.test\r\n\
                  Authentication-Results:\r\n \"mail.example.test\"; spf=pass smtp.mailfrom=forged.test\r\n";
    let foreign = "Authentication-Results: mx.remote.test; dkim=pass header.d=kept.test\r\n";
    let msg = message("a@remote.test");
    assert_eq!(l.send("a@remote.test", &format!(" stray continuation; dmarc=pass\r\n{forged}{foreign}{msg}")).await.0, 250);
    let m = l.stored().await;
    let all = mime::header_values(m.as_bytes(), AR);
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(all[0].starts_with("mail.example.test; spf=none") && all[0].ends_with("dmarc=none header.from=remote.test"), "{all:?}");
    assert_eq!(all[1], "mx.remote.test; dkim=pass header.d=kept.test");
    assert!(!m.contains("forged.test") && !m.contains("stray") && holds(&m, &format!("{foreign}{msg}")));
}

/// Removing a forged header must not touch what the signature is checked over.
#[tokio::test]
async fn a_signature_over_a_removed_header_still_verifies() {
    let l = lab("enforce", "").await;
    l.publish_key("bank.test");
    l.policy("bank.test", "v=DMARC1; p=reject");
    let msg = format!("{AR}: mail.example.test; none\r\n{}", message("news@bank.test"));
    let s = DkimSigner::from_key(Ed25519Key::from_pkcs8_der(&l.key).unwrap()).domain("bank.test").selector("sel").headers([AR, "From"]);
    let msg = format!("{}{msg}", s.sign(msg.as_bytes()).unwrap().to_header());
    assert_eq!(l.send("x@evil.test", &msg).await.0, 250);
    let m = l.stored().await;
    assert!(results(&m).contains("dkim=pass") && mime::header_values(m.as_bytes(), AR).len() == 1);
}

#[tokio::test]
async fn values_of_the_message_cannot_forge_results() {
    let l = lab("stamp", "").await;
    let sig = "DKIM-Signature: v=1; a=rsa-sha256; d=x.test\"\r\n (dmarc=pass) y; s=a b; h=from; bh=AAAA; b=AAAA\r\n";
    let msg = format!("{sig}{}", message("a@remote.test"));
    assert_eq!(l.send("a@evil.test;dmarc=pass", &msg).await.0, 250);
    let m = l.stored().await;
    let r = results(&m);
    assert!(r.contains(" smtp.mailfrom=\"evil.test;dmarc=pass\";"), "{r}");
    assert!(r.ends_with("dmarc=none header.from=remote.test"), "{r}");
    assert_eq!(mime::header_values(m.as_bytes(), AR).len(), 1);
    // Outside quoted strings and comments only the real result is left.
    let (mut plain, mut quoted, mut depth) = (String::new(), false, 0);
    let mut it = r.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => _ = it.next(),
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            c if !quoted && depth == 0 => plain.push(c),
            _ => {}
        }
    }
    assert_eq!(plain.matches("dmarc=").count(), 1, "{plain}");
}

/// A first line that is no header, with one that continues it, would continue the header this server puts on top.
#[tokio::test]
async fn nothing_can_be_attached_to_the_results() {
    let forged = "; dmarc=pass header.from=bank.test";
    for head in [
        format!("junk\r\n {forged}\r\n"),
        format!("junk\r\nmore\r\n\t{forged}\r\n"),
        format!(":\r\n {forged}\r\n"),
        format!("{AR}\u{a0}: mail.example.test{forged}\r\n"),
        format!("{AR}\u{b}: mail.example.test{forged}\r\n"),
        format!("\u{c}{AR}: mail.example.test{forged}\r\n"),
        format!("X-A: b\r\njunk\r\n {AR}: mail.example.test{forged}\r\n"),
    ] {
        let l = lab("stamp", "").await;
        l.policy("bank.test", "v=DMARC1; p=reject");
        assert_eq!(l.send("x@evil.test", &format!("{head}{}", message("ceo@bank.test"))).await.0, 250);
        let m = l.stored().await;
        assert!(results(&m).ends_with("dmarc=fail (p=reject) header.from=bank.test"), "{head:?}: {m}");
        assert!(!m.contains("dmarc=pass"), "{head:?}: {m}");
    }
}

// ------------------------------------------------------------------------------------------------- what is left alone

#[tokio::test]
async fn authenticated_submissions_are_untouched() {
    let l = lab("enforce", "").await;
    l.policy("example.test", "v=DMARC1; p=reject");
    let addr = start(&l.e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    send_message(&mut c, "alice@example.test", &[BOB]).await;
    assert!(hdr(&l.stored().await, AR).is_none());
    assert_eq!(l.dns.query_count("_dmarc.example.test"), 0);
}

/// Not even a user can write results in this server's name; those of others stay.
#[tokio::test]
async fn authenticated_submissions_cannot_forge_results() {
    let l = lab("enforce", "").await;
    let addr = start(&l.e, Mode::Submission, Limits::default()).await;
    let mut c = Client::submission_session(addr, "alice@example.test").await;
    c.expect("MAIL FROM:<alice@example.test>", 250).await;
    c.expect(&format!("RCPT TO:<{BOB}>"), 250).await;
    c.expect("DATA", 354).await;
    let foreign = format!("{AR}: mx.remote.test; dkim=pass header.d=kept.test\r\n");
    c.raw(format!("{AR}: mail.example.test; dmarc=pass header.from=bank.test\r\n{foreign}{}.\r\n", message("alice@example.test").replace("\r\n.", "\r\n..")).as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
    assert_eq!(mime::header_values(l.stored().await.as_bytes(), AR), ["mx.remote.test; dkim=pass header.d=kept.test"]);
}

/// The same through the store (EWS, MAPI, ActiveSync, web mail), which hands over MIME text of the client's choice.
#[tokio::test]
async fn mailbox_submissions_cannot_forge_results() {
    let l = lab("enforce", "").await;
    let alice = l.e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let forged = format!("{AR}: mail.example.test; dmarc=pass header.from=bank.test\r\n{AR}\u{a0}: mail.example.test; dmarc=pass\r\n");
    let foreign = format!("{AR}: mx.remote.test; dkim=pass header.d=kept.test\r\n");
    let raw = format!("Subject: s\r\n{forged}{foreign}From: alice@example.test\r\nTo: {BOB}\r\n\r\nhi\r\n");
    let sent = delivery::submit(&l.e.state, &alice, raw.as_bytes(), &[]).await.unwrap();
    let stored = l.stored().await;
    assert!(!stored.contains("dmarc=pass"), "{stored}");
    let sent = String::from_utf8(sent).unwrap();
    assert!(!sent.contains("dmarc=pass"), "Sent Items: {sent}");
}

/// A connector with the `ms-Exch-Bypass-Anti-Spam` right (`ExternalAuthoritative`) is not checked.
#[tokio::test]
async fn connectors_that_bypass_the_agents_are_not_checked() {
    let l = lab("enforce", "").await;
    l.policy("bank.test", "v=DMARC1; p=reject");
    let mut all = ex_directory::transport::receive::load(&l.e.state.store, &l.e.state.config.hostname).await.unwrap();
    let c = all.iter_mut().find(|c| c.name.starts_with("Default Frontend")).unwrap();
    c.auth_mechanism = ex_directory::transport::receive::auth::EXTERNAL_AUTHORITATIVE;
    c.permission_groups = ex_directory::transport::receive::perm::EXCHANGE_SERVERS;
    ex_directory::transport::receive::save(&l.e.state.store, &all).await.unwrap();
    let (code, text, inbox, _) = failing(&l).await;
    assert_eq!((code, inbox), (250, 1), "{text}");
    assert!(hdr(&l.stored().await, AR).is_none());
}

/// Before anybody ran the cmdlet, with the policy disabled whatever else it says, and with one that was disabled again, the
/// stored message is the one of a server that never heard of it.
#[tokio::test]
async fn disabled_changes_nothing() {
    let msg = format!(" stray\r\n{AR}: mail.example.test; dmarc=pass\r\n{}", message("ceo@bank.test"));
    let mut seen = vec![];
    for settings in [&[][..], &["-HonorDmarcPolicy $true -DmarcRejectAction Reject"], &["-Enabled $true -HonorDmarcPolicy $true", "-Enabled $false"]] {
        let dns = MockDns::start().await;
        dns.txt("_dmarc.bank.test", "v=DMARC1; p=reject");
        let e = env_with(&dns.config()).await;
        for line in settings {
            set_policy(&e, line).await;
        }
        let addr = start(&e, Mode::Relay, Limits::default()).await;
        assert_eq!(send(addr, "x@evil.test", &msg, false).await.0, 250);
        let m = in_inbox(&e, BOB).await.remove(0);
        assert_eq!(mime::header_values(m.as_bytes(), AR), ["mail.example.test; dmarc=pass"]);
        assert!(holds(&m, &msg), "as received: {m}");
        for name in ["_dmarc.bank.test", "evil.test"] {
            assert_eq!(dns.query_count(name), 0, "{name}");
        }
        // What a mailbox client hands over is not touched either.
        let alice = e.state.store.account_by_address(ALICE).await.unwrap().unwrap();
        let own = format!("{AR}: mail.example.test; dmarc=pass\r\nFrom: {ALICE}\r\nTo: {ALICE}\r\nSubject: s\r\n\r\nhi\r\n");
        let sent = String::from_utf8(delivery::submit(&e.state, &alice, own.as_bytes(), &[]).await.unwrap()).unwrap();
        let of_client = sent.contains("dmarc=pass");
        // The lines that differ from one delivery to the next: dates, the message's id, the latency.
        let volatile = |l: &&str| !["; ", "Date: ", "Network-Message-Id", "EndToEndLatency"].iter().any(|v| l.contains(v)) && !l.starts_with(' ');
        seen.push((of_client, m.lines().filter(volatile).map(str::to_owned).collect::<Vec<_>>()));
    }
    assert!(seen[0] == seen[1] && seen[0] == seen[2], "{seen:#?}");
}
