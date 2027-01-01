//! The accepted domains are the one list mail flow reads: a domain added or removed with the cmdlets is in force at the
//! next RCPT TO, relay domains pass unknown recipients on, authoritative domains refuse them.
//! Lab: analysis/live/accepted-domain-mailflow.txt.

use super::*;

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
}

async fn session(e: &Env) -> Client {
    let addr = start(e, Mode::Relay, Limits::default()).await;
    let mut c = Client::connect(addr).await;
    c.reply().await;
    c.expect("EHLO sender.remote.test", 250).await;
    c.expect("MAIL FROM:<ext@remote.test>", 250).await;
    c
}

const NOT_ACCEPTED: &str = "5.7.54 SMTP; Unable to relay recipient in non-accepted domain";

#[tokio::test]
async fn a_domain_added_or_removed_at_run_time_is_in_force_at_once() {
    let e = env().await;
    let mut c = session(&e).await;
    assert_eq!(c.expect("RCPT TO:<x@zz-new.test>", 550).await, NOT_ACCEPTED);
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZNew", "-DomainName", "zz-new.test", "-DomainType", "InternalRelay"]).await;
    c.expect("RCPT TO:<x@zz-new.test>", 250).await;
    c.expect("RCPT TO:<x@ZZ-NEW.test>", 250).await;
    cmd(&e, &["Remove-AcceptedDomain", "ZZNew"]).await;
    assert_eq!(c.expect("RCPT TO:<x@zz-new.test>", 550).await, NOT_ACCEPTED);
}

#[tokio::test]
async fn relay_domains_pass_unknown_recipients_on_and_authoritative_ones_refuse_them() {
    let e = env().await;
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZInt", "-DomainName", "zz-int.test", "-DomainType", "InternalRelay"]).await;
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZExt", "-DomainName", "zz-ext.test", "-DomainType", "ExternalRelay"]).await;
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZAuth", "-DomainName", "zz-auth.test", "-DomainType", "Authoritative"]).await;
    let mut c = session(&e).await;
    assert!(c.expect("RCPT TO:<nobody@zz-auth.test>", 550).await.starts_with("5.1.10 RESOLVER.ADR.RecipientNotFound"));
    assert!(c.expect("RCPT TO:<nobody@example.test>", 550).await.starts_with("5.1.10"));
    c.expect("RCPT TO:<someone@zz-int.test>", 250).await;
    c.expect("RCPT TO:<someone@zz-ext.test>", 250).await;
    c.expect("RCPT TO:<alice@example.test>", 250).await;
    c.expect("DATA", 354).await;
    c.raw(format!("{}.\r\n", MSG).as_bytes()).await;
    assert_eq!(c.reply().await.0, 250);
    // The relay recipients are queued for the send connectors; the mailbox is delivered at once.
    let mut queued = vec![];
    for f in std::fs::read_dir(queue::queue_dir(&e.state)).unwrap().filter_map(Result::ok).filter(|f| f.path().extension().is_some_and(|x| x == "json")) {
        let entry: queue::Entry = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
        queued.extend(entry.rcpts);
    }
    queued.sort();
    assert_eq!(queued, ["someone@zz-ext.test", "someone@zz-int.test"]);
    assert_eq!(inbox(&e, "alice@example.test").await.len(), 1);
}

#[tokio::test]
async fn an_address_book_enabled_relay_domain_looks_the_recipient_up() {
    // The Recipient Filter agent does the lookup (`[antispam]` on).
    let e = env_with("[antispam]\nenabled = true\n").await;
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZInt", "-DomainName", "zz-int.test", "-DomainType", "InternalRelay"]).await;
    let mut c = session(&e).await;
    c.expect("RCPT TO:<someone@zz-int.test>", 250).await;
    cmd(&e, &["Set-AcceptedDomain", "ZZInt", "-AddressBookEnabled", "$true"]).await;
    assert!(c.expect("RCPT TO:<someone@zz-int.test>", 550).await.starts_with("5.1.10 RESOLVER.ADR.RecipientNotFound"));
    // An authoritative domain whose address book is off is not looked up at RCPT (Exchange reports it after DATA).
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZAuth", "-DomainName", "zz-auth.test"]).await;
    cmd(&e, &["Set-AcceptedDomain", "ZZAuth", "-AddressBookEnabled", "$false"]).await;
    c.expect("RCPT TO:<nobody@zz-auth.test>", 250).await;
}

#[tokio::test]
async fn sub_domains_match_by_star_and_match_sub_domains() {
    let e = env().await;
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZStar", "-DomainName", "*.zz-star.test", "-DomainType", "InternalRelay"]).await;
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZSub", "-DomainName", "zz-sub.test", "-DomainType", "InternalRelay"]).await;
    let mut c = session(&e).await;
    c.expect("RCPT TO:<a@zz-star.test>", 250).await;
    c.expect("RCPT TO:<a@x.y.zz-star.test>", 250).await;
    assert_eq!(c.expect("RCPT TO:<a@x.zz-sub.test>", 550).await, NOT_ACCEPTED);
    cmd(&e, &["Set-AcceptedDomain", "ZZSub", "-MatchSubDomains", "$true"]).await;
    c.expect("RCPT TO:<a@x.zz-sub.test>", 250).await;
    assert_eq!(c.expect("RCPT TO:<a@zz-substitute.test>", 550).await, NOT_ACCEPTED);
}

#[tokio::test]
async fn the_wildcard_domain_accepts_everything() {
    let e = env().await;
    cmd(&e, &["New-AcceptedDomain", "-Name", "ZZAll", "-DomainName", "*", "-DomainType", "ExternalRelay"]).await;
    let mut c = session(&e).await;
    c.expect("RCPT TO:<a@anything.test>", 250).await;
}
