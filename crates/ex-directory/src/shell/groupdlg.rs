//! `Get-Group`, `Set-Group` and `Update-DistributionGroupMember` as the group dialogs of the control panel use them (UniversalGroups).

use super::args::Bound;
use super::common::*;
use super::groups::{group_obj, member_target, one_group, set_group_common};
use super::fmt::Cell;
use super::lookup::{self, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::Target;
use ex_store::Source;

const VIEW: &[&str] = &["Name", "RecipientType"];

pub(crate) async fn get_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ids: Vec<i64> = match b.str("Identity") {
        Some(i) => {
            let mut ts = vec![Target::Group(one_group(ctx, &snap, i)?)];
            super::mailbox::filter_found(&snap, &b, Scope::Group, &mut ts)?;
            let details = b.list("RecipientTypeDetails");
            if !details.is_empty() {
                ts.retain(|t| snap.facts(*t).is_some_and(|f| details.iter().any(|d| d == f.details)));
            }
            super::mailbox::identity_hit(ctx, &b, &ts)?;
            ts.into_iter().filter_map(|t| if let Target::Group(id) = t { Some(id) } else { None }).collect()
        }
        None => {
            let mut ts = super::mailbox::select(ctx, &snap, &b, Scope::Group, "Filter")?;
            let details = b.list("RecipientTypeDetails");
            if !details.is_empty() {
                ts.retain(|t| snap.facts(*t).is_some_and(|f| details.iter().any(|d| d == f.details)));
            }
            let ts = limit(ctx, ts, result_size(&b, 1000));
            ts.into_iter().filter_map(|t| if let Target::Group(id) = t { Some(id) } else { None }).collect()
        }
    };
    let objs = ids
        .iter()
        .filter_map(|id| {
            let members = snap.direct_members(*id).iter().filter_map(|m| member_target(*m)).map(|t| lookup::identity_of(ctx, &snap, t));
            group_obj(ctx, &snap, *id).map(|o| o.with("Members", Cell::multi(members)))
        })
        .collect();
    Ok(Out::table(objs, VIEW))
}

/// An empty `ManagedBy` is refused
/// (`Strings.AutoGroupManagedByCannotBeEmpty`); the rest is the recipient task's common property setters.
pub(crate) async fn set_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if let Some(m) = b.multi("ManagedBy")
        && m.replace.as_ref().is_some_and(Vec::is_empty)
    {
        return Err(Error::new("The ManagedBy property can't be empty. A group must have at least one owner."));
    }
    let snap = ctx.snapshot().await?;
    let id = one_group(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    set_group_common(ctx, &snap, id, &b).await?;
    Ok(Out::none())
}

pub(crate) async fn update_members(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = one_group(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let Some(m) = b.multi("Members") else { return Ok(Out::none()) };
    let current: Vec<Target> = snap.direct_members(id).iter().filter_map(|m| member_target(*m)).collect();
    let wanted = apply_targets(&snap, ctx, current.clone(), m, Scope::Member)?;
    for t in current.iter().filter(|t| !wanted.contains(t)) {
        if let Some(mem) = super::groups::member_of_target(*t) {
            ctx.store.remove_group_member(id, mem).await?;
        }
    }
    for t in wanted.iter().filter(|t| !current.contains(t)) {
        if let Some(mem) = super::groups::member_of_target(*t) {
            ctx.store.add_group_member(id, mem, Source::Local).await?;
        }
    }
    Ok(Out::none())
}
