//! Mailbox permissions, AD permissions (Send As) and mailbox folder permissions.

use super::args::Bound;
use super::common::*;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::{Snapshot, Target};
use super::receiveconnector;
use crate::transport::receive::{self, ConnectorAce, Principal, ReceiveConnector, right};
use ex_store::Loaded;
use ex_store::{Folder, FolderRole, Trustee, folder_rights, mailbox_rights};

const MAILBOX_PERM_VIEW: &[&str] = &["Identity", "User", "AccessRights", "IsInherited", "Deny"];
const AD_PERM_VIEW: &[&str] = &["Identity", "User", "Deny", "Inherited"];
const RECIPIENT_PERM_VIEW: &[&str] = &["Identity", "Trustee", "AccessControlType", "AccessRights"];
const FOLDER_PERM_VIEW: &[&str] = &["FolderName", "User", "AccessRights"];

/// The names of `MailboxRights` in enumeration order and their bits.
const RIGHT_BITS: [(&str, u32); 7] = [
    ("FullAccess", mailbox_rights::FULL_ACCESS),
    ("SendAs", mailbox_rights::SEND_AS),
    ("ExternalAccount", mailbox_rights::EXTERNAL_ACCOUNT),
    ("DeleteItem", mailbox_rights::DELETE_ITEM),
    ("ReadPermission", mailbox_rights::READ_PERMISSION),
    ("ChangePermission", mailbox_rights::CHANGE_PERMISSION),
    ("ChangeOwner", mailbox_rights::CHANGE_OWNER),
];

fn right_names(bits: u32) -> Vec<&'static str> {
    RIGHT_BITS
        .iter()
        .filter(|(_, b)| bits & b != 0 && *b != mailbox_rights::SEND_AS)
        .map(|(n, _)| *n)
        .collect()
}

fn netbios(ctx: &Ctx<'_>) -> String {
    ctx.env
        .default_domain()
        .split('.')
        .next()
        .unwrap_or_default()
        .to_uppercase()
}

/// `CONTOSO\alias`: how permission cmdlets show a user or group.
fn account_label(ctx: &Ctx<'_>, snap: &Snapshot, t: Trustee) -> String {
    match t {
        Trustee::Account(id) => format!(
            "{}\\{}",
            netbios(ctx),
            snap.account(id).map(|a| a.alias()).unwrap_or_default()
        ),
        Trustee::Group(id) => format!(
            "{}\\{}",
            netbios(ctx),
            snap.group(id).map(|g| g.name.clone()).unwrap_or_default()
        ),
        Trustee::Contact(id) => snap.contact(id).map(|c| c.display_name.clone()).unwrap_or_default(),
        Trustee::Default => "Default".into(),
        Trustee::Anonymous => "Anonymous".into(),
    }
}

fn trustee_target(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<Trustee, Error> {
    let t = lookup::find_one(
        ctx,
        snap,
        ident,
        Scope::Principal,
        Miss::UserOrGroup,
        Many::UsersOrGroups,
    )?;
    lookup::trustee_of(t).ok_or_else(|| lookup::miss_error(ctx, ident, Miss::UserOrGroup))
}

fn holder(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<Target, Error> {
    lookup::find_one(
        ctx,
        snap,
        ident,
        Scope::Recipient,
        Miss::Object,
        Many::Entries,
    )
    .and_then(|t| match t {
        Target::Account(_) | Target::Group(_) => Ok(t),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    })
}

fn mailbox_of(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<i64, Error> {
    match lookup::find_one(
        ctx,
        snap,
        ident,
        Scope::Mailbox,
        Miss::Object,
        Many::Entries,
    )? {
        Target::Account(id) => Ok(id),
        _ => Err(lookup::miss_error(ctx, ident, Miss::Object)),
    }
}

fn rights_bits(names: &[String]) -> u32 {
    names
        .iter()
        .filter_map(|n| RIGHT_BITS.iter().find(|(r, _)| r.eq_ignore_ascii_case(n)))
        .fold(0, |a, (_, b)| a | b)
}

fn perm_obj(ctx: &Ctx<'_>, identity: String, user: String, rights: u32, deny: bool) -> Obj {
    let _ = ctx;
    Obj::new()
        .with("Identity", Cell::text(identity))
        .with("User", Cell::text(user))
        .with("AccessRights", Cell::multi(right_names(rights)))
        .with("IsInherited", Cell::Bool(false))
        .with("Deny", Cell::Bool(deny))
}

pub(crate) async fn add_mailbox_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let user = trustee_target(ctx, &snap, b.str("User").unwrap_or_default())?;
    let names = b.list("AccessRights");
    if names.iter().any(|n| n.eq_ignore_ascii_case("SendAs")) {
        return Err(Error::new(
            "Setting the Send As permission for the mailbox doesn't work. Add the Send As permission using Add-ADPermission cmdlet.",
        ));
    }
    let bits = rights_bits(&names);
    let deny = b.switch("Deny");
    let name = snap
        .account(id)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    let existing = snap
        .grants
        .get(&id)
        .and_then(|g| g.iter().find(|g| g.trustee == user));
    let have = existing.map_or(0, |g| if deny { g.deny } else { g.rights });
    if have & bits == bits {
        let label = account_label(ctx, &snap, user);
        ctx.warn(format!("The appropriate access control entry is already present on the object \"{}\" for account \"{label}\".", ctx.env.dn(&name)));
        return Ok(Out::none());
    }
    if deny {
        ctx.store.deny_mailbox_rights(id, user, bits).await?;
    } else {
        ctx.store
            .grant_mailbox_rights(id, user, bits, b.bool("AutoMapping"))
            .await?;
    }
    Ok(Out::table(
        vec![perm_obj(
            ctx,
            ctx.env.identity(&name),
            account_label(ctx, &snap, user),
            bits,
            deny,
        )],
        MAILBOX_PERM_VIEW,
    ))
}

pub(crate) async fn remove_mailbox_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let user = trustee_target(ctx, &snap, b.str("User").unwrap_or_default())?;
    let bits = rights_bits(&b.list("AccessRights"));
    let deny = b.switch("Deny");
    let name = snap
        .account(id)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    let have = snap
        .grants
        .get(&id)
        .and_then(|g| g.iter().find(|g| g.trustee == user))
        .map_or(0, |g| if deny { g.deny } else { g.rights });
    if have & bits == 0 {
        let label = account_label(ctx, &snap, user);
        ctx.warn(format!("Can't remove the access control entry on the object \"{}\" for account \"{label}\" because the ACE doesn't exist on the object.", ctx.env.dn(&name)));
        return Ok(Out::none());
    }
    if deny {
        ctx.store.revoke_mailbox_deny(id, user, bits).await?;
    } else {
        ctx.store.revoke_mailbox_rights(id, user, bits).await?;
    }
    Ok(Out::none())
}

pub(crate) async fn get_mailbox_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let only = match b.str("User") {
        Some(u) => Some(trustee_target(ctx, &snap, u)?),
        None => None,
    };
    let name = snap
        .account(id)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    let identity = ctx.env.identity(&name);
    let mut rows = Vec::new();
    if only.is_none() {
        rows.push(perm_obj(
            ctx,
            identity.clone(),
            "NT AUTHORITY\\SELF".into(),
            mailbox_rights::FULL_ACCESS | mailbox_rights::READ_PERMISSION,
            false,
        ));
    }
    let mut grants: Vec<_> = snap.grants.get(&id).cloned().unwrap_or_default();
    grants.sort_by_key(|g| g.trustee);
    for g in grants
        .iter()
        .filter(|g| only.is_none_or(|o| o == g.trustee))
    {
        let label = account_label(ctx, &snap, g.trustee);
        let allow = g.rights & !(mailbox_rights::SEND_AS | mailbox_rights::SEND_ON_BEHALF);
        if allow != 0 {
            rows.push(perm_obj(ctx, identity.clone(), label.clone(), allow, false));
        }
        if g.deny != 0 {
            rows.push(perm_obj(ctx, identity.clone(), label, g.deny, true));
        }
    }
    let size = result_size(&b, 1000);
    let rows = limit(ctx, rows, size);
    Ok(Out::table(rows, MAILBOX_PERM_VIEW))
}

// ------------------------------------------------------------------------------------------ AD permissions

fn send_as_only(b: &Bound) -> Result<(), Error> {
    let rights = b.list("ExtendedRights");
    for r in &rights {
        if !r.eq_ignore_ascii_case("Send-As") && !r.eq_ignore_ascii_case("Send As") {
            return Err(Error::new(format!(
                "Extended right \"{r}\" was not found. Please make sure you have typed it correctly."
            )));
        }
    }
    // `-AccessRights ExtendedRight` is what ECP sends with the right (`ActiveDirectoryRights.ExtendedRight`): the entry is an
    // extended right entry, which is all this directory models.
    let access_rights_other = b.list("AccessRights").iter().any(|r| !r.eq_ignore_ascii_case("ExtendedRight"));
    if rights.is_empty()
        || access_rights_other
        || b.has("Properties")
        || b.has("ChildObjectTypes")
        || b.has("InheritedObjectType")
    {
        return Err(Error::new(
            "This server's directory models only the Send-As extended right: use -ExtendedRights Send-As.",
        ));
    }
    Ok(())
}

fn send_as_holders(snap: &Snapshot, t: Target) -> Vec<Trustee> {
    match t {
        Target::Account(id) => snap
            .grants
            .get(&id)
            .into_iter()
            .flatten()
            .filter(|g| g.rights & mailbox_rights::SEND_AS != 0)
            .map(|g| g.trustee)
            .collect(),
        Target::Group(id) => snap
            .group_grants(id)
            .iter()
            .filter(|g| g.rights & mailbox_rights::SEND_AS != 0)
            .map(|g| g.trustee)
            .collect(),
        _ => Vec::new(),
    }
}

fn ad_obj(identity: String, user: String) -> Obj {
    Obj::new()
        .with("Identity", Cell::text(identity))
        .with("User", Cell::text(user))
        .with("Deny", Cell::Bool(false))
        .with("Inherited", Cell::Bool(false))
        .with("ExtendedRights", Cell::multi(["Send-As"]))
        .with("InheritanceType", Cell::text("All"))
}

pub(crate) async fn add_ad_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let target = match ad_target(ctx, &snap, b.str("Identity").unwrap_or_default()).await? {
        AdTarget::Recipient(t) => t,
        AdTarget::Connector(all, pos) => return connector_ace(ctx, &snap, &b, all, pos, true).await,
    };
    let user = trustee_target(ctx, &snap, b.str("User").unwrap_or_default())?;
    send_as_only(&b)?;
    if b.switch("Deny") {
        return Err(Error::new(
            "Denying Send-As is not supported: remove the grant instead.",
        ));
    }
    let f = snap
        .facts(target)
        .ok_or_else(|| lookup::miss_error(ctx, "", Miss::Object))?;
    if send_as_holders(&snap, target).contains(&user) {
        let label = account_label(ctx, &snap, user);
        ctx.warn(format!("The appropriate access control entry is already present on the object \"{}\" for account \"{label}\".", ctx.env.dn(&f.name)));
        return Ok(Out::none());
    }
    match target {
        Target::Account(id) => {
            ctx.store
                .grant_mailbox_rights(id, user, mailbox_rights::SEND_AS, None)
                .await?
        }
        Target::Group(id) => {
            ctx.store
                .grant_group_rights(id, user, mailbox_rights::SEND_AS)
                .await?
        }
        _ => {}
    }
    Ok(Out::table(
        vec![ad_obj(
            ctx.env.identity(&f.name),
            account_label(ctx, &snap, user),
        )],
        AD_PERM_VIEW,
    ))
}

pub(crate) async fn remove_ad_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let target = match ad_target(ctx, &snap, b.str("Identity").unwrap_or_default()).await? {
        AdTarget::Recipient(t) => t,
        AdTarget::Connector(all, pos) => return connector_ace(ctx, &snap, &b, all, pos, false).await,
    };
    let user = trustee_target(ctx, &snap, b.str("User").unwrap_or_default())?;
    send_as_only(&b)?;
    let f = snap
        .facts(target)
        .ok_or_else(|| lookup::miss_error(ctx, "", Miss::Object))?;
    if !send_as_holders(&snap, target).contains(&user) {
        let label = account_label(ctx, &snap, user);
        ctx.warn(format!("Can't remove the access control entry on the object \"{}\" for account \"{label}\" because the ACE doesn't exist on the object.", ctx.env.dn(&f.name)));
        return Ok(Out::none());
    }
    match target {
        Target::Account(id) => {
            ctx.store
                .revoke_mailbox_rights(id, user, mailbox_rights::SEND_AS)
                .await?;
        }
        Target::Group(id) => {
            ctx.store
                .revoke_group_rights(id, user, mailbox_rights::SEND_AS)
                .await?;
        }
        _ => {}
    }
    Ok(Out::none())
}

pub(crate) async fn get_ad_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity").unwrap_or_default();
    let target = match ad_target(ctx, &snap, ident).await {
        Ok(AdTarget::Recipient(t)) => t,
        Ok(AdTarget::Connector(all, pos)) => return connector_aces(ctx, &snap, &b, &all[pos]),
        // A mail-enabled public folder is a recipient too (the control panel's Delegation tab asks for it); exmail keeps
        // no Send As grant on one, so it lists none. Granting one is still refused.
        Err(_) if super::public::is_mail_public_folder(ctx, ident).await? => return Ok(Out::table(Vec::new(), AD_PERM_VIEW)),
        Err(e) => return Err(e),
    };
    let only = match b.str("User") {
        Some(u) => Some(trustee_target(ctx, &snap, u)?),
        None => None,
    };
    let f = snap
        .facts(target)
        .ok_or_else(|| lookup::miss_error(ctx, "", Miss::Object))?;
    let identity = ctx.env.identity(&f.name);
    let rows = send_as_holders(&snap, target)
        .into_iter()
        .filter(|t| only.is_none_or(|o| o == *t))
        .map(|t| ad_obj(identity.clone(), account_label(ctx, &snap, t)))
        .collect();
    Ok(Out::table(rows, AD_PERM_VIEW))
}

// ------------------------------------------------------------------------------------------ connector permissions

/// What `-Identity` of the AD permission cmdlets names (`ADRawEntryIdParameter`): a recipient, or a Receive connector
/// (`SERVER\name` or the name), whose security descriptor holds the SMTP extended rights.
enum AdTarget {
    Recipient(Target),
    Connector(Loaded<Vec<ReceiveConnector>>, usize),
}

async fn ad_target(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<AdTarget, Error> {
    let miss = match holder(ctx, snap, ident) {
        Ok(t) => return Ok(AdTarget::Recipient(t)),
        Err(e) => e,
    };
    let all = receive::edit(ctx.store, &ctx.env.hostname).await?;
    match receiveconnector::find(ctx, &all, ident) {
        Ok(pos) => Ok(AdTarget::Connector(all, pos)),
        Err(_) => Err(miss),
    }
}

/// `-User` on a connector: a well-known principal (`NT AUTHORITY\ANONYMOUS LOGON`, `MS Exchange\Externally Secured
/// Servers`, ...) or a directory user or group (`SecurityPrincipalIdParameter`).
fn connector_principal(ctx: &Ctx<'_>, snap: &Snapshot, text: &str) -> Result<Principal, Error> {
    if let Some(p) = Principal::parse_well_known(text, &netbios(ctx)) {
        return Ok(p);
    }
    match trustee_target(ctx, snap, text)? {
        Trustee::Account(id) => Ok(Principal::Account(id)),
        Trustee::Group(id) => Ok(Principal::Group(id)),
        _ => Err(lookup::miss_error(ctx, text, Miss::UserOrGroup)),
    }
}

fn principal_label(ctx: &Ctx<'_>, snap: &Snapshot, p: Principal) -> String {
    match p {
        Principal::Account(id) => account_label(ctx, snap, Trustee::Account(id)),
        Principal::Group(id) => account_label(ctx, snap, Trustee::Group(id)),
        other => other.name(&netbios(ctx)).unwrap_or_default(),
    }
}

/// `-ExtendedRights` on a connector: the SMTP rights of `WellKnownPermission` (one access control entry each).
fn connector_rights(b: &Bound) -> Result<u32, Error> {
    let names = b.list("ExtendedRights");
    let mut bits = 0;
    for r in &names {
        bits |= right::parse(r).ok_or_else(|| {
            Error::new(format!("Extended right \"{r}\" was not found. Please make sure you have typed it correctly."))
        })?;
    }
    let plain_extended = b.list("AccessRights").iter().all(|a| a.eq_ignore_ascii_case("ExtendedRight"));
    if bits == 0 || !plain_extended || b.has("Properties") || b.has("ChildObjectTypes") || b.has("InheritedObjectType") {
        return Err(Error::new(
            "This server's directory models only extended rights on a Receive connector: use -ExtendedRights.",
        ));
    }
    Ok(bits)
}

/// One row per access control entry (one extended right each), as `ADAcePresentationObject` shows it.
fn connector_rows(identity: &str, user: &str, rights: u32, deny: bool, inheritance: &str) -> Vec<Obj> {
    right::names(rights)
        .into_iter()
        .map(|r| {
            Obj::new()
                .with("Identity", Cell::text(identity))
                .with("User", Cell::text(user))
                .with("Deny", Cell::Bool(deny))
                .with("Inherited", Cell::Bool(false))
                .with("AccessRights", Cell::multi(["ExtendedRight"]))
                .with("ExtendedRights", Cell::multi([r]))
                .with("InheritanceType", Cell::text(inheritance))
        })
        .collect()
}

/// `Add-ADPermission` / `Remove-ADPermission` with `-ExtendedRights` on a Receive connector.
async fn connector_ace(
    ctx: &mut Ctx<'_>,
    snap: &Snapshot,
    b: &Bound,
    mut all: Loaded<Vec<ReceiveConnector>>,
    pos: usize,
    add: bool,
) -> Result<Out, Error> {
    let principal = connector_principal(ctx, snap, b.str("User").unwrap_or_default())?;
    let rights = connector_rights(b)?;
    let deny = b.switch("Deny");
    let c = &mut all[pos];
    let identity = receiveconnector::identity(c, &ctx.env.hostname);
    let label = principal_label(ctx, snap, principal);
    let present: u32 = if add {
        c.aces().iter().filter(|(p, _, d)| *p == principal && *d == deny).fold(0, |a, (_, r, _)| a | r)
    } else {
        c.acl.iter().filter(|a| a.principal == principal && a.deny == deny).fold(0, |a, x| a | x.rights)
    };
    let dn = receiveconnector::dn(ctx, &c.name);
    if add {
        let new = rights & !present;
        if new == 0 {
            ctx.warn(format!("The appropriate access control entry is already present on the object \"{dn}\" for account \"{label}\"."));
            return Ok(Out::none());
        }
        match c.acl.iter_mut().find(|a| a.principal == principal && a.deny == deny) {
            Some(a) => a.rights |= new,
            None => c.acl.push(ConnectorAce { principal, rights: new, deny }),
        }
        receive::save_changes(ctx.store, &all).await?;
        return Ok(Out::table(connector_rows(&identity, &label, new, deny, "All"), AD_PERM_VIEW));
    }
    if rights & present == 0 {
        ctx.warn(format!("Can't remove the access control entry on the object \"{dn}\" for account \"{label}\" because the ACE doesn't exist on the object."));
        return Ok(Out::none());
    }
    for a in c.acl.iter_mut().filter(|a| a.principal == principal && a.deny == deny) {
        a.rights &= !rights;
    }
    c.acl.retain(|a| a.rights != 0);
    receive::save_changes(ctx.store, &all).await?;
    Ok(Out::none())
}

/// `Get-ADPermission` on a Receive connector: the entries of its security descriptor that are not inherited (the
/// permission groups' and the added ones). The inherited entries of the Configuration partition are not modelled.
fn connector_aces(ctx: &Ctx<'_>, snap: &Snapshot, b: &Bound, c: &ReceiveConnector) -> Result<Out, Error> {
    let only = match b.str("User") {
        Some(u) => Some(connector_principal(ctx, snap, u)?),
        None => None,
    };
    let identity = receiveconnector::identity(c, &ctx.env.hostname);
    let group_count = c.aces().len() - c.acl.len();
    let rows = c
        .aces()
        .into_iter()
        .enumerate()
        .filter(|(_, (p, _, _))| only.is_none_or(|o| o == *p))
        .flat_map(|(i, (p, r, d))| {
            let inheritance = if i < group_count { "None" } else { "All" };
            connector_rows(&identity, &principal_label(ctx, snap, p), r, d, inheritance)
        })
        .collect();
    Ok(Out::table(rows, AD_PERM_VIEW))
}

// ------------------------------------------------------------------------------------------ recipient permissions

fn recipient_perm_obj(identity: String, trustee: String) -> Obj {
    Obj::new()
        .with("Identity", Cell::text(identity))
        .with("Trustee", Cell::text(trustee))
        .with("AccessControlType", Cell::text("Allow"))
        .with("AccessRights", Cell::multi(["SendAs"]))
        .with("IsInherited", Cell::Bool(false))
        .with("InheritanceType", Cell::text("None"))
}

/// InternalProcessRecord; AccessRights holds `RecipientAccessRight` (only SendAs), which is the Send-As extended right.
pub(crate) async fn add_recipient_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let target = holder(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let user = trustee_target(ctx, &snap, b.str("Trustee").unwrap_or_default())?;
    let f = snap
        .facts(target)
        .ok_or_else(|| lookup::miss_error(ctx, "", Miss::Object))?;
    let label = account_label(ctx, &snap, user);
    if !send_as_holders(&snap, target).contains(&user) {
        match target {
            Target::Account(id) => {
                ctx.store
                    .grant_mailbox_rights(id, user, mailbox_rights::SEND_AS, None)
                    .await?
            }
            Target::Group(id) => {
                ctx.store
                    .grant_group_rights(id, user, mailbox_rights::SEND_AS)
                    .await?
            }
            _ => {}
        }
    } else {
        ctx.warn(format!("The appropriate access control entry is already present on the object \"{}\" for account \"{label}\".", ctx.env.dn(&f.name)));
    }
    Ok(Out::table(
        vec![recipient_perm_obj(ctx.env.identity(&f.name), label)],
        RECIPIENT_PERM_VIEW,
    ))
}

pub(crate) async fn remove_recipient_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let target = holder(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let user = trustee_target(ctx, &snap, b.str("Trustee").unwrap_or_default())?;
    let f = snap
        .facts(target)
        .ok_or_else(|| lookup::miss_error(ctx, "", Miss::Object))?;
    if !send_as_holders(&snap, target).contains(&user) {
        let label = account_label(ctx, &snap, user);
        ctx.warn(format!("Can't remove the access control entry on the object \"{}\" for account \"{label}\" because the ACE doesn't exist on the object.", ctx.env.dn(&f.name)));
        return Ok(Out::none());
    }
    match target {
        Target::Account(id) => {
            ctx.store
                .revoke_mailbox_rights(id, user, mailbox_rights::SEND_AS)
                .await?;
        }
        Target::Group(id) => {
            ctx.store
                .revoke_group_rights(id, user, mailbox_rights::SEND_AS)
                .await?;
        }
        _ => {}
    }
    Ok(Out::none())
}

// One row per Send-As ACE, filtered by -Trustee and -AccessRights; a mailbox
// also carries the SELF ACE.
pub(crate) async fn get_recipient_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let only = match b.str("Trustee") {
        Some(u) => Some(trustee_target(ctx, &snap, u)?),
        None => None,
    };
    let targets: Vec<Target> = match b.str("Identity") {
        Some(i) => vec![holder(ctx, &snap, i)?],
        None => snap
            .accounts()
            .map(|a| Target::Account(a.id))
            .chain(snap.groups().map(|g| Target::Group(g.id)))
            .collect(),
    };
    let rights = b.list("AccessRights");
    let mut rows = Vec::new();
    if rights.is_empty() || rights.iter().any(|r| r.eq_ignore_ascii_case("SendAs")) {
        for t in targets {
            let Some(f) = snap.facts(t) else { continue };
            let identity = ctx.env.identity(&f.name);
            if only.is_none() && matches!(t, Target::Account(_)) {
                rows.push(recipient_perm_obj(
                    identity.clone(),
                    "NT AUTHORITY\\SELF".into(),
                ));
            }
            for h in send_as_holders(&snap, t)
                .into_iter()
                .filter(|h| only.is_none_or(|o| o == *h))
            {
                rows.push(recipient_perm_obj(
                    identity.clone(),
                    account_label(ctx, &snap, h),
                ));
            }
        }
    }
    let size = result_size(&b, 1000);
    let rows = limit(ctx, rows, size);
    Ok(Out::table(rows, RECIPIENT_PERM_VIEW))
}

// ------------------------------------------------------------------------------------------ folder permissions

const INDIVIDUAL: [(&str, u32); 10] = [
    ("ReadItems", folder_rights::READ_ANY),
    ("CreateItems", folder_rights::CREATE),
    ("EditOwnedItems", folder_rights::EDIT_OWNED),
    ("DeleteOwnedItems", folder_rights::DELETE_OWNED),
    ("EditAllItems", folder_rights::EDIT_ANY),
    ("DeleteAllItems", folder_rights::DELETE_ANY),
    ("CreateSubfolders", folder_rights::CREATE_SUBFOLDER),
    ("FolderOwner", folder_rights::OWNER),
    ("FolderContact", folder_rights::CONTACT),
    ("FolderVisible", folder_rights::VISIBLE),
];

const ROLE_NAMES: [(&str, u32); 11] = [
    ("Owner", folder_rights::ROLE_OWNER),
    ("PublishingEditor", folder_rights::ROLE_PUBLISHING_EDITOR),
    ("Editor", folder_rights::ROLE_EDITOR),
    ("PublishingAuthor", folder_rights::ROLE_PUBLISHING_AUTHOR),
    ("Author", folder_rights::ROLE_AUTHOR),
    ("NonEditingAuthor", folder_rights::ROLE_NONEDITING_AUTHOR),
    ("Reviewer", folder_rights::ROLE_REVIEWER),
    ("Contributor", folder_rights::ROLE_CONTRIBUTOR),
    ("None", folder_rights::ROLE_NONE),
    ("AvailabilityOnly", folder_rights::ROLE_AVAILABILITY_ONLY),
    ("LimitedDetails", folder_rights::ROLE_LIMITED_DETAILS),
];

/// `{Editor}` when the rights are a role, else the individual rights.
pub(crate) fn rights_cell(r: u32) -> Cell {
    if r == 0 {
        return Cell::multi(["None"]);
    }
    if let Some((n, _)) = ROLE_NAMES.iter().find(|(_, v)| *v == r) {
        return Cell::multi([*n]);
    }
    Cell::multi(
        INDIVIDUAL
            .iter()
            .filter(|(_, b)| r & b != 0)
            .map(|(n, _)| *n),
    )
}

/// Parses `-AccessRights`: roles and individual rights, combined.
pub(crate) fn parse_rights(list: &[String]) -> Result<u32, Error> {
    let mut bits = 0;
    for n in list {
        let name = n.trim();
        if let Ok(number) = name.parse::<u32>()
            && (number == 0 || INDIVIDUAL.iter().chain(&ROLE_NAMES).any(|(_, v)| *v == number))
        {
            bits |= number;
        } else if let Some((_, v)) = INDIVIDUAL
            .iter()
            .find(|(r, _)| r.eq_ignore_ascii_case(name))
        {
            bits |= v;
        } else if let Some((_, v)) = ROLE_NAMES
            .iter()
            .find(|(r, _)| r.eq_ignore_ascii_case(name))
        {
            bits |= v;
        } else {
            return Err(Error::new(format!(
                "Cannot process argument transformation on parameter 'AccessRights'. Cannot convert value \"{name}\" to type \"Microsoft.Exchange.Management.StoreTasks.MailboxFolderAccessRight[]\". Error: \"Cannot convert value \"{name}\" to type \"Microsoft.Exchange.Management.StoreTasks.MailboxFolderAccessRight\". Error: \"Requested value '{name}' was not found.\"\""
            )));
        }
    }
    Ok(bits)
}

struct Located {
    mailbox: i64,
    folder: Folder,
    identity: String,
}

async fn locate(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<Located, Error> {
    let (mb, path) = ident
        .split_once(":\\")
        .or_else(|| ident.split_once(':'))
        .unwrap_or((ident, ""));
    let id = mailbox_of(ctx, snap, mb)?;
    let all = ctx.store.folders(id).await?;
    let mut cur = ctx
        .store
        .folder_by_role(id, FolderRole::MsgFolderRoot)
        .await?;
    for seg in path.split(['\\', '/']).filter(|s| !s.is_empty()) {
        cur = all
            .iter()
            .find(|f| f.parent_id == Some(cur.id) && f.display_name.eq_ignore_ascii_case(seg))
            .cloned()
            .ok_or_else(|| {
                Error::new(format!(
                    "The operation couldn't be performed because '{ident}' couldn't be found."
                ))
            })?;
    }
    let name = snap
        .account(id)
        .map(|a| a.name().to_owned())
        .unwrap_or_default();
    Ok(Located {
        mailbox: id,
        identity: format!("{}:\\{}", ctx.env.identity(&name), path.trim_matches('\\')),
        folder: cur,
    })
}

pub(crate) fn display_of(snap: &Snapshot, t: Trustee) -> String {
    match t {
        Trustee::Account(id) => snap
            .account(id)
            .map(|a| a.display_name.clone())
            .unwrap_or_default(),
        Trustee::Group(id) => snap
            .group(id)
            .map(|g| g.display_name.clone())
            .unwrap_or_default(),
        Trustee::Contact(id) => snap.contact(id).map(|c| c.display_name.clone()).unwrap_or_default(),
        Trustee::Default => "Default".into(),
        Trustee::Anonymous => "Anonymous".into(),
    }
}

/// The user of a folder permission: `Default`, `Anonymous`, a mailbox or a security group.
fn folder_user(ctx: &Ctx<'_>, snap: &Snapshot, s: &str) -> Option<Trustee> {
    match s.trim().to_ascii_lowercase().as_str() {
        "default" => return Some(Trustee::Default),
        "anonymous" => return Some(Trustee::Anonymous),
        _ => {}
    }
    lookup::find_one(
        ctx,
        snap,
        s,
        Scope::Principal,
        Miss::Recipient,
        Many::Recipients,
    )
    .ok()
    .and_then(lookup::trustee_of)
}

fn folder_obj(loc: &Located, snap: &Snapshot, t: Trustee, rights: u32) -> Obj {
    Obj::new()
        .with("Identity", Cell::text(&loc.identity))
        .with("FolderName", Cell::text(&loc.folder.display_name))
        .with("User", Cell::text(display_of(snap, t)))
        .with("AccessRights", rights_cell(rights))
}

pub(crate) async fn add_folder_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let loc = locate(ctx, &snap, b.str("Identity").unwrap_or_default()).await?;
    let user_text = b.str("User").unwrap_or_default();
    let user = folder_user(ctx, &snap, user_text)
        .ok_or_else(|| Error::new(format!("The user \"{user_text}\" is either not valid SMTP address, or there is no matching information.")))?;
    let rights = parse_rights(&b.list("AccessRights"))?;
    let acl = ctx.store.folder_acl(loc.folder.id).await?;
    if acl.iter().any(|a| a.trustee == user) {
        return Err(Error::new(format!(
            "An existing permission entry was found for user: {}.",
            display_of(&snap, user)
        )));
    }
    ctx.store
        .set_folder_ace(loc.folder.id, user, rights)
        .await?;
    Ok(Out::table(
        vec![folder_obj(&loc, &snap, user, rights)],
        FOLDER_PERM_VIEW,
    ))
}

pub(crate) async fn set_folder_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let loc = locate(ctx, &snap, b.str("Identity").unwrap_or_default()).await?;
    let user_text = b.str("User").unwrap_or_default();
    let rights = parse_rights(&b.list("AccessRights"))?;
    let (user, exists) = existing_entry(ctx, &snap, &loc, user_text).await?;
    let _ = exists;
    ctx.store
        .set_folder_ace(loc.folder.id, user, rights)
        .await?;
    Ok(Out::none())
}

/// The entry of a user, or the "no existing permission entry" error.
async fn existing_entry(
    ctx: &Ctx<'_>,
    snap: &Snapshot,
    loc: &Located,
    user_text: &str,
) -> Result<(Trustee, u32), Error> {
    let acl = ctx.store.folder_acl(loc.folder.id).await?;
    let user = folder_user(ctx, snap, user_text);
    match user {
        Some(t @ (Trustee::Default | Trustee::Anonymous)) => Ok((
            t,
            acl.iter().find(|a| a.trustee == t).map_or(0, |a| a.rights),
        )),
        Some(t) => match acl.iter().find(|a| a.trustee == t) {
            Some(a) => Ok((t, a.rights)),
            None => Err(Error::new(format!(
                "There is no existing permission entry found for user: {}.",
                display_of(snap, t)
            ))),
        },
        None => Err(Error::new(format!(
            "There is no existing permission entry found for user: {user_text}."
        ))),
    }
}

pub(crate) async fn remove_folder_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let loc = locate(ctx, &snap, b.str("Identity").unwrap_or_default()).await?;
    let (user, _) = existing_entry(ctx, &snap, &loc, b.str("User").unwrap_or_default()).await?;
    ctx.store.remove_folder_ace(loc.folder.id, user).await?;
    Ok(Out::none())
}

pub(crate) async fn get_folder_permission(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let loc = locate(ctx, &snap, b.str("Identity").unwrap_or_default()).await?;
    let acl = ctx.store.folder_acl(loc.folder.id).await?;
    if let Some(u) = b.str("User") {
        let (user, rights) = existing_entry(ctx, &snap, &loc, u).await?;
        let rights = effective_default(&loc, user, rights, &acl);
        return Ok(Out::table(
            vec![folder_obj(&loc, &snap, user, rights)],
            FOLDER_PERM_VIEW,
        ));
    }
    let mut rows = Vec::new();
    for t in [Trustee::Default, Trustee::Anonymous] {
        let r = acl.iter().find(|a| a.trustee == t).map_or(0, |a| a.rights);
        rows.push(folder_obj(
            &loc,
            &snap,
            t,
            effective_default(&loc, t, r, &acl),
        ));
    }
    for a in acl
        .iter()
        .filter(|a| !matches!(a.trustee, Trustee::Default | Trustee::Anonymous))
    {
        rows.push(folder_obj(&loc, &snap, a.trustee, a.rights));
    }
    let _ = loc.mailbox;
    Ok(Out::table(rows, FOLDER_PERM_VIEW))
}

/// A Calendar without a `Default` entry shows free/busy to everybody.
// The default permission of the Calendar folder is AvailabilityOnly.
fn effective_default(loc: &Located, t: Trustee, stored: u32, acl: &[ex_store::FolderAce]) -> u32 {
    if t == Trustee::Default
        && loc.folder.role() == Some(FolderRole::Calendar)
        && !acl.iter().any(|a| a.trustee == Trustee::Default)
    {
        folder_rights::ROLE_AVAILABILITY_ONLY
    } else {
        stored
    }
}
