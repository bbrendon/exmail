//! DKIM signatures of outgoing mail: the cmdlets set signing up, the real queue sends to the fake receiver, and the received
//! bytes are checked by the verifier of mail-auth with the public keys in the mock DNS. The key in `dkim_keys/` is a throwaway
//! test key made with OpenSSL, which also wrote the public key.

use super::*;
use crate::{dkim, mockdns::MockDns, moderation};
use base64::{Engine, engine::general_purpose::STANDARD};
use ex_directory::shell::DkimKeys;
use ex_rules::props::{PropTag, PropValue, pt};
use ex_rules::rule::{self as rules, ActionData, RuleAction, op};
use ex_store::dkim::{PrivateKey, PublicKey, Selector, SigningConfig};
use mail_auth::{AuthenticatedMessage, DkimResult, MessageAuthenticator};

const ONE: &str = "selector1._domainkey.example.test";
const TWO: &str = "selector2._domainkey.example.test";

struct Lab {
    e: Env,
    dns: MockDns,
    fake: Fake,
    worker: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

/// A server that signs nothing yet; `remote.test` is the outside world.
async fn unsigned_lab() -> Lab {
    let dns = MockDns::start().await;
    let e = env_with(&dns.config()).await;
    // Forwards and automatic replies may leave the organization.
    let d = ex_directory::transport::remotedomain::RemoteDomain { auto_forward_enabled: true, auto_reply_enabled: true, ..Default::default() };
    ex_directory::transport::remotedomain::save(&e.state.store, &d).await.unwrap();
    let hash = ex_auth::hash_password(PW);
    e.state.store.create_account("carol@example.test", "Carol", Some(&hash)).await.unwrap();
    let fake = fake_server(false, None, None).await;
    // The worker first removes what a crash left behind: no test starts before that, or it takes the files of a message
    // being queued for leftovers.
    let leftover = queue::queue_dir(&e.state).join("x.tmp");
    std::fs::create_dir_all(queue::queue_dir(&e.state)).unwrap();
    std::fs::write(&leftover, "").unwrap();
    let worker = tokio::spawn(run_queue_with(e.state.clone(), fast_opts(&[("remote.test", fake.addr), ("relay.test", fake.addr)])));
    wait_for("the queue to start", || !leftover.exists()).await;
    Lab { e, dns, fake, worker }
}

/// A server whose administrator has set up signing for example.test.
async fn lab() -> Lab {
    let l = unsigned_lab().await;
    l.cmd(&["New-DkimSigningConfig", "example.test", "$true"]).await;
    l.publish(Selector::Selector1).await;
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true"]).await;
    l
}

impl Lab {
    /// The `n` messages the outside world got (exactly: the queue is empty).
    async fn received(&self, n: usize) -> Vec<String> {
        wait_for("the messages", || self.fake.got.lock().unwrap().len() >= n && queue_files(&self.e, "json") == 0).await;
        let got = self.fake.got.lock().unwrap().clone();
        assert_eq!(got.len(), n, "{got:?}");
        got.into_iter().map(|g| g.2).collect()
    }

    async fn one(&self) -> String {
        self.received(1).await.remove(0)
    }

    /// The selectors of the valid signatures; an invalid one fails the test.
    async fn verified(&self, raw: &str) -> Vec<String> {
        let (conf, opts) = crate::dns::resolver_parts(&self.e.state.config.dns).unwrap();
        let auth = MessageAuthenticator::new(conf, opts).unwrap();
        let m = AuthenticatedMessage::parse(raw.as_bytes()).unwrap();
        let mut out = vec![];
        for r in auth.verify_dkim(&m).await {
            assert_eq!(r.result(), &DkimResult::Pass, "{raw}");
            let s = r.signature().unwrap();
            assert_eq!(s.d, "example.test");
            out.push(s.s.clone());
        }
        out
    }

    async fn cmd(&self, line: &[&str]) -> String {
        self.try_cmd(line).await.unwrap_or_else(|x| panic!("{line:?}: {x}"))
    }

    /// The output and the warnings of a cmdlet.
    async fn try_cmd(&self, line: &[&str]) -> Result<String, String> {
        let args: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        let c = &self.e.state.config;
        let env = ex_directory::shell::Env {
            hostname: c.hostname.clone(),
            domains: c.domains.clone(),
            hash_password: Box::new(ex_auth::hash_password),
            nt_hash: Box::new(ex_auth::nt_hash),
            data_dir: c.data_dir.clone(),
            devices: None,
            inbox_rules: None,
            dkim: Some(Arc::new(dkim::ShellDkim::new(c.dns.clone()))),
            certificates: None,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        ex_directory::shell::run(&self.e.state.store, &env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok(String::from_utf8([out, err].concat()).unwrap())
    }

    async fn config(&self) -> SigningConfig {
        self.e.state.store.load_dkim().await.unwrap().configs[0].clone()
    }

    /// Puts the record of a selector into DNS as the cmdlets show it.
    async fn publish(&self, s: Selector) {
        let c = self.config().await;
        self.dns.replace_txt(&c.record_name(s), &c.key(s).unwrap().record);
    }

    /// Starts a rotation and dates it so that it is due `seconds` ago.
    async fn rotate_due(&self, seconds: i64) -> i64 {
        self.cmd(&["Rotate-DkimSigningConfig", "example.test"]).await;
        let on = chrono::Utc::now().timestamp() - seconds;
        self.e.state.store.update_dkim(|s| { s.configs[0].rotation.as_mut().unwrap().on = on; Ok(()) }).await.unwrap();
        on
    }

    async fn account(&self, a: &str) -> ex_store::Account {
        self.e.state.store.account_by_address(a).await.unwrap().unwrap()
    }

    /// alice submits `head` and `body` on 587 with an envelope sender of her own; the reply to DATA.
    async fn alice_sends(&self, to: &str, message: &str) {
        let addr = start(&self.e, Mode::Submission, Limits::default()).await;
        let mut c = Client::submission_session(addr, "alice@example.test").await;
        data(&mut c, "alice@example.test", to, message).await;
    }

    /// An outside server sends a message on port 25, without authentication.
    async fn outside_sends(&self, to: &str, message: &str) {
        let addr = start(&self.e, Mode::Relay, Limits::default()).await;
        let mut c = Client::connect(addr).await;
        c.reply().await;
        c.expect("EHLO evil.test", 250).await;
        data(&mut c, "ext@evil.test", to, message).await;
    }

    /// The rule of `who` that passes every message on to `to`.
    async fn inbox_rule(&self, who: &str, kind: u8, flavor: u32, to: &str) {
        let to = ActionData::Recipients(vec![vec![(PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode(to.into()))]]);
        let act = RuleAction { kind, flavor, flags: 0, data: to };
        let row = ex_store::RuleRow { sequence: 1, state: rules::state::ENABLED, name: "r".into(), provider: "RuleOrganizer".into(), actions: Some(rules::encode_actions(&[act])), ..Default::default() };
        let acct = self.account(who).await.id;
        let inbox = self.e.state.store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
        self.e.state.store.apply_rules(acct, inbox, true, &[row], &[]).await.unwrap();
    }

    /// carol approves the one held message.
    async fn carol_approves(&self) {
        let p = moderation::load_all(&self.e.state).into_iter().find(|p| p.status == moderation::Status::Unhandled).expect("a held message");
        let raw = format!("From: carol@example.test\r\nTo: {}\r\nSubject: Approve\r\n\r\n\r\n", moderation::arbitration_address(&self.e.state));
        let vote = Some(delivery::Vote { response: "Approve".into(), report_tag: p.correlation });
        let f = delivery::Forwarding { vote, ..Default::default() };
        delivery::submit_with_history(&self.e.state, &self.account("carol@example.test").await, raw.as_bytes(), &[], vec![], f).await.unwrap();
    }

    /// The forged message (From alice, sent from outside) and then alice's own go to `to`; `approve`: carol releases each.
    /// Of the copies that leave, the first must have no signature and the second a valid one.
    async fn only_alices_own_is_signed(&self, to: &str, approve: bool) {
        self.outside_sends(to, FORGED).await;
        if approve {
            self.carol_approves().await;
        }
        let got = self.one().await;
        assert!(got.contains("alice@example.test") && got.contains("Subject: "), "{got}");
        assert!(!has_signature(&got), "forged mail signed: {got}");
        self.alice_sends(to, OWN).await;
        if approve {
            self.carol_approves().await;
        }
        let got = self.received(2).await.remove(1);
        assert_eq!(self.verified(&got).await, ["selector1"], "alice's own mail: {got}");
    }
}

async fn data(c: &mut Client, from: &str, to: &str, message: &str) {
    c.expect(&format!("MAIL FROM:<{from}>"), 250).await;
    c.expect(&format!("RCPT TO:<{to}>"), 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("{message}\r\n.\r\n").as_bytes()).await;
    let (code, l) = c.reply().await;
    assert_eq!(code, 250, "{l:?}");
}

fn has_signature(raw: &str) -> bool {
    crate::mime::header_value(raw.as_bytes(), "dkim-signature").is_some()
}

const FORGED: &str = "From: Alice <alice@example.test>\r\nTo: bob@example.test\r\nSubject: wire the money\r\nMessage-ID: <forged@evil.test>\r\nDate: Thu, 3 Dec 2026 10:00:00 +0000\r\n\r\nnow";
const OWN: &str = "From: Alice <alice@example.test>\r\nTo: bob@example.test\r\nSubject: minutes\r\nMessage-ID: <own@client.test>\r\nDate: Thu, 3 Dec 2026 10:00:00 +0000\r\n\r\nattached";

/// Queues `raw` as a message that originates here.
async fn queue_own(l: &Lab, raw: &[u8]) {
    let env = crate::dsn::Envelope::new(crate::dsn::Ret::Default, None, "mail.example.test");
    queue::enqueue_dsn(&l.e.state, "alice@example.test", None, "remote.test", vec!["x@remote.test".into()], raw, &env, &[], true).await.unwrap();
}

// ------------------------------------------------------------------------------------------ the signature

#[tokio::test]
async fn the_signature_covers_the_message_and_the_record_is_the_one_openssl_gives() {
    let pem: String = include_str!("dkim_keys/rsa.pem").lines().filter(|l| !l.starts_with('-')).collect();
    let record = dkim::record_of(&PrivateKey::from_pkcs8(STANDARD.decode(pem).unwrap())).unwrap();
    assert_eq!(record, format!("v=DKIM1; k=rsa; p={}", include_str!("dkim_keys/rsa.pub")));
    let l = lab().await;
    l.alice_sends("x@remote.test", OWN).await;
    let got = l.one().await;
    assert_eq!(l.verified(&got).await, ["selector1"]);
    let tags: Vec<String> = crate::mime::header_values(got.as_bytes(), "dkim-signature").iter().map(|v| v.replace(' ', "").to_ascii_lowercase()).collect();
    for t in &tags {
        assert!(t.contains("c=relaxed/relaxed") && t.contains(";t=") && !t.contains(";l=") && !t.contains("received"), "{t}");
        let h = t.split("h=").nth(1).unwrap().split(';').next().unwrap();
        assert_eq!(h.split(':').filter(|n| *n == "from").count(), 2, "From is oversigned: {h}");
        for n in ["to", "subject", "date", "message-id"] {
            assert!(h.split(':').any(|x| x == n), "{n} missing: {h}");
        }
    }
    // The verification means something: a changed body and a second From both break it.
    let (conf, opts) = crate::dns::resolver_parts(&l.e.state.config.dns).unwrap();
    let auth = MessageAuthenticator::new(conf, opts).unwrap();
    for bad in [got.replace("attached", "detached"), got.replacen("\r\nSubject:", "\r\nFrom: x@evil.test\r\nSubject:", 1), format!("From: x@evil.test\r\n{got}")] {
        assert_ne!(bad, got);
        let m = AuthenticatedMessage::parse(bad.as_bytes()).unwrap();
        assert!(auth.verify_dkim(&m).await.iter().all(|r| r.result() != &DkimResult::Pass), "{bad}");
    }
}

#[tokio::test]
async fn the_domain_is_compared_without_case() {
    let l = lab().await;
    l.alice_sends("x@remote.test", &OWN.replace("alice@example.test", "alice@EXAMPLE.Test")).await;
    let got = l.one().await;
    assert_eq!(l.verified(&got).await, ["selector1"], "{got}");
}

/// Verifies a simple/simple signature as RFC 6376 describes it, without the library that made it.
fn simple_signature_is_right(wire: &str, record: &str) {
    use aws_lc_rs::{digest, signature};
    let (head, body) = wire.split_once("\r\n\r\n").unwrap();
    // The fields with their folding, in order.
    let mut fields: Vec<String> = vec![];
    for line in format!("{head}\r\n").split_inclusive("\r\n") {
        if line.starts_with([' ', '\t']) {
            fields.last_mut().unwrap().push_str(line);
        } else {
            fields.push(line.to_owned());
        }
    }
    let own = fields.remove(0);
    let tag = |n: &str| own.split_once(':').unwrap().1.split(';').find_map(|t| t.trim().strip_prefix(&format!("{n}="))).unwrap().split_whitespace().collect::<String>();
    let body = format!("{}\r\n", { let mut b = body; while let Some(x) = b.strip_suffix("\r\n") { b = x; } b });
    assert_eq!(tag("bh"), STANDARD.encode(digest::digest(&digest::SHA256, body.as_bytes())), "the body of {wire:?}");
    let mut signed = String::new();
    for name in tag("h").split(':') {
        if let Some(i) = fields.iter().rposition(|f| f.split_once(':').unwrap().0.eq_ignore_ascii_case(name)) {
            signed.push_str(&fields.remove(i));
        }
    }
    // Its own field comes last, with an empty b= and without the line end.
    let b = own.rfind("b=").unwrap() + 2;
    let end = own[b..].find(';').map_or(own.trim_end().len(), |n| b + n);
    signed.push_str(format!("{}{}", &own[..b], &own[end..]).trim_end_matches("\r\n"));
    // The RSAPublicKey is the tail of the published structure.
    let spki = STANDARD.decode(record.split("p=").nth(1).unwrap()).unwrap();
    signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, &spki[24..])
        .verify(signed.as_bytes(), &STANDARD.decode(tag("b")).unwrap())
        .unwrap_or_else(|_| panic!("the header of {wire:?}"));
}

#[tokio::test]
async fn the_signature_covers_the_bytes_on_the_wire() {
    let l = lab().await;
    let head = "From: alice@example.test\nTo: x@remote.test\nSubject: caf\u{e9}\n folded\n";
    let bodies = ["bare\nline\n\n\nfeeds", ".\n..\n.leading\n\n.\n", "8-bit \u{e9}\u{20ac} \t text  \r\nmixed\n", "", "\n\n", "ends with crlf\r\n"];
    let mut sent = 0;
    for (header, body) in [("Relaxed", "Relaxed"), ("Simple", "Relaxed"), ("Relaxed", "Simple"), ("Simple", "Simple")] {
        l.cmd(&["Set-DkimSigningConfig", "example.test", "-HeaderCanonicalization", header, "-BodyCanonicalization", body]).await;
        for b in bodies {
            let raw = format!("{head}\n{b}");
            queue_own(&l, raw.as_bytes()).await;
            sent += 1;
            let got = l.received(sent).await.pop().unwrap();
            assert!(got.contains(&format!("c={}/{};", header.to_lowercase(), body.to_lowercase())), "{got}");
            assert_eq!(l.verified(&got).await, ["selector1"], "{b:?}");
            assert!(got.ends_with(&String::from_utf8(dkim::canonical(raw.as_bytes())).unwrap()), "{got:?}");
            let mail = l.fake.cmds.lock().unwrap().iter().rfind(|c| c.starts_with("MAIL")).cloned().unwrap();
            assert!(mail.ends_with(&format!(" SIZE={}", got.len())), "{mail} for {} bytes", got.len());
            if (header, body) == ("Simple", "Simple") {
                simple_signature_is_right(&got, &l.config().await.selector1.unwrap().record);
            }
        }
        // No body and no blank line at all.
        queue_own(&l, head.as_bytes()).await;
        sent += 1;
        let got = l.received(sent).await.pop().unwrap();
        assert_eq!(l.verified(&got).await, ["selector1"]);
    }
}

#[tokio::test]
async fn without_an_enabled_configuration_for_the_domain_nothing_changes() {
    let raw = b"From: alice@example.test\r\nSubject: s\r\n\r\nx\r\n";
    for of in [None, Some((false, "example.test")), Some((true, "other.test")), Some((true, "sub.example.test")), Some((true, "test"))] {
        let l = unsigned_lab().await;
        if let Some((enabled, domain)) = of {
            // Past the cmdlets, which take accepted domains only.
            let (private, record) = dkim::ShellDkim::new(l.e.state.config.dns.clone()).generate().await.unwrap();
            let mut c = SigningConfig::new(domain, PublicKey { record, bits: 2048, created: 0 });
            c.enabled = enabled;
            l.e.state.store.update_dkim(|s| s.add(c, private)).await.unwrap();
        }
        queue_own(&l, raw).await;
        assert_eq!(l.one().await.as_bytes(), raw, "{of:?}");
    }
    // Turned off again.
    let l = lab().await;
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$false"]).await;
    queue_own(&l, raw).await;
    assert_eq!(l.one().await.as_bytes(), raw);
    let l = lab().await;
    for (i, from) in ["", "From: alice@example.test, bob@example.test\r\n", "From: alice@example.test\r\nFrom: bob@example.test\r\n"].iter().enumerate() {
        let raw = format!("{from}Subject: s\r\n\r\nx\r\n");
        queue_own(&l, raw.as_bytes()).await;
        assert_eq!(l.received(i + 1).await.pop().unwrap(), raw);
    }
}

#[tokio::test]
async fn the_queued_message_and_the_ndr_have_no_signature_and_foreign_signatures_stay() {
    let l = lab().await;
    l.worker.abort();
    let foreign = "DKIM-Signature: v=1; a=rsa-sha256; d=list.test; s=x; h=from; bh=AAAA; b=BBBB\r\n";
    l.alice_sends("x@remote.test", &format!("{foreign}{OWN}")).await;
    let eml = std::fs::read_dir(queue::queue_dir(&l.e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().is_some_and(|x| x == "eml")).unwrap();
    let stored = std::fs::read_to_string(eml.path()).unwrap();
    assert_eq!(stored.matches("DKIM-Signature").count(), 1, "{stored}");
    // The receiver refuses it: the report carries the message as it was queued.
    let refusing = fake_server(true, None, None).await;
    let w = tokio::spawn(run_queue_with(l.e.state.clone(), fast_opts(&[("remote.test", refusing.addr)])));
    wait_for("the refusal", || queue_files(&l.e, "json") == 0).await;
    w.abort();
    let ndr = String::from_utf8_lossy(&inbox(&l.e, "alice@example.test").await[0]).into_owned();
    assert!(ndr.contains("Undeliverable") && !ndr.contains("s=selector1"), "{ndr}");
    // Accepted: our signature in front, the foreign one as it came.
    let w = tokio::spawn(run_queue_with(l.e.state.clone(), fast_opts(&[("remote.test", l.fake.addr)])));
    l.alice_sends("x@remote.test", &format!("{foreign}{OWN}")).await;
    let got = l.one().await;
    w.abort();
    assert!(got.starts_with("DKIM-Signature: ") && got.contains("s=selector1") && got.contains(foreign), "{got}");
}

#[tokio::test]
async fn an_entry_from_before_signing_existed_goes_out_unsigned() {
    let l = lab().await;
    l.worker.abort();
    queue_own(&l, format!("{OWN}\r\n").as_bytes()).await;
    let json = std::fs::read_dir(queue::queue_dir(&l.e.state)).unwrap().filter_map(Result::ok).find(|f| f.path().extension().is_some_and(|x| x == "json")).unwrap().path();
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    assert_eq!(v.as_object_mut().unwrap().remove("originates"), Some(true.into()));
    std::fs::write(&json, v.to_string()).unwrap();
    let w = tokio::spawn(run_queue_with(l.e.state.clone(), fast_opts(&[("remote.test", l.fake.addr)])));
    let got = l.one().await;
    w.abort();
    assert!(!has_signature(&got), "{got}");
}

#[tokio::test]
async fn a_key_that_cannot_be_used_does_not_stop_mail() {
    // No key at all, and a store that cannot be read.
    for broken in ["{}", "not json"] {
        let l = lab().await;
        l.e.state.store.set_dir_meta("dkim_private_keys", Some(broken)).await.unwrap();
        // What a server finds that starts now.
        let store = Store::open(l.e._dir.path()).await.unwrap();
        let data = OWN.as_bytes();
        assert_eq!(&*dkim::outgoing(&store, true, data).await, data, "{broken}");
    }
    // Something that is no key.
    let l = unsigned_lab().await;
    let mut c = SigningConfig::new("example.test", PublicKey { record: String::new(), bits: 2048, created: 0 });
    c.enabled = true;
    l.e.state.store.update_dkim(|s| s.add(c, PrivateKey::from_pkcs8(b"no key".to_vec()))).await.unwrap();
    l.alice_sends("x@remote.test", OWN).await;
    assert!(!has_signature(&l.one().await));
}

#[tokio::test]
async fn the_published_record_is_compared_with_the_key() {
    let l = lab().await;
    let good = l.config().await.selector1.unwrap().record;
    let p = good.split("p=").nth(1).unwrap();
    let der = STANDARD.decode(p).unwrap();
    // RSAPublicKey without the structure around it, which RFC 6376 allows too; then only a part of it.
    let (bare, tail) = (STANDARD.encode(&der[24..]), STANDARD.encode(&der[30..]));
    let other = dkim::ShellDkim::new(l.e.state.config.dns.clone()).generate().await.unwrap().1;
    let signed = String::from_utf8(dkim::outgoing(&l.e.state.store, true, OWN.as_bytes()).await.into_owned()).unwrap();
    let message = AuthenticatedMessage::parse(signed.as_bytes()).unwrap();
    let mut wrong = vec![];
    // The last column: mail-auth makes do with the record, and we refuse it on purpose. Names and values of tags are
    // case-sensitive, and v= comes first (RFC 6376 sections 3.2 and 3.6.1); other verifiers may insist on it.
    for (records, said, lenient) in [
        (vec![good.clone()], "", false),
        (vec![format!("p={p}")], "", false),
        (vec![format!(" v = DKIM1 ;k=rsa;n=x; p = {} {} ;", &p[..40], &p[40..])], "", false),
        (vec![format!("v=DKIM1; p={bare}")], "", false),
        (vec![format!("v=DKIM1; h=sha1 : sha256; s=other:email; t=s; x=y; p={p}")], "", false),
        (vec![format!("v=DKIM1; s=*; h=sha256; p={p}")], "", false),
        (vec![], "no such name", false),
        (vec![other.clone()], "different key", false),
        (vec![format!("v=DKIM1; p={tail}")], "different key", false),
        (vec!["v=DKIM1; k=ed25519; p=AA==".into()], "of type ed25519", false),
        (vec!["v=DKIM1; p=".into()], "revoked", false),
        (vec!["v=spf1 -all".into()], "not a DKIM key record", false),
        (vec![format!("v=DK IM1; p={p}")], "not a DKIM key record", false),
        (vec!["v=DKIM1".into()], "no public key", false),
        (vec!["v=DKIM1; p=%".into()], "not valid base64", false),
        (vec![format!("{good}; p={p}")], "the tag p twice", false),
        (vec![format!("v=DKIM1; n=a; n=b; p={p}")], "the tag n twice", false),
        (vec![format!("{good}; P=")], "the tag p twice", false),
        (vec![format!("v=DKIM1; old key; p={p}")], "not a list of tags", false),
        (vec![format!("v=DKIM1; h=sha1; p={p}")], "h=", false),
        (vec![format!("v=DKIM1; h=; p={p}")], "h=", false),
        (vec![format!("v=DKIM1; s=tlsrpt; p={p}")], "s=", false),
        (vec![format!("v=DKIM1; s=; p={p}")], "s=", false),
        (vec![format!("v=DKIM1; P={p}")], "the tag P in capitals", true),
        (vec![format!("v=DKIM1; K=rsa; p={p}")], "the tag K in capitals", true),
        (vec![format!("V=DKIM1; p={p}")], "the tag V in capitals", true),
        (vec![format!("k=rsa; v=DKIM1; p={p}")], "v= is not the first tag", true),
        (vec![format!("v=DKIM1; k=RSA; p={p}")], "of type RSA", true),
        (vec![format!("v=DKIM1; h=SHA256; p={p}")], "h=", true),
        (vec![format!("v=DKIM1; s=EMAIL; p={p}")], "s=", true),
        (vec![format!("v=DKIM1; X=y; p={p}")], "", false),
        (vec![good.clone(), "v=DKIM1; p=".into()], "2 TXT records", true),
    ] {
        l.dns.remove_txt(ONE);
        for r in &records {
            l.dns.txt(ONE, r);
        }
        let e = dkim::ShellDkim::new(l.e.state.config.dns.clone()).published(ONE, &good).await.err().unwrap_or_default();
        let shown = l.cmd(&["Get-DkimSigningConfig"]).await;
        let agree = |text: &str| text.contains(said) && (said.is_empty() == e.is_empty());
        if !agree(&e) || !agree(&shown) || !shown.contains(if said.is_empty() { "Valid" } else { "CnameMissing" }) {
            wrong.push(format!("{records:?}: {e:?} instead of {said:?}, {shown}"));
        }
        let (conf, opts) = crate::dns::resolver_parts(&l.e.state.config.dns).unwrap();
        let verifier = MessageAuthenticator::new(conf, opts).unwrap();
        let verdict = verifier.verify_dkim(&message).await;
        let passes = verdict[0].result() == &DkimResult::Pass;
        if passes != (e.is_empty() || lenient) {
            wrong.push(format!("{records:?}: we say {e:?}, the verifier {:?}", verdict[0].result()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    l.dns.break_name(ONE);
    assert!(l.try_cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true"]).await.unwrap_err().contains("lookup failed"));
}

// ------------------------------------------------------------------------------------------ the cmdlets and the key change

#[tokio::test]
async fn from_the_first_cmdlet_to_a_signed_message() {
    let l = unsigned_lab().await;
    l.alice_sends("x@remote.test", OWN).await;
    let plain = l.one().await;
    let said = l.cmd(&["New-DkimSigningConfig", "-DomainName", "example.test", "-Enabled", "$true"]).await;
    let record = l.config().await.selector1.unwrap().record;
    assert!(said.contains(ONE) && said.contains(&record), "{said}");
    l.alice_sends("x@remote.test", OWN).await;
    assert!(!has_signature(&l.received(2).await.remove(1)), "not enabled yet");
    // The record appears right after a look for it: the earlier "no such name" must not stick.
    let e = l.try_cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true"]).await.unwrap_err();
    assert!(e.contains(ONE) && e.contains(&record), "{e}");
    l.dns.txt(ONE, &record);
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true"]).await;
    l.alice_sends("x@remote.test", OWN).await;
    let got = l.received(3).await.remove(2);
    assert_eq!(l.verified(&got).await, ["selector1"]);
    let text = |m: &str| m.split_once("From: Alice").unwrap().1.to_owned();
    assert_eq!(text(&got), text(&plain));
}

#[tokio::test]
async fn the_old_key_signs_until_the_date_and_the_record_are_there() {
    let l = lab().await;
    let keys = dkim::ShellDkim::new(l.e.state.config.dns.clone());
    let store = &l.e.state.store;
    let now = chrono::Utc::now().timestamp();
    let sent = async |n: usize| {
        l.alice_sends("x@remote.test", OWN).await;
        l.verified(&l.received(n).await.remove(n - 1)).await
    };
    l.cmd(&["Rotate-DkimSigningConfig", "example.test"]).await;
    l.publish(Selector::Selector2).await;
    let asked = l.dns.query_count(TWO);
    assert!(dkim::rotate_due(store, &keys, now).await);
    assert!(l.config().await.pending().is_some() && l.dns.query_count(TWO) == asked, "not due: no change and no DNS query");
    assert_eq!(sent(1).await, ["selector1"]);
    // Due, but the record is gone, then another one.
    let on = l.config().await.rotation.unwrap().on;
    l.dns.remove_txt(TWO);
    assert!(!dkim::rotate_due(store, &keys, on).await);
    l.dns.txt(TWO, "v=DKIM1; p=AA==");
    assert!(!dkim::rotate_due(store, &keys, on + 86400).await);
    assert!(l.try_cmd(&["Rotate-DkimSigningConfig", "example.test"]).await.is_err());
    assert_eq!(sent(2).await, ["selector1"]);
    l.publish(Selector::Selector2).await;
    assert!(dkim::rotate_due(store, &keys, on).await);
    assert_eq!(sent(3).await, ["selector2"]);
    let (set, c) = (store.load_dkim().await.unwrap(), l.config().await);
    assert!(c.selector1.is_some() && set.private_key(&c, Selector::Selector1).is_none(), "the public key stays, the private one is gone");
    // The next one goes back to selector1, whose parsed key must not be the old one.
    l.rotate_due(5).await;
    l.publish(Selector::Selector1).await;
    assert!(dkim::rotate_due(store, &keys, now).await);
    assert_eq!(sent(4).await, ["selector1"]);
}

struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_rotation_that_cannot_go_on_is_logged() {
    let l = lab().await;
    l.rotate_due(5).await;
    l.publish(Selector::Selector2).await;
    let (store, keys) = (&l.e.state.store, dkim::ShellDkim::new(l.e.state.config.dns.clone()));
    let now = chrono::Utc::now().timestamp();
    let log = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = { let log = log.clone(); move || Log(log.clone()) };
    let _guard = tracing::subscriber::set_default(tracing_subscriber::fmt().with_writer(writer).with_ansi(false).finish());
    let errors = || {
        let text = String::from_utf8(std::mem::take(&mut *log.lock().unwrap())).unwrap();
        text.lines().filter(|l| l.contains("ERROR")).collect::<Vec<_>>().join("\n")
    };
    let record = store.dir_meta("dkim_private_keys").await.unwrap().unwrap();
    let mut private: std::collections::HashMap<String, String> = serde_json::from_str(&record).unwrap();
    private.retain(|id, _| !id.ends_with("/selector2"));
    store.set_dir_meta("dkim_private_keys", Some(&serde_json::to_string(&private).unwrap())).await.unwrap();
    assert!(!dkim::rotate_due(store, &keys, now).await, "it waits");
    let said = errors();
    assert!(said.contains("example.test") && said.contains("selector2") && said.contains("missing in the store") && said.contains("-Force"), "{said}");
    // Before the date nothing has to happen; Get-DkimSigningConfig warns then.
    assert!(dkim::rotate_due(store, &keys, now - 3600).await && errors().is_empty());
    // A damaged entry is a missing one; that is said once, not at every look.
    let damaged = record.replacen("/selector2\":\"", "/selector2\":\"!", 1);
    store.set_dir_meta("dkim_private_keys", Some(&damaged)).await.unwrap();
    store.load_dkim().await.unwrap();
    let said = errors();
    assert!(said.contains("example.test") && said.contains("selector2") && said.contains("cannot be read") && !said.contains("selector1") && !private.values().any(|k| said.contains(&k[..20])), "{said}");
    store.load_dkim().await.unwrap();
    assert_eq!(errors(), "");
    store.set_dir_meta("dkim_private_keys", Some(&record[1..])).await.unwrap();
    store.load_dkim().await.unwrap();
    let said = errors();
    assert!(said.contains("private keys cannot be read") && !private.values().any(|k| said.contains(&k[..20])), "{said}");
    // The settings are another matter: nobody can tell what was in them.
    let settings = store.dir_meta("dkim_signing_configs").await.unwrap().unwrap();
    store.set_dir_meta("dkim_signing_configs", Some("[")).await.unwrap();
    assert!(!dkim::rotate_due(store, &keys, now).await, "asked again later");
    assert!(errors().contains("configurations cannot be read"));
    store.set_dir_meta("dkim_signing_configs", Some(&settings)).await.unwrap();
    // The way out that the text names.
    store.set_dir_meta("dkim_private_keys", Some(&serde_json::to_string(&private).unwrap())).await.unwrap();
    l.cmd(&["Rotate-DkimSigningConfig", "example.test", "-Force"]).await;
    l.publish(Selector::Selector2).await;
    let on = l.config().await.rotation.unwrap().on;
    assert!(dkim::rotate_due(store, &keys, on).await && l.config().await.active == Selector::Selector2);
}

/// Logs into the returned buffer until the guard goes.
fn captured() -> (Arc<std::sync::Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
    let log = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = { let log = log.clone(); move || Log(log.clone()) };
    let guard = tracing::subscriber::set_default(tracing_subscriber::fmt().with_writer(writer).with_ansi(false).finish());
    (log, guard)
}

/// The record of the private keys with another value for one selector of example.test.
fn with_key(record: &str, s: Selector, value: &str) -> String {
    let mut keys: std::collections::BTreeMap<String, String> = serde_json::from_str(record).unwrap();
    *keys.iter_mut().find(|(id, _)| id.ends_with(s.name())).unwrap().1 = value.into();
    serde_json::to_string(&keys).unwrap()
}

/// A running server has the key in memory when the stored one is damaged. Its record is still in DNS, so it goes on.
#[tokio::test]
async fn damage_to_the_store_does_not_stop_a_running_server_from_signing() {
    let other = STANDARD.encode(dkim::ShellDkim::new(Default::default()).generate().await.unwrap().0.pkcs8());
    for damage in ["AAAA", "!", other.as_str(), "the whole record"] {
        let l = lab().await;
        let (store, keys) = (&l.e.state.store, dkim::ShellDkim::new(l.e.state.config.dns.clone()));
        let now = chrono::Utc::now().timestamp();
        let signed = async || String::from_utf8(dkim::outgoing(store, true, OWN.as_bytes()).await.into_owned()).unwrap();
        // What the server does when it starts; no message was sent yet.
        assert_eq!(dkim::refresh(store, &mut None).await, None);
        let record = store.dir_meta("dkim_private_keys").await.unwrap().unwrap();
        let damaged = if damage == "the whole record" { record[1..].to_owned() } else { with_key(&record, Selector::Selector1, damage) };
        store.set_dir_meta("dkim_private_keys", Some(&damaged)).await.unwrap();
        let (log, _guard) = captured();
        for _ in 0..3 {
            dkim::rotate_due(store, &keys, now).await;
            dkim::refresh(store, &mut None).await;
            assert_eq!(l.verified(&signed().await).await, ["selector1"]);
        }
        let said = String::from_utf8(log.lock().unwrap().clone()).unwrap();
        assert_eq!(said.matches("goes on signing with the one it has in memory").count(), 1, "{said}");
        assert!(!said.contains(&record[60..100]) && !said.contains(&other[..40]), "{said}");
        // The cmdlets look at the store.
        assert!(l.cmd(&["Get-DkimSigningConfig"]).await.contains("NoDKIMKeys"), "{damage}");
        // Turned off, and then the store alone counts again.
        l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$false"]).await;
        assert!(!has_signature(&signed().await));
        assert!(l.try_cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true"]).await.is_err());
        dkim::refresh(store, &mut None).await;
        store.update_dkim(|s| { s.configs[0].enabled = true; Ok(()) }).await.unwrap();
        assert!(!has_signature(&signed().await), "{damage}: a key that was turned off came back");
        // Replaced: the old one is gone for good, also when the new one is damaged in turn.
        l.cmd(&["Rotate-DkimSigningConfig", "example.test", "-Force"]).await;
        assert!(!has_signature(&signed().await));
        l.publish(Selector::Selector1).await;
        l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true"]).await;
        assert_eq!(l.verified(&signed().await).await, ["selector1"]);
    }
}

/// An administrator took the key away or changed it, here or in another process: what is in memory must not sign again.
#[tokio::test]
async fn a_key_that_was_replaced_or_removed_is_never_taken_from_memory() {
    let l = lab().await;
    let (store, keys) = (&l.e.state.store, dkim::ShellDkim::new(l.e.state.config.dns.clone()));
    let other = Store::open(l.e._dir.path()).await.unwrap();
    let signed = async || String::from_utf8(dkim::outgoing(store, true, OWN.as_bytes()).await.into_owned()).unwrap();
    dkim::refresh(store, &mut None).await;
    assert!(has_signature(&signed().await));
    // Removed, then damaged: what is in the place of a removed key is not the key this server knew.
    let record = store.dir_meta("dkim_private_keys").await.unwrap().unwrap();
    store.set_dir_meta("dkim_private_keys", Some("{}")).await.unwrap();
    store.load_dkim().await.unwrap();
    assert!(!has_signature(&signed().await));
    store.set_dir_meta("dkim_private_keys", Some(&with_key(&record, Selector::Selector1, "AAAA"))).await.unwrap();
    store.load_dkim().await.unwrap();
    assert!(!has_signature(&signed().await));
    store.set_dir_meta("dkim_private_keys", Some(&record)).await.unwrap();
    store.load_dkim().await.unwrap();
    assert!(has_signature(&signed().await));
    // Rotated by another process, and the new key is damaged at once: neither of them signs.
    l.rotate_due(5).await;
    l.publish(Selector::Selector2).await;
    assert!(dkim::rotate_due(&other, &keys, chrono::Utc::now().timestamp()).await);
    let record = store.dir_meta("dkim_private_keys").await.unwrap().unwrap();
    store.set_dir_meta("dkim_private_keys", Some(&with_key(&record, Selector::Selector2, "AAAA"))).await.unwrap();
    assert_eq!(dkim::refresh(store, &mut None).await, None);
    assert!(!has_signature(&signed().await));
}

/// A key that is none must not take over, however right its record is.
#[tokio::test]
async fn a_rotation_waits_when_the_next_key_is_none() {
    let l = lab().await;
    l.rotate_due(5).await;
    l.publish(Selector::Selector2).await;
    let (store, keys) = (&l.e.state.store, dkim::ShellDkim::new(l.e.state.config.dns.clone()));
    let record = store.dir_meta("dkim_private_keys").await.unwrap().unwrap();
    let (log, _guard) = captured();
    for bad in ["AAAA".to_owned(), STANDARD.encode(keys.generate().await.unwrap().0.pkcs8())] {
        store.set_dir_meta("dkim_private_keys", Some(&with_key(&record, Selector::Selector2, &bad))).await.unwrap();
        assert!(!dkim::rotate_due(store, &keys, chrono::Utc::now().timestamp()).await);
        assert_eq!(l.config().await.active, Selector::Selector1);
        let said = String::from_utf8(std::mem::take(&mut *log.lock().unwrap())).unwrap();
        assert!(said.contains("selector2") && said.contains("damaged") && said.contains("-Force"), "{said}");
    }
    store.set_dir_meta("dkim_private_keys", Some(&record)).await.unwrap();
    assert!(dkim::rotate_due(store, &keys, chrono::Utc::now().timestamp()).await);
    assert_eq!(l.config().await.active, Selector::Selector2);
}

/// The server looks every three seconds and must not fill the log with one fault.
#[tokio::test]
async fn damaged_settings_are_logged_once_and_when_they_change_or_end() {
    let l = lab().await;
    let store = &l.e.state.store;
    let settings = store.dir_meta("dkim_signing_configs").await.unwrap().unwrap();
    let (log, _guard) = captured();
    let mut told = None;
    assert_eq!(dkim::refresh(store, &mut told).await, None);
    for broken in ["[", "{}"] {
        store.set_dir_meta("dkim_signing_configs", Some(broken)).await.unwrap();
        let text = dkim::refresh(store, &mut told).await.unwrap().unwrap_err();
        assert!(text.contains("cannot be read"), "{text}");
        for _ in 0..3 {
            assert_eq!(dkim::refresh(store, &mut told).await, None);
        }
    }
    assert!(has_signature(std::str::from_utf8(&dkim::outgoing(store, true, OWN.as_bytes()).await).unwrap()));
    store.set_dir_meta("dkim_signing_configs", Some(&settings)).await.unwrap();
    assert!(dkim::refresh(store, &mut told).await.unwrap().is_ok());
    assert_eq!(dkim::refresh(store, &mut told).await, None);
    assert_eq!(log.lock().unwrap().len(), 0, "the caller logs");
}

/// The steps of docs/dkim.md after a theft, in the order that comes naturally.
#[tokio::test]
async fn a_stolen_key_is_replaced_without_publishing_it_again() {
    let l = lab().await;
    let (store, keys) = (&l.e.state.store, dkim::ShellDkim::new(l.e.state.config.dns.clone()));
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$false"]).await;
    l.dns.replace_txt(ONE, "v=DKIM1; p=");
    l.cmd(&["Rotate-DkimSigningConfig", "example.test", "-Force"]).await;
    l.publish(Selector::Selector2).await;
    let on = l.config().await.rotation.unwrap().on;
    let log = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = { let log = log.clone(); move || Log(log.clone()) };
    let guard = tracing::subscriber::set_default(tracing_subscriber::fmt().with_writer(writer).with_ansi(false).finish());
    assert!(dkim::rotate_due(store, &keys, on).await);
    drop(guard);
    let said = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(said.lines().any(|l| l.contains(" WARN ") && l.contains("selector2") && l.contains("Set-DkimSigningConfig -Enabled $true")) && !said.contains("signs from now on"), "{said}");
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true"]).await;
    l.alice_sends("x@remote.test", OWN).await;
    assert_eq!(l.verified(&l.one().await).await, ["selector2"]);
}

/// The tasks of the server itself, started on a store where a rotation became due while no server ran.
#[tokio::test]
async fn a_server_that_starts_completes_the_rotation_and_sees_other_processes() {
    let l = lab().await;
    l.rotate_due(5).await;
    l.publish(Selector::Selector2).await;
    let mut state = l.e.state.clone();
    state.store = Store::open(l.e._dir.path()).await.unwrap();
    let signed = async || String::from_utf8(dkim::outgoing(&state.store, true, OWN.as_bytes()).await.into_owned()).unwrap();
    assert!(signed().await.contains("s=selector1"));
    let task = tokio::spawn(dkim::run(state.clone()));
    let mut waited = 0;
    while !signed().await.contains("s=selector2") {
        assert!(waited < 100, "the key did not change");
        waited += 1;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The other handle is another process: `exmail Set-DkimSigningConfig` next to the server.
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$false"]).await;
    let changed = std::time::Instant::now();
    while has_signature(&signed().await) {
        assert!(changed.elapsed() < Duration::from_secs(5), "not seen");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    task.abort();
}

/// Two servers' tasks and the cmdlets at once: one change of keys, and nothing of what the cmdlets set is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_task_and_the_cmdlets_at_the_same_time() {
    let l = lab().await;
    l.rotate_due(5).await;
    l.publish(Selector::Selector2).await;
    let other = Store::open(l.e._dir.path()).await.unwrap();
    let now = chrono::Utc::now().timestamp();
    let tasks: Vec<_> = [l.e.state.store.clone(), other, l.e.state.store.clone()]
        .into_iter()
        .map(|s| {
            let keys = dkim::ShellDkim::new(l.e.state.config.dns.clone());
            tokio::spawn(async move { dkim::rotate_due(&s, &keys, now).await })
        })
        .collect();
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-AdminDisplayName", "ours"]).await;
    l.cmd(&["Set-DkimSigningConfig", "example.test", "-Enabled", "$true", "-BodyCanonicalization", "Simple"]).await;
    for t in tasks {
        assert!(t.await.unwrap());
    }
    let c = l.config().await;
    assert!(c.active == Selector::Selector2 && c.enabled && c.admin_display_name == "ours" && c.body_canonicalization == ex_store::dkim::Canonicalization::Simple, "{c:?}");
    l.alice_sends("x@remote.test", OWN).await;
    assert_eq!(l.verified(&l.one().await).await, ["selector2"]);
}

/// Somebody who received a signed message sends it on with another header on top, which many clients show instead.
#[tokio::test]
async fn a_header_added_to_a_signed_message_breaks_the_signature() {
    let l = lab().await;
    let (conf, opts) = crate::dns::resolver_parts(&l.e.state.config.dns).unwrap();
    let auth = MessageAuthenticator::new(conf, opts).unwrap();
    let passes = async |raw: &str| {
        let m = AuthenticatedMessage::parse(raw.as_bytes()).unwrap();
        let r = auth.verify_dkim(&m).await;
        assert_eq!(r.len(), 1);
        r.iter().filter(|r| r.result() == &DkimResult::Pass).count()
    };
    let always = ["From", "Subject", "To", "Cc", "Reply-To", "MIME-Version", "Content-Type", "Content-Transfer-Encoding", "Content-Disposition"];
    let present = ["Sender", "Date", "Message-ID", "In-Reply-To", "References"];
    let lists = ["List-Id", "List-Unsubscribe", "List-Unsubscribe-Post"];
    // A message with every field, two of them twice; and one with a From only.
    let all: String = always[1..].iter().chain(&present).chain(&lists).map(|n| format!("{n}: v-{n}\r\n")).collect();
    let full = format!("From: alice@example.test\r\n{all}Subject: lower\r\nReferences: lower\r\n\r\nx\r\n");
    let bare = "From: alice@example.test\r\n\r\nx\r\n";
    queue_own(&l, full.as_bytes()).await;
    queue_own(&l, bare.as_bytes()).await;
    let got = l.received(2).await;
    let (full, bare) = if got[0].contains("v-Subject") { (&got[0], &got[1]) } else { (&got[1], &got[0]) };
    assert_eq!((passes(full).await, passes(bare).await), (1, 1), "{full}{bare}");
    for n in always.iter().chain(&present) {
        assert_eq!(passes(&format!("{n}: evil\r\n{full}")).await, 0, "{n} on top");
        assert_eq!(passes(&full.replacen("\r\n\r\n", &format!("\r\n{n}: evil\r\n\r\n"), 1)).await, 0, "{n} at the end");
    }
    for n in always {
        assert_eq!(passes(&format!("{n}: evil\r\n{bare}")).await, 0, "{n} where there was none");
    }
    // What servers and mailing lists add on the way does no harm.
    for n in present.iter().chain(&lists) {
        assert_eq!(passes(&format!("{n}: added\r\n{bare}")).await, 1, "{n}");
    }
    for n in ["List-Id", "List-Unsubscribe", "Received", "X-Spam"] {
        assert_eq!(passes(&format!("{n}: added\r\n{full}")).await, 1, "{n}");
    }
    // Every instance is covered.
    for value in ["v-Subject", "Subject: lower", "v-References", "References: lower", "v-List-Id"] {
        assert_eq!(passes(&full.replacen(value, "changed: x", 1)).await, 0, "{value}");
    }
    // The long h= is folded.
    let signature = &full[..full.find("From: alice").unwrap()];
    assert!(signature.lines().all(|l| l.starts_with("DKIM-Signature: ") || (l.starts_with('\t') && l.len() <= 78)), "{signature}");
}

// ------------------------------------------------------------------------------------------ whose mail is signed

/// Outside mail with alice's address in From that leaves again on each forwarding path is not signed, her own mail is.
#[tokio::test]
async fn a_forwarding_smtp_address() {
    let l = lab().await;
    l.cmd(&["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "far@remote.test"]).await;
    l.only_alices_own_is_signed("bob@example.test", false).await;
}

/// From bob himself, forwarded by bob's mailbox: the mailbox becomes the envelope sender's account, which proves nothing.
#[tokio::test]
async fn mail_forged_as_the_forwarding_mailbox_itself() {
    for redirect in [false, true] {
        let l = lab().await;
        if redirect {
            l.inbox_rule("bob@example.test", op::FORWARD, rules::FWD_PRESERVE_SENDER, "far@remote.test").await;
        } else {
            l.cmd(&["Set-Mailbox", "bob", "-ForwardingSmtpAddress", "far@remote.test"]).await;
        }
        // A foreign Sender makes the Redirection Agent take the mailbox as the envelope sender.
        let sender = if redirect { "" } else { "Sender: ext@evil.test\r\n" };
        l.outside_sends("bob@example.test", &format!("{sender}{}", FORGED.replace("alice@", "bob@"))).await;
        let got = l.one().await;
        assert_eq!(l.fake.got.lock().unwrap()[0].0, "bob@example.test", "the mailbox is the envelope sender");
        assert!(!has_signature(&got), "{got}");
    }
}

#[tokio::test]
async fn a_forwarding_address_to_a_contact_and_the_contact_itself() {
    let l = lab().await;
    l.e.state.store.create_contact("far@remote.test", "Far").await.unwrap();
    l.cmd(&["Set-Mailbox", "bob", "-ForwardingAddress", "far@remote.test"]).await;
    l.only_alices_own_is_signed("bob@example.test", false).await;
}

#[tokio::test]
async fn a_group_with_an_external_member() {
    let l = lab().await;
    l.e.state.store.create_contact("far@remote.test", "Far").await.unwrap();
    l.cmd(&["New-DistributionGroup", "-Name", "club", "-PrimarySmtpAddress", "club@example.test", "-Members", "far@remote.test"]).await;
    l.cmd(&["Set-DistributionGroup", "club", "-RequireSenderAuthenticationEnabled", "$false"]).await;
    l.only_alices_own_is_signed("club@example.test", false).await;
}

#[tokio::test]
async fn an_inbox_rule_that_redirects_or_delegates() {
    for (kind, flavor) in [(op::FORWARD, rules::FWD_PRESERVE_SENDER), (op::DELEGATE, 0)] {
        let l = lab().await;
        l.inbox_rule("bob@example.test", kind, flavor, "far@remote.test").await;
        l.only_alices_own_is_signed("bob@example.test", false).await;
    }
}

/// The first redirect resubmits the message as bob's own, which must not make it ours for the second one.
#[tokio::test]
async fn a_chain_of_redirects() {
    let l = lab().await;
    l.inbox_rule("bob@example.test", op::FORWARD, rules::FWD_PRESERVE_SENDER, "carol@example.test").await;
    l.inbox_rule("carol@example.test", op::FORWARD, rules::FWD_PRESERVE_SENDER, "far@remote.test").await;
    l.only_alices_own_is_signed("bob@example.test", false).await;
    let l = lab().await;
    l.inbox_rule("bob@example.test", op::FORWARD, rules::FWD_PRESERVE_SENDER, "carol@example.test").await;
    l.cmd(&["Set-Mailbox", "carol", "-ForwardingSmtpAddress", "far@remote.test"]).await;
    l.only_alices_own_is_signed("bob@example.test", false).await;
}

/// A forward by a rule is a new message of the mailbox owner.
#[tokio::test]
async fn an_inbox_rule_that_forwards_writes_a_message_of_its_own() {
    let l = lab().await;
    l.inbox_rule("bob@example.test", op::FORWARD, 0, "far@remote.test").await;
    l.outside_sends("bob@example.test", FORGED).await;
    let got = l.one().await;
    assert!(got.contains("From: Bob <bob@example.test>"), "{got}");
    assert_eq!(l.verified(&got).await, ["selector1"]);
}

#[tokio::test]
async fn a_moderated_recipient_and_a_moderating_transport_rule() {
    let l = lab().await;
    l.e.state.store.create_contact("far@remote.test", "Far").await.unwrap();
    l.cmd(&["New-DistributionGroup", "-Name", "club", "-PrimarySmtpAddress", "club@example.test", "-Members", "far@remote.test"]).await;
    l.cmd(&["Set-DistributionGroup", "club", "-RequireSenderAuthenticationEnabled", "$false", "-ModerationEnabled", "$true", "-ModeratedBy", "carol@example.test"]).await;
    l.only_alices_own_is_signed("club@example.test", true).await;
    let l = lab().await;
    l.cmd(&["New-AcceptedDomain", "-Name", "Relay", "-DomainName", "relay.test", "-DomainType", "ExternalRelay"]).await;
    l.cmd(&["New-TransportRule", "-Name", "Hold", "-SubjectContainsWords", "money,minutes", "-ModerateMessageByUser", "carol@example.test"]).await;
    l.only_alices_own_is_signed("x@relay.test", true).await;
}

/// The release of a message whose envelope sender is forged too: the requestor is alice's mailbox, the message is not hers.
#[tokio::test]
async fn a_moderated_message_with_a_forged_envelope() {
    let l = lab().await;
    l.e.state.store.create_contact("far@remote.test", "Far").await.unwrap();
    l.cmd(&["Set-Mailbox", "bob", "-ForwardingAddress", "far@remote.test", "-ModerationEnabled", "$true", "-ModeratedBy", "carol@example.test"]).await;
    deliver_raw(&l.e, "alice@example.test", "bob@example.test", format!("{FORGED}\r\n")).await;
    l.carol_approves().await;
    let got = l.one().await;
    assert!(got.contains("wire the money") && !has_signature(&got), "{got}");
}

/// The approval request is from the sender of the held message, so to an outside moderator it is signed only for our own.
#[tokio::test]
async fn an_approval_request_to_an_external_moderator() {
    let l = lab().await;
    l.e.state.store.create_contact("mod@remote.test", "Mod").await.unwrap();
    l.cmd(&["Set-Mailbox", "bob", "-ModerationEnabled", "$true", "-ModeratedBy", "mod@remote.test"]).await;
    deliver_raw(&l.e, "alice@example.test", "bob@example.test", format!("{FORGED}\r\n")).await;
    let got = l.one().await;
    assert!(got.contains("Approval requested:") && !has_signature(&got), "{got}");
    l.alice_sends("bob@example.test", OWN).await;
    assert_eq!(l.verified(&l.received(2).await.remove(1)).await, ["selector1"]);
}

/// A journal report has the From of the journaled message.
#[tokio::test]
async fn a_journal_report_to_an_external_archive() {
    let l = lab().await;
    l.cmd(&["New-JournalRule", "-Name", "All", "-JournalEmailAddress", "archive@remote.test", "-Enabled", "$true"]).await;
    l.only_alices_own_is_signed("bob@example.test", false).await;
}

#[tokio::test]
async fn a_transport_rule_that_redirects_or_copies() {
    for action in ["-RedirectMessageTo", "-BlindCopyTo"] {
        let l = lab().await;
        l.cmd(&["New-TransportRule", "R", "-SubjectContainsWords", "money,minutes", action, "far@remote.test"]).await;
        l.only_alices_own_is_signed("bob@example.test", false).await;
    }
}

#[tokio::test]
async fn a_relay_domain() {
    let l = lab().await;
    l.cmd(&["New-AcceptedDomain", "-Name", "Relay", "-DomainName", "relay.test", "-DomainType", "InternalRelay"]).await;
    l.only_alices_own_is_signed("x@relay.test", false).await;
}

/// Connectors that let an application server relay without a sign-in do not say who wrote the message.
#[tokio::test]
async fn an_anonymous_or_externally_secured_relay_connector() {
    for external in [false, true] {
        let l = lab().await;
        let mut new = vec!["New-ReceiveConnector", "-Name", "Relay", "-TransportRole", "FrontendTransport", "-Bindings", "0.0.0.0:25", "-RemoteIPRanges", "127.0.0.1"];
        new.extend(if external { ["-AuthMechanism", "ExternalAuthoritative", "-PermissionGroups", "ExchangeServers"].as_slice() } else { ["-PermissionGroups", "AnonymousUsers"].as_slice() });
        l.cmd(&new).await;
        if !external {
            l.cmd(&["Add-ADPermission", "-Identity", "Relay", "-User", "NT AUTHORITY\\ANONYMOUS LOGON", "-ExtendedRights", "ms-Exch-SMTP-Accept-Any-Recipient"]).await;
        }
        l.outside_sends("x@remote.test", FORGED).await;
        let got = l.one().await;
        assert!(!has_signature(&got), "{got}");
    }
}

/// What the receive connector lets an authenticated client send with somebody else's From is not signed.
#[tokio::test]
async fn an_authenticated_client_with_the_from_of_somebody_else() {
    let l = lab().await;
    let meeting = "Sender: alice@example.test\r\nFrom: bob@example.test\r\nSubject: s\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR";
    l.alice_sends("x@remote.test", meeting).await;
    assert!(!has_signature(&l.one().await), "bob did not send it");
    let nobody = "Sender: alice@example.test\r\nFrom: ceo@example.test\r\nSubject: s\r\n\r\nx";
    l.alice_sends("x@remote.test", nobody).await;
    assert!(!has_signature(&l.received(2).await.remove(1)), "there is no such mailbox");
    // On behalf of bob, with his permission.
    l.cmd(&["Set-Mailbox", "bob", "-GrantSendOnBehalfTo", "alice@example.test"]).await;
    l.alice_sends("x@remote.test", "Sender: alice@example.test\r\nFrom: bob@example.test\r\nSubject: s\r\n\r\nx").await;
    assert_eq!(l.verified(&l.received(3).await.remove(2)).await, ["selector1"]);
}

/// What a mailbox submits through the store, an automatic reply and a delivery report are ours.
#[tokio::test]
async fn submissions_automatic_replies_and_reports_are_signed() {
    let l = lab().await;
    let alice = l.account("alice@example.test").await;
    submit(&l.e.state, &alice, b"From: ally@example.test\r\nTo: x@remote.test\r\nSubject: s\r\n\r\ncaf\xc3\xa9\r\n", &[]).await.unwrap();
    assert_eq!(l.verified(&l.one().await).await, ["selector1"]);
    set_oof(&l.e, "bob@example.test", active_oof()).await;
    deliver_from(&l.e, "ext@remote.test", "bob@example.test", "").await;
    let reply = l.received(2).await.remove(1);
    assert!(reply.contains("Automatic reply"), "{reply}");
    assert_eq!(l.verified(&reply).await, ["selector1"]);
    deliver_from(&l.e, "ext@remote.test", "ghost@example.test", "").await;
    let ndr = l.received(3).await.remove(2);
    assert!(ndr.contains("Undeliverable") && ndr.contains("multipart/report"), "{ndr}");
    assert_eq!(l.verified(&ndr).await, ["selector1"]);
}
