//! The checks Exchange makes on who may change a role group or create a role assignment, for a cmdlet that runs as a user
//! (`invoke_as`, the control panel). The local operator (`Ctx::caller` is `None`) is not checked, as running the shell on
//! the server is not an RBAC session.
//!
//! Trace:
//! analysis/109-ecp-permissions-trace.md.

use super::{Ctx, Error};
use crate::rbac_model::{self as m, AssigneeRef, Rbac, RoleDef, RoleGroupView, ScopeType};
use crate::rbac::Delegation;
use crate::snapshot::Snapshot;

/// `Strings.ErrorOperationRequiresManager`.
pub const NOT_MANAGER: &str = "You don't have sufficient permissions. This operation can only be performed by a manager of the group.";

/// Is the caller in `ManagedBy` of the group, directly or through a role group he is in? A group without owners, and one
/// created by `New-RoleGroup` without `-ManagedBy`, is owned by Organization Management; there is no other bypass.
// Any id of the user's nested token (user, universal security groups, role groups).
pub fn is_manager(rbac: &Rbac, snap: &Snapshot, caller: i64, g: &RoleGroupView) -> bool {
    g.managed_by.contains(&caller) || (g.om_manages && rbac.in_role_group(snap, caller, "Organization Management"))
}

/// `ValidateExecutingUserHasGroupManagementRights` unless `-BypassSecurityGroupManagerCheck`.
pub fn require_manager(ctx: &Ctx<'_>, rbac: &Rbac, snap: &Snapshot, g: &RoleGroupView, bypass: bool) -> Result<(), Error> {
    let Some(c) = ctx.caller else { return Ok(()) };
    if bypass || is_manager(rbac, snap, c.account, g) {
        return Ok(());
    }
    Err(Error::new(NOT_MANAGER))
}

fn chain(role: &'static RoleDef) -> Vec<&'static str> {
    let mut v = vec![role.name];
    let mut cur = role;
    while let Some(p) = cur.parent.and_then(m::role_by_name) {
        if v.contains(&p.name) {
            break;
        }
        v.push(p.name);
        cur = p;
    }
    v
}

/// The scopes and type of the assignment that is created, changed or removed.
pub struct Wanted<'a> {
    pub role: &'static RoleDef,
    pub recipient_write: ScopeType,
    pub config_write: ScopeType,
    pub custom: Option<&'a str>,
    pub delegation: Delegation,
}

/// `HasDelegatingHierarchicalRoleAssignment`: the caller has enabled delegating assignments (through any assignee that
/// covers him) of the role or an ancestor, one covering the recipient write scope and one the configuration write scope,
/// and a delegating-org-wide one when the new assignment is. `skip` is an assignment left out (the one being removed).
pub fn has_delegation(rbac: &Rbac, snap: &Snapshot, caller: i64, w: &Wanted<'_>, skip: Option<&str>) -> bool {
    let names = chain(w.role);
    let mine: Vec<m::Assignment> = rbac
        .assignments()
        .into_iter()
        .filter(|a| {
            a.enabled
                && matches!(a.delegation, Delegation::Delegating | Delegation::DelegatingOrgWide)
                && names.contains(&a.role.name)
                && skip.is_none_or(|s| !a.name.eq_ignore_ascii_case(s))
                && !matches!(a.assignee, AssigneeRef::Policy(_))
                && rbac.covers(snap, &a.assignee, caller)
        })
        .collect();
    let level_ok = |a: &m::Assignment| w.delegation != Delegation::DelegatingOrgWide || a.delegation == Delegation::DelegatingOrgWide;
    let recipient = mine.iter().any(|a| {
        level_ok(a)
            && w.recipient_write.is_smaller_or_equal(a.scopes.recipient_write)
            && (w.recipient_write != a.scopes.recipient_write || !matches!(w.recipient_write, ScopeType::CustomRecipientScope | ScopeType::ExclusiveRecipientScope | ScopeType::OU) || w.custom.map(str::to_ascii_lowercase) == a.custom_scope.as_ref().map(|c| c.to_ascii_lowercase()))
    });
    let config = mine.iter().any(|a| level_ok(a) && w.config_write.is_smaller_or_equal(a.scopes.config_write));
    recipient && config
}

/// `HierarchicalCheckForRoleAssignmentCreation` (`ErrorNewRemoveRoleAssignmentNeedHierarchicalRoleAssignment`).
pub fn require_delegation(ctx: &Ctx<'_>, rbac: &Rbac, snap: &Snapshot, w: &Wanted<'_>, assignment_name: &str) -> Result<(), Error> {
    let Some(c) = ctx.caller else { return Ok(()) };
    if has_delegation(rbac, snap, c.account, w, None) {
        return Ok(());
    }
    Err(Error::new(need_delegation_message(assignment_name)))
}

pub fn need_delegation_message(assignment_name: &str) -> String {
    format!("You don't have access to create, change, or remove the \"{assignment_name}\" management role assignment. You must be assigned a delegating role assignment to the management role or its parent in the hierarchy without a scope restriction.")
}
