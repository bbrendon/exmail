//! Finding recipients by identity and the "not found" / "matches multiple" errors of the cmdlets.

use super::{Ctx, Error};
use crate::snapshot::{Facts, Snapshot, Target};
use ex_store::Trustee;

/// What kind of object an identity must name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Mailbox,
    /// Mailboxes and mail users.
    User,
    /// Mail-enabled distribution and security groups, room lists (not dynamic groups).
    Group,
    Ddg,
    Contact,
    MailUser,
    Recipient,
    /// What can be a member of a group.
    Member,
    /// Security principals: mailboxes and mail-enabled security groups.
    Principal,
    /// What can be a manager.
    UserOrContact,
    /// Who may be listed for the send and reject lists: mailboxes, contacts, mail users, groups.
    Sender,
}

/// The error for an identity nothing matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Miss {
    /// `The operation couldn't be performed because object 'x' couldn't be found on 'DC'.` (the Identity of a cmdlet)
    Object,
    /// `Couldn't find object "x". ...` (recipients named in a parameter)
    Recipient,
    /// `User or group "x" wasn't found. ...` (the -User of permission cmdlets)
    UserOrGroup,
    /// `Couldn't find a user or contact with identity "x".`
    UserOrContact,
}

/// The error for an identity several objects match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Many {
    /// `The operation couldn't be performed because 'x' matches multiple entries.`
    Entries,
    /// `There are multiple recipients matching the identity "x". Please specify a unique value.`
    Recipients,
    /// `There are multiple users or groups matching the identity "x". ...`
    UsersOrGroups,
}

fn bare(ident: &str) -> &str {
    let t = ident.trim();
    match t.get(..5) {
        Some(p) if p.eq_ignore_ascii_case("smtp:") => &t[5..],
        _ => t,
    }
}

fn key_matches(ctx: &Ctx<'_>, f: &Facts, ident: &str) -> bool {
    let id = bare(ident);
    let eq = |s: &str| s.eq_ignore_ascii_case(id);
    eq(&f.name)
        || eq(&f.alias)
        || eq(&f.display_name)
        || f.addresses.iter().any(|a| eq(a))
        || f.external.as_deref().is_some_and(eq)
        || eq(&ctx.env.identity(&f.name))
        || eq(&format!(
            "{}\\{}",
            ctx.env
                .default_domain()
                .split('.')
                .next()
                .unwrap_or_default(),
            f.alias
        ))
        || (f.details.ends_with("Mailbox")
            && f.primary
                .as_deref()
                .is_some_and(|p| eq(&ex_core::ids::mailbox_guid(p).to_string())))
}

/// The identity is the object's `Guid` or its distinguished name.
fn id_matches(snap: &Snapshot, t: Target, ident: &str) -> bool {
    let id = ident.trim();
    if let Ok(g) = uuid::Uuid::parse_str(id) {
        return snap.object_guid(t) == g;
    }
    id.contains('=')
        && snap
            .distinguished_name(t)
            .is_some_and(|d| crate::normalize_dn(&d) == crate::normalize_dn(id))
}

pub(crate) fn in_scope(snap: &Snapshot, t: Target, f: &Facts, scope: Scope) -> bool {
    let d = f.details;
    let mailbox = matches!(
        d,
        "UserMailbox" | "SharedMailbox" | "RoomMailbox" | "EquipmentMailbox"
    );
    let group = matches!(
        d,
        "MailUniversalDistributionGroup" | "MailUniversalSecurityGroup" | "RoomList"
    );
    match scope {
        Scope::Mailbox => mailbox,
        Scope::User => mailbox || d == "MailUser",
        Scope::Group => group,
        Scope::Ddg => d == "DynamicDistributionGroup",
        Scope::Contact => d == "MailContact",
        Scope::MailUser => d == "MailUser",
        Scope::Recipient => true,
        Scope::Member => mailbox || group || matches!(d, "MailUser" | "MailContact"),
        Scope::Principal => {
            mailbox || matches!(t, Target::Group(id) if snap.group(id).is_some_and(|g| g.security))
        }
        Scope::UserOrContact => mailbox || matches!(d, "MailUser" | "MailContact"),
        Scope::Sender => mailbox || group || matches!(d, "MailUser" | "MailContact"),
    }
}

/// Every recipient in scope the identity names, in directory order.
pub(crate) fn find_all(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str, scope: Scope) -> Vec<Target> {
    let mut v: Vec<Target> = snap
        .filter_recipients(None)
        .into_iter()
        .filter(|t| {
            snap.facts(*t)
                .is_some_and(|f| in_scope(snap, *t, &f, scope) && (key_matches(ctx, &f, ident) || id_matches(snap, *t, ident)))
        })
        .collect();
    v.sort_by_key(|t| match t {
        Target::Account(i) => (0, *i),
        Target::Group(i) => (1, *i),
        Target::Contact(i) => (2, *i),
        Target::PublicFolder(i) => (3, *i),
    });
    v
}

pub(crate) fn miss_error(ctx: &Ctx<'_>, ident: &str, miss: Miss) -> Error {
    Error::new(match miss {
        Miss::Object => format!(
            "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
            ctx.env.hostname
        ),
        Miss::Recipient => format!(
            "Couldn't find object \"{ident}\". Please make sure that it was spelled correctly or specify a different object."
        ),
        Miss::UserOrGroup => format!(
            "User or group \"{ident}\" wasn't found. Please make sure you've typed it correctly."
        ),
        Miss::UserOrContact => {
            format!("Couldn't find a user or contact with identity \"{ident}\".")
        }
    })
}

fn many_error(ident: &str, many: Many) -> Error {
    Error::new(match many {
        Many::Entries => format!(
            "The operation couldn't be performed because '{ident}' matches multiple entries."
        ),
        Many::Recipients => format!(
            "There are multiple recipients matching the identity \"{ident}\". Please specify a unique value."
        ),
        Many::UsersOrGroups => format!(
            "There are multiple users or groups matching the identity \"{ident}\". Please specify a unique value."
        ),
    })
}

/// The one recipient an identity names.
pub(crate) fn find_one(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    ident: &str,
    scope: Scope,
    miss: Miss,
    many: Many,
) -> Result<Target, Error> {
    let v = find_all(ctx, snap, ident, scope);
    match v.as_slice() {
        [] => Err(miss_error(ctx, ident, miss)),
        [one] => Ok(*one),
        _ => Err(many_error(ident, many)),
    }
}

/// Resolves a list of identities.
pub(crate) fn find_each(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    idents: &[String],
    scope: Scope,
    miss: Miss,
    many: Many,
) -> Result<Vec<Target>, Error> {
    idents
        .iter()
        .map(|i| find_one(ctx, snap, i, scope, miss, many))
        .collect()
}

/// A trustee of the store for a recipient.
pub(crate) fn trustee_of(t: Target) -> Option<Trustee> {
    match t {
        Target::Account(id) => Some(Trustee::Account(id)),
        Target::Group(id) => Some(Trustee::Group(id)),
        _ => None,
    }
}

/// [`trustee_of`] for the owner list (`ManagedBy`): a mail contact or mail user owns a group too.
pub(crate) fn owner_trustee_of(t: Target) -> Option<Trustee> {
    match t {
        Target::Contact(id) => Some(Trustee::Contact(id)),
        t => trustee_of(t),
    }
}

/// The identity (`domain/Users/name`) of a target, as the cmdlets show it.
pub(crate) fn identity_of(ctx: &Ctx<'_>, snap: &Snapshot, t: Target) -> String {
    snap.facts(t)
        .map(|f| ctx.env.identity(&f.name))
        .unwrap_or_default()
}

/// The recipient that already has this `Name`, if any (other than `except`).
pub(crate) fn name_taken(snap: &Snapshot, name: &str, except: Option<Target>) -> bool {
    snap.filter_recipients(None).into_iter().any(|t| {
        Some(t) != except
            && snap
                .facts(t)
                .is_some_and(|f| f.name.eq_ignore_ascii_case(name))
    })
}

/// The error for a name already used.
pub(crate) fn exists_error(ctx: &Ctx<'_>, name: &str) -> Error {
    Error::new(format!(
        "Active Directory operation failed on {}. The object '{}' already exists.",
        ctx.env.hostname,
        ctx.env.dn(name)
    ))
}

/// The error for a proxy address used by another recipient.
pub(crate) fn address_taken_error(ctx: &Ctx<'_>, snap: &Snapshot, address: &str) -> Error {
    let owner = match snap.resolve(address) {
        Some(crate::Recipient::Mailbox(a)) => a.name().to_owned(),
        Some(crate::Recipient::Group(g)) => g.name,
        Some(crate::Recipient::Contact { display_name, .. }) => display_name,
        _ => address.to_owned(),
    };
    Error::new(format!(
        "The proxy address \"SMTP:{address}\" is already being used by the proxy addresses or LegacyExchangeDN of \"{}\". Please choose another proxy address.",
        ctx.env.identity(&owner)
    ))
}
