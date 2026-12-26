//! The server objects of one server with one mailbox database and no availability group, the normal state of a fresh Exchange
//! installation: `Get-MailboxServer`, `Get-ClientAccessService`, `Get-MailboxDatabaseCopyStatus`, and the identity rules
//! shared by every cmdlet that names this server or its database.
//!

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::server::{matches_server, server_guid};
use super::{Ctx, Error, Out};
use crate::transport::receive::machine_name;

const SERVER_VIEW: &[&str] = &["Name"];
const COPY_VIEW: &[&str] = &["Name", "Status", "CopyQueueLength", "ReplayQueueLength", "ContentIndexState"];

/// `ADMIN_DISPLAY_VERSION` of this server (`ServerVersion.ToString`).
pub(crate) const ADMIN_DISPLAY_VERSION: &str = "Version 15.2 (Build 2562.57)";

fn not_found(ctx: &Ctx<'_>, identity: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because object '{identity}' couldn't be found on '{}'.", ctx.env.hostname))
}

/// The objects this server answers for one `-Identity` of a server cmdlet: itself, nothing for a wildcard that does not
/// match it, and an error for a name that is not it.
fn selected(ctx: &Ctx<'_>, b: &Bound) -> Result<bool, Error> {
    match b.str("Identity").map(str::trim) {
        None => Ok(true),
        Some(i) if matches_server(ctx, i) => Ok(true),
        Some(i) if i.contains(['*', '?']) => Ok(false),
        Some(i) => Err(not_found(ctx, i)),
    }
}

/// `MailboxServer`: the server as the mailbox role. `DatabaseAvailabilityGroup` is empty outside a group.
pub(crate) async fn get_mailbox_server(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if !selected(ctx, &b)? {
        return Ok(Out::table(Vec::new(), SERVER_VIEW));
    }
    let name = machine_name(&ctx.env.hostname);
    let o = Obj::new()
        .with("Name", Cell::text(&name))
        .with("DatabaseAvailabilityGroup", Cell::Empty)
        .with("AdminDisplayVersion", Cell::text(ADMIN_DISPLAY_VERSION))
        .with("Identity", Cell::text(&name))
        .with("Guid", Cell::text(server_guid(ctx)));
    Ok(Out::table(vec![o], SERVER_VIEW))
}

/// `ClientAccessServer`: `OutlookAnywhereEnabled` is whether the server has an `Rpc` virtual directory (RPC over HTTP), which
/// this server does not.
pub(crate) async fn get_client_access_service(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if !selected(ctx, &b)? {
        return Ok(Out::table(Vec::new(), SERVER_VIEW));
    }
    let name = machine_name(&ctx.env.hostname);
    let o = Obj::new()
        .with("Name", Cell::text(&name))
        .with("Fqdn", Cell::text(&ctx.env.hostname))
        .with("OutlookAnywhereEnabled", Cell::Bool(false))
        .with("Identity", Cell::text(&name))
        .with("Guid", Cell::text(server_guid(ctx)));
    Ok(Out::table(vec![o], SERVER_VIEW))
}

/// The copy of the one database on this server: mounted (the server is running), the active copy, never behind.
pub(crate) async fn get_mailbox_database_copy_status(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let db = super::quota::database_name(ctx).await?;
    let server = machine_name(&ctx.env.hostname);
    if let Some(s) = b.str("Server").map(str::trim)
        && !matches_server(ctx, s)
    {
        return Err(not_found(ctx, s));
    }
    // `DatabaseCopyIdParameter`: `<database>`, `<database>\<server>`, either part a wildcard.
    let full = format!("{db}\\{server}");
    let guid = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, format!("copy\\{full}").to_lowercase().as_bytes());
    // A GUID is the copy's object (`ADObjectIdParameter`), as the admin center addresses it.
    if let Some(i) = b.str("Identity").map(str::trim).filter(|i| !i.eq_ignore_ascii_case(&guid.to_string())) {
        let (d, s) = i.split_once('\\').unwrap_or((i, "*"));
        let hit = (super::quota::matches_database(ctx, &db, d) || d == "*") && (s == "*" || matches_server(ctx, s));
        if !hit {
            if i.contains(['*', '?']) {
                return Ok(Out::table(Vec::new(), COPY_VIEW));
            }
            return Err(not_found(ctx, i));
        }
    }
    let o = Obj::new()
        .with("Identity", Cell::text(&full))
        .with("Name", Cell::text(&full))
        .with("DatabaseName", Cell::text(&db))
        .with("Status", Cell::text("Mounted"))
        .with("MailboxServer", Cell::text(&server))
        .with("ActiveDatabaseCopy", Cell::text(&server))
        .with("ActiveCopy", Cell::Bool(true))
        .with("ActivationPreference", Cell::Int(1))
        .with("SuspendComment", Cell::Empty)
        .with("CopyQueueLength", Cell::Int(0))
        .with("ReplayQueueLength", Cell::Int(0))
        .with("ContentIndexState", Cell::text("NotApplicable"))
        .with("Guid", Cell::text(guid.to_string()));
    Ok(Out::table(vec![o], COPY_VIEW))
}
