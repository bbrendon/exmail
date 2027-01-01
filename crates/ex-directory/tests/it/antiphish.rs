//! The cmdlets of the anti-phish policy on a directory. What the policy does to mail is in the tests of `ex-smtp`.

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{ErrorCategory, invoke_as};
use ex_directory::shell::{Env, Value, run};
use ex_directory::{Directory, Options};
use ex_store::Store;
use ex_store::antiphish::{AntiPhishPolicy, KEY};
use std::time::Duration;

const NAME: &str = "AntiPhish Default";

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
}

async fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let env = Env {
        hostname: "ex1.contoso.com".into(),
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

impl Lab {
    /// Output and warnings.
    async fn run(&self, args: &[&str]) -> Result<(String, String), String> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = run(&self.store, &self.env, &args, &mut out, &mut err).await;
        result.map(|()| (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())).map_err(|e| e.0)
    }

    /// `Set-AntiPhishPolicy` on the policy, the parameters separated by blanks; the warnings.
    async fn set(&self, line: &str) -> Result<String, String> {
        let args: Vec<&str> = ["Set-AntiPhishPolicy", NAME].into_iter().chain(line.split_whitespace()).collect();
        let (out, warned) = self.run(&args).await?;
        assert!(out.is_empty(), "{out}");
        Ok(warned)
    }

    /// The value of one property in the list view.
    async fn prop(&self, name: &str) -> String {
        let (out, _) = self.run(&["Get-AntiPhishPolicy", "--fl", name]).await.unwrap();
        out.trim().split_once(':').unwrap_or_else(|| panic!("{name}: {out}")).1.trim().to_owned()
    }
}

#[tokio::test]
async fn the_policy_is_there_before_anything_is_stored() {
    let l = lab().await;
    let (out, warned) = l.run(&["Get-AntiPhishPolicy"]).await.unwrap();
    let lines: Vec<Vec<&str>> = out.lines().filter(|l| !l.trim().is_empty()).map(|l| l.split_whitespace().collect()).collect();
    assert_eq!(lines[0], ["Name", "Enabled", "HonorDmarcPolicy", "DmarcQuarantineAction", "DmarcRejectAction"]);
    assert_eq!(lines.last().unwrap(), &["AntiPhish", "Default", "False", "False", "MoveToJmf", "Reject"]);
    assert!(warned.is_empty(), "{warned}");
    for (name, want) in [
        ("Name", NAME), ("Identity", NAME), ("IsDefault", "True"), ("Enabled", "False"), ("HonorDmarcPolicy", "False"), ("DmarcQuarantineAction", "MoveToJmf"),
        ("DmarcRejectAction", "Reject"), ("AdminDisplayName", ""), ("WhenChanged", ""), ("IsValid", "True"),
    ] {
        assert_eq!(l.prop(name).await, want, "{name}");
    }
    assert_eq!(l.store.dir_meta(KEY).await.unwrap(), None, "looking writes nothing");
}

#[tokio::test]
async fn the_policy_is_found_by_name_dn_and_guid_only() {
    let l = lab().await;
    let (guid, dn) = (l.prop("Guid").await, l.prop("DistinguishedName").await);
    for ident in ["antiphish default", &guid.to_uppercase(), &dn] {
        assert!(l.run(&["Get-AntiPhishPolicy", "-Identity", ident]).await.unwrap().0.contains(NAME), "{ident}");
        l.run(&["Set-AntiPhishPolicy", "-Identity", ident, "-AdminDisplayName", ident]).await.unwrap();
        assert_eq!(l.prop("AdminDisplayName").await, ident);
    }
    assert_eq!(l.prop("Guid").await, guid);
    for cmdlet in ["Get-AntiPhishPolicy", "Set-AntiPhishPolicy"] {
        let e = l.run(&[cmdlet, "Office365 AntiPhish Default"]).await.unwrap_err();
        assert!(e.contains("couldn't be found") && e.contains(NAME), "{e}");
    }
    assert!(l.run(&["Set-AntiPhishPolicy", "-Enabled", "$true"]).await.unwrap_err().contains("Identity"));
}

#[tokio::test]
async fn every_setting_can_be_changed_alone() {
    let l = lab().await;
    let mut want = AntiPhishPolicy::default();
    for (line, name, value) in [
        ("-Enabled $true", "Enabled", "True"),
        ("-HonorDmarcPolicy $true", "HonorDmarcPolicy", "True"),
        ("-DmarcRejectAction movetojmf", "DmarcRejectAction", "MoveToJmf"),
        ("-DmarcRejectAction Reject", "DmarcRejectAction", "Reject"),
        ("-DmarcQuarantineAction MoveToJmf -AdminDisplayName ours", "AdminDisplayName", "ours"),
        ("-AdminDisplayName $null", "AdminDisplayName", ""),
        ("-HonorDmarcPolicy $false", "HonorDmarcPolicy", "False"),
        ("-Enabled $false", "Enabled", "False"),
    ] {
        assert_eq!(l.set(line).await.unwrap(), "", "{line}");
        assert_eq!(l.prop(name).await, value, "{line}");
        // In force for this process at once, and nothing else has changed.
        let now = (*l.store.anti_phish_policy().await.unwrap()).clone();
        match name {
            "Enabled" => want.enabled = value == "True",
            "HonorDmarcPolicy" => want.honor_dmarc_policy = value == "True",
            "DmarcRejectAction" => want.dmarc_reject_action = now.dmarc_reject_action,
            _ => want.admin_display_name = value.into(),
        }
        assert!(now.changed.is_some());
        assert_eq!(now, AntiPhishPolicy { changed: now.changed, ..want.clone() }, "{line}");
    }
    assert!(l.set("-Enabled $false").await.unwrap().contains("no settings of 'AntiPhish Default' have been modified"));
    let (out, _) = l.run(&["Set-AntiPhishPolicy", NAME, "-Enabled", "$true", "-WhatIf"]).await.unwrap();
    assert!(out.contains("What if") && l.prop("Enabled").await == "False", "{out}");
}

/// Accepting a parameter of the cloud that does nothing here would promise a protection that does not exist.
#[tokio::test]
async fn what_this_server_does_not_do_is_refused() {
    let l = lab().await;
    for param in [
        "AuthenticationFailAction", "EnableSpoofIntelligence", "EnableTargetedUserProtection", "EnableTargetedDomainsProtection", "EnableOrganizationDomainsProtection",
        "EnableMailboxIntelligence", "EnableMailboxIntelligenceProtection", "EnableFirstContactSafetyTips", "EnableUnauthenticatedSender", "EnableViaTag", "ExcludedSenders",
        "ExcludedDomains", "TargetedUsersToProtect", "PhishThresholdLevel", "ImpersonationProtectionState", "SpoofQuarantineTag", "MakeDefault", "Name",
    ] {
        let e = l.set(&format!("-Enabled $true -{param} $true")).await.unwrap_err();
        assert!(e.contains(param), "{param}: {e}");
    }
    for (line, offered) in [
        ("-DmarcQuarantineAction Reject", "Use MoveToJmf."),
        ("-DmarcQuarantineAction $null", "Use MoveToJmf."),
        ("-DmarcRejectAction Delete", "'Delete' isn't an action for it. Use MoveToJmf or Reject."),
        ("-DmarcQuarantineAction Quarantine", "quarantine of this server isn't available for mail that fails DMARC. Use MoveToJmf."),
        ("-DmarcRejectAction quarantine", "quarantine of this server isn't available for mail that fails DMARC. Use MoveToJmf or Reject."),
        ("-Enabled maybe", "System.Boolean"),
    ] {
        let e = l.set(line).await.unwrap_err();
        assert!(e.contains(offered), "{line}: {e}");
    }
    for cmdlet in ["New-AntiPhishPolicy", "Remove-AntiPhishPolicy", "Get-AntiPhishRule", "New-AntiPhishRule", "Set-AntiPhishRule"] {
        assert!(l.run(&[cmdlet, NAME]).await.unwrap_err().contains(cmdlet), "{cmdlet}");
    }
    assert_eq!(l.store.dir_meta(KEY).await.unwrap(), None, "nothing of a refused command is kept");
}

#[tokio::test]
async fn honoring_without_the_checks_is_stored_with_a_warning() {
    let l = lab().await;
    let warned = l.set("-HonorDmarcPolicy $true").await.unwrap();
    assert!(warned.contains("no effect") && warned.contains("-Enabled $true"), "{warned}");
    assert_eq!((l.prop("HonorDmarcPolicy").await, l.prop("Enabled").await), ("True".into(), "False".into()));
    assert_eq!(l.set("-Enabled $true").await.unwrap(), "");
    assert!(!l.set("-HonorDmarcPolicy $true").await.unwrap().contains("no effect"));
    assert!(l.set("-Enabled $false -HonorDmarcPolicy $true").await.unwrap().contains("no effect"));
}

/// What is stored cannot be read, so only the administrator can say whether mail is to be checked.
#[tokio::test]
async fn a_damaged_record_is_replaced_only_by_an_explicit_choice() {
    for (given, enabled) in [("-Enabled $true -HonorDmarcPolicy $true", "True"), ("-Enabled $false", "False")] {
        let l = lab().await;
        l.store.set_dir_meta(KEY, Some("{damaged")).await.unwrap();
        for e in [l.run(&["Get-AntiPhishPolicy"]).await.unwrap_err(), l.set("-DmarcRejectAction MoveToJmf").await.unwrap_err(), l.set("-HonorDmarcPolicy $true").await.unwrap_err()] {
            assert!(e.contains("damaged") && e.contains("Set-AntiPhishPolicy -Identity \"AntiPhish Default\" -Enabled $true -HonorDmarcPolicy $true"), "{e}");
        }
        assert_eq!(l.store.dir_meta(KEY).await.unwrap().unwrap(), "{damaged", "nothing of a refused command is kept");
        let warned = l.set(given).await.unwrap();
        assert!(warned.contains("has been replaced") && warned.contains(&format!("Enabled ${}", enabled.to_lowercase())), "{warned}");
        assert_eq!((l.prop("Enabled").await, l.prop("HonorDmarcPolicy").await), (enabled.into(), enabled.into()));
    }
}

/// Escape sequences and line breaks of a value must not reach the terminal: they could fake lines of output.
#[tokio::test]
async fn no_value_controls_the_terminal() {
    let l = lab().await;
    for bad in ["\u{1b}[2J", "a\u{7}", "a\nEnabled : True", "a\rb", "\u{9b}2J", "a\u{202e}b"] {
        let e = l.run(&["Set-AntiPhishPolicy", NAME, "-AdminDisplayName", bad]).await.unwrap_err();
        assert!(e.contains("AdminDisplayName") && e.contains("control characters"), "{e:?}");
        for cmdlet in ["Get-AntiPhishPolicy", "Set-AntiPhishPolicy"] {
            let e = l.run(&[cmdlet, bad]).await.unwrap_err();
            assert!(e.contains("couldn't be found") && e.contains('\\') && !e.contains(|c: char| c.is_control() || c == '\u{202e}'), "{e:?}");
        }
        let e = l.run(&["Set-AntiPhishPolicy", NAME, "-DmarcRejectAction", bad]).await.unwrap_err();
        assert!(!e.contains(|c: char| c.is_control() || c == '\u{202e}'), "{e:?}");
    }
    assert_eq!(l.store.dir_meta(KEY).await.unwrap(), None);
    l.run(&["Set-AntiPhishPolicy", NAME, "-AdminDisplayName", "Sch\u{fc}tzt 'uns' \u{1f600}"]).await.unwrap();
    assert_eq!(l.prop("AdminDisplayName").await, "Sch\u{fc}tzt 'uns' \u{1f600}");
}

#[tokio::test]
async fn the_role_of_the_cmdlets_is_transport_hygiene() {
    let l = lab().await;
    for (a, n) in [("ann@contoso.com", "Ann"), ("bob@contoso.com", "Bob"), ("cy@contoso.com", "Cy")] {
        l.store.create_account(a, n, None).await.unwrap();
    }
    for (group, who) in [("Organization Management", "bob@contoso.com"), ("Hygiene Management", "cy@contoso.com")] {
        l.run(&["Add-RoleGroupMember", group, "-Member", who]).await.unwrap();
    }
    let snap = Directory::with_options(l.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
    let rbac = Rbac::load(&l.store).await.unwrap();
    let all = [
        ("Identity", Value::Str(NAME.into())), ("AdminDisplayName", Value::Str("x".into())), ("DmarcQuarantineAction", Value::Str("MoveToJmf".into())),
        ("DmarcRejectAction", Value::Str("Reject".into())), ("Enabled", Value::Bool(true)), ("HonorDmarcPolicy", Value::Bool(true)),
    ];
    for who in ["ann@contoso.com", "bob@contoso.com", "cy@contoso.com"] {
        let caller = RbacContext::load(&rbac, &snap, l.store.account_by_address(who).await.unwrap().unwrap().id);
        let set = invoke_as(&l.store, &l.env, &caller, "Set-AntiPhishPolicy", &all).await;
        let get = invoke_as(&l.store, &l.env, &caller, "Get-AntiPhishPolicy", &[]).await;
        if who.starts_with("ann") {
            for e in [set.err().unwrap(), get.err().unwrap()] {
                assert_eq!(e.record.category, ErrorCategory::PermissionDenied);
            }
        } else {
            assert!(set.is_ok(), "{who}");
            assert_eq!(get.map(|o| o.objects.len()).unwrap_or(0), 1, "{who}");
        }
    }
    let (out, _) = l.run(&["Get-ManagementRole", "-Cmdlet", "Set-AntiPhishPolicy"]).await.unwrap();
    assert!(out.contains("Transport Hygiene"), "{out}");
}
