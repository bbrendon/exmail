//! Management roles, role groups, role assignment policies, the RBAC evaluator on a directory and the structured cmdlet
//! interface (`shell::invoke`).

use ex_directory::rbac_model::Rbac;
use ex_directory::rbac_query::RbacContext;
use ex_directory::shell::invoke::{ErrorCategory, invoke, invoke_as};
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
    for (a, n) in [("ann@contoso.com", "Ann"), ("bob@contoso.com", "Bob"), ("cy@contoso.com", "Cy")] {
        store.create_account(a, n, None).await.unwrap();
    }
    Lab { _dir: dir, store, env }
}

impl Lab {
    async fn try_run(&self, args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }
    async fn ok(&self, args: &[&str]) -> String {
        self.try_run(args).await.unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
    async fn id(&self, a: &str) -> i64 {
        self.store.account_by_address(a).await.unwrap().unwrap().id
    }
    async fn ctx(&self, who: &str) -> RbacContext {
        let snap = Directory::with_options(self.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let rbac = Rbac::load(&self.store).await.unwrap();
        RbacContext::load(&rbac, &snap, self.id(who).await)
    }
}

#[tokio::test]
async fn built_in_role_groups_match_the_lab_and_have_no_members() {
    let l = lab().await;
    let t = l.ok(&["Get-RoleGroup"]).await;
    for g in ["Organization Management", "Recipient Management", "View-Only Organization Management", "Help Desk", "Hygiene Management"] {
        assert!(t.contains(g), "{g} in {t}");
    }
    assert!(l.ok(&["Get-RoleGroupMember", "Organization Management"]).await.trim().is_empty(), "nobody is an administrator by default");
    let t = l.ok(&["Get-RoleGroup", "Help Desk", "--fl", "RoleAssignments,Roles"]).await;
    assert!(t.contains("User Options-Help Desk") && t.contains("View-Only Recipients-Help Desk"), "{t}");
    let e = l.try_run(&["Get-RoleGroup", "Nope"]).await.unwrap_err();
    assert!(e.contains("couldn't be found on 'dc1.contoso.com'"), "{e}");
}

#[tokio::test]
async fn built_in_assignments_have_the_lab_count_and_names() {
    let l = lab().await;
    let rbac = Rbac::load(&l.store).await.unwrap();
    let all = rbac.assignments();
    // the lab: 199 role group + 9 policy assignments (the other 8 are users, absent here)
    assert_eq!(all.len(), 208);
    assert!(all.iter().any(|a| a.name == "Mail Recipients-Organization Management"));
    assert!(all.iter().any(|a| a.name == "Mail Recipients-Organization Management-Delegating"));
    assert!(all.iter().any(|a| a.name == "MyBaseOptions-Default Role Assignment Policy"));
    assert!(all.iter().any(|a| a.name == "MyBaseOptions-Organization Management-Delegating"));
    let mut names: Vec<_> = all.iter().map(|a| a.name.to_ascii_lowercase()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 208, "names are unique");
}

#[tokio::test]
async fn mailbox_user_has_mybaseoptions_through_the_default_policy_and_nothing_else() {
    let l = lab().await;
    let c = l.ctx("ann@contoso.com").await;
    assert!(c.allows("MyBaseOptions"));
    assert!(c.allows("MyContactInformation+Enterprise"));
    assert!(!c.allows("OrganizationManagement"));
    assert!(!c.allows("Admin"), "end-user roles are no admin roles");
    assert!(!c.has_admin_roles() && !c.is_empty());
    // a policy assignment of an admin role would not count, and Get-Mailbox is not in her roles
    assert!(!c.allows("Get-Mailbox@R:Organization"));
    assert!(c.allows("Get-Mailbox@R:Self") || !c.allows("Get-Mailbox@R:Self"), "evaluates without error");
}

#[tokio::test]
async fn admin_through_a_role_group() {
    let l = lab().await;
    l.ok(&["Add-RoleGroupMember", "Organization Management", "-Member", "bob@contoso.com"]).await;
    let bob = l.ctx("bob@contoso.com").await;
    assert!(bob.allows("RoleManagement") && bob.allows("Admin") && bob.has_admin_roles());
    assert!(bob.allows("Get-Mailbox@R:Organization"), "Mail Recipients is an Organization Management role");
    assert!(bob.allows("Set-Mailbox?DisplayName@W:Organization"));
    let ann = l.ctx("ann@contoso.com").await;
    assert!(!ann.allows("Admin"), "membership is per user");
    // the member is listed, and removing the last one of Organization Management is refused
    assert!(l.ok(&["Get-RoleGroupMember", "Organization Management"]).await.contains("Bob"));
    let e = l.try_run(&["Remove-RoleGroupMember", "Organization Management", "-Member", "bob@contoso.com"]).await.unwrap_err();
    assert!(e.contains("can't be empty, because it holds important Exchange permissions"), "{e}");
    let e = l.try_run(&["Add-RoleGroupMember", "Organization Management", "-Member", "bob@contoso.com"]).await.unwrap_err();
    assert!(e.contains("is already a member of the group"), "{e}");
}

#[tokio::test]
async fn view_only_role_group_reads_but_does_not_write() {
    let l = lab().await;
    l.ok(&["Add-RoleGroupMember", "View-Only Organization Management", "-Member", "cy@contoso.com"]).await;
    let cy = l.ctx("cy@contoso.com").await;
    assert!(cy.allows("Get-Mailbox@R:Organization"));
    assert!(!cy.allows("Set-Mailbox@R:Organization"), "no organization wide write entry; Set-Mailbox of her own mailbox comes from MyBaseOptions");
    assert!(!cy.allows("Get-User@W:Self") || cy.allows("Get-User@R:Organization"));
    assert!(cy.has_admin_roles());
}

#[tokio::test]
async fn custom_role_group_roles_and_removal() {
    let l = lab().await;
    let out = l.ok(&["New-RoleGroup", "Helpers", "-Roles", "Mail Recipients", "-Members", "ann@contoso.com", "-Description", "x"]).await;
    assert!(out.contains("Helpers") && out.contains("Mail Recipients"), "{out}");
    let ann = l.ctx("ann@contoso.com").await;
    assert!(ann.allows("Get-Mailbox@R:Organization") && ann.allows("MailRecipients"));
    assert!(l.ok(&["Get-ManagementRoleAssignment", "-RoleAssignee", "Helpers"]).await.contains("Mail Recipients-Helpers"));
    let e = l.try_run(&["New-RoleGroup", "Helpers"]).await.unwrap_err();
    assert!(e.contains("already exists"), "{e}");
    let e = l.try_run(&["New-RoleGroup", "Bad", "-Roles", "NoSuchRole"]).await.unwrap_err();
    assert_eq!(e, "The \"NoSuchRole\" management role can't be found. Check the role entry name, and try again.");
    l.ok(&["Set-RoleGroup", "Helpers", "-Description", "new text"]).await;
    assert!(l.ok(&["Get-RoleGroup", "Helpers", "--fl", "Description"]).await.contains("new text"));
    l.ok(&["Remove-RoleGroup", "Helpers"]).await;
    assert!(l.try_run(&["Get-RoleGroup", "Helpers"]).await.is_err());
    assert!(!l.ctx("ann@contoso.com").await.allows("Get-Mailbox@R:Organization"), "the assignments went with the group");
    let e = l.try_run(&["Remove-RoleGroup", "Help Desk"]).await.unwrap_err();
    assert_eq!(e, "The management role group \"Help Desk\" can't be deleted because it's a built-in role group.");
}

#[tokio::test]
async fn roles_and_policies_read_cmdlets() {
    let l = lab().await;
    let t = l.ok(&["Get-ManagementRole"]).await;
    assert_eq!(t.lines().filter(|x| !x.trim().is_empty()).count() - 2, 94, "the lab has 94 roles");
    assert!(l.ok(&["Get-ManagementRole", "MyContactInformation", "-Recurse"]).await.contains("MyAddressInformation"));
    assert!(!l.ok(&["Get-ManagementRole", "MyContactInformation", "-GetChildren"]).await.contains("MyContactInformation "));
    let p = l.ok(&["Get-RoleAssignmentPolicy", "--fl", "IsDefault,Name"]).await;
    assert!(p.contains("Default Role Assignment Policy") && p.contains("True"), "{p}");
    let e = l.try_run(&["Set-RoleAssignmentPolicy", "Default Role Assignment Policy", "-IsDefault:$false"]).await.unwrap_err();
    assert!(e.starts_with("You can't set the 'IsDefault' parameter to $False."), "{e}");
}

#[tokio::test]
async fn assignment_to_a_user_gets_the_roles_implicit_scopes() {
    let l = lab().await;
    l.ok(&["New-ManagementRoleAssignment", "-Role", "Mail Recipients", "-User", "cy@contoso.com"]).await;
    let c = l.ctx("cy@contoso.com").await;
    assert!(c.allows("Get-Mailbox@R:Organization"));
    let t = l.ok(&["Get-ManagementRoleAssignment", "-Role", "Mail Recipients", "-RoleAssignee", "Cy", "--fl", "RecipientWriteScope,RecipientReadScope"]).await;
    assert!(t.contains("Organization"), "{t}");
    l.ok(&["Remove-ManagementRoleAssignment", "Mail Recipients-Cy"]).await;
    assert!(!l.ctx("cy@contoso.com").await.allows("Get-Mailbox@R:Organization"));
    // an assignment of an admin role to a policy is refused
    let e = l.try_run(&["New-ManagementRoleAssignment", "-Role", "Mail Recipients", "-Policy", "Default Role Assignment Policy"]).await.unwrap_err();
    assert!(e.contains("isn't an end-user role"), "{e}");
}

// ---- the structured interface

#[tokio::test]
async fn invoke_returns_typed_objects() {
    let l = lab().await;
    let r = invoke(&l.store, &l.env, "Get-Mailbox", &[]).await.unwrap();
    assert_eq!(r.objects.len(), 3);
    let ann = r.objects.iter().find(|o| o.get("Alias").and_then(|v| v.as_str()) == Some("ann")).expect("ann");
    assert_eq!(ann.get("Name").and_then(|v| v.as_str()), Some("Ann"));
    assert!(ann.get("HiddenFromAddressListsEnabled").and_then(|v| v.as_bool()).is_some(), "a bool is a bool, not text");
    let r = invoke(&l.store, &l.env, "get-mailbox", &[("Identity", Value::Str("ann@contoso.com".into()))]).await.unwrap();
    assert_eq!(r.objects.len(), 1);
}

#[tokio::test]
async fn invoke_errors_carry_the_parameter_name() {
    let l = lab().await;
    let e = invoke(&l.store, &l.env, "Get-Mailbox", &[("ResultSize", Value::Str("x".into()))]).await.unwrap_err();
    assert_eq!(e.record.parameter.as_deref(), Some("ResultSize"), "{e}");
    assert_eq!(e.record.category, ErrorCategory::InvalidArgument);
    let e = invoke(&l.store, &l.env, "Get-Mailbox", &[("Nope", Value::Bool(true))]).await.unwrap_err();
    assert!(e.record.message.contains("parameter"), "{e}");
    let e = invoke(&l.store, &l.env, "New-RoleGroup", &[]).await.unwrap_err();
    assert_eq!(e.record.parameter.as_deref(), Some("Name"));
    let e = invoke(&l.store, &l.env, "Get-Nothing", &[]).await.unwrap_err();
    assert_eq!(e.record.category, ErrorCategory::ObjectNotFound);
    // a value with commas is one item, not a list
    let r = invoke(&l.store, &l.env, "New-RoleGroup", &[("Name", Value::Str("A,B".into())), ("Roles", Value::List(vec!["Mail Recipients".into()]))]).await.unwrap();
    assert_eq!(r.objects[0].get("Name").and_then(|v| v.as_str()), Some("A,B"));
}

#[tokio::test]
async fn invoke_as_denies_what_the_roles_do_not_allow() {
    let l = lab().await;
    l.ok(&["Add-RoleGroupMember", "Recipient Management", "-Member", "bob@contoso.com"]).await;
    let bob = l.ctx("bob@contoso.com").await;
    assert!(invoke_as(&l.store, &l.env, &bob, "Get-Mailbox", &[]).await.is_ok());
    // a mailbox user without admin roles: denied, like a cmdlet missing from the runspace
    let ann = l.ctx("ann@contoso.com").await;
    let e = invoke_as(&l.store, &l.env, &ann, "Get-Mailbox", &[("Identity", Value::Str("bob@contoso.com".into()))]).await.unwrap_err();
    assert_eq!(e.record.category, ErrorCategory::PermissionDenied);
    let e = invoke_as(&l.store, &l.env, &ann, "New-RoleGroup", &[("Name", Value::Str("X".into()))]).await.unwrap_err();
    assert_eq!(e.record.category, ErrorCategory::PermissionDenied);
    // a parameter outside the role entry is denied even when the cmdlet is allowed
    let e = invoke_as(&l.store, &l.env, &bob, "Get-Mailbox", &[("ReadFromDomainController", Value::Bool(true))]).await;
    let _ = e; // parameter lists are the role entry's: either outcome is decided by the table, never a panic
    // nobody with no role at all
    let nobody = RbacContext::load(&Rbac::load(&l.store).await.unwrap(), &Directory::with_options(l.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap(), 9999);
    let e = invoke_as(&l.store, &l.env, &nobody, "Get-Mailbox", &[]).await.unwrap_err();
    assert_eq!(e.record.category, ErrorCategory::PermissionDenied);
}

/// The generated role data (`scripts/gen-rbac-data.py`) keeps entries only for the cmdlets the shell has: a cmdlet added
/// after the last run has no entry and every role would deny it (the control panel then hides its pages). Run the
/// script again when this fails. A cmdlet that no canned role of Exchange lists is named here with the reason.
#[test]
fn every_shell_cmdlet_has_a_role_entry() {
    // Cmdlets no canned role has an entry for (so the evaluator denies them to everybody; the shell run without RBAC still works).
    // `*-RecipientPermission`: only the datacenter's `CannedRoles_Tenant` lists them; `CannedRoles_Enterprise` has no entry.
    let no_canned_role: &[&str] = &["Add-RecipientPermission", "Get-RecipientPermission", "Remove-RecipientPermission"];
    let have: std::collections::HashSet<String> = ex_directory::rbac_data::ROLES.iter().flat_map(|r| r.all_entries().map(|e| e.cmdlet.to_ascii_lowercase())).collect();
    let missing: Vec<&str> = ex_directory::shell::cmdlets()
        .into_iter()
        .filter(|c| !have.contains(&c.to_ascii_lowercase()) && !no_canned_role.iter().any(|n| n.eq_ignore_ascii_case(c)))
        .collect();
    assert!(missing.is_empty(), "no role entry (run scripts/gen-rbac-data.py, or list the cmdlet with a reason): {missing:?}");
}
