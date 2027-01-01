//! The certificate cmdlets on a store, with a made-up server behind them. The real one is in the tests of `ex-server`.

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{ErrorCategory, invoke_as};
use ex_directory::shell::{AcmeState, Certificates, Env, FoundCertificate, FoundCertificates, Value, Wait, run};
use ex_directory::{Directory, Options};
use ex_store::Store;
use ex_store::acme::{AcmeConfig, LETS_ENCRYPT};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Fake {
    found: Mutex<FoundCertificates>,
    unreadable: Mutex<Option<String>>,
    tls: Mutex<bool>,
    state: Mutex<AcmeState>,
}

impl Certificates for Fake {
    fn found(&self) -> Result<FoundCertificates, String> {
        self.unreadable.lock().unwrap().clone().map_or_else(|| Ok(self.found.lock().unwrap().clone()), Err)
    }
    fn tls_section(&self) -> bool {
        *self.tls.lock().unwrap()
    }
    fn read_roots(&self, file: &str) -> Result<Vec<String>, String> {
        if file == "root.pem" { Ok(vec!["ROOT".into()]) } else { Err(format!("{file} holds no certificate")) }
    }
    fn describe_root(&self, root: &str) -> String {
        format!("CN=Private {root}")
    }
    fn acme_state(&self, _: &AcmeConfig, _: i64) -> Result<AcmeState, String> {
        self.unreadable.lock().unwrap().clone().map_or_else(|| Ok(self.state.lock().unwrap().clone()), Err)
    }
}

struct Lab {
    dir: tempfile::TempDir,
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
        dkim: None,
        certificates: Some(fake.clone()),
    };
    Lab { dir, store, env, fake }
}

impl Lab {
    /// Output and warnings.
    async fn run(&self, line: &str) -> Result<(String, String), String> {
        let args: Vec<String> = line.split(' ').map(|a| a.replace('_', " ")).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = run(&self.store, &self.env, &args, &mut out, &mut err).await;
        result.map(|()| (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())).map_err(|e| e.0)
    }
    async fn ok(&self, line: &str) -> (String, String) {
        self.run(line).await.unwrap_or_else(|e| panic!("{line}: {e}"))
    }
    async fn err(&self, line: &str) -> String {
        self.run(line).await.map(|o| panic!("{line}: {o:?}")).unwrap_err()
    }
    async fn prop(&self, name: &str) -> String {
        let (out, _) = self.ok(&format!("Get-AcmeConfig --fl {name}")).await;
        out.trim().split_once(':').unwrap_or_else(|| panic!("{name}: {out}")).1.trim().to_owned()
    }
    async fn enabled(&self) {
        self.ok("Set-AcmeConfig -AcceptTermsOfService $true -Enabled $true").await;
    }
}

fn two() -> FoundCertificates {
    let c = FoundCertificate {
        subject: "CN=mail.contoso.com".into(),
        issuer: "O=Evil\u{1b}[2J\u{202e} CA".into(),
        serial_number: "0A".into(),
        thumbprint: "AB12".into(),
        not_before: 0,
        not_after: 86400,
        domains: vec!["mail.contoso.com".into(), "autodiscover.contoso.com".into()],
        key_bits: Some(256),
        has_private_key: Some(true),
        self_signed: false,
        status: "Valid",
        services: vec!["IMAP", "POP", "IIS", "SMTP"],
    };
    let other = FoundCertificate { subject: "CN=old".into(), thumbprint: "CD34".into(), domains: vec!["old.contoso.com".into()], has_private_key: None, self_signed: true, status: "Untrusted", services: vec![], ..c.clone() };
    FoundCertificates { certificates: vec![c, other], warnings: vec!["a \u{7} warning".into()] }
}

#[tokio::test]
async fn certificates_are_shown_and_chosen_as_in_exchange() {
    let l = lab().await;
    *l.fake.found.lock().unwrap() = two();
    let (out, warned) = l.ok("Get-ExchangeCertificate").await;
    let head: Vec<&str> = out.lines().find(|l| l.contains("Thumbprint")).unwrap().split_whitespace().collect();
    assert_eq!(head, ["Thumbprint", "Services", "Subject"]);
    assert!(out.contains("IMAP, POP, IIS, SMTP") && out.contains("None") && warned.contains("a \\u{7} warning"), "{out}{warned}");
    let (out, _) = l.ok("Get-ExchangeCertificate ab:12 --fl").await;
    let names: Vec<&str> = out.lines().filter_map(|l| l.split_once(':')).map(|(n, _)| n.trim()).collect();
    assert_eq!(
        names,
        [
            "AccessRules", "CertificateDomains", "HasPrivateKey", "IsSelfSigned", "Issuer", "NotAfter", "NotBefore", "PublicKeySize", "RootCAType", "SerialNumber", "Services",
            "Status", "Subject", "Thumbprint"
        ]
    );
    assert!(!out.contains('\u{1b}') && !out.contains('\u{202e}') && out.contains("Evil\\u{1b}[2J\\u{202e} CA"), "{out}");
    let shown = |out: &str| (out.contains("AB12"), out.contains("CD34"));
    for (line, expect) in [
        ("Get-ExchangeCertificate AB12", (true, false)),
        ("Get-ExchangeCertificate ex1\\cd34", (false, true)),
        ("Get-ExchangeCertificate -Identity FFFF", (true, true)),
        ("Get-ExchangeCertificate -Thumbprint cd_34", (false, true)),
        ("Get-ExchangeCertificate -Server ex1.contoso.com", (true, true)),
        ("Get-ExchangeCertificate -DomainName OLD.contoso.com", (false, true)),
        ("Get-ExchangeCertificate -DomainName old.contoso.com,autodiscover.contoso.com", (true, true)),
        ("Get-ExchangeCertificate -DomainName contoso.com", (false, false)),
        ("Get-ExchangeCertificate AB12 -DomainName old.contoso.com", (false, false)),
    ] {
        assert_eq!(shown(&l.ok(line).await.0), expect, "{line}");
    }
    assert!(l.err("Get-ExchangeCertificate -Thumbprint FFFF").await.contains("FFFF"));
    for line in ["Get-ExchangeCertificate -Server other", "Get-ExchangeCertificate other\\AB12"] {
        assert!(l.err(line).await.contains("couldn't be found"), "{line}");
    }
    assert!(l.run("Get-ExchangeCertificate -Identity AB12 -Thumbprint AB12").await.is_err(), "two parameter sets");
    // A failed request is pointed at, its text is not repeated.
    l.fake.state.lock().unwrap().last_error = Some((1, "secret of the CA".into()));
    assert!(!l.ok("Get-ExchangeCertificate").await.1.contains("Get-AcmeConfig"), "not enabled");
    l.enabled().await;
    let (_, warned) = l.ok("Get-ExchangeCertificate").await;
    assert!(warned.contains("Get-AcmeConfig") && !warned.contains("secret of the CA"), "{warned}");
    // No answer is better than a wrong one.
    *l.fake.unreadable.lock().unwrap() = Some("permission denied".into());
    assert_eq!(l.err("Get-ExchangeCertificate").await, "permission denied");
}

#[tokio::test]
async fn the_settings_are_off_at_first_and_wrong_ones_are_refused() {
    let l = lab().await;
    let (out, warned) = l.ok("Get-AcmeConfig").await;
    assert!(warned.is_empty() && out.contains(LETS_ENCRYPT), "{out}{warned}");
    for (name, v) in [("Enabled", "False"), ("AcceptTermsOfService", "False"), ("HttpListen", "0.0.0.0:80"), ("Status", "Disabled"), ("DomainName", ""), ("WhenChanged", ""), ("RequestPending", "False")] {
        assert_eq!(l.prop(name).await, v, "{name}");
    }
    assert_eq!(l.prop("RequestedDomains").await, "{ex1.contoso.com, autodiscover.contoso.com, autodiscover.fabrikam.com}");
    assert!(l.err("Set-AcmeConfig -Enabled $true").await.contains("-AcceptTermsOfService $true"));
    l.ok("Set-AcmeConfig -AcceptTermsOfService $true").await;
    for line in [
        "Set-AcmeConfig -DomainName *.contoso.com",
        "Set-AcmeConfig -DomainName mail",
        "Set-AcmeConfig -DomainName a.contoso.com,b\u{1b}.contoso.com",
        "Set-AcmeConfig -DirectoryUrl http://ca.contoso.com/directory",
        "Set-AcmeConfig -DirectoryUrl https://ca.contoso.com/a\u{1b}[2J",
        "Set-AcmeConfig -ContactEmail nobody",
        "Set-AcmeConfig -ContactEmail a@contoso.com,b@contoso.com",
        "Set-AcmeConfig -ContactEmail a\u{7}@contoso.com",
        "Set-AcmeConfig -HttpListen 80",
        "Set-AcmeConfig -HttpListen 0.0.0.0:0",
        "Set-AcmeConfig -HttpListen host:80",
        "Set-AcmeConfig -RootCertificateFile no\u{1b}.pem",
        // One wrong value, and nothing of the command is stored.
        "Set-AcmeConfig -Enabled $true -HttpListen nonsense",
    ] {
        let e = l.err(line).await;
        assert!(!e.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n')), "{line}: {e:?}");
    }
    let c = l.store.load_acme_config().await.unwrap();
    assert_eq!(*c, AcmeConfig { accept_terms: true, changed: c.changed, ..Default::default() });
    // What is enabled cannot lose what it needs.
    l.ok("Set-AcmeConfig -Enabled $true").await;
    assert!(l.err("Set-AcmeConfig -AcceptTermsOfService $false").await.contains("terms"));
    l.ok("Set-AcmeConfig -AcceptTermsOfService $false -Enabled $false").await;
    // A host name that no CA takes: refused here, and not by the server at its start.
    let short = Lab { env: Env { hostname: "ex1".into(), ..l.env }, ..l };
    assert!(short.err("Set-AcmeConfig -AcceptTermsOfService $true -Enabled $true").await.contains("\"ex1\""));
    short.ok("Set-AcmeConfig -AcceptTermsOfService $true -Enabled $true -DomainName mail.contoso.com").await;
    drop(short.dir);
}

#[tokio::test]
async fn settings_are_changed_and_returned_to_their_defaults() {
    let l = lab().await;
    l.ok("Set-AcmeConfig -ContactEmail postmaster@contoso.com -DomainName Mail.contoso.com.,imap.contoso.com,mail.contoso.com -DirectoryUrl https://ca.contoso.com/dir -HttpListen [::]:8080 -RootCertificateFile root.pem").await;
    for (name, v) in [
        ("ContactEmail", "postmaster@contoso.com"), ("DomainName", "{mail.contoso.com, imap.contoso.com}"), ("RequestedDomains", "{mail.contoso.com, imap.contoso.com}"),
        ("DirectoryUrl", "https://ca.contoso.com/dir"), ("HttpListen", "[::]:8080"), ("RootCertificates", "{CN=Private ROOT}"),
    ] {
        assert_eq!(l.prop(name).await, v, "{name}");
    }
    assert!(l.ok("Set-AcmeConfig -HttpListen [::]:8080").await.1.contains("no settings"));
    l.ok("Set-AcmeConfig -DomainName @{Add='pop.contoso.com';Remove='IMAP.contoso.com'}").await;
    assert_eq!(l.prop("DomainName").await, "{mail.contoso.com, pop.contoso.com}");
    assert!(l.err("Set-AcmeConfig -DomainName @{Remove='mail.contoso.com','pop.contoso.com'}").await.contains("$null"));
    l.ok("Set-AcmeConfig -ContactEmail $null -DomainName $null -DirectoryUrl $null -HttpListen $null -RootCertificateFile $null").await;
    let c = l.store.load_acme_config().await.unwrap();
    assert_eq!(*c, AcmeConfig { changed: c.changed, ..Default::default() });
    // Adding to the default names keeps them.
    l.ok("Set-AcmeConfig -DomainName @{Add='imap.contoso.com'}").await;
    assert_eq!(l.prop("DomainName").await, "{ex1.contoso.com, autodiscover.contoso.com, autodiscover.fabrikam.com, imap.contoso.com}");
}

#[tokio::test]
async fn a_certificate_in_tls_excludes_the_automatic_one() {
    let l = lab().await;
    *l.fake.tls.lock().unwrap() = true;
    assert!(l.err("Set-AcmeConfig -AcceptTermsOfService $true -Enabled $true").await.contains("[tls]"));
    assert!(!l.store.load_acme_config().await.unwrap().accept_terms, "nothing was stored");
    *l.fake.tls.lock().unwrap() = false;
    l.enabled().await;
    // [tls] came later.
    *l.fake.tls.lock().unwrap() = true;
    let (_, warned) = l.ok("Get-AcmeConfig").await;
    assert!(warned.contains("[tls]"), "{warned}");
    assert_eq!(l.prop("Status").await, "NotUsed");
    assert!(l.err("New-ExchangeCertificate -Acme").await.contains("[tls]"));
    assert!(l.ok("Set-AcmeConfig -ContactEmail a@contoso.com").await.1.contains("not used"));
    l.ok("Set-AcmeConfig -Enabled $false").await;
}

#[tokio::test]
async fn the_state_is_shown_and_a_certificate_that_is_no_longer_renewed_is_pointed_at() {
    let l = lab().await;
    l.enabled().await;
    let set = |s: AcmeState| *l.fake.state.lock().unwrap() = s;
    set(AcmeState { needed: Some("there is no certificate yet"), ..Default::default() });
    assert_eq!(l.prop("Status").await, "Pending");
    let wait = Wait { until: 1_800_000_000, reason: "the last request failed" };
    set(AcmeState { needed: Some("there is no certificate yet"), wait: Some(wait), failures: 3, last_error: Some((5, "no\u{1b}[31m such name".into())), ..Default::default() });
    for (name, v) in [("Status", "Waiting"), ("FailedAttempts", "3"), ("LastError", "no\\u{1b}[31m such name"), ("StatusDetails", "there is no certificate yet; the last request failed")] {
        assert_eq!(l.prop(name).await, v, "{name}");
    }
    assert!(l.prop("NextAttempt").await.contains("2027"));
    set(AcmeState { port_error: Some("cannot listen on 0.0.0.0:80".into()), ..Default::default() });
    assert_eq!((l.prop("Status").await, l.prop("StatusDetails").await), ("PortUnavailable".into(), "cannot listen on 0.0.0.0:80".into()));
    set(AcmeState { renewal: Some(1_800_000_000), expires: Some(1_802_592_000), ..Default::default() });
    assert_eq!(l.prop("Status").await, "Valid");
    assert!(l.ok("Get-AcmeConfig").await.1.is_empty());
    let (_, warned) = l.ok("Set-AcmeConfig -Enabled $false").await;
    assert!(warned.contains("no longer renewed") && warned.contains("2/14/2027"), "{warned}");
    assert!(l.ok("Get-AcmeConfig").await.1.contains("2/14/2027"));
    // The settings are shown also to somebody who cannot read the state.
    *l.fake.unreadable.lock().unwrap() = Some("permission denied".into());
    let (out, warned) = l.ok("Get-AcmeConfig").await;
    assert!(out.contains(LETS_ENCRYPT) && warned.contains("permission denied"), "{out}{warned}");
}

#[tokio::test]
async fn a_request_is_handed_over_or_refused_with_the_reason() {
    let l = lab().await;
    for line in ["New-ExchangeCertificate", "New-ExchangeCertificate -Force", "New-ExchangeCertificate -Acme:$false"] {
        let e = l.err(line).await;
        assert!(e.contains("Self-signed") && e.contains("-Acme"), "{line}: {e}");
    }
    assert!(l.err("New-ExchangeCertificate -Acme").await.contains("Set-AcmeConfig"), "not enabled");
    l.enabled().await;
    assert!(l.ok("New-ExchangeCertificate -Acme -WhatIf").await.0.contains("What if"));
    assert_eq!(l.store.acme_request().await.unwrap(), None);
    let wait = |reason| Some(Wait { until: 1_800_000_000, reason });
    *l.fake.state.lock().unwrap() = AcmeState { wait: wait("the last request failed"), ..Default::default() };
    let e = l.err("New-ExchangeCertificate -Acme").await;
    assert!(e.contains("1/15/2027") && e.contains("the last request failed") && e.contains("-Force"), "{e}");
    assert_eq!(l.store.acme_request().await.unwrap(), None);
    let (_, said) = l.ok("New-ExchangeCertificate -Acme -Force").await;
    assert!(said.contains("handed over") && said.contains("next start") && said.contains("Get-AcmeConfig"), "{said}");
    assert!(l.store.acme_request().await.unwrap().unwrap().force);
    assert_eq!(l.prop("RequestPending").await, "True");
    // What the CA said holds for -Force as well, which is then not advertised.
    *l.fake.state.lock().unwrap() = AcmeState { wait: wait("the CA asked for it"), forced_wait: wait("the CA asked for it"), ..Default::default() };
    for line in ["New-ExchangeCertificate -Acme", "New-ExchangeCertificate -Acme -Force"] {
        let e = l.err(line).await;
        assert!(e.contains("the CA asked for it") && !e.contains("With -Force"), "{line}: {e}");
    }
    // Who cannot read the state does not ask blindly.
    *l.fake.unreadable.lock().unwrap() = Some("permission denied".into());
    assert!(l.err("New-ExchangeCertificate -Acme -Force").await.contains("permission denied"));
}

#[tokio::test]
async fn only_who_manages_certificates_has_the_cmdlets() {
    let l = lab().await;
    for (a, n) in [("ann@contoso.com", "Ann"), ("bob@contoso.com", "Bob"), ("cy@contoso.com", "Cy")] {
        l.store.create_account(a, n, None).await.unwrap();
    }
    for (group, who) in [("Organization Management", "bob@contoso.com"), ("Recipient Management", "cy@contoso.com")] {
        let args = ["Add-RoleGroupMember", group, "-Member", who].map(str::to_owned);
        run(&l.store, &l.env, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    }
    let caller = async |address: &str| {
        let snap = Directory::with_options(l.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let rbac = Rbac::load(&l.store).await.unwrap();
        RbacContext::load(&rbac, &snap, l.store.account_by_address(address).await.unwrap().unwrap().id)
    };
    let yes = Value::Bool(true);
    let calls: [(&str, Vec<(&str, Value)>); 4] = [
        ("Get-AcmeConfig", vec![]),
        ("Set-AcmeConfig", vec![("AcceptTermsOfService", yes.clone()), ("Enabled", yes.clone())]),
        ("Get-ExchangeCertificate", vec![]),
        ("New-ExchangeCertificate", vec![("Acme", yes)]),
    ];
    for who in ["ann@contoso.com", "cy@contoso.com", "bob@contoso.com"] {
        let c = caller(who).await;
        for (cmdlet, params) in &calls {
            let r = invoke_as(&l.store, &l.env, &c, cmdlet, params).await;
            if who.starts_with("bob") {
                assert!(r.is_ok(), "{cmdlet}");
            } else {
                assert_eq!(r.err().unwrap().record.category, ErrorCategory::PermissionDenied, "{who} {cmdlet}");
            }
        }
    }
    let (out, _) = l.ok("Get-ManagementRole -Cmdlet Set-AcmeConfig").await;
    assert!(out.contains("Exchange Server Certificates"), "{out}");
}

#[tokio::test]
async fn damaged_settings_can_be_replaced() {
    let l = lab().await;
    for stored in ["{\"enabled\":7}", "{\"enabled\":\"\u{1b}[2J\"}", "no JSON"] {
        l.store.set_dir_meta(ex_store::acme::KEY, Some(stored)).await.unwrap();
        for line in ["Get-AcmeConfig", "Set-AcmeConfig -Enabled $false", "New-ExchangeCertificate -Acme"] {
            let e = l.err(line).await;
            assert!(e.contains("damaged") && e.contains("Set-AcmeConfig -Force") && !e.contains('\u{1b}'), "{line}: {e:?}");
        }
        assert!(l.ok("Get-ExchangeCertificate").await.1.contains("Set-AcmeConfig -Force"));
        // A wrong value leaves it as it is.
        l.err("Set-AcmeConfig -Force -Enabled $true").await;
        assert_eq!(l.store.dir_meta(ex_store::acme::KEY).await.unwrap().unwrap(), stored);
        let (_, warned) = l.ok("Set-AcmeConfig -Force").await;
        assert!(warned.contains("defaults"), "{warned}");
        assert_eq!(l.prop("Enabled").await, "False");
    }
    // Settings that are good are not reset by it.
    l.enabled().await;
    let (_, warned) = l.ok("Set-AcmeConfig -Force -ContactEmail a@contoso.com").await;
    assert!(!warned.contains("defaults") && l.prop("Enabled").await == "True", "{warned}");
}

#[tokio::test]
async fn the_terms_are_those_of_one_ca() {
    let l = lab().await;
    // Nothing was accepted yet.
    l.ok("Set-AcmeConfig -DirectoryUrl https://CA.contoso.com:443/dir").await;
    assert_eq!(l.prop("DirectoryUrl").await, "https://ca.contoso.com/dir", "written in one way");
    l.ok("Set-AcmeConfig -DirectoryUrl $null").await;
    l.enabled().await;
    for line in ["Set-AcmeConfig -DirectoryUrl https://ca.contoso.com/dir", "Set-AcmeConfig -DirectoryUrl https://ca.contoso.com/dir -Enabled $false"] {
        let e = l.err(line).await;
        assert!(e.contains("terms") && e.contains("-AcceptTermsOfService $true"), "{line}: {e}");
    }
    assert_eq!(l.prop("DirectoryUrl").await, LETS_ENCRYPT);
    // One organization, one set of terms.
    l.ok("Set-AcmeConfig -DirectoryUrl https://acme-staging-v02.api.letsencrypt.org/directory").await;
    l.ok("Set-AcmeConfig -DirectoryUrl $null").await;
    l.ok("Set-AcmeConfig -DirectoryUrl https://ca.contoso.com/dir -AcceptTermsOfService $true").await;
    l.ok("Set-AcmeConfig -DirectoryUrl https://ca.contoso.com/other").await;
    assert!(l.err("Set-AcmeConfig -DirectoryUrl https://ca.contoso.com:8443/dir").await.contains("terms"));
    assert!(l.err("Set-AcmeConfig -DirectoryUrl $null").await.contains("terms"));
}
