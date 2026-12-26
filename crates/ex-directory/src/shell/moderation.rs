//! The moderation parameters of `Set-Mailbox`, `Set-DistributionGroup` and `New-DistributionGroup`, and the
//! properties the `Get-` cmdlets show.

use super::args::{Bound, EnumDef};
use super::common::{apply_targets, is_replaced, set_attr, set_attr_list};
use super::fmt::Cell;
use super::lookup::{self, Scope};
use super::{Ctx, Error};
use crate::moderation::{self, MAX_MODERATORS, Moderation, Notifications};
use crate::snapshot::{Snapshot, Target};

pub static NOTIFICATION_FLAGS: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.Recipient.TransportModerationNotificationFlags",
    names: &["Never", "Internal", "Always"],
};

/// The properties of a recipient the Get cmdlets add.
pub(crate) fn cells(ctx: &Ctx<'_>, snap: &Snapshot, t: Target) -> Vec<(&'static str, Cell)> {
    if !matches!(t, Target::Account(_) | Target::Group(_)) {
        return Vec::new();
    }
    let m = snap.moderation(t);
    let names = |ts: &[Target]| Cell::multi(ts.iter().map(|x| lookup::identity_of(ctx, snap, *x)).filter(|s| !s.is_empty()));
    let individuals: Vec<Target> = m.bypass.iter().copied().filter(|x| !matches!(x, Target::Group(_))).collect();
    let groups: Vec<Target> = m.bypass.iter().copied().filter(|x| matches!(x, Target::Group(_))).collect();
    vec![
        ("ModerationEnabled", Cell::Bool(m.enabled)),
        ("ModeratedBy", names(&m.moderated_by)),
        ("BypassModerationFrom", names(&individuals)),
        ("BypassModerationFromDLMembers", names(&groups)),
        ("BypassModerationFromSendersOrMembers", names(&m.bypass)),
        ("SendModerationNotifications", Cell::text(m.notifications.as_str())),
    ]
}

fn kind_error(ident: &str) -> Error {
    Error::new(format!("\"{ident}\" isn't a group or an individual recipient. Remove it to continue."))
}

/// Applies the moderation parameters that were given. The moderation as a whole is validated: moderation needs a
/// moderator (a group without `ModeratedBy` falls back to its owners), an arbitration mailbox is not moderated.
pub(crate) async fn apply(ctx: &Ctx<'_>, snap: &Snapshot, t: Target, b: &Bound) -> Result<(), Error> {
    let given = ["ModerationEnabled", "ModeratedBy", "BypassModerationFromSendersOrMembers", "SendModerationNotifications"];
    if !given.iter().any(|p| b.has(p)) {
        return Ok(());
    }
    let mut m: Moderation = snap.moderation(t);
    let before = m.clone();
    if let Some(v) = b.bool("ModerationEnabled") {
        m.enabled = v;
    }
    if b.is_null("ModeratedBy") {
        m.moderated_by.clear();
    } else if let Some(mu) = b.multi("ModeratedBy") {
        // Duplicates are dropped silently; each moderator is a mailbox, mail user or contact.
        let mut v = apply_targets(snap, ctx, m.moderated_by.clone(), mu, Scope::UserOrContact)?;
        let mut seen = Vec::new();
        v.retain(|x| {
            let new = !seen.contains(x);
            seen.push(*x);
            new
        });
        if v.len() > MAX_MODERATORS {
            return Err(Error::new(format!("The maximum number of moderators is {MAX_MODERATORS}.")));
        }
        for x in &v {
            if !matches!(x, Target::Account(_) | Target::Contact(_)) {
                let ident = lookup::identity_of(ctx, snap, *x);
                return Err(Error::new(format!("'{ident}' can't be a moderator for this group.")));
            }
        }
        m.moderated_by = v;
    }
    if b.is_null("BypassModerationFromSendersOrMembers") {
        m.bypass.clear();
    } else if let Some(mu) = b.multi("BypassModerationFromSendersOrMembers") {
        let v = apply_targets(snap, ctx, m.bypass.clone(), mu, Scope::Sender)?;
        for x in &v {
            if !matches!(x, Target::Account(_) | Target::Group(_) | Target::Contact(_)) {
                return Err(kind_error(&lookup::identity_of(ctx, snap, *x)));
            }
        }
        m.bypass = v;
    }
    if let Some(s) = b.str("SendModerationNotifications") {
        m.notifications = Notifications::parse(s).ok_or_else(|| Error::new(format!("Cannot convert value \"{s}\" to type \"{}\". Error: \"Unable to match the identifier name {s} to a valid enumerator name. Specify one of the following enumerator names and try again: Never, Internal, Always\"", NOTIFICATION_FLAGS.ty)))?;
    }
    if m.enabled {
        let owners = match t {
            Target::Group(g) => !snap.group_owners(g).is_empty(),
            _ => false,
        };
        if snap.facts(t).is_some_and(|f| f.details == "ArbitrationMailbox") {
            return Err(Error::new("You can't configure an arbitration mailbox as a moderated recipient."));
        }
        if m.moderated_by.is_empty() && !owners {
            return Err(Error::new("You need to add at least one moderator when message approval is turned on."));
        }
    }
    set_attr(ctx, t, moderation::ENABLED, Some(if m.enabled { "true" } else { "false" })).await?;
    let list = |ts: &[Target]| (!ts.is_empty()).then(|| moderation::format_refs(ts));
    let refusal = format!("The maximum number of moderators is {MAX_MODERATORS}.");
    for (param, name, old, new, most) in [
        ("ModeratedBy", moderation::MODERATED_BY, &before.moderated_by, &m.moderated_by, Some((MAX_MODERATORS, refusal.as_str()))),
        ("BypassModerationFromSendersOrMembers", moderation::BYPASS, &before.bypass, &m.bypass, None),
    ] {
        if b.has(param) {
            set_attr_list(ctx, t, name, list(old).as_deref(), list(new).as_deref(), Some('\n'), is_replaced(b, param), most).await?;
        }
    }
    set_attr(ctx, t, moderation::NOTIFICATIONS, Some(m.notifications.as_str())).await?;
    Ok(())
}
