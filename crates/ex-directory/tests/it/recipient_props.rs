//! Recipient properties of the ECP mailbox pages and the Members / MemberOfGroup filter (analysis/107-recipient-properties-trace.md).
#![allow(dead_code)]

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
    fn data(&self) -> &std::path::Path {
        self._dir.path()
    }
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
    async fn warn(&self, line: &str) -> String {
        self.try_run(line).await.unwrap().1
    }
    async fn id(&self, address: &str) -> i64 {
        self.store
            .account_by_address(address)
            .await
            .unwrap()
            .unwrap()
            .id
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

fn sq(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shlex(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut cur, mut q, mut any) = (String::new(), None::<char>, false);
    for c in s.chars() {
        match (q, c) {
            (Some(x), c) if c == x => q = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                q = Some(c);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn value(out: &str, prop: &str) -> String {
    sq(out)
        .split(&format!("{prop} : "))
        .nth(1)
        .map(|r| r.split(' ').next().unwrap_or_default().to_owned())
        .unwrap_or_default()
}

#[tokio::test]
async fn guid_ou_dn_and_defaults_of_a_mailbox_in_the_three_cmdlets() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    let props = "Guid,ExchangeGuid,OrganizationalUnit,DistinguishedName,EmailAddressPolicyEnabled,Database,ArchiveGuid,ArchiveDatabase,UMEnabled,IsInactiveMailbox,DirectReports";
    let mb = l.ok(&format!("Get-Mailbox ann --fl {props}")).await;
    let guid = value(&mb, "Guid");
    assert_eq!(guid.len(), 36, "{mb}");
    assert_ne!(guid, value(&mb, "ExchangeGuid"), "{mb}");
    let m = sq(&mb);
    assert!(m.contains("OrganizationalUnit : contoso.com/Users"), "{m}");
    assert!(m.contains("DistinguishedName : CN=ann,CN=Users,DC=contoso,DC=com"), "{m}");
    // No policy stamped: the getter finds no included policy.
    assert!(m.contains("EmailAddressPolicyEnabled : False"), "{m}");
    assert!(m.contains("Database : Mailbox Database"), "{m}");
    assert!(m.contains("ArchiveGuid : 00000000-0000-0000-0000-000000000000"), "{m}");
    assert!(m.contains("UMEnabled : False") && m.contains("IsInactiveMailbox : False"), "{m}");
    assert!(!m.contains("DirectReports"), "Get-Mailbox has no DirectReports: {m}");
    // The same object through Get-Recipient and Get-User: same Guid.
    let r = l.ok(&format!("Get-Recipient ann --fl {props}")).await;
    assert_eq!(value(&r, "Guid"), guid);
    assert!(!sq(&r).contains("IsInactiveMailbox") && !sq(&r).contains("DirectReports"), "{r}");
    assert_eq!(value(&r, "ExchangeGuid"), value(&mb, "ExchangeGuid"));
    let u = l.ok(&format!("Get-User ann --fl {props}")).await;
    assert_eq!(value(&u, "Guid"), guid);
    let u = sq(&u);
    assert!(u.contains("DirectReports : {}") && u.contains("OrganizationalUnit : contoso.com/Users"), "{u}");
    assert!(!u.contains("Database") && !u.contains("UMEnabled") && !u.contains("EmailAddressPolicyEnabled"), "{u}");
    // The identity may be the Guid or the DN.
    for ident in [guid.clone(), "CN=ann,CN=Users,DC=contoso,DC=com".to_owned(), "cn=ANN, cn=users,dc=contoso,dc=com".to_owned()] {
        for cmd in ["Get-Mailbox", "Get-Recipient", "Get-User"] {
            let o = l.ok(&format!("{cmd} '{ident}' --fl Name")).await;
            assert!(sq(&o).contains("Name : ann"), "{cmd} {ident}: {o}");
        }
    }
    // The Guid does not change when the mailbox is renamed.
    l.ok("Set-User ann -Department Sales").await;
    assert_eq!(value(&l.ok("Get-Recipient ann --fl Guid").await, "Guid"), guid);
}

#[tokio::test]
async fn archive_guid_follows_the_archive_and_other_recipients_have_the_defaults() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    l.ok("New-DistributionGroup -Name Team").await;
    l.ok("New-MailContact -Name Ext -ExternalEmailAddress ext@example.org").await;
    let before = sq(&l.ok("Get-Recipient ann --fl ArchiveGuid,ArchiveState,ArchiveDatabase").await);
    assert!(before.contains("ArchiveGuid : 00000000-0000-0000-0000-000000000000") && before.contains("ArchiveState : None"), "{before}");
    l.ok("Enable-Mailbox ann -Archive").await;
    let mb = l.ok("Get-Mailbox ann --fl ArchiveGuid").await;
    let after = sq(&l.ok("Get-Recipient ann --fl ArchiveGuid,ArchiveState,ArchiveDatabase").await);
    assert!(after.contains(&format!("ArchiveGuid : {}", value(&mb, "ArchiveGuid"))), "{after}");
    assert!(after.contains("ArchiveState : Local") && after.contains("ArchiveDatabase : Mailbox Database"), "{after}");
    for who in ["Team", "Ext"] {
        let o = sq(&l.ok(&format!("Get-Recipient {who} --fl ExchangeGuid,ArchiveGuid,Database,UMEnabled,OrganizationalUnit")).await);
        assert!(o.contains("ExchangeGuid : 00000000-0000-0000-0000-000000000000"), "{who}: {o}");
        assert!(o.contains("ArchiveGuid : 00000000-0000-0000-0000-000000000000"), "{who}: {o}");
        assert!(o.contains("Database :") && !o.contains("Database : M"), "{who}: {o}");
        assert!(o.contains("UMEnabled : False") && o.contains("OrganizationalUnit : contoso.com/Users"), "{who}: {o}");
    }
    // Filters on the GUID properties.
    let f = l.ok(&format!("Get-Recipient -Filter \"ArchiveGuid -eq '{}'\" --ft Name", value(&mb, "ArchiveGuid"))).await;
    assert!(sq(&f).contains("ann") && !sq(&f).contains("Team"), "{f}");
    let none = l.ok("Get-Recipient -Filter \"ArchiveGuid -eq '00000000-0000-0000-0000-000000000000'\" --ft Name").await;
    assert!(sq(&none).contains("Team") && !sq(&none).contains("ann"), "{none}");
    let e = l.err("Get-Recipient -Filter \"Guid -eq 'zz'\"").await;
    assert!(e.contains("The value \"zz\" could not be converted to type System.Guid."), "{e}");
}

#[tokio::test]
async fn members_and_member_of_group_filters_use_distinguished_names() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    l.ok("New-Mailbox -Name ben -UserPrincipalName ben@contoso.com -Password secret1").await;
    l.ok("New-DistributionGroup -Name Team -Members ann").await;
    l.ok("New-DistributionGroup -Name Outer -Members Team").await;
    let ann = "CN=ann,CN=Users,DC=contoso,DC=com";
    let team = "CN=Team,CN=Users,DC=contoso,DC=com";
    let names = |o: String| -> Vec<String> {
        sq(&o).lines().map(str::to_owned).collect::<Vec<_>>().join(" ").split(' ').filter(|w| !matches!(*w, "Name" | "----")).map(str::to_owned).collect()
    };
    // Groups that contain ann directly (ECP's BackLinkResolver: `Get-Recipient -Filter "Members -eq '<DN>'"`).
    let g = names(l.ok(&format!("Get-Recipient -Filter \"Members -eq '{ann}'\" --ft Name")).await);
    assert_eq!(g, ["Team"]);
    // The match ignores case and spaces; a name or an unknown DN matches nothing and is no error.
    let g = names(l.ok(&format!("Get-Recipient -Filter \"Members -eq '{}'\" --ft Name", ann.to_lowercase().replace(',', ", "))).await);
    assert_eq!(g, ["Team"]);
    assert!(l.ok("Get-Recipient -Filter \"Members -eq 'ann'\" --ft Name").await.trim().is_empty());
    assert!(l.ok("Get-Recipient -Filter \"Members -eq 'CN=x,DC=y'\" --ft Name").await.trim().is_empty());
    // A group is a member of the group it was added to; nesting is not followed.
    assert_eq!(names(l.ok(&format!("Get-Recipient -Filter \"Members -eq '{team}'\" --ft Name")).await), ["Outer"]);
    // MemberOfGroup: the direct members of a group.
    let m = names(l.ok(&format!("Get-Recipient -Filter \"MemberOfGroup -eq '{team}'\" --ft Name")).await);
    assert_eq!(m, ["ann"]);
    let m = names(l.ok(&format!("Get-Mailbox -Filter \"MemberOfGroup -eq '{team}'\" --ft Name")).await);
    assert_eq!(m, ["ann"]);
    // Existence: groups with members; `-eq $null` the recipients without a `member` attribute.
    assert_eq!(names(l.ok("Get-Recipient -Filter \"Members -like '*'\" --ft Name").await), ["Outer", "Team"]);
    let none = names(l.ok("Get-Recipient -Filter \"Members -eq $null\" --ft Name").await);
    assert!(none.contains(&"ann".to_owned()) && !none.contains(&"Team".to_owned()), "{none:?}");
}

#[tokio::test]
async fn direct_reports_are_the_back_link_of_manager_and_mailbox_filters_know_inactive_mailbox() {
    let l = lab().await;
    l.ok("New-Mailbox -Name boss -UserPrincipalName boss@contoso.com -Password secret1").await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    l.ok("New-Mailbox -Name ben -UserPrincipalName ben@contoso.com -Password secret1").await;
    l.ok("Set-User ann -Manager boss").await;
    l.ok("Set-User ben -Manager boss").await;
    let b = sq(&l.ok("Get-User boss --fl DirectReports").await);
    assert!(b.contains("DirectReports : {contoso.com/Users/ann, contoso.com/Users/ben}"), "{b}");
    let dn = "CN=ann,CN=Users,DC=contoso,DC=com";
    let f = l.ok(&format!("Get-User -Filter \"DirectReports -eq '{dn}'\" --ft Name")).await;
    assert!(sq(&f).contains("boss") && !sq(&f).contains("ben"), "{f}");
    // IsInactiveMailbox is a Get-Mailbox filter; Get-Recipient does not know it.
    let n = l.ok("Get-Mailbox -Filter \"IsInactiveMailbox -eq 'false'\" --ft Name").await;
    assert!(sq(&n).contains("boss"), "{n}");
    let e = l.err("Get-Recipient -Filter \"IsInactiveMailbox -eq 'false'\"").await;
    assert!(e.contains("\"IsInactiveMailbox\" is not a recognized filterable property"), "{e}");
    // Database is a DN; UMEnabled and EmailAddressPolicyEnabled are booleans.
    let db = "CN=Mailbox Database,CN=Databases,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,DC=contoso,DC=com";
    let d = l.ok(&format!("Get-Mailbox -Filter \"Database -eq '{db}'\" --ft Name")).await;
    assert!(sq(&d).contains("boss"), "{d}");
    assert!(l.ok("Get-Mailbox -Filter \"Database -eq 'x'\" --ft Name").await.trim().is_empty());
    assert!(sq(&l.ok("Get-Mailbox -Filter \"UMEnabled -eq 'false'\" --ft Name").await).contains("ann"));
    assert!(l.ok("Get-Mailbox -Filter \"EmailAddressPolicyEnabled -eq 'true'\" --ft Name").await.trim().is_empty());
}
