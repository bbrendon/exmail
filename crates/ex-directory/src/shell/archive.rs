//! In-Place Archive cmdlets: `Enable-Mailbox -Archive`, `Disable-Mailbox -Archive`, the archive fields of `Get-Mailbox`,
//! `Set-Mailbox -ArchiveName/-ArchiveQuota/-ArchiveWarningQuota` and `Get-MailboxStatistics -Archive`.
//! See analysis/105-archive-trace.md.

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use ex_store::quota::Limit;
use ex_store::{ARCHIVE_NAME_ATTR, ARCHIVE_QUOTA_ATTR, ARCHIVE_WARNING_QUOTA_ATTR, ArchiveLink};

const NAME_PREFIX: &str = "In-Place Archive -";
/// Attribute set when the archive was first opened by a client (`ArchiveStatus` Active).
pub(crate) const ARCHIVE_ACTIVE_ATTR: &str = ex_store::archive::ARCHIVE_ACTIVE_ATTR;

fn not_enabled(who: &str) -> Error {
    Error::new(format!("The Archive Mailbox is not enabled for {who}."))
}

fn names_of(attr: Option<&String>) -> Vec<String> {
    attr.map(|v| v.split('\n').filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}

/// The archive columns of `Get-Mailbox`.
pub(crate) fn mailbox_props(o: Obj, f: &crate::snapshot::Facts, link: Option<&ArchiveLink>, db: &str) -> Obj {
    let quota = |attr: &str, default: u64| {
        f.attrs.get(attr).and_then(|v| Limit::from_attr(v)).unwrap_or(Limit::bytes(default))
    };
    let name = if link.is_some() { names_of(f.attrs.get(ARCHIVE_NAME_ATTR)) } else { Vec::new() };
    o.with("ArchiveDatabase", if link.is_some() { Cell::text(db) } else { Cell::Empty })
        .with("ArchiveGuid", Cell::text(link.map_or(uuid::Uuid::nil(), |l| l.guid).to_string()))
        .with("ArchiveName", Cell::multi(name))
        .with("ArchiveQuota", Cell::text(quota(ARCHIVE_QUOTA_ATTR, ex_store::archive::DEFAULT_ARCHIVE_QUOTA).to_string()))
        .with(
            "ArchiveWarningQuota",
            Cell::text(quota(ARCHIVE_WARNING_QUOTA_ATTR, ex_store::archive::DEFAULT_ARCHIVE_WARNING_QUOTA).to_string()),
        )
        .with("ArchiveDomain", Cell::Empty)
        // Lab: ArchiveStatus stays None for an archive in use (`SetActiveArchiveStatus` is off in 15.2.2562.57).
        .with("ArchiveStatus", Cell::text("None"))
        .with("ArchiveState", Cell::text(if link.is_some() { "Local" } else { "None" }))
        .with("ArchiveRelease", Cell::Empty)
}

fn mailbox_id(ctx: &Ctx<'_>, snap: &crate::snapshot::Snapshot, b: &Bound) -> Result<i64, Error> {
    let ident = b.str("Identity").unwrap_or_default();
    match lookup::find_one(ctx, snap, ident, Scope::Mailbox, Miss::Object, Many::Entries)? {
        Target::Account(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    }
}

/// The archive of a mailbox with its name(s) and the default archive policy (`Enable-Mailbox -Archive`, `New-Mailbox -Archive`).
/// `named`: the names were given by the caller.
async fn add_archive(ctx: &mut Ctx<'_>, snap: &Snapshot, id: i64, guid: Option<uuid::Uuid>, names: Vec<String>, named: bool) -> Result<ex_store::archive::ArchiveLink, Error> {
    let first = names.first().cloned().unwrap_or_default();
    let link = ctx.store.enable_archive(id, guid, &first).await.map_err(|e| match e {
        ex_store::Error::Conflict(w) if w == "archive guid" => Error::new(format!(
            "The ArchiveGuid '{}' is already used by another mailbox or archive.",
            guid.unwrap_or_default()
        )),
        e => Error::from(e),
    })?;
    if named || ctx.store.attrs(id).await?.iter().all(|a| a.name != ARCHIVE_NAME_ATTR) {
        set_attr(ctx, Target::Account(id), ARCHIVE_NAME_ATTR, Some(&names.join("\n"))).await?;
    }
    if snap.facts(Target::Account(id)).is_some_and(|f| !f.attrs.contains_key(crate::retention::POLICY_ATTR))
        && let Some(p) = crate::retention::load_policies(ctx.store).await?.into_iter().find(|p| p.name == "Default MRM Policy")
    {
        set_attr(ctx, Target::Account(id), crate::retention::POLICY_ATTR, Some(&p.guid)).await?;
        set_attr(ctx, Target::Account(id), crate::retention::POLICY_NAME_ATTR, Some(&p.name)).await?;
    }
    Ok(link)
}

pub(crate) async fn new_mailbox_archive(ctx: &mut Ctx<'_>, id: i64, display_name: &str) -> Result<(), Error> {
    let snap = ctx.snapshot().await?;
    add_archive(ctx, &snap, id, None, vec![format!("{NAME_PREFIX}{display_name}")], true).await?;
    Ok(())
}

pub(crate) async fn check_database(ctx: &mut Ctx<'_>, b: &Bound, param: &'static str) -> Result<(), Error> {
    let Some(v) = b.str(param) else { return Ok(()) };
    let name = super::quota::db_name(ctx.store.dir_meta(ex_store::quota::db_keys::NAME).await?);
    if v.eq_ignore_ascii_case(&name) {
        return Ok(());
    }
    Err(Error::new(format!("Couldn't find database \"{v}\". Make sure you have typed it correctly.")).with_param(param))
}

/// `Enable-Mailbox -Archive`.
pub(crate) async fn enable_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if !b.switch("Archive") {
        return Err(Error::new("Parameter set cannot be resolved using the specified named parameters. Specify -Archive."));
    }
    let snap = ctx.snapshot().await?;
    let id = mailbox_id(ctx, &snap, &b)?;
    check_database(ctx, &b, "ArchiveDatabase").await?;
    let account = snap.account(id).ok_or_else(|| Error::new("mailbox vanished"))?.clone();
    if ctx.store.archive_of(id).await?.is_some() {
        // `ErrorArchiveAlreadyPresent(Identity.ToString())`: the identity as it was given (lab: the same).
        let who = b.str("Identity").unwrap_or_default();
        return Err(Error::new(format!(
            "Recipient {who} already has an archive. This task doesn't support multiple archives per recipient."
        )));
    }
    let guid = match b.str("ArchiveGuid") {
        None => None,
        Some(g) => Some(uuid::Uuid::parse_str(g.trim()).map_err(|_| {
            Error::new(format!("Cannot process argument transformation on parameter 'ArchiveGuid'. Cannot convert value \"{g}\" to type \"System.Guid\"."))
        })?),
    };
    let names: Vec<String> = match b.multi("ArchiveName") {
        Some(m) => apply_multi(Vec::new(), m),
        None => vec![format!("{NAME_PREFIX}{}", account.display_name)],
    };
    check_archive_names(&names)?;
    let named = b.multi("ArchiveName").is_some();
    let link = add_archive(ctx, &snap, id, guid, names, named).await?;
    let o = Obj::new().with("Name", Cell::text(lookup::identity_of(ctx, &snap, Target::Account(id)))).with("ArchiveGuid", Cell::text(link.guid.to_string()));
    Ok(Out::table(vec![o], &["Name", "ArchiveGuid"]))
}

/// `Disable-Mailbox -Archive`.
pub(crate) async fn disable_mailbox(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_id(ctx, &snap, &b)?;
    super::mailbox::block_litigation_hold(ctx, &snap, &b, id, "disable").await?;
    if !b.switch("Archive") {
        return super::disconnected::disable(ctx, id).await;
    }
    ctx.store.disable_archive(id).await?;
    set_attr(ctx, Target::Account(id), ARCHIVE_NAME_ATTR, None).await?;
    set_attr(ctx, Target::Account(id), ARCHIVE_ACTIVE_ATTR, None).await?;
    Ok(Out::none())
}

/// Every ArchiveName value is 1..512 characters (`ErrorEmptyArchiveName`).
fn check_archive_names(names: &[String]) -> Result<(), Error> {
    if names.iter().any(|n| n.trim().is_empty()) {
        return Err(Error::new("Archive Name cannot be empty. Please specify a name."));
    }
    if names.iter().any(|n| n.chars().count() > ex_store::archive::MAX_ARCHIVE_NAME || n.contains('\n')) {
        return Err(Error::new("The archive name is too long."));
    }
    Ok(())
}

/// The archive parameters of `Set-Mailbox`.
pub(crate) async fn apply_set_mailbox(ctx: &mut Ctx<'_>, id: i64, b: &Bound) -> Result<(), Error> {
    let given = |n: &str| b.str(n).is_some();
    if b.multi("ArchiveName").is_none() && !given("ArchiveQuota") && !given("ArchiveWarningQuota") {
        return Ok(());
    }
    let snap = ctx.snapshot().await?;
    let f = snap.facts(Target::Account(id)).ok_or_else(|| Error::new("mailbox vanished"))?;
    let attr = |n: &str| f.attrs.get(n).cloned();
    let t = Target::Account(id);
    if let Some(m) = b.multi("ArchiveName") {
        check_archive_names(m.replace.as_deref().unwrap_or_default())?;
        check_archive_names(&m.add)?;
        let names = apply_multi(names_of(attr(ARCHIVE_NAME_ATTR).as_ref()), m);
        check_archive_names(&names)?;
        let joined = names.join("\n");
        set_attr(ctx, t, ARCHIVE_NAME_ATTR, if names.is_empty() { None } else { Some(&joined) }).await?;
        if let (Some(l), Some(first)) = (ctx.store.archive_of(id).await?, names.first()) {
            ctx.store.set_display_name(l.archive_id, first).await?;
        }
    }
    if given("ArchiveQuota") || given("ArchiveWarningQuota") {
        let cur = |n: &str, d: u64| attr(n).and_then(|v| Limit::from_attr(&v)).unwrap_or(Limit::bytes(d));
        let mut quota = cur(ARCHIVE_QUOTA_ATTR, ex_store::archive::DEFAULT_ARCHIVE_QUOTA);
        let mut warn = cur(ARCHIVE_WARNING_QUOTA_ATTR, ex_store::archive::DEFAULT_ARCHIVE_WARNING_QUOTA);
        if let Some(v) = b.str("ArchiveQuota") {
            quota = super::quota::parse_quota("ArchiveQuota", v)?;
        }
        if let Some(v) = b.str("ArchiveWarningQuota") {
            warn = super::quota::parse_quota("ArchiveWarningQuota", v)?;
        }
        let defaults = attr(ex_store::quota::attrs::USE_DATABASE_QUOTA_DEFAULTS).is_none_or(|v| v == "true");
        if !defaults && let (Some(w), Some(q)) = (warn.0, quota.0) && w > q {
            let (n1, v1, n2, v2) = if given("ArchiveWarningQuota") {
                ("ArchiveWarningQuota", warn, "ArchiveQuota", quota)
            } else {
                ("ArchiveQuota", quota, "ArchiveWarningQuota", warn)
            };
            return Err(Error::new(if n1 == "ArchiveWarningQuota" {
                format!("The value of property '{n1}' must be less than or equal to that of property '{n2}'. {n1}: '{v1}', {n2}: '{v2}'.")
            } else {
                format!("The value of property '{n1}' must be greater than or equal to that of property '{n2}'. {n1}: '{v1}', {n2}: '{v2}'.")
            }));
        }
        set_attr(ctx, t, ARCHIVE_QUOTA_ATTR, Some(&quota.to_attr())).await?;
        set_attr(ctx, t, ARCHIVE_WARNING_QUOTA_ATTR, Some(&warn.to_attr())).await?;
    }
    Ok(())
}

/// The mailbox's archive for `Get-MailboxStatistics -Archive`: statistics of the archive account.
pub(crate) async fn archive_statistics(
    ctx: &mut Ctx<'_>,
    snap: &crate::snapshot::Snapshot,
    ids: Vec<i64>,
    view: &'static [&'static str],
    server: &str,
    db: &str,
) -> Result<Out, Error> {
    let mut objs = Vec::new();
    for id in ids {
        let who = lookup::identity_of(ctx, snap, Target::Account(id));
        let Some(l) = ctx.store.archive_of(id).await? else { return Err(not_enabled(&who)) };
        let active = snap.facts(Target::Account(id)).is_some_and(|f| f.attrs.contains_key(ARCHIVE_ACTIVE_ATTR));
        if !active {
            ctx.warn(format!(
                "The user hasn't logged on to mailbox '{who}' ('{}'), so there is no data to return. After the user logs on, this warning will no longer appear.",
                l.guid
            ));
            continue;
        }
        let acct = ctx.store.account(l.archive_id).await?;
        let u = ctx.store.usage(l.archive_id).await?;
        let act = ctx.store.mailbox_activity(l.archive_id).await?;
        let size = |n: u64| Cell::text(ex_store::quota::format_size(n));
        objs.push(
            Obj::new()
                .with("DeletedItemCount", Cell::Int(u.deleted_items as i64))
                .with("ItemCount", Cell::Int(u.items as i64))
                .with("TotalDeletedItemSize", size(u.deleted_size))
                .with("TotalItemSize", size(u.size))
                .with("DisplayName", Cell::text(&acct.display_name))
                .with("LastLogoffTime", super::quota::time_cell(act.last_logoff))
                .with("LastLogonTime", super::quota::time_cell(act.last_logon))
                .with("MailboxGuid", Cell::text(l.guid.to_string()))
                .with("MailboxType", Cell::text("Private"))
                .with("IsArchiveMailbox", Cell::Bool(true))
                .with("ServerName", Cell::text(server))
                .with("DatabaseName", Cell::text(db))
                .with("Database", Cell::text(db))
                .with("IsQuarantined", Cell::Bool(false)),
        );
    }
    Ok(Out::table(objs, view))
}
