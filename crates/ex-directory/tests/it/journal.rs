//! Journal rules and `Set-TransportConfig -JournalingReportNdrTo`, end to end on a store (analysis/100-journaling-trace.md
//! section 1: the texts and results are the lab's).

use ex_directory::shell::{Env, run};
use ex_directory::{Directory, Options};
use ex_store::Store;
use std::time::Duration;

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
    Lab {
        _dir: dir,
        store,
        env,
    }
}

impl Lab {
    /// Runs `cmd`, returns `(stdout, stderr)` or the error text.
    async fn try_run(&self, line: &str) -> Result<(String, String), String> {
        let args: Vec<String> = shlex(line);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err)
            .await
            .map_err(|e| e.0)?;
        Ok((
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        ))
    }
    async fn ok(&self, line: &str) -> String {
        match self.try_run(line).await {
            Ok((o, _)) => o,
            Err(e) => panic!("{line}: {e}"),
        }
    }
    async fn err(&self, line: &str) -> String {
        self.try_run(line).await.expect_err(line)
    }
    async fn snap(&self) -> std::sync::Arc<ex_directory::Snapshot> {
        Directory::with_options(
            self.store.clone(),
            Options {
                poll_interval: Duration::ZERO,
            },
        )
        .snapshot()
        .await
        .unwrap()
    }
}

/// Collapses runs of white space: the values of a Format-List output without the column alignment.
fn sq(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Splits like a shell: spaces separate, single and double quotes group.
fn shlex(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut any) = (Vec::new(), String::new(), None, false);
    for c in s.chars() {
        match (q, c) {
            (Some(x), c) if c == x => q = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                q = Some(c);
                any = true;
            }
            (None, ' ') => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            (None, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}


use ex_directory::transport::journal::{self, Facts};

async fn setup(l: &Lab) {
    for n in ["alice", "bob", "carol"] {
        l.ok(&format!("New-Mailbox -Name {n} -UserPrincipalName {n}@contoso.com -Password secret1")).await;
    }
    l.ok("New-DistributionGroup -Name sales -PrimarySmtpAddress sales@contoso.com").await;
    l.ok("Add-DistributionGroupMember -Identity sales -Member carol@contoso.com").await;
}

#[tokio::test]
async fn new_journal_rule_defaults_and_errors() {
    let l = lab().await;
    setup(&l).await;
    let out = sq(&l.ok("New-JournalRule -Name ZZjr0 -JournalEmailAddress alice@contoso.com --fl").await);
    assert!(out.contains("Enabled : False") && out.contains("Scope : Global") && out.contains("RuleType : Journaling") && out.contains("JournalEmailAddress : alice@contoso.com"), "{out}");
    assert_eq!(l.err("New-JournalRule -Name zzjr0 -JournalEmailAddress alice@contoso.com").await, "A journal rule with that name already exists.\nParameter name: Name");
    assert_eq!(l.err("New-JournalRule -Name ZZjr9 -JournalEmailAddress nobody-nowhere").await, "No recipient matched the specified parameter value.");
    let e = l.err("New-JournalRule -Name ZZjr9 -JournalEmailAddress alice@contoso.com -Recipient notanaddress").await;
    assert!(e.starts_with("Cannot process argument transformation on parameter 'Recipient'. Cannot convert value \"notanaddress\" to type \"Microsoft.Exchange.Data.SmtpAddress\"."), "{e}");
    // The lawful-interception parameters are not on the cmdlet without -LawfulInterception.
    assert!(l.try_run("New-JournalRule -Name ZZjr9 -JournalEmailAddress alice@contoso.com -ExpiryDate 1/1/2030").await.is_err());
    // A mailbox name is looked up and replaced by its address.
    l.ok("New-JournalRule -Name ZZjr1 -JournalEmailAddress bob -Scope Internal -Enabled $true -Recipient carol@contoso.com").await;
    let all = journal::load_all(&l.store).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].address, "bob@contoso.com");
    assert!(all[1].enabled);
    assert_eq!(all[1].scope, journal::Scope::Internal);
    assert_eq!(all[1].recipient.as_deref(), Some("carol@contoso.com"));
}

#[tokio::test]
async fn set_get_enable_disable_remove() {
    let l = lab().await;
    setup(&l).await;
    l.ok("New-JournalRule -Name ZZjr0 -JournalEmailAddress alice@contoso.com -Recipient bob@contoso.com").await;
    l.ok("Set-JournalRule ZZjr0 -Recipient carol@contoso.com -Scope External -Name ZZjr0b").await;
    let out = sq(&l.ok("Get-JournalRule ZZjr0b --fl Name,Recipient,Scope").await);
    assert!(out.contains("Name : ZZjr0b") && out.contains("Recipient : carol@contoso.com") && out.contains("Scope : External"), "{out}");
    l.ok("Enable-JournalRule ZZjr0b").await;
    assert!(journal::load_all(&l.store).await.unwrap()[0].enabled);
    l.ok("Disable-JournalRule ZZjr0b").await;
    assert!(!journal::load_all(&l.store).await.unwrap()[0].enabled);
    // `-Recipient $null` clears it.
    l.ok("Set-JournalRule ZZjr0b -Recipient $null").await;
    assert_eq!(journal::load_all(&l.store).await.unwrap()[0].recipient, None);
    assert_eq!(l.err("Set-JournalRule ZZjr0b -JournalEmailAddress $null").await, "No recipient matched the specified parameter value.\nParameter name: JournalEmailAddress");
    l.ok("New-JournalRule -Name Other -JournalEmailAddress alice@contoso.com").await;
    assert_eq!(l.err("Set-JournalRule Other -Name zzjr0b").await, "A rule with this name already exists.");
    // By Guid.
    let guid = journal::load_all(&l.store).await.unwrap()[1].guid.clone();
    l.ok(&format!("Remove-JournalRule {guid}")).await;
    assert_eq!(journal::load_all(&l.store).await.unwrap().len(), 1);
    assert_eq!(l.err("Get-JournalRule ZZnone").await, "The operation couldn't be performed because object 'ZZnone' couldn't be found on 'dc1.contoso.com'.");
    assert!(l.err("Remove-JournalRule ZZnone").await.contains("couldn't be found"));
    assert!(l.err("Enable-JournalRule ZZnone").await.contains("couldn't be found"));
}

#[tokio::test]
async fn journaling_report_ndr_to() {
    let l = lab().await;
    setup(&l).await;
    assert!(sq(&l.ok("Get-TransportConfig --fl JournalingReportNdrTo").await).contains("JournalingReportNdrTo : <>"));
    let (_, err) = l.try_run("Set-TransportConfig -JournalingReportNdrTo alice@contoso.com").await.unwrap();
    assert!(sq(&err).contains("Any mail sent to the address used for undeliverable journal reports won't be journaled and won't honor transport and mailbox rules settings."), "{err}");
    assert!(sq(&l.ok("Get-TransportConfig --fl JournalingReportNdrTo").await).contains("JournalingReportNdrTo : alice@contoso.com"));
    let (_, err) = l.try_run("Set-TransportConfig -JournalingReportNdrTo '<>'").await.unwrap();
    assert!(err.is_empty(), "{err}");
    assert!(sq(&l.ok("Get-TransportConfig --fl JournalingReportNdrTo").await).contains("JournalingReportNdrTo : <>"));
    assert!(l.err("Set-TransportConfig -JournalingReportNdrTo nonsense").await.contains("Microsoft.Exchange.Data.SmtpAddress"));
}

/// An old stored config (before the journaling field) still loads and means `<>`.
#[tokio::test]
async fn old_transport_config_loads() {
    let l = lab().await;
    l.store
        .set_dir_meta("transport_config", Some(r#"{"max_receive_size":1,"max_send_size":2,"max_recipient_envelope_limit":3,"internal_smtp_servers":[],"rfc2231_encoding_enabled":false,"external_postmaster_address":null,"max_dumpster_time":5,"open_domain_routing_enabled":false}"#))
        .await
        .unwrap();
    let c = ex_directory::transport::config::load(&l.store).await.unwrap();
    assert_eq!(c.journaling_report_ndr_to, None);
}

fn rule(recipient: Option<&str>, scope: journal::Scope, enabled: bool) -> journal::JournalRule {
    journal::JournalRule { guid: "g".into(), name: "r".into(), enabled, recipient: recipient.map(Into::into), address: "j@contoso.com".into(), scope, changed: 0 }
}

#[tokio::test]
async fn rule_matching() {
    let l = lab().await;
    setup(&l).await;
    let snap = l.snap().await;
    let rc = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let r = rc(&["bob@contoso.com"]);
    let facts = Facts { sender: "alice@contoso.com", rcpts: &r, internal: true, external: false };
    assert!(journal::matches(&rule(None, journal::Scope::Global, true), &snap, &facts));
    assert!(!journal::matches(&rule(None, journal::Scope::Global, false), &snap, &facts), "disabled");
    assert!(journal::matches(&rule(None, journal::Scope::Internal, true), &snap, &facts));
    assert!(!journal::matches(&rule(None, journal::Scope::External, true), &snap, &facts));
    assert!(journal::matches(&rule(Some("alice@contoso.com"), journal::Scope::Global, true), &snap, &facts), "the sender");
    assert!(journal::matches(&rule(Some("BOB@contoso.com"), journal::Scope::Global, true), &snap, &facts), "a recipient, any case");
    assert!(!journal::matches(&rule(Some("carol@contoso.com"), journal::Scope::Global, true), &snap, &facts));
    let r2 = rc(&["carol@contoso.com"]);
    let facts = Facts { sender: "ext@example.org", rcpts: &r2, internal: false, external: true };
    assert!(journal::matches(&rule(Some("sales@contoso.com"), journal::Scope::External, true), &snap, &facts), "a member of the group");
    assert!(!journal::matches(&rule(Some("sales@contoso.com"), journal::Scope::Internal, true), &snap, &facts));
    let both = vec![rule(None, journal::Scope::Global, true), rule(Some("carol@contoso.com"), journal::Scope::Global, true)];
    assert_eq!(journal::targets(&both, &snap, &facts), vec!["j@contoso.com".to_string()], "one report per address");
}

#[tokio::test]
async fn database_journal_recipient() {
    let l = lab().await;
    setup(&l).await;
    assert_eq!(l.err("Set-MailboxDatabase 'Mailbox Database' -JournalRecipient ZZnobodyhere").await, "Couldn't find object \"ZZnobodyhere\". Please make sure that it was spelled correctly or specify a different object.");
    l.ok("Set-MailboxDatabase 'Mailbox Database' -JournalRecipient alice").await;
    assert!(sq(&l.ok("Get-MailboxDatabase --fl JournalRecipient").await).contains("JournalRecipient : contoso.com/Users/alice"));
    assert_eq!(journal::db_recipient(&l.store).await.unwrap().as_deref(), Some("alice@contoso.com"));
    l.ok("Set-MailboxDatabase 'Mailbox Database' -JournalRecipient $null").await;
    assert_eq!(journal::db_recipient(&l.store).await.unwrap(), None);
}
