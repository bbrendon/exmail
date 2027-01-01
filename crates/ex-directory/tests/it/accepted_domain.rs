//! `Get-/New-/Set-/Remove-AcceptedDomain` and `Get-Contact`/`Set-Contact`: every error text and order below was captured on the
//! lab Exchange (2026-12-22, ZZ-prefixed objects; `analysis/live/ecp/accepted-domain-*.txt`).

use ex_directory::shell::{Env, run};
use ex_store::Store;

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
}

async fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let env = Env {
        hostname: "dc1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    Lab { _dir: dir, store, env }
}

fn split(s: &str) -> Vec<String> {
    s.split_whitespace().map(|x| x.trim_matches('\'').to_owned()).collect()
}

impl Lab {
    /// (stdout, stderr) or the error text.
    async fn go(&self, line: &str) -> Result<(String, String), String> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &split(line), &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
    }
    async fn ok(&self, line: &str) -> String {
        self.go(line).await.unwrap_or_else(|e| panic!("{line}: {e}")).0
    }
    async fn warn(&self, line: &str) -> String {
        self.go(line).await.unwrap_or_else(|e| panic!("{line}: {e}")).1
    }
    async fn err(&self, line: &str) -> String {
        self.go(line).await.expect_err(line)
    }
}

fn names(table: &str) -> Vec<String> {
    let rows = table.lines().skip_while(|l| !l.starts_with("----"));
    rows.skip(1).filter_map(|l| l.split_whitespace().next()).map(str::to_owned).collect()
}

#[tokio::test]
async fn the_config_domain_is_the_default_and_cannot_be_removed() {
    let l = lab().await;
    let t = l.ok("Get-AcceptedDomain").await;
    assert_eq!(names(&t), ["contoso.com"]);
    assert!(t.contains("Authoritative") && t.contains("True"), "{t}");
    let fl = l.ok("Get-AcceptedDomain --fl DomainName,Default,AddressBookEnabled,ExchangeVersion,Identity").await;
    assert!(fl.contains("ExchangeVersion") && fl.contains("0.20 (15.0.0.0)") && fl.contains("AddressBookEnabled : True"), "{fl}");
    assert_eq!(l.err("Remove-AcceptedDomain contoso.com").await, "The default accepted domain can't be removed.");
    assert_eq!(l.err("Get-AcceptedDomain nosuch").await, "The operation couldn't be performed because object 'nosuch' couldn't be found on 'dc1.contoso.com'.");
    assert_eq!(l.err("Remove-AcceptedDomain nosuch").await, "The operation couldn't be performed because object 'nosuch' couldn't be found on 'dc1.contoso.com'.");
    // The domain name is not an identity (lab: `Get-AcceptedDomain zz1.example.test` after `-Name ZZ1`).
    l.ok("New-AcceptedDomain -Name ZZ1 -DomainName zz1.example.test").await;
    assert!(l.err("Get-AcceptedDomain zz1.example.test").await.contains("couldn't be found"));
}

#[tokio::test]
async fn new_creates_in_order_and_refuses_duplicates() {
    let l = lab().await;
    let t = l.ok("New-AcceptedDomain -Name ZZ1 -DomainName zz1.example.test").await;
    assert!(t.contains("ZZ1") && t.contains("zz1.example.test") && t.contains("Authoritative") && t.contains("False"), "{t}");
    l.ok("New-AcceptedDomain -Name ZZ3 -DomainName *.zz3.example.test -DomainType InternalRelay").await;
    l.ok("New-AcceptedDomain -Name ZZ4 -DomainName bad_domain").await;
    // Creation order, as AD returns them; only the first domain of the organization is the default.
    assert_eq!(names(&l.ok("Get-AcceptedDomain").await), ["contoso.com", "ZZ1", "ZZ3", "ZZ4"]);
    assert_eq!(names(&l.ok("Get-AcceptedDomain ZZ*").await), ["ZZ1", "ZZ3", "ZZ4"]);
    assert_eq!(l.err("New-AcceptedDomain -Name ZZ1b -DomainName zz1.example.test").await, "The accepted domain zz1.example.test already exists.");
    assert_eq!(l.err("New-AcceptedDomain -Name ZZ7 -DomainName ZZ1.EXAMPLE.test").await, "The accepted domain ZZ1.EXAMPLE.test already exists.");
    assert_eq!(l.err("New-AcceptedDomain -Name ZZ9 -DomainName *.zz1.example.test").await, "The accepted domain zz1.example.test already exists.");
    // A subdomain is another domain.
    l.ok("New-AcceptedDomain -Name ZZ8 -DomainName sub.zz1.example.test -DomainType ExternalRelay").await;
    // The name is the AD object's name: same name, other domain.
    assert_eq!(
        l.err("New-AcceptedDomain -Name ZZ1 -DomainName zz1b.example.test").await,
        "Active Directory operation failed on dc1.contoso.com. The object 'CN=ZZ1,CN=Accepted Domains,CN=Transport Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,DC=contoso,DC=com' already exists."
    );
    let e = l.err("New-AcceptedDomain -Name ZZ10 -DomainName a..b").await;
    assert!(e.starts_with("Cannot process argument transformation on parameter 'DomainName'. Cannot convert value \"a..b\" to type \"Microsoft.Exchange.Data.SmtpDomainWithSubdomains\"."), "{e}");
    let e = l.err("New-AcceptedDomain -Name ZZ11 -DomainName zz11.test -DomainType Bogus").await;
    assert!(e.contains("DomainType") && e.contains("Authoritative, ExternalRelay, InternalRelay"), "{e}");
    // `AddressBookEnabled` follows the type.
    let fl = l.ok("Get-AcceptedDomain ZZ8 --fl AddressBookEnabled").await;
    assert!(fl.contains("False"), "{fl}");
}

#[tokio::test]
async fn the_star_domain_rules() {
    let l = lab().await;
    assert_eq!(l.err("New-AcceptedDomain -Name ZZS -DomainName *").await, "The * domain cannot be marked as Authoritative.");
    let w = l.warn("New-AcceptedDomain -Name ZZS -DomainName * -DomainType ExternalRelay").await;
    assert!(w.contains("Configuring '*' as an accepted domain creates an open relay that isn't recommended."), "{w}");
    // The warning comes before the process-time check of `-MakeDefault`; a type check comes before the warning.
    assert_eq!(l.err("Set-AcceptedDomain ZZS -MakeDefault $true").await, "The * domain cannot be the default accepted domain.");
    assert_eq!(l.err("Set-AcceptedDomain ZZS -DomainType Authoritative").await, "The * domain cannot be marked as Authoritative.");
}

#[tokio::test]
async fn set_make_default_match_sub_domains_pending_removal() {
    let l = lab().await;
    l.ok("New-AcceptedDomain -Name ZZ1 -DomainName zz1.example.test").await;
    l.ok("New-AcceptedDomain -Name ZZ2 -DomainName zz2.example.test -DomainType InternalRelay").await;
    l.ok("Set-AcceptedDomain ZZ1 -MakeDefault $true").await;
    let t = l.ok("Get-AcceptedDomain").await;
    let row = |n: &str| t.lines().find(|l| l.starts_with(n)).unwrap().trim_end().to_owned();
    assert!(row("contoso.com").ends_with("False") && row("ZZ1").ends_with("True"), "{t}");
    assert_eq!(l.err("Remove-AcceptedDomain ZZ1").await, "The default accepted domain can't be removed.");
    // `MatchSubDomains` only on an InternalRelay domain; the check also runs when the type changes.
    l.ok("Set-AcceptedDomain ZZ2 -MatchSubDomains $true").await;
    assert_eq!(l.err("Set-AcceptedDomain ZZ1 -MatchSubDomains $true").await, "MatchSubDomains can only be enabled on an InternalRelay domain.");
    assert_eq!(l.err("Set-AcceptedDomain ZZ2 -DomainType Authoritative").await, "MatchSubDomains can only be enabled on an InternalRelay domain.");
    assert!(l.ok("Get-AcceptedDomain ZZ2 --fl DomainType,MatchSubDomains").await.contains("InternalRelay"));
    // The type changes without touching `AddressBookEnabled`.
    l.ok("Set-AcceptedDomain ZZ1 -DomainType ExternalRelay").await;
    assert!(l.ok("Get-AcceptedDomain ZZ1 --fl DomainType,AddressBookEnabled").await.contains("AddressBookEnabled : True"));
    // Rename; a taken name is an AD error; nothing changed is a warning.
    l.ok("Set-AcceptedDomain ZZ1 -Name ZZ1x").await;
    assert!(l.err("Set-AcceptedDomain ZZ1x -Name ZZ2").await.contains("CN=ZZ2,CN=Accepted Domains") && l.err("Set-AcceptedDomain ZZ1x -Name ZZ2").await.ends_with("already exists."));
    assert_eq!(l.warn("Set-AcceptedDomain ZZ1x -MakeDefault $false").await.trim(), "WARNING: The command completed successfully but no settings of 'ZZ1x' have been modified.");
    // Pending removal: later changes are refused; the default cannot be marked.
    assert_eq!(l.err("Set-AcceptedDomain ZZ1x -PendingRemoval $true").await, "The default accepted domain can't be removed.");
    l.ok("Set-AcceptedDomain ZZ2 -PendingRemoval $true").await;
    assert_eq!(l.err("Set-AcceptedDomain ZZ2 -AddressBookEnabled $false").await, "The accepted domain zz2.example.test is pending removal. You can't modify settings for this accepted domain.");
    // A wildcard identity that matches several objects.
    l.ok("New-AcceptedDomain -Name ZZ5 -DomainName zz5.example.test").await;
    assert_eq!(l.err("Remove-AcceptedDomain ZZ*").await, "The operation couldn't be performed because 'ZZ*' matches multiple entries.");
    // Back to the original default, then the ZZ domains go.
    l.ok("Set-AcceptedDomain contoso.com -MakeDefault $true").await;
    for n in ["ZZ1x", "ZZ2", "ZZ5"] {
        l.ok(&format!("Remove-AcceptedDomain {n}")).await;
    }
    assert_eq!(names(&l.ok("Get-AcceptedDomain").await), ["contoso.com"]);
}

#[tokio::test]
async fn a_removed_config_domain_stays_removed() {
    let mut l = lab().await;
    l.env.domains = vec!["contoso.com".into(), "second.test".into()];
    // The config file's domains are listed in its order; removing one keeps it away although the file still names it.
    assert_eq!(names(&l.ok("Get-AcceptedDomain").await), ["contoso.com", "second.test"]);
    l.ok("Remove-AcceptedDomain second.test").await;
    assert_eq!(names(&l.ok("Get-AcceptedDomain").await), ["contoso.com"]);
}

#[tokio::test]
async fn contacts() {
    let l = lab().await;
    l.ok("New-MailContact -Name ZZct1 -ExternalEmailAddress zzct1@example.test").await;
    let t = l.ok("Get-Contact ZZct1").await;
    assert_eq!(names(&t), ["ZZct1"]);
    assert_eq!(l.err("Get-Contact nosuchzz").await, "The operation couldn't be performed because object 'nosuchzz' couldn't be found on 'dc1.contoso.com'.");
    // A mail contact is not a user (lab: `Get-User ZZct1` finds nothing).
    assert!(l.err("Get-User ZZct1").await.contains("couldn't be found"));
    l.ok("Set-Contact ZZct1 -Notes hello").await;
    assert!(l.ok("Get-Contact ZZct1 --fl Notes,RecipientType").await.contains("MailContact"));
}

#[tokio::test]
async fn a_store_without_the_list_is_seeded_from_the_config_domains_and_the_set_is_cached() {
    use ex_directory::transport::accepteddomain as ad;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert!(store.dir_meta("accepted_domains").await.unwrap().is_none() && store.accepted_domains_cached().is_none());
    let seed = vec!["Contoso.com".to_owned(), "ad.contoso.com".to_owned()];
    let set = ad::prime(&store, &seed).await.unwrap();
    assert_eq!(set.default_name(), Some("Contoso.com"));
    assert!(set.is_authoritative("CONTOSO.com") && set.is_authoritative("ad.contoso.com") && !set.is_accepted("sub.contoso.com"));
    assert!(set.entries().iter().all(|e| e.address_book_enabled && e.is_authoritative()));
    // A second start changes nothing.
    let before = store.dir_meta("accepted_domains").await.unwrap();
    ad::prime(&store, &seed).await.unwrap();
    assert_eq!(store.dir_meta("accepted_domains").await.unwrap(), before);
    // A domain added to the file later is merged, and is not the default.
    let more = vec!["Contoso.com".to_owned(), "ad.contoso.com".to_owned(), "new.test".to_owned()];
    let set = ad::prime(&store, &more).await.unwrap();
    assert_eq!(set.default_name(), Some("Contoso.com"));
    assert!(set.is_authoritative("new.test"));
}

#[tokio::test]
async fn a_removed_config_domain_stays_removed_and_the_default_follows_set_accepted_domain() {
    use ex_directory::transport::accepteddomain as ad;
    let l = lab().await;
    let seed = vec!["contoso.com".to_owned(), "second.test".to_owned()];
    ad::prime(&l.store, &seed).await.unwrap();
    let mut env = Env { domains: seed.clone(), ..lab_env(&l) };
    env.domains = seed.clone();
    let go = |line: &str| {
        let (store, env, args) = (&l.store, &env, split(line));
        async move {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            run(store, env, &args, &mut out, &mut err).await.map_err(|e| e.0)
        }
    };
    go("Set-AcceptedDomain second.test -MakeDefault $true").await.unwrap();
    assert_eq!(l.store.accepted_domains_cached().unwrap().default_name(), Some("second.test"));
    go("Remove-AcceptedDomain contoso.com").await.unwrap();
    let set = ad::prime(&l.store, &seed).await.unwrap();
    assert!(!set.is_accepted("contoso.com"), "removed with the cmdlet: it does not come back from the file");
    assert_eq!(set.names(), ["second.test"]);
}

#[tokio::test]
async fn a_change_of_another_process_is_picked_up_by_the_refresh() {
    use ex_directory::transport::accepteddomain as ad;
    let l = lab().await;
    ad::prime(&l.store, &["contoso.com".to_owned()]).await.unwrap();
    // A second process (the command line) has its own store handle and its own cache.
    let other = Store::open(l._dir.path()).await.unwrap();
    ad::prime(&other, &["contoso.com".to_owned()]).await.unwrap();
    let env = Env { domains: vec!["contoso.com".into()], ..lab_env(&l) };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    run(&other, &env, &split("New-AcceptedDomain -Name ZZ -DomainName zz.test -DomainType InternalRelay"), &mut out, &mut err).await.unwrap();
    assert!(!l.store.accepted_domains_cached().unwrap().is_accepted("zz.test"));
    ad::refresh(&l.store).await.unwrap();
    let set = l.store.accepted_domains_cached().unwrap();
    assert!(set.is_internal("zz.test") && !set.is_authoritative("zz.test"));
}

fn lab_env(l: &Lab) -> Env {
    Env {
        hostname: "dc1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: l._dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    }
}
