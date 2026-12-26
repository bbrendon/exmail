//! `Add-`/`Remove-DistributionGroupMember` without `-Member`: the executing user joins or leaves the group (the "Join" and "Depart"
//! commands of the user options).
//!
//! Exchange (join): `DistributionGroupMemberTaskBase.InternalValidate` (a universal security group needs a manager unless
//! `-BypassSecurityGroupManagerCheck`, `GetExecutingUserAndCheckGroupOwnership`; then `MemberJoinRestriction` Open, a user in
//! `ManagedBy` or a group administrator, else `AddDistributionGroupMember.WriteClosedUpdateError`
//! (`ErrorDistributionListJoinClosed`); `GroupMemberCheck` (`SelfMemberAlreadyExistsException`)). exmail has no owner approval:
//! `ApprovalRequired` is answered as closed.
//!
//! Not ported: the owner approval request of `ApprovalRequired` (it is answered as closed) and `IsExecutingUserGroupAdmin`.

use super::args::Bound;
use super::{Ctx, Error, Out};
use ex_store::{Member, Source, Trustee};

/// `IsExecutingUserGroupAdmin`: the caller may run the cmdlet with `-Member` on this group, so each of the two parameters is granted
/// with a write scope that holds it.
fn group_admin(caller: &crate::rbac_query::RbacContext, cmdlet: &str) -> bool {
    let lists = caller.parameter_scopes(&format!("{}\\{cmdlet}", crate::rbac_model::DEFAULT_SNAPIN), &["Identity".to_owned(), "Member".to_owned()]);
    // a parameter no entry grants has no list
    lists.len() == 2 && lists.iter().all(|l| l.iter().any(|s| s.recipient_write == crate::rbac_model::ScopeType::Organization))
}

pub(crate) async fn add_self(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let gident = b.str("Identity").unwrap_or_default();
    let id = super::groups::one_group(ctx, &snap, gident)?;
    let Some(caller) = ctx.caller else { return Err(Error::new("The requester cannot be determined.")) };
    let me = caller.account;
    let Some(g) = snap.group(id) else { return Err(Error::new(format!("The group \"{gident}\" doesn't exist."))) };
    let owner = snap.group_owners(id).iter().any(|t| matches!(t, Trustee::Account(a) if *a == me));
    if g.security && !owner && !b.switch("BypassSecurityGroupManagerCheck") {
        return Err(Error::new(super::guard::NOT_MANAGER));
    }
    let admin = group_admin(caller, "Add-DistributionGroupMember");
    if g.member_join != "Open" && !owner && !admin {
        return Err(Error::new(format!("The group \"{}\" is closed to new membership requests.", g.display_name)));
    }
    if snap.direct_members(id).contains(&Member::Account(me)) {
        return Err(Error::new(format!("You are already a member of the group \"{gident}\".")));
    }
    ctx.store.add_group_member(id, Member::Account(me), Source::Local).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_self(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let gident = b.str("Identity").unwrap_or_default();
    let id = super::groups::one_group(ctx, &snap, gident)?;
    let Some(caller) = ctx.caller else { return Err(Error::new("The requester cannot be determined.")) };
    let me = caller.account;
    let Some(g) = snap.group(id) else { return Err(Error::new(format!("The group \"{gident}\" doesn't exist."))) };
    let owner = snap.group_owners(id).iter().any(|t| matches!(t, Trustee::Account(a) if *a == me));
    // `GetExecutingUserAndCheckGroupOwnership`: joining and leaving alike
    if g.security && !owner && !b.switch("BypassSecurityGroupManagerCheck") {
        return Err(Error::new(super::guard::NOT_MANAGER));
    }
    if g.member_depart != "Open" && !owner && !group_admin(caller, "Remove-DistributionGroupMember") {
        return Err(Error::new(format!("The group \"{}\" is closed to membership departures.", g.display_name)));
    }
    if !snap.direct_members(id).contains(&Member::Account(me)) {
        return Err(Error::new(format!("You aren't a member of the group \"{gident}\".")));
    }
    ctx.store.remove_group_member(id, Member::Account(me)).await?;
    Ok(Out::none())
}
