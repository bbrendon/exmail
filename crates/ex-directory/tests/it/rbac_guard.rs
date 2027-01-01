//! Privilege boundaries of the role group and role assignment cmdlets for a user (`invoke_as`, what the control panel runs).

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{ErrorCategory, invoke_as};
use ex_directory::shell::{Env, Value, run};
use ex_directory::{Directory, Options};
use ex_store::Store;
use std::time::Duration;

const NOT_MANAGER: &str = "You don't have sufficient permissions. This operation can only be performed by a manager of the group.";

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
    async fn members(&self, group: &str) -> String {
        self.ok(&["Get-RoleGroupMember", group]).await
    }
}

/// bob holds the Role Management role through a custom group (only Organization Management has it built in) but is not in Organization Management.
async fn with_role_manager() -> Lab {
    let l = lab().await;
    l.ok(&["New-RoleGroup", "ZZ-rm", "-Roles", "Role Management", "-Members", "bob@contoso.com"]).await;
    l.ok(&["Add-RoleGroupMember", "Organization Management", "-Member", "cy@contoso.com"]).await;
    l
}

#[tokio::test]
async fn a_user_without_roles_cannot_add_himself_to_organization_management() {
    let l = with_role_manager().await;
    let before = l.members("Organization Management").await;
    for (cmdlet, params) in [
        ("Add-RoleGroupMember", vec![("Identity", s("Organization Management")), ("Member", s("ann@contoso.com"))]),
        ("Update-RoleGroupMember", vec![("Identity", s("Organization Management")), ("Members", Value::List(vec!["ann@contoso.com".into(), "cy@contoso.com".into()]))]),
        ("Set-RoleGroup", vec![("Identity", s("Organization Management")), ("ManagedBy", Value::List(vec!["ann@contoso.com".into()]))]),
        ("New-ManagementRoleAssignment", vec![("Role", s("Role Management")), ("User", s("ann@contoso.com"))]),
        ("New-RoleGroup", vec![("Name", s("Sneaky")), ("Roles", Value::List(vec!["Role Management".into()])), ("Members", Value::List(vec!["ann@contoso.com".into()]))]),
    ] {
        let e = l.as_user("ann@contoso.com", cmdlet, &params).await.unwrap_err();
        assert_eq!(e.record.category, ErrorCategory::PermissionDenied, "{cmdlet}");
    }
    assert_eq!(l.members("Organization Management").await, before);
    assert!(l.ok(&["Get-RoleGroup"]).await.find("Sneaky").is_none());
}

#[tokio::test]
async fn a_role_manager_who_does_not_manage_the_group_is_refused() {
    let l = with_role_manager().await;
    let before = l.members("Organization Management").await;
    // bob has Role Management (the cmdlets are his) but Organization Management is owned by its own members
    for (cmdlet, params) in [
        ("Add-RoleGroupMember", vec![("Identity", s("Organization Management")), ("Member", s("bob@contoso.com"))]),
        ("Update-RoleGroupMember", vec![("Identity", s("Organization Management")), ("Members", Value::List(vec!["bob@contoso.com".into(), "cy@contoso.com".into()]))]),
        ("Remove-RoleGroupMember", vec![("Identity", s("Organization Management")), ("Member", s("cy@contoso.com"))]),
        ("Set-RoleGroup", vec![("Identity", s("Organization Management")), ("ManagedBy", Value::List(vec!["bob@contoso.com".into()]))]),
    ] {
        let e = l.as_user("bob@contoso.com", cmdlet, &params).await.unwrap_err();
        assert_eq!(e.record.message, NOT_MANAGER, "{cmdlet}");
    }
    assert_eq!(l.members("Organization Management").await, before);
    // a member of Organization Management, the owner of the built-in groups, may
    l.as_user("cy@contoso.com", "Add-RoleGroupMember", &[("Identity", s("Help Desk")), ("Member", s("ann@contoso.com"))]).await.unwrap();
    assert!(l.members("Help Desk").await.contains("Ann"));
}

#[tokio::test]
async fn managed_by_is_honoured_in_both_directions() {
    let l = with_role_manager().await;
    // the operator creates a group owned by dee (no role of her own) and one owned by bob
    l.ok(&["New-RoleGroup", "ZZ-dee", "-ManagedBy", "dee@contoso.com", "-Roles", "Mail Recipients"]).await;
    l.ok(&["New-RoleGroup", "ZZ-bob", "-ManagedBy", "bob@contoso.com", "-Roles", "Mail Recipients"]).await;
    // dee is the manager but holds no role entry for the cmdlet: the runspace has no such cmdlet
    let e = l.as_user("dee@contoso.com", "Add-RoleGroupMember", &[("Identity", s("ZZ-dee")), ("Member", s("dee@contoso.com"))]).await.unwrap_err();
    assert_eq!(e.record.category, ErrorCategory::PermissionDenied);
    // bob holds the role and does not own ZZ-dee
    let e = l.as_user("bob@contoso.com", "Add-RoleGroupMember", &[("Identity", s("ZZ-dee")), ("Member", s("bob@contoso.com"))]).await.unwrap_err();
    assert_eq!(e.record.message, NOT_MANAGER);
    assert!(!l.members("ZZ-dee").await.contains("Bob"));
    // bob holds the role and owns ZZ-bob
    l.as_user("bob@contoso.com", "Add-RoleGroupMember", &[("Identity", s("ZZ-bob")), ("Member", s("ann@contoso.com"))]).await.unwrap();
    assert!(l.members("ZZ-bob").await.contains("Ann"));
    l.as_user("bob@contoso.com", "Update-RoleGroupMember", &[("Identity", s("ZZ-bob")), ("Members", Value::List(vec!["cy@contoso.com".into()]))]).await.unwrap();
    let m = l.members("ZZ-bob").await;
    assert!(m.contains("Cy") && !m.contains("Ann"), "{m}");
    // Remove-RoleGroup is checked the same way
    assert_eq!(l.as_user("bob@contoso.com", "Remove-RoleGroup", &[("Identity", s("ZZ-dee"))]).await.unwrap_err().record.message, NOT_MANAGER);
    l.as_user("bob@contoso.com", "Remove-RoleGroup", &[("Identity", s("ZZ-bob"))]).await.unwrap();
}

#[tokio::test]
async fn new_role_group_is_owned_by_organization_management_and_its_creator() {
    let l = with_role_manager().await;
    // cy (Organization Management) creates a group without -ManagedBy: cy and Organization Management own it
    l.as_user("cy@contoso.com", "New-RoleGroup", &[("Name", s("ZZ-cy")), ("Roles", Value::List(vec!["Mail Recipients".into()]))]).await.unwrap();
    l.as_user("cy@contoso.com", "Add-RoleGroupMember", &[("Identity", s("ZZ-cy")), ("Member", s("ann@contoso.com"))]).await.unwrap();
    // another member of Organization Management owns it too; bob, who is not, does not
    l.ok(&["Add-RoleGroupMember", "Organization Management", "-Member", "dee@contoso.com"]).await;
    l.as_user("dee@contoso.com", "Add-RoleGroupMember", &[("Identity", s("ZZ-cy")), ("Member", s("bob@contoso.com"))]).await.unwrap();
    let e = l.as_user("bob@contoso.com", "Remove-RoleGroupMember", &[("Identity", s("ZZ-cy")), ("Member", s("ann@contoso.com"))]).await.unwrap_err();
    assert_eq!(e.record.message, NOT_MANAGER);
}

#[tokio::test]
async fn a_role_cannot_be_given_without_a_delegating_assignment_of_it() {
    let l = with_role_manager().await;
    let need = |m: &str| m.contains("You must be assigned a delegating role assignment to the management role or its parent");
    // bob holds Role Management but delegates nothing
    let e = l.as_user("bob@contoso.com", "New-ManagementRoleAssignment", &[("Role", s("Mail Recipients")), ("User", s("bob@contoso.com"))]).await.unwrap_err();
    assert!(need(&e.record.message), "{}", e.record.message);
    let e = l.as_user("bob@contoso.com", "New-RoleGroup", &[("Name", s("ZZ-x")), ("Roles", Value::List(vec!["Mail Recipients".into()])), ("Members", Value::List(vec!["bob@contoso.com".into()]))]).await.unwrap_err();
    assert!(need(&e.record.message), "{}", e.record.message);
    assert!(l.ok(&["Get-RoleGroup"]).await.find("ZZ-x").is_none(), "nothing was created");
    // a delegating assignment of Role Management makes it his to hand out
    l.ok(&["New-ManagementRoleAssignment", "-Role", "Role Management", "-SecurityGroup", "ZZ-rm", "-Delegating"]).await;
    l.as_user("bob@contoso.com", "New-RoleGroup", &[("Name", s("ZZ-y")), ("Roles", Value::List(vec!["Role Management".into()]))]).await.unwrap();
    // an assignment bob may not remove
    let rbac = Rbac::load(&l.store).await.unwrap();
    let a = rbac.assignments().into_iter().find(|a| a.role.name == "Mail Recipients" && matches!(&a.assignee, ex_directory::rbac_model::AssigneeRef::RoleGroup(n) if n == "Organization Management") && a.delegation == ex_directory::rbac::Delegation::Regular).unwrap();
    let e = l.as_user("bob@contoso.com", "Remove-ManagementRoleAssignment", &[("Identity", s(&a.name))]).await.unwrap_err();
    assert!(need(&e.record.message), "{}", e.record.message);
    // cy, in Organization Management, delegates it
    l.as_user("cy@contoso.com", "New-ManagementRoleAssignment", &[("Role", s("Mail Recipients")), ("SecurityGroup", s("ZZ-y"))]).await.unwrap();
}

#[tokio::test]
async fn an_admin_role_cannot_be_put_on_a_role_assignment_policy() {
    let l = with_role_manager().await;
    let e = l.as_user("cy@contoso.com", "New-ManagementRoleAssignment", &[("Role", s("Mail Recipients")), ("Policy", s("Default Role Assignment Policy"))]).await.unwrap_err();
    assert!(e.record.message.contains("isn't an end-user role"), "{}", e.record.message);
}

#[tokio::test]
async fn role_assignment_policies_take_end_user_roles_and_are_removed_in_exchanges_order() {
    let l = with_role_manager().await;
    // a user without the cmdlets cannot create one; an admin role is refused for everybody
    assert_eq!(l.as_user("ann@contoso.com", "New-RoleAssignmentPolicy", &[("Name", s("ZZ-p"))]).await.unwrap_err().record.category, ErrorCategory::PermissionDenied);
    let e = l.as_user("cy@contoso.com", "New-RoleAssignmentPolicy", &[("Name", s("ZZ-p")), ("Roles", Value::List(vec!["Mail Recipients".into()]))]).await.unwrap_err();
    assert!(e.record.message.contains("isn't an end-user role"), "{}", e.record.message);
    assert!(l.ok(&["Get-RoleAssignmentPolicy"]).await.find("ZZ-p").is_none());
    l.as_user("cy@contoso.com", "New-RoleAssignmentPolicy", &[("Name", s("ZZ-p")), ("Roles", Value::List(vec!["MyBaseOptions".into()]))]).await.unwrap();
    let t = l.ok(&["Get-RoleAssignmentPolicy", "ZZ-p", "--fl", "RoleAssignments,IsDefault"]).await;
    assert!(t.contains("MyBaseOptions-ZZ-p"), "{t}");
    // the default policy and a policy with assignments stay
    let e = l.as_user("cy@contoso.com", "Remove-RoleAssignmentPolicy", &[("Identity", s("Default Role Assignment Policy"))]).await.unwrap_err();
    assert!(e.record.message.contains("can't be removed"), "{}", e.record.message);
    let e = l.as_user("cy@contoso.com", "Remove-RoleAssignmentPolicy", &[("Identity", s("ZZ-p"))]).await.unwrap_err();
    assert!(e.record.message.contains("at least one role assignment"), "{}", e.record.message);
    l.as_user("cy@contoso.com", "Remove-ManagementRoleAssignment", &[("Identity", s("MyBaseOptions-ZZ-p"))]).await.unwrap();
    l.as_user("cy@contoso.com", "Remove-RoleAssignmentPolicy", &[("Identity", s("ZZ-p"))]).await.unwrap();
    assert!(l.ok(&["Get-RoleAssignmentPolicy"]).await.find("ZZ-p").is_none());
}

async fn asg(l: &Lab, name: &str) -> (String, bool, String) {
    let a = Rbac::load(&l.store).await.unwrap().assignment_by_name(name).unwrap();
    (a.scopes.recipient_write.name().to_owned(), a.enabled, a.guid)
}

#[tokio::test]
async fn set_management_role_assignment_checks_the_delegation_of_the_new_scope() {
    let l = with_role_manager().await;
    let need = "You must be assigned a delegating role assignment to the management role or its parent";
    l.ok(&["New-ManagementRoleAssignment", "ZZ-mr", "-Role", "Mail Recipients", "-SecurityGroup", "ZZ-rm"]).await;
    let before = asg(&l, "ZZ-mr").await;
    // bob holds Role Management but delegates nothing: refused, nothing stored
    let e = l.as_user("bob@contoso.com", "Set-ManagementRoleAssignment", &[("Identity", s("ZZ-mr")), ("RecipientRelativeWriteScope", s("Self"))]).await.unwrap_err();
    assert!(e.record.message.contains(need), "{}", e.record.message);
    assert_eq!(asg(&l, "ZZ-mr").await, before);
    // cy is in Organization Management, which delegates Mail Recipients org-wide
    l.as_user("cy@contoso.com", "Set-ManagementRoleAssignment", &[("Identity", s("ZZ-mr")), ("RecipientRelativeWriteScope", s("Self"))]).await.unwrap();
    assert_eq!(asg(&l, "ZZ-mr").await.0, "Self");
    // the local operator is not checked
    l.ok(&["Set-ManagementRoleAssignment", "ZZ-mr", "-RecipientRelativeWriteScope", "MyDistributionGroups"]).await;
    assert_eq!(asg(&l, "ZZ-mr").await.0, "MyDistributionGroups");
    // a value the cmdlet does not allow is refused with the allowed list
    let e = l.as_user("cy@contoso.com", "Set-ManagementRoleAssignment", &[("Identity", s("ZZ-mr")), ("RecipientRelativeWriteScope", s("MyGAL"))]).await.unwrap_err();
    assert!(e.record.message.contains("The allowed values are: 'None', 'Organization', 'Self', 'MyDistributionGroups', 'MailboxICanDelegate'."), "{}", e.record.message);
}

#[tokio::test]
async fn a_built_in_assignment_can_be_changed_but_not_the_last_delegating_one() {
    let l = with_role_manager().await;
    // the org-wide delegating Mail Recipients assignment of Organization Management is the only one: refused, as on the lab
    let name = "Mail Recipients-Organization Management-Delegating";
    let before = asg(&l, name).await;
    let e = l.as_user("cy@contoso.com", "Set-ManagementRoleAssignment", &[("Identity", s(name)), ("RecipientRelativeWriteScope", s("Self"))]).await.unwrap_err();
    assert!(e.record.message.contains("last delegating role assignment to the \"Mail Recipients\" management role"), "{}", e.record.message);
    assert_eq!(asg(&l, name).await, before);
    // a regular assignment of a built-in role group may be disabled: the change is stored and the GUID stays
    let reg = "Mail Recipients-Organization Management";
    let before = asg(&l, reg).await;
    assert!(before.1);
    l.ok(&["Set-ManagementRoleAssignment", reg, "-Enabled", "$false"]).await;
    let after = asg(&l, reg).await;
    assert!(!after.1);
    assert_eq!(after.2, before.2);
}
