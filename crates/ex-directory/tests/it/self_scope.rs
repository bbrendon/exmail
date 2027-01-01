//! The write scopes of the end-user roles (`MyDistributionGroups`, `MyDistributionGroupMembership`, `Self`): what a user changes with
//! `invoke_as`.

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::invoke_as;
use ex_directory::shell::{Env, Value, run};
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
    for (a, n) in [("ann@contoso.com", "Ann"), ("bob@contoso.com", "Bob"), ("cy@contoso.com", "Cy"), ("dee@contoso.com", "Dee")] {
        store.create_account(a, n, None).await.unwrap();
    }
    Lab { _dir: dir, store, env }
}

fn s(v: &str) -> Value {
    Value::Str(v.into())
}

impl Lab {
    /// As the local operator (set-up).
    async fn ok(&self, args: &[&str]) -> String {
        let args: Vec<String> = args.iter().map(|x| (*x).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err).await.unwrap_or_else(|e| panic!("{args:?}: {}", e.0));
        String::from_utf8(out).unwrap()
    }
    async fn ctx(&self, who: &str) -> RbacContext {
        let snap = Directory::with_options(self.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let rbac = Rbac::load(&self.store).await.unwrap();
        let id = self.store.account_by_address(who).await.unwrap().unwrap().id;
        RbacContext::load(&rbac, &snap, id)
    }
    async fn as_user(&self, who: &str, cmdlet: &str, p: &[(&str, Value)]) -> Result<ex_directory::shell::invoke::Invocation, ex_directory::shell::invoke::CmdletError> {
        let c = self.ctx(who).await;
        invoke_as(&self.store, &self.env, &c, cmdlet, p).await
    }
}

fn list(v: &[&str]) -> Value {
    Value::List(v.iter().map(|x| (*x).to_owned()).collect())
}

/// bob holds every end-user role; dee's mailbox, cy's group and cy's dynamic group are not his.
async fn end_user() -> Lab {
    let l = lab().await;
    l.ok(&["New-DistributionGroup", "-Name", "ZZ-own", "-ManagedBy", "bob@contoso.com"]).await;
    l.ok(&["New-DistributionGroup", "-Name", "ZZ-other", "-ManagedBy", "cy@contoso.com", "-Members", "dee@contoso.com"]).await;
    l.ok(&["New-DistributionGroup", "-Name", "ZZ-twin", "-Alias", "zz-twin1", "-ManagedBy", "bob@contoso.com"]).await;
    l.ok(&["New-DynamicDistributionGroup", "-Name", "ZZ-dyn", "-IncludedRecipients", "MailboxUsers"]).await;
    l.ok(&["Set-DynamicDistributionGroup", "ZZ-dyn", "-ManagedBy", "cy@contoso.com"]).await;
    for role in ["MyDistributionGroups", "MyDistributionGroupMembership", "MyRetentionPolicies", "MyTextMessaging", "MyContactInformation", "MyProfileInformation", "MyVoiceMail", "MyBaseOptions"] {
        l.ok(&["New-ManagementRoleAssignment", "-Name", &format!("ZZ-{role}"), "-Role", role, "-User", "bob@contoso.com"]).await;
    }
    l
}

/// Every write cmdlet of the `My*` roles against an object that is not the caller's.
#[tokio::test]
async fn end_user_roles_write_nothing_of_somebody_else() {
    let l = end_user().await;
    let dee = || s("dee@contoso.com");
    let me = "bob@contoso.com";
    let mut calls: Vec<(&str, Vec<(&str, Value)>)> = vec![
        ("Set-DistributionGroup", vec![("Identity", s("ZZ-other")), ("MailTip", s("x"))]),
        ("Set-Group", vec![("Identity", s("ZZ-other")), ("Notes", s("x"))]),
        ("Update-DistributionGroupMember", vec![("Identity", s("ZZ-other")), ("Members", list(&[me]))]),
        ("Add-DistributionGroupMember", vec![("Identity", s("ZZ-other")), ("Member", s(me))]),
        ("Remove-DistributionGroupMember", vec![("Identity", s("ZZ-other")), ("Member", dee())]),
        ("Remove-DistributionGroup", vec![("Identity", s("ZZ-other"))]),
        ("Set-DynamicDistributionGroup", vec![("Identity", s("ZZ-dyn")), ("MailTip", s("x"))]),
        // not a string
        ("Set-DistributionGroup", vec![("Identity", list(&["ZZ-other"])), ("MailTip", s("x"))]),
        ("Remove-DistributionGroup", vec![("Identity", list(&["ZZ-own", "ZZ-other"]))]),
        ("Add-DistributionGroupMember", vec![("Identity", list(&["ZZ-other"])), ("Member", s(me))]),
        // no identity at all
        ("Set-Group", vec![("Notes", s("x"))]),
    ];
    for c in ["Set-Mailbox", "Set-MailUser", "Set-User", "Set-CASMailbox", "Set-CalendarProcessing", "Set-MailboxAutoReplyConfiguration", "Set-MailboxCalendarConfiguration", "Set-MailboxJunkEmailConfiguration", "Set-MailboxMessageConfiguration", "Set-MailboxRegionalConfiguration", "Set-UserPhoto", "Remove-UserPhoto", "Set-RetentionPolicyTag"] {
        calls.push((c, vec![("Identity", dee())]));
        calls.push((c, vec![("Identity", list(&["dee@contoso.com"]))]));
    }
    for c in ["Clear-MobileDevice", "Remove-MobileDevice", "Disable-InboxRule", "Enable-InboxRule", "Remove-InboxRule", "Set-InboxRule"] {
        calls.push((c, vec![("Identity", s("dee@contoso.com\\1"))]));
    }
    for c in ["Add-MailboxFolderPermission", "Set-MailboxFolderPermission", "Remove-MailboxFolderPermission"] {
        calls.push((c, vec![("Identity", s("dee@contoso.com:\\Inbox")), ("User", s(me))]));
    }
    calls.push(("New-InboxRule", vec![("Mailbox", dee()), ("Name", s("ZZ")), ("DeleteMessage", s("$true"))]));
    calls.push(("New-MailboxFolder", vec![("Parent", s("dee@contoso.com:\\Inbox")), ("Name", s("ZZ"))]));
    let before = l.ok(&["Get-DistributionGroup"]).await;
    let mut through = Vec::new();
    for (c, p) in calls {
        match l.as_user(me, c, &p).await {
            Ok(_) => through.push(format!("{c} {p:?}")),
            Err(e) => println!("{c}: {}", e.record.message),
        }
    }
    assert!(through.is_empty(), "{through:#?}");
    assert_eq!(l.ok(&["Get-DistributionGroup"]).await, before);
}

/// What the roles do allow, and how an identity is told apart.
#[tokio::test]
async fn managed_and_open_groups_stay_reachable() {
    let l = end_user().await;
    let me = "bob@contoso.com";
    l.as_user(me, "Set-DistributionGroup", &[("Identity", s("ZZ-own")), ("MailTip", s("x"))]).await.unwrap();
    l.as_user(me, "Add-DistributionGroupMember", &[("Identity", s("ZZ-own")), ("Member", s("dee@contoso.com"))]).await.unwrap();
    l.as_user(me, "Remove-DistributionGroupMember", &[("Identity", s("ZZ-own")), ("Member", s("dee@contoso.com"))]).await.unwrap();
    let e = l.as_user(me, "Set-DistributionGroup", &[("Identity", s("ZZ-none")), ("MailTip", s("x"))]).await.unwrap_err();
    assert!(e.record.message.contains("couldn't be found"), "{}", e.record.message);
    // an identity that two groups answer to, one of them managed
    l.ok(&["New-DistributionGroup", "-Name", "ZZ-twin2", "-DisplayName", "ZZ-twin", "-ManagedBy", "cy@contoso.com"]).await;
    let e = l.as_user(me, "Set-DistributionGroup", &[("Identity", s("ZZ-twin")), ("MailTip", s("x"))]).await.unwrap_err();
    assert!(e.record.message.contains("insufficient permissions"), "{}", e.record.message);
}

/// `DistributionGroupMemberTaskBase.GetExecutingUserAndCheckGroupOwnership`: a security group is joined and left only by its manager.
#[tokio::test]
async fn a_security_group_is_left_only_by_its_manager() {
    let l = end_user().await;
    let me = "bob@contoso.com";
    l.ok(&["New-DistributionGroup", "-Name", "ZZ-sec", "-Type", "Security", "-ManagedBy", "cy@contoso.com", "-Members", me]).await;
    for cmdlet in ["Remove-DistributionGroupMember", "Add-DistributionGroupMember"] {
        let e = l.as_user(me, cmdlet, &[("Identity", s("ZZ-sec"))]).await.unwrap_err();
        assert!(e.record.message.contains("manage"), "{cmdlet}: {}", e.record.message);
    }
}

/// `MyRetentionPolicies`: a user reads the tags and changes what his own mailbox is opted into, nothing else.
#[tokio::test]
async fn a_user_opts_in_only_for_his_own_mailbox() {
    let l = lab().await;
    l.ok(&["Set-Mailbox", "ann", "-RetentionPolicy", "Default MRM Policy"]).await;
    l.ok(&["Set-Mailbox", "bob", "-RetentionPolicy", "Default MRM Policy"]).await;
    l.ok(&["New-RetentionPolicyTag", "extra", "-Type", "Personal", "-RetentionEnabled", "$true", "-AgeLimitForRetention", "90", "-RetentionAction", "DeleteAndAllowRecovery"]).await;
    let c = "ann@contoso.com";
    // The default role assignment policy does not hold the role: a user cannot opt in until an administrator adds it.
    assert!(l.as_user(c, "Set-RetentionPolicyTag", &[("Mailbox", s(c)), ("OptionalInMailbox", list(&["extra"]))]).await.is_err());
    l.ok(&["New-ManagementRoleAssignment", "-Role", "MyRetentionPolicies", "-Policy", "Default Role Assignment Policy"]).await;
    l.as_user(c, "Get-RetentionPolicyTag", &[("Types", list(&["Personal"]))]).await.unwrap();
    l.as_user(c, "Set-RetentionPolicyTag", &[("Mailbox", s(c)), ("OptionalInMailbox", list(&["extra"]))]).await.unwrap();
    let mine = l.as_user(c, "Get-RetentionPolicyTag", &[("Mailbox", s(c)), ("OptionalInMailbox", Value::Bool(true))]).await.unwrap();
    assert_eq!(mine.objects.len(), 1);
    for (cmdlet, params) in [
        ("Set-RetentionPolicyTag", vec![("Mailbox", s("bob@contoso.com")), ("OptionalInMailbox", list(&["extra"]))]),
        ("Get-RetentionPolicyTag", vec![("Mailbox", s("bob@contoso.com"))]),
        ("Set-RetentionPolicyTag", vec![("Identity", s("extra")), ("MessageClass", s("IPM.Note"))]),
        ("Set-RetentionPolicyTag", vec![("Identity", s(c)), ("MessageClass", s("IPM.Note"))]),
        ("Set-RetentionPolicyTag", vec![("Mailbox", s(c)), ("Identity", s("extra")), ("MessageClass", s("IPM.Note"))]),
    ] {
        assert!(l.as_user(c, cmdlet, &params).await.is_err(), "{cmdlet} {params:?}");
    }
    let bob = l.store.account_by_address("bob@contoso.com").await.unwrap().unwrap().id;
    assert!(ex_directory::mrm::opted_in(&l.store, bob).await.unwrap().is_empty());
}
