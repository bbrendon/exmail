//! The delivery restrictions of a mailbox (`AcceptMessagesOnlyFrom*`, `RejectMessagesFrom*`,
//! `RequireSenderAuthenticationEnabled`).

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error};
use crate::snapshot::{Snapshot, Target};
use ex_store::attrs;

/// The lists and switch a `Set-Mailbox` call changes, resolved before anything is saved.
pub(super) struct Restrictions {
    values: Vec<(&'static str, Option<String>)>,
    /// The lists as read, and whether a parameter gave the list as a whole.
    lists: Vec<(&'static str, String, Option<String>, bool)>,
}

impl Restrictions {
    pub(super) async fn save(&self, ctx: &Ctx<'_>, t: Target) -> Result<(), Error> {
        for (name, value) in &self.values {
            set_attr(ctx, t, name, value.as_deref()).await?;
        }
        for (name, base, new, replaced) in &self.lists {
            set_attr_list(ctx, t, name, Some(base), new.as_deref(), Some(' '), *replaced, None).await?;
        }
        Ok(())
    }
}

/// Which recipients a parameter takes.
#[derive(Clone, Copy, PartialEq)]
enum Takes {
    /// `ADRecipient.IsAllowedDeliveryRestrictionIndividual`: user mailboxes, mail users and mail contacts.
    Individuals,
    /// `ADRecipient.IsAllowedDeliveryRestrictionGroup`.
    Groups,
    Both,
}

impl Takes {
    fn holds(self, t: Target) -> bool {
        match self {
            Takes::Individuals => !matches!(t, Target::Group(_)),
            Takes::Groups => matches!(t, Target::Group(_)),
            Takes::Both => true,
        }
    }
}

/// The three parameters of a list: individuals, groups, both.
pub(super) const ACCEPT: [&str; 3] = ["AcceptMessagesOnlyFrom", "AcceptMessagesOnlyFromDLMembers", "AcceptMessagesOnlyFromSendersOrMembers"];
pub(super) const REJECT: [&str; 3] = ["RejectMessagesFrom", "RejectMessagesFromDLMembers", "RejectMessagesFromSendersOrMembers"];
const TAKES: [Takes; 3] = [Takes::Individuals, Takes::Groups, Takes::Both];

/// One list after the changes, or `None` when no parameter of it was given.
pub(super) fn list(ctx: &Ctx<'_>, snap: &Snapshot, current: Vec<Target>, b: &Bound, names: [&'static str; 3]) -> Result<Option<Vec<Target>>, Error> {
    let params = names.into_iter().zip(TAKES);
    if !names.iter().any(|p| b.has(p)) {
        return Ok(None);
    }
    let mut list = current;
    for (param, takes) in params {
        if !b.has(param) {
            continue;
        }
        let Some(m) = b.multi(param) else {
            // `$null`: the property is cleared.
            list.retain(|t| !takes.holds(*t));
            continue;
        };
        let named: Vec<&String> = m.replace.iter().flatten().chain(&m.add).chain(&m.remove).collect();
        for ident in named {
            let t = lookup::find_one(ctx, snap, ident, Scope::Sender, Miss::Recipient, Many::Recipients)?;
            if !takes.holds(t) {
                let what = if takes == Takes::Individuals { "isn't an individual recipient" } else { "isn't a group" };
                return Err(Error::new(format!("\"{ident}\" {what}.")).with_param(param));
            }
        }
        let current: Vec<Target> = list.iter().copied().filter(|t| takes.holds(*t)).collect();
        let wanted = apply_targets(snap, ctx, current, m, Scope::Sender)?;
        list.retain(|t| !takes.holds(*t));
        list.extend(wanted);
    }
    Ok(Some(list))
}

/// `...FromSendersOrMembers` excludes the two single parameters.
pub(super) fn check_conflicts(b: &Bound) -> Result<(), Error> {
    for [from, dl, both] in [ACCEPT, REJECT] {
        for other in [from, dl] {
            if b.has(both) && b.has(other) {
                return Err(Error::new(format!("The \"{both}\" and \"{other}\" parameters can't be specified at the same time.")));
            }
        }
    }
    Ok(())
}

pub(super) fn resolve(ctx: &Ctx<'_>, snap: &Snapshot, id: i64, b: &Bound) -> Result<Restrictions, Error> {
    check_conflicts(b)?;
    let mut values = Vec::new();
    let mut lists = Vec::new();
    let join = |list: &[Target]| list.iter().map(|t| crate::TargetRef(*t).to_string()).collect::<Vec<_>>().join(" ");
    for (stored, names) in [(attrs::ACCEPT_SENDERS, ACCEPT), (attrs::REJECT_SENDERS, REJECT)] {
        if let Some(list) = list(ctx, snap, snap.sender_list(id, stored), b, names)? {
            let text = join(&list);
            if text.len() > attrs::MAX_SENDER_LIST {
                return Err(Error::new("Too many recipients in the delivery restriction list."));
            }
            let replaced = names.iter().any(|p| is_replaced(b, p));
            lists.push((stored, join(&snap.sender_list(id, stored)), Some(text).filter(|t| !t.is_empty()), replaced));
        }
    }
    if let Some(on) = b.bool("RequireSenderAuthenticationEnabled") {
        values.push((attrs::REQUIRE_SENDER_AUTH, on.then(|| "true".to_owned())));
    }
    Ok(Restrictions { values, lists })
}

/// The properties `Get-Mailbox` shows.
pub(super) fn props(ctx: &Ctx<'_>, snap: &Snapshot, id: i64, mut o: Obj) -> Obj {
    let required = snap.account(id).and_then(|a| a.attr(attrs::REQUIRE_SENDER_AUTH)) == Some("true");
    o = o.with("RequireSenderAuthenticationEnabled", Cell::Bool(required));
    for (stored, names) in [(attrs::ACCEPT_SENDERS, ACCEPT), (attrs::REJECT_SENDERS, REJECT)] {
        let list = snap.sender_list(id, stored);
        for (name, takes) in names.into_iter().zip(TAKES) {
            let shown: Vec<String> = list.iter().filter(|t| takes.holds(**t)).map(|t| lookup::identity_of(ctx, snap, *t)).collect();
            o = o.with(name, Cell::multi(shown));
        }
    }
    o
}
