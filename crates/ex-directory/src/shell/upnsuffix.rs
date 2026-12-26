//! `Get-UserPrincipalNamesSuffix`.
//!
//! UPN suffixes of the forest (the `Partitions` container) and, with `-OrganizationalUnit`, those of the unit and of its domains.
//! exmail's forest is the default domain with no extra suffix. Its units are the `Users` container and, for recipients synchronised
//! from Active Directory, the units those lie in; exmail does not read a unit's own `uPNSuffixes`.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};

pub(crate) async fn get_upn_suffix(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let root = ctx.env.default_domain().to_string();
    let mut suffixes = vec![root.clone()];
    if let Some(ou) = b.str("OrganizationalUnit").map(str::trim).filter(|o| !o.is_empty())
        && super::ou::check(ctx, &b).is_err()
    {
        let snap = ctx.snapshot().await?;
        let Some(domain) = snap.unit_domain(ou) else {
            return Err(Error::new(format!("The operation couldn't be performed because object '{ou}' couldn't be found on '{}'.", ctx.env.hostname)));
        };
        if !domain.eq_ignore_ascii_case(&root) {
            suffixes.push(domain);
        }
    }
    // Each value is written to the pipeline as a string; the structured front ends read `UPNDomainName` as that string.
    let rows = suffixes.into_iter().map(|s| Obj::new().with("UPNDomainName", Cell::text(s))).collect();
    Ok(Out::table(rows, &["UPNDomainName"]))
}

/// `Enable-MailUser`.
///
/// exmail's directory has no such users: every account is a mailbox and every other recipient is already mail-enabled, so the
/// task answers what Exchange answers for them (lab 2026-12-22): a mailbox or mail user is not supported by the task, a
/// mail contact, a group or an unknown name is not found as a user.
pub(crate) async fn enable_mail_user(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    use super::lookup::{self, Many, Miss, Scope};
    use crate::snapshot::Target;
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let t = lookup::find_one(ctx, &snap, ident, Scope::Recipient, Miss::Object, Many::Entries)?;
    let Some(f) = snap.facts(t) else { return Err(lookup::miss_error(ctx, ident, Miss::Object)) };
    // `UserIdParameter` finds users only: a contact and a group are "not found" (lab).
    if matches!(t, Target::Group(_) | Target::PublicFolder(_)) || f.details == "MailContact" {
        return Err(lookup::miss_error(ctx, ident, Miss::Object));
    }
    Err(Error::new(format!(
        "This task does not support recipients of this type. The specified recipient {} is of type {}. Please make sure that this recipient matches the required recipient type for this task.",
        ctx.env.identity(&f.name),
        // the recipient type, not the details: a room is "of type UserMailbox" (lab)
        crate::recipient_type::recipient_type_of(f.details)
    )))
}
