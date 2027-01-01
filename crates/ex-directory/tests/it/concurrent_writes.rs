//! Writers of a setting that is kept as one value, running at the same time: every change survives.
//
//
// The writers are joined on one thread, so each of them reads before the first one writes; the result does not depend
// on timing or on the load of the machine.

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
    store.create_account("bob@contoso.com", "Bob", None).await.unwrap();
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

impl Lab {
    /// Runs one command; the arguments are separated by `|`.
    async fn ok(&self, line: &str) -> String {
        let args: Vec<String> = line.split('|').map(str::to_owned).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        if let Err(e) = ex_store::apart(run(&self.store, &self.env, &args, &mut out, &mut err)).await {
            panic!("{line}: {}", e.0);
        }
        String::from_utf8(out).unwrap()
    }
}

#[tokio::test]
async fn retention_tags_and_policy_links() {
    let l = lab().await;
    let tag = |n: u8| format!("New-RetentionPolicyTag|-Name|ZZ{n}|-Type|Personal|-AgeLimitForRetention|30|-RetentionAction|DeleteAndAllowRecovery");
    let (a, b, c, d) = (tag(1), tag(2), tag(3), tag(4));
    tokio::join!(l.ok(&a), l.ok(&b), l.ok(&c), l.ok(&d));
    let tags = ex_directory::retention::load_tags(&l.store).await.unwrap();
    for n in 1..=4 {
        assert!(tags.iter().any(|t| t.name == format!("ZZ{n}")), "ZZ{n} was dropped");
    }
    // `@{Add=..}` on the same list of the same policy.
    l.ok("New-RetentionPolicy|-Name|ZZP|-RetentionPolicyTagLinks|ZZ1").await;
    let add = |n: u8| format!("Set-RetentionPolicy|-Identity|ZZP|-RetentionPolicyTagLinks|@{{Add=\"ZZ{n}\"}}");
    let (a, b, c) = (add(2), add(3), add(4));
    tokio::join!(l.ok(&a), l.ok(&b), l.ok(&c));
    let policies = ex_directory::retention::load_policies(&l.store).await.unwrap();
    let p = policies.iter().find(|p| p.name == "ZZP").unwrap();
    assert_eq!(p.links.len(), 4, "{:?}", p.links);
}

#[tokio::test]
async fn organization_transport_settings() {
    let l = lab().await;
    l.ok("Set-TransportConfig|-InternalSMTPServers|10.0.0.1").await;
    tokio::join!(
        l.ok("Set-TransportConfig|-MaxReceiveSize|20MB"),
        l.ok("Set-TransportConfig|-MaxSendSize|21MB"),
        l.ok("Set-TransportConfig|-MaxRecipientEnvelopeLimit|22"),
        l.ok("Set-TransportConfig|-InternalSMTPServers|@{Add=\"10.0.0.2\"}"),
        l.ok("Set-TransportConfig|-InternalSMTPServers|@{Add=\"10.0.0.3\"}"),
    );
    let out = l.ok("Get-TransportConfig").await;
    for value in ["20 MB", "21 MB", "22", "10.0.0.1", "10.0.0.2", "10.0.0.3"] {
        assert!(out.contains(value), "{value} was dropped:\n{out}");
    }
}

#[tokio::test]
async fn mailbox_settings() {
    let l = lab().await;
    // The OWA.UserOptions dictionary, written by parallel requests of one browser.
    let id = l.store.account_by_address("bob@contoso.com").await.unwrap().unwrap().id;
    l.store.ensure_special_folders(id).await.unwrap();
    let set = async |name: &str| ex_store::apart(ex_store::userconfig::set_mailbox_options(&l.store, id, &[(name, "String", "1")])).await.unwrap();
    set("zz-first").await;
    tokio::join!(set("zz-a"), set("zz-b"), set("zz-c"), set("zz-d"));
    let names: Vec<String> = ex_store::userconfig::mailbox_option_entries(&l.store, id).await.unwrap().into_iter().map(|e| e.0).collect();
    for name in ["zz-first", "zz-a", "zz-b", "zz-c", "zz-d"] {
        assert!(names.iter().any(|n| n == name), "{name} was dropped: {names:?}");
    }
    // Junk e-mail lists.
    let add = |n: u8| format!("Set-MailboxJunkEmailConfiguration|-Identity|bob|-BlockedSendersAndDomains|@{{Add=\"zz{n}@example.net\"}}");
    let (a, b, c) = (add(1), add(2), add(3));
    tokio::join!(l.ok(&a), l.ok(&b), l.ok(&c), l.ok("Set-MailboxJunkEmailConfiguration|-Identity|bob|-ContactsTrusted|$true"));
    let out = l.ok("Get-MailboxJunkEmailConfiguration|-Identity|bob").await;
    for n in 1..=3 {
        assert!(out.contains(&format!("zz{n}@example.net")), "zz{n} was dropped:\n{out}");
    }
}

// A protocol that one administrator turns off is not turned on again by another one's change to the same mailbox.
#[tokio::test]
async fn protocol_switches() {
    let l = lab().await;
    let set = |parameter: &str| format!("Set-CASMailbox|-Identity|bob|{parameter}");
    let (a, b, c, d, e) = (set("-ActiveSyncEnabled|$false"), set("-OWAEnabled|$false"), set("-MAPIEnabled|$false"), set("-ECPEnabled|$false"), set("-EwsBlockList|@{Add=\"One*\"}"));
    let (f, g) = (set("-EwsBlockList|@{Add=\"Two*\"}"), set("-PopEnabled|$false"));
    tokio::join!(l.ok(&a), l.ok(&b), l.ok(&c), l.ok(&d), l.ok(&e), l.ok(&f), l.ok(&g));
    let id = l.store.account_by_address("bob@contoso.com").await.unwrap().unwrap().id;
    let s = ex_directory::casmailbox::load(&l.store, id).await.unwrap();
    assert!(!s.active_sync && !s.owa && !s.mapi && !s.ecp, "{s:?}");
    assert_eq!(s.ews_exceptions.len(), 2, "{s:?}");
    assert!(!ex_directory::popimap::protocol_enabled(&l.store, id, ex_directory::popimap::Protocol::Pop).await.unwrap());
}

#[tokio::test]
async fn role_groups_and_role_assignments() {
    let l = lab().await;
    for name in ["Ann", "Cy", "Dee"] {
        l.store.create_account(&format!("{}@contoso.com", name.to_lowercase()), name, None).await.unwrap();
    }
    l.ok("New-RoleGroup|-Name|ZZ Helpers|-Roles|Mail Recipients").await;
    tokio::join!(
        l.ok("Add-RoleGroupMember|-Identity|ZZ Helpers|-Member|ann@contoso.com"),
        l.ok("Add-RoleGroupMember|-Identity|ZZ Helpers|-Member|cy@contoso.com"),
        l.ok("Add-RoleGroupMember|-Identity|ZZ Helpers|-Member|dee@contoso.com"),
        l.ok("New-RoleGroup|-Name|ZZ Others"),
        l.ok("New-ManagementRoleAssignment|-Name|ZZ1|-Role|Mail Recipients|-User|ann@contoso.com"),
        l.ok("New-ManagementRoleAssignment|-Name|ZZ2|-Role|Mail Recipients|-User|cy@contoso.com"),
    );
    let members = l.ok("Get-RoleGroupMember|-Identity|ZZ Helpers").await;
    for name in ["Ann", "Cy", "Dee"] {
        assert!(members.contains(name), "{name} was dropped:\n{members}");
    }
    l.ok("Get-RoleGroup|-Identity|ZZ Others").await;
    for name in ["ZZ1", "ZZ2"] {
        l.ok(&format!("Get-ManagementRoleAssignment|-Identity|{name}")).await;
    }
}

// Two administrators each make another object the default: one default is left, the one saved last.
#[tokio::test]
async fn one_default_is_left() {
    let l = lab().await;
    for n in ["ZZA", "ZZB"] {
        l.ok(&format!("New-RetentionPolicy|-Name|{n}")).await;
        l.ok(&format!("New-MobileDeviceMailboxPolicy|-Name|{n}")).await;
        l.ok(&format!("New-RoleAssignmentPolicy|-Name|{n}")).await;
    }
    for command in ["Set-RetentionPolicy|-IsDefault|$true|-Identity", "Set-MobileDeviceMailboxPolicy|-IsDefault|$true|-Identity", "Set-RoleAssignmentPolicy|-IsDefault|$true|-Identity"] {
        let (a, b) = (format!("{command}|ZZA"), format!("{command}|ZZB"));
        tokio::join!(l.ok(&a), l.ok(&b));
    }
    let retention = ex_directory::retention::load_policies(&l.store).await.unwrap();
    let defaults: Vec<&str> = retention.iter().filter(|p| p.is_default).map(|p| p.name.as_str()).collect();
    assert!(defaults == ["ZZA"] || defaults == ["ZZB"], "{defaults:?}");
    let mobile = ex_directory::mobilepolicy::load(&l.store).await.unwrap();
    assert_eq!(mobile.iter().filter(|p| p.is_default).count(), 1);
    let rbac = ex_directory::rbac_model::load_state(&l.store).await.unwrap();
    assert_eq!(rbac.policies.values().filter(|p| p.is_default == Some(true)).count(), 1, "{:?}", rbac.policies);
}

// Each writer is within the limit by what it read; together they are not.
#[tokio::test]
async fn a_count_limit_holds_for_writers_together() {
    let l = lab().await;
    let mut tags = ex_directory::retention::edit_tags(&l.store).await.unwrap();
    let template = tags[0].clone();
    for n in tags.len()..ex_directory::retention::MAX_TAGS - 1 {
        let mut t = template.clone();
        (t.name, t.guid) = (format!("ZZ fill {n}"), format!("zz-{n}"));
        tags.push(t);
    }
    ex_directory::retention::save_tags(&l.store, &tags).await.unwrap();
    let new = async |name: &str| {
        let line = format!("New-RetentionPolicyTag|-Name|{name}|-Type|Personal|-AgeLimitForRetention|30|-RetentionAction|DeleteAndAllowRecovery");
        let args: Vec<String> = line.split('|').map(str::to_owned).collect();
        ex_store::apart(run(&l.store, &l.env, &args, &mut Vec::new(), &mut Vec::new())).await.map_err(|e| e.0)
    };
    let (a, b) = tokio::join!(new("ZZ last"), new("ZZ over"));
    let refused = [a, b].into_iter().filter_map(Result::err).collect::<Vec<_>>();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("maximum number of tags"), "{refused:?}");
    assert_eq!(ex_directory::retention::load_tags(&l.store).await.unwrap().len(), ex_directory::retention::MAX_TAGS);
}
