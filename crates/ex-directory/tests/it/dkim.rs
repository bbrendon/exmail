//! The DKIM cmdlets on a directory, with made-up keys and a made-up DNS. The real ones are in the tests of `ex-smtp`.

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{ErrorCategory, invoke_as};
use ex_directory::shell::{BoxFut, DkimKeys, Env, Value, run};
use ex_directory::{Directory, Options};
use ex_store::Store;
use ex_store::dkim::{PrivateKey, Selector};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Key number n is `PRIVATEn` with the record value `v=DKIM1; k=rsa; p=PUBLICn`.
#[derive(Default)]
struct Fake {
    made: AtomicUsize,
    dns: Mutex<HashMap<String, String>>,
    silent: Mutex<bool>,
    /// Making a key takes a while, as a real one does.
    slow: Mutex<bool>,
}

impl DkimKeys for Fake {
    fn generate(&self) -> BoxFut<'_, Result<(PrivateKey, String), String>> {
        let n = self.made.fetch_add(1, Ordering::SeqCst) + 1;
        let slow = *self.slow.lock().unwrap();
        Box::pin(async move {
            if slow {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok((PrivateKey::from_pkcs8(format!("PRIVATE{n}").into_bytes()), format!("v=DKIM1; k=rsa; p=PUBLIC{n}")))
        })
    }

    fn usable(&self, key: &PrivateKey, value: &str) -> bool {
        std::str::from_utf8(key.pkcs8()).ok().and_then(|k| k.strip_prefix("PRIVATE")).is_some_and(|n| value == format!("v=DKIM1; k=rsa; p=PUBLIC{n}"))
    }

    fn published<'a>(&'a self, name: &'a str, value: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            if *self.silent.lock().unwrap() {
                std::future::pending::<()>().await;
            }
            match self.dns.lock().unwrap().get(name) {
                None => Err("there is no such name in DNS".into()),
                Some(v) if v == value => Ok(()),
                Some(_) => Err("the published key is a different key".into()),
            }
        })
    }
}

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
    fake: Arc<Fake>,
}

async fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let fake = Arc::new(Fake::default());
    let env = Env {
        hostname: "ex1.contoso.com".into(),
        domains: vec!["contoso.com".into(), "fabrikam.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: Some(fake.clone()),
        certificates: None,
    };
    Lab { _dir: dir, store, env, fake }
}

/// The record value of key n.
fn value(n: usize) -> String {
    format!("v=DKIM1; k=rsa; p=PUBLIC{n}")
}

impl Lab {
    /// Output and warnings. A private key in either, or in an error, fails the test, whatever it is about.
    async fn run(&self, line: &str) -> Result<(String, String), String> {
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        self.run_args(&args).await
    }

    async fn run_args(&self, args: &[String]) -> Result<(String, String), String> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = run(&self.store, &self.env, args, &mut out, &mut err).await;
        let (out, err) = (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap());
        // `PRIVATE` as text, as base64 and as the bytes of a Debug output.
        for shown in [&out, &err, &format!("{result:?}")] {
            assert!(!shown.contains("PRIVATE") && !shown.contains("UFJJVkFUR") && !shown.contains("80, 82, 73"), "{args:?}: {shown}");
        }
        result.map(|()| (out, err)).map_err(|e| e.0)
    }

    async fn ok(&self, line: &str) -> (String, String) {
        self.run(line).await.unwrap_or_else(|e| panic!("{line}: {e}"))
    }

    async fn err(&self, line: &str) -> String {
        self.run(line).await.map(|o| panic!("{line}: {o:?}")).unwrap_err()
    }

    fn publish(&self, name: &str, n: usize) {
        self.fake.dns.lock().unwrap().insert(name.into(), value(n));
    }

    /// contoso.com with key 1 published and enabled.
    async fn enabled(&self) {
        self.ok("New-DkimSigningConfig contoso.com $false").await;
        self.publish("selector1._domainkey.contoso.com", 1);
        self.ok("Set-DkimSigningConfig contoso.com -Enabled $true").await;
    }

    /// The value of one property in the list view.
    async fn prop(&self, name: &str) -> String {
        let (out, _) = self.ok(&format!("Get-DkimSigningConfig contoso.com --fl {name}")).await;
        out.trim().split_once(':').unwrap_or_else(|| panic!("{name}: {out}")).1.trim().to_owned()
    }

    /// The store loses the private key of a selector of contoso.com.
    async fn lose(&self, s: Selector) {
        let id = format!("{}/{}", self.store.load_dkim().await.unwrap().configs[0].guid, s.name());
        let mut keys: HashMap<String, String> = serde_json::from_str(&self.store.dir_meta("dkim_private_keys").await.unwrap().unwrap()).unwrap();
        assert!(keys.remove(&id).is_some(), "{id}");
        self.store.set_dir_meta("dkim_private_keys", Some(&serde_json::to_string(&keys).unwrap())).await.unwrap();
    }

    /// Puts something else in the place of the private key of a selector of contoso.com.
    async fn replace_key(&self, s: Selector, value: &str) {
        let id = format!("{}/{}", self.store.load_dkim().await.unwrap().configs[0].guid, s.name());
        let mut keys: HashMap<String, String> = serde_json::from_str(&self.store.dir_meta("dkim_private_keys").await.unwrap().unwrap()).unwrap();
        assert!(keys.insert(id, value.into()).is_some());
        self.store.set_dir_meta("dkim_private_keys", Some(&serde_json::to_string(&keys).unwrap())).await.unwrap();
    }

    async fn caller(&self, address: &str) -> RbacContext {
        let snap = Directory::with_options(self.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let rbac = Rbac::load(&self.store).await.unwrap();
        RbacContext::load(&rbac, &snap, self.store.account_by_address(address).await.unwrap().unwrap().id)
    }
}

#[tokio::test]
async fn new_makes_a_disabled_configuration_and_says_what_to_publish() {
    let l = lab().await;
    for (line, domain) in [("New-DkimSigningConfig -DomainName Contoso.COM. -Enabled $true -AdminDisplayName main", "contoso.com"), ("New-DkimSigningConfig fabrikam.com $false -KeySize 2048 -HeaderCanonicalization simple -BodyCanonicalization Simple", "fabrikam.com")] {
        let n = if domain == "contoso.com" { 1 } else { 2 };
        let (out, warned) = l.ok(line).await;
        assert!(out.contains(domain) && out.contains("False") && out.contains("CnameMissing"), "{out}");
        assert!(warned.contains(&format!("selector1._domainkey.{domain}")) && warned.contains(&value(n)), "{warned}");
        assert_eq!(warned.contains("Enabled False"), n == 1, "says that it did not do what was asked: {warned}");
    }
    let (out, _) = l.ok("Get-DkimSigningConfig contoso.com --fl").await;
    for (name, v) in [
        ("Domain", "contoso.com"), ("Name", "contoso.com"), ("Identity", "contoso.com"), ("AdminDisplayName", "main"), ("Enabled", "False"), ("Status", "CnameMissing"),
        ("HeaderCanonicalization", "Relaxed"), ("BodyCanonicalization", "Relaxed"), ("Algorithm", "RsaSHA256"), ("Selector1KeySize", "2048"), ("Selector2KeySize", ""),
        ("Selector1CNAME", ""), ("Selector2CNAME", ""), ("Selector1PublicKey", &value(1)), ("Selector2PublicKey", ""), ("RotateOnDate", ""),
        ("SelectorBeforeRotateOnDate", "selector1"), ("SelectorAfterRotateOnDate", "selector1"),
    ] {
        let line = out.lines().find(|l| l.split(':').next().unwrap().trim() == name).unwrap_or_else(|| panic!("{name} in {out}"));
        assert_eq!(line.split_once(':').unwrap().1.trim(), v, "{name}");
    }
    let (out, _) = l.ok("Get-DkimSigningConfig fabrikam.com --fl HeaderCanonicalization,BodyCanonicalization").await;
    assert_eq!(out.matches("Simple").count(), 2, "{out}");
}

#[tokio::test]
async fn new_refuses_what_it_cannot_sign_for() {
    let l = lab().await;
    l.ok("New-DkimSigningConfig contoso.com $false").await;
    assert!(l.err("New-DkimSigningConfig CONTOSO.com $false").await.contains("already"));
    for other in ["example.org", "sub.contoso.com"] {
        assert!(l.err(&format!("New-DkimSigningConfig {other} $false")).await.contains("accepted domain"), "{other}");
    }
    for bad in ["*.contoso.com", "*", "contoso", "a@contoso.com", "contoso..com"] {
        assert!(l.err(&format!("New-DkimSigningConfig {bad} $false")).await.contains("domain name"), "{bad}");
    }
    let e = l.err("New-DkimSigningConfig fabrikam.com $false -KeySize 1024").await;
    assert!(e.contains("2048") && e.contains("RFC 8301"), "{e}");
    assert!(l.err("New-DkimSigningConfig fabrikam.com $false -KeySize 4096").await.contains("2048"));
    assert!(l.err("New-DkimSigningConfig fabrikam.com").await.contains("Enabled"));
    assert!(l.err("New-DkimSigningConfig -Enabled $true").await.contains("DomainName"));
    assert!(l.err("New-DkimSigningConfig fabrikam.com $false -BodyCanonicalization Strict").await.contains("Relaxed"));
    assert_eq!(l.fake.made.load(Ordering::SeqCst), 1, "no key is made for a refused command");
    // A sub-domain of a wildcard domain is a domain of ours; one that only `*` accepts is not.
    l.ok("New-AcceptedDomain sub -DomainName *.tailspin.com -DomainType InternalRelay").await;
    l.ok("New-AcceptedDomain all -DomainName * -DomainType ExternalRelay").await;
    l.ok("New-DkimSigningConfig eu.tailspin.com $false").await;
    l.ok("New-DkimSigningConfig tailspin.com $false").await;
    assert!(l.err("New-DkimSigningConfig example.org $false").await.contains("accepted domain"));
    let (out, _) = l.ok("New-DkimSigningConfig fabrikam.com $false -WhatIf").await;
    assert!(out.contains("fabrikam.com") && l.store.load_dkim().await.unwrap().configs.len() == 3, "{out}");
}

#[tokio::test]
async fn get_finds_one_or_lists_all() {
    let l = lab().await;
    assert_eq!(l.ok("Get-DkimSigningConfig").await, (String::new(), String::new()));
    l.ok("New-DkimSigningConfig contoso.com $false").await;
    l.ok("New-DkimSigningConfig fabrikam.com $false").await;
    let (guid, dn) = (l.prop("Guid").await, l.prop("DistinguishedName").await);
    for ident in ["CONTOSO.com", &guid, &dn] {
        let (out, _) = l.run_args(&["Get-DkimSigningConfig".into(), ident.into()]).await.unwrap();
        assert!(out.contains("contoso.com") && !out.contains("fabrikam.com"), "{ident}: {out}");
    }
    // As documented for the cloud: an identity that does not exist is like none.
    for line in ["Get-DkimSigningConfig", "Get-DkimSigningConfig nosuch.example", "Get-DkimSigningConfig -Identity nosuch.example"] {
        let (out, _) = l.ok(line).await;
        assert!(out.contains("contoso.com") && out.contains("fabrikam.com"), "{line}: {out}");
        let head = out.lines().find(|l| !l.trim().is_empty()).unwrap();
        assert_eq!(head.split_whitespace().collect::<Vec<_>>(), ["Domain", "Enabled", "Status"]);
    }
}

#[tokio::test]
async fn get_shows_the_state_of_the_record_and_does_not_hang() {
    let l = lab().await;
    l.ok("New-DkimSigningConfig contoso.com $false").await;
    l.ok("New-DkimSigningConfig fabrikam.com $false").await;
    l.publish("selector1._domainkey.contoso.com", 1);
    l.publish("selector1._domainkey.fabrikam.com", 9);
    let (out, warned) = l.ok("Get-DkimSigningConfig").await;
    let status = |d: &str| out.lines().find(|l| l.starts_with(d)).unwrap().split_whitespace().last().unwrap().to_owned();
    assert_eq!((status("contoso.com").as_str(), status("fabrikam.com").as_str()), ("Valid", "CnameMissing"));
    assert!(warned.contains("selector1._domainkey.fabrikam.com") && warned.contains("different key") && !warned.contains("contoso"), "{warned}");
    // A DNS that does not answer: both are asked at once, and the cmdlet gives up after a few seconds.
    *l.fake.silent.lock().unwrap() = true;
    let started = Instant::now();
    let (out, warned) = l.ok("Get-DkimSigningConfig").await;
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    assert!(out.matches("CnameMissing").count() == 2 && warned.matches("did not answer").count() == 2, "{out} {warned}");
}

#[tokio::test]
async fn set_enables_only_what_dns_confirms() {
    let l = lab().await;
    l.ok("New-DkimSigningConfig contoso.com $false").await;
    let e = l.err("Set-DkimSigningConfig contoso.com -Enabled $true -BodyCanonicalization Simple").await;
    assert!(e.contains("no such name") && e.contains("selector1._domainkey.contoso.com") && e.contains(&value(1)), "{e}");
    assert!(e.contains("don't publish it again: Rotate-DkimSigningConfig -Force"), "a record revoked after a theft: {e}");
    assert_eq!((l.prop("Enabled").await, l.prop("BodyCanonicalization").await), ("False".into(), "Relaxed".into()), "nothing of a failed command is kept");
    l.publish("selector1._domainkey.contoso.com", 7);
    assert!(l.err("Set-DkimSigningConfig contoso.com -Enabled $true").await.contains("different key"));
    l.publish("selector1._domainkey.contoso.com", 1);
    l.ok("Set-DkimSigningConfig -Identity contoso.com -Enabled $true -AdminDisplayName ours").await;
    assert_eq!((l.prop("Enabled").await, l.prop("Status").await, l.prop("AdminDisplayName").await), ("True".into(), "Valid".into(), "ours".into()));
    // The rest needs no DNS, nor does turning signing off.
    l.fake.dns.lock().unwrap().clear();
    l.ok("Set-DkimSigningConfig contoso.com -HeaderCanonicalization Simple -AdminDisplayName $null").await;
    assert_eq!((l.prop("Enabled").await, l.prop("HeaderCanonicalization").await, l.prop("AdminDisplayName").await), ("True".into(), "Simple".into(), String::new()));
    let (_, warned) = l.ok("Set-DkimSigningConfig contoso.com -HeaderCanonicalization Simple").await;
    assert!(warned.contains("no settings of 'contoso.com' have been modified"), "{warned}");
    l.ok("Set-DkimSigningConfig contoso.com -Enabled $false").await;
    assert_eq!(l.prop("Enabled").await, "False");
    assert!(l.err("Set-DkimSigningConfig nosuch.example -Enabled $false").await.contains("couldn't be found"));
    assert!(l.err("Set-DkimSigningConfig contoso.com -PublishTxtRecords").await.contains("PublishTxtRecords"));
}

#[tokio::test]
async fn a_domain_that_is_no_longer_accepted_cannot_be_enabled() {
    let l = lab().await;
    l.ok("New-DkimSigningConfig fabrikam.com $false").await;
    l.publish("selector1._domainkey.fabrikam.com", 1);
    l.ok("Remove-AcceptedDomain fabrikam.com").await;
    assert!(l.err("Set-DkimSigningConfig fabrikam.com -Enabled $true").await.contains("accepted domain"));
    l.ok("Set-DkimSigningConfig fabrikam.com -AdminDisplayName old").await;
}

#[tokio::test]
async fn rotate_makes_the_next_key_and_the_old_one_goes_on() {
    let l = lab().await;
    l.ok("New-DkimSigningConfig contoso.com $false").await;
    assert!(l.err("Rotate-DkimSigningConfig contoso.com").await.contains("enabled"));
    l.publish("selector1._domainkey.contoso.com", 1);
    l.ok("Set-DkimSigningConfig contoso.com -Enabled $true").await;
    assert!(l.err("Rotate-DkimSigningConfig contoso.com -KeySize 1024").await.contains("RFC 8301"));
    let before = chrono::Utc::now().timestamp();
    let (out, warned) = l.ok("Rotate-DkimSigningConfig contoso.com").await;
    assert!(out.is_empty() && warned.contains("selector2._domainkey.contoso.com") && warned.contains(&value(2)), "{out} {warned}");
    let set = l.store.dkim().await.unwrap();
    let c = &set.configs[0];
    let on = c.pending().unwrap().on;
    assert!((before + 96 * 3600..before + 96 * 3600 + 60).contains(&on), "four days");
    assert!(c.active == Selector::Selector1 && set.private_key(c, Selector::Selector2) == Some(&PrivateKey::from_pkcs8(b"PRIVATE2".to_vec())));
    assert_eq!((l.prop("SelectorBeforeRotateOnDate").await, l.prop("SelectorAfterRotateOnDate").await), ("selector1".into(), "selector2".into()));
    let date = l.prop("RotateOnDate").await;
    assert!(!date.is_empty() && warned.contains(&date), "{date} {warned}");
    assert_eq!((l.prop("Status").await, l.prop("Selector2PublicKey").await, l.prop("Selector2KeySize").await), ("Valid".into(), value(2), "2048".into()));
    let (_, warned) = l.ok("Get-DkimSigningConfig").await;
    assert!(warned.contains("selector2._domainkey.contoso.com"), "the next record is missing: {warned}");
    assert!(l.err("Rotate-DkimSigningConfig contoso.com").await.contains(&date), "one at a time");
    assert_eq!(l.fake.made.load(Ordering::SeqCst), 2, "a refused command makes no key");
}

#[tokio::test]
async fn a_rotation_that_is_overdue_is_shown_and_the_next_one_goes_back() {
    let l = lab().await;
    l.enabled().await;
    l.ok("Rotate-DkimSigningConfig contoso.com").await;
    let past = chrono::Utc::now().timestamp() - 10;
    l.store.update_dkim(|s| { s.configs[0].rotation.as_mut().unwrap().on = past; Ok(()) }).await.unwrap();
    let (_, warned) = l.ok("Get-DkimSigningConfig").await;
    assert!(warned.contains("selector1 goes on signing"), "{warned}");
    assert!(l.err("Rotate-DkimSigningConfig contoso.com").await.contains("selector2"));
    let guid = l.store.dkim().await.unwrap().configs[0].guid.clone();
    assert!(l.store.update_dkim(|s| Ok(s.complete_rotation(&guid, &value(2), past))).await.unwrap());
    // After the change the old public key is still there, and the next key takes its selector.
    assert_eq!((l.prop("SelectorBeforeRotateOnDate").await, l.prop("SelectorAfterRotateOnDate").await, l.prop("Selector1PublicKey").await), ("selector1".into(), "selector2".into(), value(1)));
    let (_, warned) = l.ok("Rotate-DkimSigningConfig contoso.com").await;
    assert!(warned.contains("selector1._domainkey.contoso.com") && warned.contains(&value(3)) && warned.contains("eplace"), "{warned}");
    assert_eq!((l.prop("SelectorBeforeRotateOnDate").await, l.prop("SelectorAfterRotateOnDate").await), ("selector2".into(), "selector1".into()));
}

#[tokio::test]
async fn force_replaces_the_key_that_waits() {
    let l = lab().await;
    l.enabled().await;
    l.ok("Rotate-DkimSigningConfig contoso.com").await;
    let e = l.err("Rotate-DkimSigningConfig contoso.com").await;
    assert!(e.contains("-Force"), "the way out: {e}");
    // Overdue by a wrong clock, stolen, or gone from the store, and signing turned off because of the theft.
    for (n, state) in ["overdue", "disabled", "lost"].into_iter().enumerate() {
        let n = n + 3;
        l.store.update_dkim(|s| { s.configs[0].rotation.as_mut().unwrap().on = 5; Ok(()) }).await.unwrap();
        match state {
            "disabled" => { l.ok("Set-DkimSigningConfig contoso.com -Enabled $false").await; }
            "lost" => l.lose(Selector::Selector2).await,
            _ => {}
        }
        let before = chrono::Utc::now().timestamp();
        let (_, warned) = l.ok("Rotate-DkimSigningConfig contoso.com -Force").await;
        assert!(warned.contains("Replace the DNS record of selector2") && warned.contains("selector2._domainkey.contoso.com") && warned.contains(&value(n)), "{state}: {warned}");
        assert_eq!((warned.contains("selector1 goes on signing, and its record must stay"), warned.contains("signing is turned off")), (state == "overdue", state != "overdue"), "{warned}");
        let set = l.store.load_dkim().await.unwrap();
        let c = &set.configs[0];
        let on = c.pending().unwrap().on;
        assert!((before + 96 * 3600..before + 96 * 3600 + 60).contains(&on), "{state}: the four days start again");
        assert_eq!((c.active, c.enabled), (Selector::Selector1, state == "overdue"));
        assert_eq!(c.key(Selector::Selector2).unwrap().record, value(n));
        assert_eq!(set.private_key(c, Selector::Selector2), Some(&PrivateKey::from_pkcs8(format!("PRIVATE{n}").into_bytes())), "{state}");
        assert!(set.private_key(c, Selector::Selector1).is_some());
        // The key before does not take over any more, although somebody may have published it.
        let guid = c.guid.clone();
        assert!(!l.store.update_dkim(|s| Ok(s.complete_rotation(&guid, &value(n - 1), i64::MAX))).await.unwrap());
    }
}

/// Each of the two tells an administrator which record to publish, so the second must not replace the key of the first.
#[tokio::test]
async fn two_forced_changes_at_once_make_one_key() {
    for waiting in [false, true] {
        let l = lab().await;
        l.enabled().await;
        if waiting {
            l.ok("Rotate-DkimSigningConfig contoso.com").await;
        }
        *l.fake.slow.lock().unwrap() = true;
        let line = "Rotate-DkimSigningConfig contoso.com -Force";
        // Store writers of one task may not overlap: each command has its own.
        let l = std::rc::Rc::new(l);
        let local = tokio::task::LocalSet::new();
        let start = || { let l = l.clone(); local.spawn_local(async move { l.run(line).await }) };
        let (a, b) = (start(), start());
        let (a, b) = local.run_until(async { (a.await.unwrap(), b.await.unwrap()) }).await;
        let (done, refused) = if a.is_ok() { (a, b) } else { (b, a) };
        let (shown, refused) = (done.unwrap().1, refused.unwrap_err());
        assert!(refused.contains("another command"), "{refused}");
        let record = l.store.load_dkim().await.unwrap().configs[0].key(Selector::Selector2).unwrap().record.clone();
        assert!(shown.contains(&record), "{shown}");
    }
}

/// Somebody whose key was stolen turns signing off and revokes the record before anything else.
#[tokio::test]
async fn force_starts_a_rotation_while_signing_is_disabled() {
    let l = lab().await;
    l.enabled().await;
    l.ok("Set-DkimSigningConfig contoso.com -Enabled $false").await;
    l.publish("selector1._domainkey.contoso.com", 99);
    let e = l.err("Rotate-DkimSigningConfig contoso.com").await;
    assert!(e.contains("isn't enabled") && e.contains("-Force"), "{e}");
    let (_, warned) = l.ok("Rotate-DkimSigningConfig contoso.com -Force").await;
    let enable = "Set-DkimSigningConfig -Identity contoso.com -Enabled $true";
    assert!(warned.contains(&value(2)) && warned.contains("Publish this DNS record") && warned.contains("turned off") && warned.contains(enable) && !warned.contains("must stay"), "{warned}");
    let set = l.store.load_dkim().await.unwrap();
    let c = &set.configs[0];
    assert!(!c.enabled && c.active == Selector::Selector1 && c.pending().is_some());
    // Until the change, enabling says to wait and not only to publish the old key.
    let e = l.err("Set-DkimSigningConfig contoso.com -Enabled $true").await;
    assert!(e.contains("selector2 takes over") && e.contains("revoked"), "{e}");
    assert!(!l.ok("Get-DkimSigningConfig").await.1.contains(enable), "not yet");
    l.publish("selector2._domainkey.contoso.com", 2);
    let guid = c.guid.clone();
    assert!(l.store.update_dkim(|s| Ok(s.complete_rotation(&guid, &value(2), i64::MAX))).await.unwrap());
    let (out, warned) = l.ok("Get-DkimSigningConfig").await;
    assert!(out.contains("Valid") && warned.contains("selector2") && warned.contains(enable), "{out} {warned}");
    l.ok("Set-DkimSigningConfig contoso.com -Enabled $true").await;
    assert_eq!(l.ok("Get-DkimSigningConfig").await.1, "");
}

/// Nobody can tell what is in the record of the private keys: only what makes new keys or turns signing off goes on.
#[tokio::test]
async fn private_keys_damaged_as_a_whole_are_only_overwritten_by_force() {
    let l = lab().await;
    l.enabled().await;
    l.ok("New-DkimSigningConfig fabrikam.com $false").await;
    l.ok("New-AcceptedDomain third -DomainName tailspin.com").await;
    let damaged = "{\"x\":\"UFJJVkFURTE";
    l.store.set_dir_meta("dkim_private_keys", Some(damaged)).await.unwrap();
    let (out, warned) = l.ok("Get-DkimSigningConfig").await;
    assert!(out.matches("NoDKIMKeys").count() == 2 && warned.matches("-Force makes a new one").count() == 2 && warned.contains("damaged"), "{out} {warned}");
    let made = l.fake.made.load(Ordering::SeqCst);
    for line in ["Set-DkimSigningConfig contoso.com -AdminDisplayName x", "Set-DkimSigningConfig contoso.com -BodyCanonicalization Simple", "Set-DkimSigningConfig contoso.com -Enabled $true", "New-DkimSigningConfig tailspin.com $false", "Rotate-DkimSigningConfig contoso.com"] {
        let e = l.err(line).await;
        assert!(e.contains("damaged") && e.contains("-Force"), "{line}: {e}");
    }
    assert_eq!((l.prop("AdminDisplayName").await, l.fake.made.load(Ordering::SeqCst)), (String::new(), made));
    l.ok("Set-DkimSigningConfig contoso.com -Enabled $false").await;
    assert_eq!(l.prop("Enabled").await, "False");
    assert_eq!(l.store.dir_meta("dkim_private_keys").await.unwrap().unwrap(), damaged);
    let (_, warned) = l.ok("Rotate-DkimSigningConfig fabrikam.com -Force").await;
    assert!(warned.contains("other domains too: contoso.com."), "{warned}");
    let (_, warned) = l.ok("Rotate-DkimSigningConfig contoso.com -Force").await;
    assert!(!warned.contains("other domains"), "{warned}");
    assert_eq!(l.ok("Get-DkimSigningConfig").await.0.matches("CnameMissing").count(), 2);
}

/// Text that decodes but is no key, or is the key of another record, and text that does not even decode.
#[tokio::test]
async fn a_private_key_that_is_none_counts_as_missing_everywhere() {
    for bad in ["AAAA", "UFJJVkFURTk=", "!"] {
        let l = lab().await;
        l.enabled().await;
        l.ok("New-DkimSigningConfig fabrikam.com $false").await;
        l.replace_key(Selector::Selector1, bad).await;
        let (out, warned) = l.ok("Get-DkimSigningConfig contoso.com").await;
        assert!(out.contains("NoDKIMKeys") && warned.contains("selector1") && warned.contains("damaged in the store"), "{bad}: {out} {warned}");
        let e = l.err("Set-DkimSigningConfig contoso.com -Enabled $true").await;
        assert!(e.contains("damaged in the store") && e.contains("-Force"), "{bad}: {e}");
        assert!(l.err("Rotate-DkimSigningConfig contoso.com").await.contains("damaged in the store"), "{bad}");
        // Other changes say so and leave it in place, also those of another domain.
        for line in ["Set-DkimSigningConfig contoso.com -AdminDisplayName x", "Set-DkimSigningConfig fabrikam.com -AdminDisplayName x", "Rotate-DkimSigningConfig fabrikam.com -Force"] {
            let (_, warned) = l.ok(line).await;
            assert!(warned.contains("selector1 of contoso.com") && warned.contains("damaged"), "{bad} {line}: {warned}");
            assert!(l.store.dir_meta("dkim_private_keys").await.unwrap().unwrap().contains(&format!("\"{bad}\"")), "{bad} {line}");
        }
        let (_, warned) = l.ok("Rotate-DkimSigningConfig contoso.com -Force").await;
        assert!(warned.contains("selector1._domainkey.contoso.com") && warned.contains("isn't signed until") && !warned.contains("goes on signing") && !warned.contains("count as missing"), "{bad}: {warned}");
        assert_eq!((l.prop("Enabled").await, l.prop("RotateOnDate").await), ("False".into(), String::new()));
        assert!(!l.store.dir_meta("dkim_private_keys").await.unwrap().unwrap().contains(&format!("\"{bad}\"")), "{bad}");
        // The key that waits.
        l.publish("selector1._domainkey.contoso.com", 4);
        l.ok("Set-DkimSigningConfig contoso.com -Enabled $true").await;
        l.ok("Rotate-DkimSigningConfig contoso.com").await;
        l.replace_key(Selector::Selector2, bad).await;
        let (_, warned) = l.ok("Get-DkimSigningConfig contoso.com").await;
        assert!(warned.contains("The next key of contoso.com, of selector2, is damaged in the store"), "{bad}: {warned}");
    }
}

#[tokio::test]
async fn control_characters_do_not_reach_the_terminal() {
    let l = lab().await;
    let run = |args: &[&str]| args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    for bad in ["a\u{1b}[2Jb", "a\nb", "a\u{9b}b", "a\u{7f}", "a\u{202e}b", "a\u{2066}b", "a\u{200f}b"] {
        for line in [run(&["New-DkimSigningConfig", "fabrikam.com", "$false", "-AdminDisplayName", bad]), run(&["Set-DkimSigningConfig", "contoso.com", "-AdminDisplayName", bad]), run(&["Set-DkimSigningConfig", bad, "-Enabled", "$false"]), run(&["Rotate-DkimSigningConfig", bad]), run(&["New-DkimSigningConfig", bad, "$false"])] {
            if line[0] == "Set-DkimSigningConfig" && l.store.load_dkim().await.unwrap().configs.is_empty() {
                l.ok("New-DkimSigningConfig contoso.com $false -AdminDisplayName Müller").await;
            }
            let e = l.run_args(&line).await.map(|o| panic!("{line:?}: {o:?}")).unwrap_err();
            assert!(!e.contains(|c: char| c.is_control() || ('\u{200e}'..='\u{2069}').contains(&c)), "{e:?}");
            assert!(e.contains(if line.contains(&"-AdminDisplayName".to_string()) { "AdminDisplayName" } else { "a\\" }), "{e}");
        }
    }
    assert_eq!(l.prop("AdminDisplayName").await, "Müller");
    assert!(l.err("Rotate-DkimSigningConfig münchen").await.contains("'münchen'"), "other text stays readable");
}

#[tokio::test]
async fn force_without_a_key_that_waits_is_an_ordinary_rotation() {
    let l = lab().await;
    l.ok("New-DkimSigningConfig contoso.com $false").await;
    l.publish("selector1._domainkey.contoso.com", 1);
    l.ok("Set-DkimSigningConfig contoso.com -Enabled $true").await;
    let (_, warned) = l.ok("Rotate-DkimSigningConfig contoso.com -Force").await;
    assert!(warned.contains("Publish this DNS record") && warned.contains(&value(2)), "{warned}");
    assert_eq!((l.prop("Selector1PublicKey").await, l.prop("Enabled").await), (value(1), "True".into()));
}

#[tokio::test]
async fn force_replaces_the_key_that_should_sign_and_is_gone() {
    for waiting in [false, true] {
        let l = lab().await;
        l.enabled().await;
        if waiting {
            l.ok("Rotate-DkimSigningConfig contoso.com").await;
        }
        let made = l.fake.made.load(Ordering::SeqCst);
        l.lose(Selector::Selector1).await;
        let (_, warned) = l.ok("Get-DkimSigningConfig").await;
        assert!(warned.contains("isn't signed") && warned.contains("Rotate-DkimSigningConfig -Identity contoso.com -Force"), "{warned}");
        let e = l.err("Rotate-DkimSigningConfig contoso.com").await;
        assert!(e.contains("selector1 is missing") && e.contains("-Force"), "{e}");
        assert_eq!(l.fake.made.load(Ordering::SeqCst), made, "a refused command makes no key");
        let new = value(made + 1);
        let (_, warned) = l.ok("Rotate-DkimSigningConfig contoso.com -Force").await;
        assert!(warned.contains("selector1._domainkey.contoso.com") && warned.contains(&new) && warned.contains("Set-DkimSigningConfig -Identity contoso.com -Enabled $true"), "{warned}");
        // The key that waited may be published already, and nothing here names it any more.
        assert_eq!(warned.contains("selector2._domainkey.contoso.com") && warned.contains("v=DKIM1; p="), waiting, "{warned}");
        assert_eq!((l.prop("Enabled").await, l.prop("RotateOnDate").await, l.prop("Selector1PublicKey").await, l.prop("Selector2PublicKey").await), ("False".into(), String::new(), new, String::new()));
        // The old record is still there, so signing starts only with the new one.
        assert!(l.err("Set-DkimSigningConfig contoso.com -Enabled $true").await.contains("different key"));
        l.publish("selector1._domainkey.contoso.com", made + 1);
        l.ok("Set-DkimSigningConfig contoso.com -Enabled $true").await;
        assert_eq!(l.prop("Status").await, "Valid");
        l.ok("Rotate-DkimSigningConfig contoso.com").await;
    }
}

#[tokio::test]
async fn get_warns_when_the_key_that_waits_is_gone() {
    let l = lab().await;
    l.enabled().await;
    l.ok("Rotate-DkimSigningConfig contoso.com").await;
    l.publish("selector2._domainkey.contoso.com", 2);
    assert_eq!(l.ok("Get-DkimSigningConfig").await.1, "");
    l.lose(Selector::Selector2).await;
    let (out, warned) = l.ok("Get-DkimSigningConfig").await;
    assert!(out.contains("Valid") && warned.contains("selector2") && warned.contains("missing in the store") && warned.contains("Rotate-DkimSigningConfig -Identity contoso.com -Force"), "{out} {warned}");
}

#[tokio::test]
async fn cmdlets_at_the_same_time_keep_each_others_changes() {
    let l = std::rc::Rc::new(lab().await);
    l.enabled().await;
    let local = tokio::task::LocalSet::new();
    let start = |line: &'static str| {
        let l = l.clone();
        local.spawn_local(async move { l.run(line).await })
    };
    let (a, b, c, d) = (
        start("Rotate-DkimSigningConfig contoso.com"),
        start("Rotate-DkimSigningConfig contoso.com"),
        start("Set-DkimSigningConfig contoso.com -AdminDisplayName x"),
        start("Set-DkimSigningConfig contoso.com -Enabled $true -BodyCanonicalization Simple"),
    );
    let (a, b, c, d) = local.run_until(async { (a.await.unwrap(), b.await.unwrap(), c.await.unwrap(), d.await.unwrap()) }).await;
    assert!(a.is_ok() != b.is_ok(), "one of the two: {a:?} {b:?}");
    c.unwrap();
    d.unwrap();
    assert_eq!((l.prop("AdminDisplayName").await, l.prop("BodyCanonicalization").await, l.prop("Enabled").await), ("x".into(), "Simple".into(), "True".into()));
    let set = l.store.load_dkim().await.unwrap();
    let cfg = &set.configs[0];
    let private = set.private_key(cfg, Selector::Selector2).unwrap().pkcs8();
    assert!(cfg.key(Selector::Selector2).unwrap().record.ends_with(&String::from_utf8_lossy(private)[7..]), "the stored halves belong together");
}

#[tokio::test]
async fn the_role_of_the_cmdlets_is_transport_hygiene() {
    let l = lab().await;
    for (a, n) in [("ann@contoso.com", "Ann"), ("bob@contoso.com", "Bob"), ("cy@contoso.com", "Cy")] {
        l.store.create_account(a, n, None).await.unwrap();
    }
    for (group, who) in [("Organization Management", "bob@contoso.com"), ("Hygiene Management", "cy@contoso.com")] {
        l.run_args(&["Add-RoleGroupMember", group, "-Member", who].map(str::to_owned)).await.unwrap();
    }
    let s = |v: &str| Value::Str(v.into());
    for who in ["bob@contoso.com", "cy@contoso.com"] {
        let c = l.caller(who).await;
        let domain = if who.starts_with("bob") { "contoso.com" } else { "fabrikam.com" };
        let r = invoke_as(&l.store, &l.env, &c, "New-DkimSigningConfig", &[("DomainName", s(domain)), ("Enabled", Value::Bool(false))]).await;
        assert!(r.is_ok(), "{who}");
        l.publish(&format!("selector1._domainkey.{domain}"), l.fake.made.load(Ordering::SeqCst));
        assert!(invoke_as(&l.store, &l.env, &c, "Set-DkimSigningConfig", &[("Identity", s(domain)), ("Enabled", Value::Bool(true))]).await.is_ok(), "{who}");
        assert!(invoke_as(&l.store, &l.env, &c, "Rotate-DkimSigningConfig", &[("Identity", s(domain))]).await.is_ok(), "{who}");
        let force = [("Identity", s(domain)), ("Force", Value::Bool(true))];
        assert!(invoke_as(&l.store, &l.env, &c, "Rotate-DkimSigningConfig", &force).await.is_ok(), "{who}: the role has the parameter");
        assert_eq!(invoke_as(&l.store, &l.env, &c, "Get-DkimSigningConfig", &[]).await.map(|o| o.objects.len()).unwrap_or(0), if who.starts_with("bob") { 1 } else { 2 });
    }
    let ann = l.caller("ann@contoso.com").await;
    let e = invoke_as(&l.store, &l.env, &ann, "Get-DkimSigningConfig", &[]).await.err().unwrap();
    assert_eq!(e.record.category, ErrorCategory::PermissionDenied);
    let (out, _) = l.ok("Get-ManagementRole -Cmdlet Rotate-DkimSigningConfig").await;
    assert!(out.contains("Transport Hygiene"), "{out}");
}
