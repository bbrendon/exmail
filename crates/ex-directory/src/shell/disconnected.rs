//! Disconnected mailboxes: `Remove-Mailbox`, `Disable-Mailbox`, `Connect-Mailbox`, `Remove-StoreMailbox` and their
//! rows of `Get-MailboxStatistics` (analysis/124).

use ex_store::{Disconnect, DisconnectedMailbox};
use uuid::Uuid;

use super::args::Bound;
use super::common::*;
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};

/// What `-WhatIf` (and the confirmation) says for the cmdlets of this module, as the lab does.
pub(crate) fn confirmation(cmdlet: &str, b: &Bound) -> Option<String> {
    let identity = b.str("Identity").unwrap_or_default();
    let database = b.str("Database").unwrap_or_default();
    Some(match cmdlet {
        "Disable-Mailbox" if !b.switch("Archive") => format!(
            "Disabling mailbox \"{identity}\" will remove the Exchange properties from the Active Directory user object and mark the mailbox in the database for removal. If the mailbox has an archive or remote archive, the archive will also be marked for removal. In the case of remote archives, this action is permanent. You can't reconnect this user to the remote archive again."
        ),
        "Remove-Mailbox" if b.str("StoreMailboxIdentity").is_some() => format!(
            "Removing mailbox \"{}\" on database \"{database}\".",
            b.str("StoreMailboxIdentity").unwrap_or_default()
        ),
        "Remove-Mailbox" if b.bool("Permanent") == Some(true) => format!(
            "Removing the mailbox \"{identity}\" will remove the Active Directory user object and mark the mailbox in the database for removal."
        ),
        "Remove-Mailbox" if !b.switch("PublicFolder") => format!(
            "Removing mailbox \"{identity}\" will remove the Active Directory user object and mark the mailbox and the archive (if present) in the database for removal."
        ),
        "Connect-Mailbox" => format!("Connecting mailbox \"{identity}\" on database \"{database}\"."),
        "Remove-StoreMailbox" => format!("Removing mailbox \"{identity}\" on database \"{database}\"."),
        _ => return None,
    })
}

/// The users of disabled mailboxes that match `filter`, as `Get-User` lists them in Exchange (there the user stays, without
/// mailbox): `(display name, address, RecipientTypeDetails)`. This server has no user object apart from the mailbox, so
/// only the control panel's search for the user to connect to asks for them.
pub async fn disabled_users(store: &ex_store::Store, filter: &str) -> Result<Vec<(String, String, &'static str)>, String> {
    let filter = crate::opath::parse(filter, &UserSchema).map_err(|e| e.message)?;
    let mut out = Vec::new();
    for m in store.disconnected_mailboxes().await.map_err(|e| e.to_string())? {
        if m.removed || m.kind == "archive" || store.account_by_address(&m.address).await.map_err(|e| e.to_string())?.is_some() {
            continue;
        }
        let kind = if m.kind == "user" { "User" } else { "DisabledUser" };
        if filter.as_ref().is_none_or(|f| f.matches(&UserRow(&m, kind))) {
            out.push((m.display_name.clone(), m.address.clone(), kind));
        }
    }
    Ok(out)
}

struct UserSchema;
impl crate::opath::Schema for UserSchema {
    fn lookup(&self, name: &str) -> Option<(&'static str, crate::opath::Kind)> {
        ["DisplayName", "SamAccountName", "RecipientTypeDetails"].into_iter().find(|p| p.eq_ignore_ascii_case(name.trim())).map(|p| (p, crate::opath::Kind::Text))
    }
}
struct UserRow<'a>(&'a DisconnectedMailbox, &'static str);
impl crate::opath::Subject for UserRow<'_> {
    fn values(&self, prop: &str) -> Vec<crate::opath::Val> {
        vec![crate::opath::Val::text(match prop {
            "DisplayName" => self.0.display_name.clone(),
            "SamAccountName" => self.0.address.split('@').next().unwrap_or_default().to_owned(),
            _ => self.1.to_owned(),
        })]
    }
}

async fn database(ctx: &mut Ctx<'_>, b: &Bound) -> Result<String, Error> {
    super::archive::check_database(ctx, b, "Database").await?;
    super::quota::database_name(ctx).await
}

/// A mailbox of the database as a `StoreMailboxIdParameter` finds it: by mailbox GUID, display name or
/// legacyExchangeDN.
enum StoreMailbox {
    Connected { name: String, guid: Uuid },
    Disconnected(DisconnectedMailbox),
}

async fn store_mailbox(ctx: &mut Ctx<'_>, snap: &Snapshot, identity: &str, db: &str) -> Result<StoreMailbox, Error> {
    let guid = Uuid::parse_str(identity.trim()).ok();
    let matches = |g: Uuid, name: &str, address: &str| {
        guid == Some(g) || name.eq_ignore_ascii_case(identity) || ex_core::ids::legacy_dn(address).eq_ignore_ascii_case(identity)
    };
    let mut hits = Vec::new();
    for m in ctx.store.disconnected_mailboxes().await? {
        if matches(m.guid, &m.display_name, &m.address) {
            hits.push(StoreMailbox::Disconnected(m));
        }
    }
    // This server derives the mailbox GUID from the address, so a new mailbox at a disconnected one's address has its
    // GUID (in Exchange they differ): a disconnected mailbox that matches is the one meant.
    let none_disconnected = hits.is_empty();
    for a in snap.accounts.values() {
        let g = ex_core::ids::mailbox_guid(&a.address);
        if none_disconnected && matches(g, &a.display_name, &a.address) {
            hits.push(StoreMailbox::Connected { name: a.display_name.clone(), guid: g });
        }
    }
    match hits.len() {
        0 => Err(Error::new(format!("Mailbox \"{identity}\" doesn't exist on database \"{db}\"."))),
        1 => Ok(hits.remove(0)),
        _ => Err(Error::new(format!("Mailbox \"{identity}\" isn't unique on database \"{db}\"."))),
    }
}

/// The disconnected mailbox `identity` names, for the cmdlets that take no connected one.
async fn disconnected(ctx: &mut Ctx<'_>, snap: &Snapshot, identity: &str, db: &str) -> Result<DisconnectedMailbox, Error> {
    match store_mailbox(ctx, snap, identity, db).await? {
        StoreMailbox::Disconnected(m) => Ok(m),
        StoreMailbox::Connected { name, guid } => Err(Error::new(format!(
            "The mailbox that you specified is connected to \"{name}\". Only disconnected mailboxes can be reconnected. Specified mailbox: \"{guid}\"."
        ))),
    }
}

/// `Disable-Mailbox` of the whole mailbox: the mailbox is disconnected, the user (password, groups) is kept for
/// `Connect-Mailbox`. The litigation hold check is the caller's.
pub(crate) async fn disable(ctx: &mut Ctx<'_>, id: i64) -> Result<Out, Error> {
    ctx.store.disconnect_mailbox(id, Disconnect::Disable).await?;
    Ok(Out::none())
}

/// `Remove-Mailbox` of a connected mailbox. `-Permanent $true` also destroys the mailbox, not its archive.
pub(crate) async fn remove(ctx: &mut Ctx<'_>, id: i64, permanent: bool) -> Result<Out, Error> {
    let new = ctx.store.disconnect_mailbox(id, Disconnect::Remove).await?;
    if permanent {
        ctx.store.purge_disconnected_mailbox(new).await?;
    }
    Ok(Out::none())
}

/// `Remove-Mailbox -Database <db> -StoreMailboxIdentity <id>`: destroys a disconnected mailbox.
pub(crate) async fn remove_by_store_identity(ctx: &mut Ctx<'_>, b: &Bound) -> Result<Out, Error> {
    let db = database(ctx, b).await?;
    let snap = ctx.snapshot().await?;
    let m = disconnected(ctx, &snap, b.str("StoreMailboxIdentity").unwrap_or_default(), &db).await?;
    ctx.store.purge_disconnected_mailbox(m.id).await?;
    Ok(Out::none())
}

/// `Remove-StoreMailbox -Database <db> -Identity <id> -MailboxState Disabled|SoftDeleted`.
// A mailbox is `SoftDeleted` only as the
// source of a move, of which this server has none.
pub(crate) async fn remove_store_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let db = database(ctx, &b).await?;
    let snap = ctx.snapshot().await?;
    let m = match store_mailbox(ctx, &snap, b.str("Identity").unwrap_or_default(), &db).await? {
        StoreMailbox::Disconnected(m) => m,
        StoreMailbox::Connected { guid, .. } => return Err(Error::new(format!("The mailbox {guid} isn't disconnected."))),
    };
    let wanted = b.str("MailboxState").unwrap_or_default();
    if !wanted.eq_ignore_ascii_case("Disabled") {
        return Err(Error::new(format!(
            "The operation could not be performed because mailbox {} was in state Disabled, which is different from the requested state {wanted}.",
            m.guid
        )));
    }
    ctx.store.purge_disconnected_mailbox(m.id).await?;
    Ok(Out::none())
}

/// The mailbox or other recipient an address or name stands for now.
fn recipient(ctx: &Ctx<'_>, snap: &Snapshot, identity: &str) -> Option<Target> {
    lookup::find_one(ctx, snap, identity, Scope::Recipient, Miss::Recipient, Many::Recipients).ok()
}

/// `ErrorNoMatchedUserTypeFound`: `-User` names a recipient that cannot take the mailbox.
fn not_a_user(snap: &Snapshot, t: Target, wanted: &str, user: &str) -> Error {
    let kind = snap.facts(t).map_or("MailContact", |f| f.details);
    Error::new(format!(
        "This task expects mail-disabled recipients of type {wanted}. The specified recipient {user} is mail-enabled or is the type {kind}. Please make sure that this recipient matches the required recipient type for this task."
    ))
}

/// `Connect-Mailbox`. This server has no user object apart from the mailbox: `-User` names the address the user of
/// the mailbox has. Without it the matching user is the one a disabled mailbox had, and the cmdlet asks first unless
/// `-Force`; a removed mailbox's is gone.
pub(crate) async fn connect(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let db = database(ctx, &b).await?;
    let snap = ctx.snapshot().await?;
    let identity = b.str("Identity").unwrap_or_default();
    let m = disconnected(ctx, &snap, identity, &db).await?;
    let user = b.str("User").map(str::trim).filter(|u| !u.is_empty());
    let archive = b.switch("Archive");
    if archive != (m.kind == "archive") {
        let who = user.unwrap_or(&m.address);
        return Err(Error::new(if archive {
            format!("The disconnected mailbox '{identity}' cannot be connected as the archive for '{who}'.")
        } else {
            format!("The disconnected mailbox '{identity}' cannot be connected as the mailbox for '{who}'.")
        }));
    }
    if archive {
        return connect_archive(ctx, &snap, &m, user, b.switch("AllowLegacyDNMismatch")).await;
    }
    // The parameter set: a user mailbox connects to an enabled user, a shared or resource mailbox to a disabled one.
    let switch = ["Shared", "Room", "Equipment"].into_iter().find(|s| b.switch(s)).map(str::to_ascii_lowercase);
    let kind = switch.unwrap_or_else(|| "user".to_owned());
    // The user the mailbox had (`disable` keeps him): enabled after a user mailbox, disabled after any other. A removed
    // mailbox's is gone.
    let own = !m.removed && recipient(ctx, &snap, &m.address).is_none();
    let fits = (kind == "user") == (m.kind == "user");
    let is_own = |u: &str| u.eq_ignore_ascii_case(&m.display_name) || u.eq_ignore_ascii_case(&m.address);
    let address = match user {
        Some(u) if own && is_own(u) => {
            if !fits {
                return Err(Error::new(if kind == "user" {
                    "The user's Active Directory account must be logon-enabled for the user's mailbox."
                } else {
                    "The user's Active Directory account must be logon-disabled for linked, shared, or resource mailbox."
                }));
            }
            m.address.clone()
        }
        Some(u) => match recipient(ctx, &snap, u) {
            Some(t) => return Err(not_a_user(&snap, t, "User", u)),
            None if u.contains('@') => check_smtp(u)?,
            None => return Err(lookup::miss_error(ctx, u, Miss::Recipient)),
        },
        // `FindMatchedUser`, then `ShouldContinue(ComfirmConnectToMatchingUser)`.
        None if own && fits => {
            if !b.switch("Force") {
                let alias = b.str("Alias").unwrap_or_else(|| m.address.split('@').next().unwrap_or(&m.address));
                return Err(Error::new(format!(
                    "{}Do you want to connect this mailbox to the user account \"{}\" and use the alias \"{alias}\"?",
                    super::vdir::PROMPT_FAILED,
                    ctx.env.identity(&m.display_name),
                )));
            }
            m.address.clone()
        }
        None => {
            return Err(Error::new(
                "Couldn't find any matching users. Use the -User parameter to specify the user to which this mailbox should be connected.",
            ));
        }
    };
    ctx.store.reconnect_mailbox(m.id, &address, &m.display_name, Some(&kind)).await?;
    if let Some(alias) = b.str("Alias") {
        set_attr(ctx, Target::Account(m.id), ex_store::attrs::ALIAS, Some(alias)).await?;
    }
    Ok(Out::none())
}

async fn connect_archive(
    ctx: &mut Ctx<'_>,
    snap: &Snapshot,
    m: &DisconnectedMailbox,
    user: Option<&str>,
    allow_mismatch: bool,
) -> Result<Out, Error> {
    let name = user.unwrap_or(&m.address);
    let id = match recipient(ctx, snap, name) {
        Some(Target::Account(id)) => id,
        Some(t) => return Err(not_a_user(snap, t, "UserMailbox", name)),
        None => return Err(lookup::miss_error(ctx, name, Miss::Recipient)),
    };
    let address = snap.account(id).map(|a| a.address.clone()).ok_or_else(|| Error::new("mailbox vanished"))?;
    let (was, is) = (ex_core::ids::legacy_dn(&m.address), ex_core::ids::legacy_dn(&address));
    if !allow_mismatch && !was.eq_ignore_ascii_case(&is) {
        return Err(Error::new(format!("The legacy DN '{was}' of disconnected mailbox does not match user legacy DN '{is}'.")));
    }
    if ctx.store.archive_of(id).await?.is_some() {
        return Err(Error::new(format!(
            "Recipient {} already has an archive. This task doesn't support multiple archives per recipient.",
            lookup::identity_of(ctx, snap, Target::Account(id))
        )));
    }
    ctx.store.reconnect_archive(m.id, id).await?;
    Ok(Out::none())
}
