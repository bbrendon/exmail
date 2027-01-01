//! `New-ManagementRoleAssignment`, `Get-ManagementRoleAssignment`, `Remove-ManagementRoleAssignment` and the management scope
//! cmdlets, and the impersonation decision on top of them.

use ex_directory::shell::{Env, run};
use ex_directory::{Directory, Options, rbac};
use ex_store::{Member, NewGroup, Source, Store};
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
    for (a, n) in [("cwsync@contoso.com", "cwsync"), ("ann@contoso.com", "Ann"), ("bob@contoso.com", "Bob")] {
        store.create_account(a, n, None).await.unwrap();
    }
    Lab { _dir: dir, store, env }
}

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

impl Lab {
    async fn try_run(&self, line: &str) -> Result<String, String> {
        let args = shlex(line);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }
    async fn ok(&self, line: &str) -> String {
        self.try_run(line).await.unwrap_or_else(|e| panic!("{line}: {e}"))
    }
    async fn err(&self, line: &str) -> String {
        self.try_run(line).await.expect_err(line)
    }
    async fn id(&self, a: &str) -> i64 {
        self.store.account_by_address(a).await.unwrap().unwrap().id
    }
    /// Whether `cwsync` may impersonate `target` (a fresh directory snapshot, the assignments from the store).
    async fn allowed(&self, caller: &str, target: &str) -> bool {
        let snap = Directory::with_options(self.store.clone(), Options { poll_interval: Duration::ZERO }).snapshot().await.unwrap();
        let (a, s) = (rbac::load_assignments(&self.store).await.unwrap(), rbac::load_scopes(&self.store).await.unwrap());
        rbac::impersonation_allowed(&snap, &a, &s, self.id(caller).await, self.id(target).await)
    }
}

#[tokio::test]
async fn assignment_names_follow_the_exchange_rules() {
    let l = lab().await;
    let out = l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@contoso.com").await;
    assert!(out.contains("ApplicationImpersonation-cwsync") && out.contains("cwsync") && out.contains("User"), "{out}");
    // A clash is resolved with -N, a delegating assignment gets the suffix.
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@contoso.com").await;
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@contoso.com -Delegating").await;
    let names = rbac::load_assignments(&l.store).await.unwrap().into_iter().map(|a| a.name).collect::<Vec<_>>();
    assert_eq!(names, ["ApplicationImpersonation-cwsync", "ApplicationImpersonation-cwsync-1", "ApplicationImpersonation-cwsync-Delegating"]);
    let long = "x".repeat(70);
    assert_eq!(rbac::unique_assignment_name("ApplicationImpersonation", &long, rbac::Delegation::Regular, &|_| false).chars().count(), 64);
    let taken = |n: &str| n.chars().count() >= 64;
    let n = rbac::unique_assignment_name("ApplicationImpersonation", &long, rbac::Delegation::Regular, &taken);
    assert!(n.ends_with("-1") && n.chars().count() == 63, "{n}");
    // An explicit name that exists is refused.
    l.ok("New-ManagementRoleAssignment CW1 -Role ApplicationImpersonation -User ann@contoso.com").await;
    let e = l.err("New-ManagementRoleAssignment CW1 -Role ApplicationImpersonation -User ann@contoso.com").await;
    assert!(e.contains("already exists"), "{e}");
}

#[tokio::test]
async fn parameter_errors() {
    let l = lab().await;
    let e = l.err("New-ManagementRoleAssignment -Role Nope -User ann@contoso.com").await;
    assert_eq!(e, "The \"Nope\" management role can't be found. Check the role entry name, and try again.");
    let e = l.err("New-ManagementRoleAssignment -Role ApplicationImpersonation -User nobody@contoso.com").await;
    assert_eq!(e, "Couldn't find a user with the identity \"nobody@contoso.com\".");
    let e = l.err("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -CustomRecipientWriteScope Nope").await;
    assert_eq!(e, "The Nope management scope wasn't found. Make sure you typed it correctly.");
    l.ok("New-ManagementScope -Name Sales -RecipientRestrictionFilter \"Department -eq 'Sales'\"").await;
    l.ok("New-ManagementScope -Name Secret -Exclusive -RecipientRestrictionFilter \"Department -eq 'Board'\"").await;
    let e = l.err("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -CustomRecipientWriteScope Secret").await;
    assert!(e.contains("is an exclusive scope, and it can't be specified as parameter CustomRecipientWriteScope"), "{e}");
    let e = l.err("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -ExclusiveRecipientWriteScope Sales").await;
    assert!(e.contains("isn't an exclusive scope"), "{e}");
    let e = l.err("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -CustomRecipientWriteScope Sales -RecipientRelativeWriteScope Self").await;
    assert!(e.contains("mutually exclusive"), "{e}");
    let e = l.err("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -Delegating -ExclusiveRecipientWriteScope Secret").await;
    assert!(e.contains("mutually exclusive"), "{e}");
    let e = l.err("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -SecurityGroup g").await;
    assert!(e.contains("Parameter set cannot be resolved"), "{e}");
    // Scope cmdlets.
    let e = l.err("New-ManagementScope -Name Sales2 -RecipientRestrictionFilter \"Department -eq 'Sales'\"").await;
    assert!(e.contains("has the same RecipientRoot, RecipientFilter"), "{e}");
    let e = l.err("New-ManagementScope -Name Bad -RecipientRestrictionFilter \"Nonsense -eq 1\"").await;
    assert!(e.starts_with("Cannot bind parameter 'RecipientRestrictionFilter'"), "{e}");
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -CustomRecipientWriteScope Sales").await;
    let e = l.err("Remove-ManagementScope Sales").await;
    assert!(e.contains("currently in use by one or more management role assignments"), "{e}");
    l.ok("Remove-ManagementRoleAssignment ApplicationImpersonation-Ann").await;
    l.ok("Remove-ManagementScope Sales").await;
    let e = l.err("Get-ManagementScope Sales").await;
    assert!(e.contains("couldn't be found"), "{e}");
    let e = l.err("Remove-ManagementRoleAssignment Nope").await;
    assert!(e.contains("Verify the name of the management role assignment"), "{e}");
    assert!(l.ok("Get-ManagementScope -Exclusive $true").await.contains("Secret"));
}

#[tokio::test]
async fn get_filters() {
    let l = lab().await;
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@contoso.com").await;
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User ann@contoso.com -Delegating").await;
    let all = l.ok("Get-ManagementRoleAssignment").await;
    assert!(all.contains("ApplicationImpersonation-cwsync") && all.contains("ApplicationImpersonation-Ann-Delegating"), "{all}");
    let d = l.ok("Get-ManagementRoleAssignment -Delegating $true").await;
    assert!(d.contains("Ann") && !d.contains("cwsync"), "{d}");
    let u = l.ok("Get-ManagementRoleAssignment -RoleAssignee cwsync@contoso.com").await;
    assert!(u.contains("cwsync") && !u.contains("Ann"), "{u}");
    assert!(l.ok("Get-ManagementRoleAssignment -Role ApplicationImpersonation").await.contains("Ann"));
}

#[tokio::test]
async fn the_decision() {
    let l = lab().await;
    assert!(!l.allowed("cwsync@contoso.com", "bob@contoso.com").await, "no assignment, no right");
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@contoso.com -RecipientRelativeWriteScope Self").await;
    assert!(!l.allowed("cwsync@contoso.com", "bob@contoso.com").await, "Self scope reaches only the caller");
    assert!(l.allowed("cwsync@contoso.com", "cwsync@contoso.com").await);
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -User cwsync@contoso.com").await;
    assert!(l.allowed("cwsync@contoso.com", "bob@contoso.com").await);
    assert!(!l.allowed("ann@contoso.com", "bob@contoso.com").await, "another user has no assignment");
    // A group assignment applies to members of the security group, through nesting, and not to a distribution group.
    let g = |name: &str, security| NewGroup { name: name.into(), display_name: name.into(), source: Source::Local, security, ..Default::default() };
    let sec = l.store.create_group(g("integrators", true)).await.unwrap();
    let dl = l.store.create_group(g("everyone", false)).await.unwrap();
    l.ok("Remove-ManagementRoleAssignment ApplicationImpersonation-cwsync").await;
    l.ok("Remove-ManagementRoleAssignment ApplicationImpersonation-cwsync-1").await;
    l.ok("New-ManagementRoleAssignment -Role ApplicationImpersonation -SecurityGroup integrators").await;
    let ann = l.id("ann@contoso.com").await;
    l.store.add_group_member(dl.id, Member::Account(ann), Source::Local).await.unwrap();
    l.store.add_group_member(sec.id, Member::Group(dl.id), Source::Local).await.unwrap();
    assert!(!l.allowed("ann@contoso.com", "bob@contoso.com").await, "a distribution group is not in the token");
    l.store.add_group_member(sec.id, Member::Account(ann), Source::Local).await.unwrap();
    assert!(l.allowed("ann@contoso.com", "bob@contoso.com").await);
}

/// `-RoleAssignee <user>` lists what the user has through his role assignment policy and his role groups, each with how he got
/// it; with `-GetEffectiveUsers` a group's assignment is followed by the user's own row (lab, `Administrator` and a new user).
#[tokio::test]
async fn assignments_of_a_user_include_the_policy_and_the_role_groups() {
    let l = lab().await;
    let out = l.ok("Get-ManagementRoleAssignment -RoleAssignee ann@contoso.com").await;
    assert!(out.contains("MyBaseOptions-Default Role Assignment Policy"), "{out}");
    l.ok("Add-RoleGroupMember 'Recipient Management' -Member ann@contoso.com").await;
    let plain = l.ok("Get-ManagementRoleAssignment -RoleAssignee ann@contoso.com").await;
    assert!(plain.contains("Recipient Management"), "{plain}");
    let effective = l.ok("Get-ManagementRoleAssignment -RoleAssignee ann@contoso.com -GetEffectiveUsers:$true").await;
    let groups = plain.lines().filter(|x| x.contains("Recipient Management")).count();
    assert_eq!(effective.lines().filter(|x| x.contains("Recipient Management")).count(), 2 * groups, "{effective}");
    // without a `RoleAssignee`: each group's assignment is followed by one row per member; a policy's is not
    let by_role = l.ok("Get-ManagementRoleAssignment -Role 'Mail Recipients' -GetEffectiveUsers:$true --fl Identity,EffectiveUserName,AssignmentMethod").await;
    assert!(by_role.contains("All Group Members"), "{by_role}");
    assert!(by_role.contains("Recipient Management\\Ann"), "{by_role}");
    let policy = l.ok("Get-ManagementRoleAssignment -Role MyBaseOptions -GetEffectiveUsers:$true --fl EffectiveUserName").await;
    assert!(!policy.contains("Ann"), "{policy}");
}
