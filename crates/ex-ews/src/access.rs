//! Delegate and shared mailbox access.
//!
//! A mailbox owner and a FullAccess holder have every right; others get what the folder ACL grants
//! (`ex_directory::Snapshot::folder_access`).

use crate::{
    Ctx,
    error::{EwsError, R},
    ids::IdCtx,
};
use ex_directory::{Directory, Recipient, Snapshot};
use ex_store::{Account, AccountKind, Folder, folder_rights as fr};
use std::sync::Arc;
use uuid::Uuid;

/// One cached directory per store (keyed by data directory), shared by every request.
pub fn directory_for(state: &ex_http::AppState) -> Directory {
    ex_http::directory(state)
}

fn dir_err(e: ex_directory::Error) -> EwsError {
    tracing::error!(error = %e, "directory error in EWS");
    EwsError::new("ErrorInternalServerError")
}

/// What a folder operation needs (Exchange `FolderSecurity.ExchangeFolderRights`).
pub mod need {
    use ex_store::folder_rights as fr;
    /// Open a folder, view the hierarchy (`FolderOpen`: ViewItem).
    pub const VISIBLE: u32 = fr::VISIBLE;
    /// List and read items (`ReadBody | ReadProperty`).
    pub const READ: u32 = fr::READ_ANY;
    /// Create items (`WriteBody`).
    pub const CREATE: u32 = fr::CREATE;
    /// Modify any item.
    pub const EDIT: u32 = fr::EDIT_ANY;
    /// Delete any item.
    pub const DELETE: u32 = fr::DELETE_ANY;
    /// Create child folders (`AppendMsg`).
    pub const SUBFOLDER: u32 = fr::CREATE_SUBFOLDER;
    /// Rename, move, delete the folder, change its permissions (`Delete`, `WriteProperty` on the folder).
    pub const OWNER: u32 = fr::OWNER;
}

impl Ctx {
    pub async fn snapshot(&self) -> R<Arc<Snapshot>> {
        self.dir.snapshot().await.map_err(dir_err)
    }

    /// The request as seen from another mailbox: ids, folders and items resolve there, the caller stays.
    pub fn at(&self, target: Account) -> Ctx {
        if target.id == self.acct.id {
            return self.clone();
        }
        Ctx {
            state: self.state.clone(),
            caller: self.caller.clone(),
            ids: IdCtx { guid: ex_core::ids::mailbox_guid(&target.primary_address), address: target.primary_address.clone(), smtp_based: self.ids.smtp_based },
            acct: target,
            ver: self.ver,
            dir: self.dir.clone(),
            owa: self.owa,
            tz: self.tz.clone(),
            culture: self.culture.clone(),
        }
    }

    /// The request as seen from the caller's own In-Place Archive: the archive is the mailbox and, being the owner's, the
    /// "caller" too (every right is the owner's). Ids carry the archive GUID (`MailboxId(archiveGuid, isArchive)`).
    pub fn at_archive(&self, archive: Account) -> Ctx {
        let mut c = self.at(archive.clone());
        c.caller = archive;
        c
    }

    /// Is the caller this archive's session (see [`Ctx::at_archive`])?
    pub(crate) fn caller_is_archive(&self) -> bool {
        ex_core::ids::archive_guid_of_address(&self.caller.primary_address).is_some()
    }

    /// The request as seen from the public folder mailbox (its ids use the fixed public folder GUID).
    pub fn at_public(&self, target: Account) -> Ctx {
        let mut c = self.at(target);
        c.ids.guid = crate::ids::public_guid();
        c
    }

    /// The caller's own mailbox.
    pub fn is_own(&self) -> bool {
        self.caller.id == self.acct.id
    }

    /// The context of the caller's own mailbox (for operations that act for the caller, e.g. Sent Items).
    pub fn own(&self) -> Ctx {
        self.at(self.caller.clone())
    }
}

/// `ErrorNonExistentMailbox` texts (`CoreResources`).
pub(crate) fn no_mailbox_smtp(address: &str) -> EwsError {
    // Lab: `<MessageXml><Value Name="SmtpAddress">address</Value></MessageXml>`.
    let mut e = EwsError::msg("ErrorNonExistentMailbox", "The SMTP address has no mailbox associated with it.");
    let mut o = crate::xml::Out::new();
    o.el_attrs("t:Value", &[("Name", "SmtpAddress")], address.trim());
    e.message_xml = Some(o.finish());
    e
}
fn no_mailbox_guid() -> EwsError {
    EwsError::msg("ErrorNonExistentMailbox", "No mailbox with such guid.")
}

/// The mailbox an SMTP address belongs to (any address of it). Groups, contacts and public folders have no
/// mailbox.
pub async fn mailbox_by_address(ctx: &Ctx, address: &str) -> R<Ctx> {
    let snap = ctx.snapshot().await?;
    match snap.resolve(address.trim()) {
        Some(Recipient::Mailbox(a)) if a.kind != AccountKind::Public => {
            if a.id == ctx.acct.id {
                return Ok(ctx.clone());
            }
            let acct = ctx.store().account(a.id).await.map_err(|_| no_mailbox_smtp(address))?;
            Ok(ctx.at(acct))
        }
        _ => Err(no_mailbox_smtp(address)),
    }
}

/// The mailbox with this GUID (ids embed it).
pub async fn mailbox_by_guid(ctx: &Ctx, guid: &Uuid) -> R<Ctx> {
    if *guid == ctx.acct_guid() {
        return Ok(ctx.clone());
    }
    // An item or folder id of the caller's In-Place Archive: only the owner's session resolves it.
    let owner = owner_ctx(ctx).await?;
    if let Ok(Some(link)) = ctx.store().archive_by_guid(*guid).await
        && link.primary_id == owner.caller.id
    {
        let a = ctx.store().account(link.archive_id).await.map_err(|_| no_mailbox_guid())?;
        return Ok(owner.at_archive(a));
    }
    if ctx.caller_is_archive() {
        // From the archive back to the owner's mailbox.
        if *guid == owner.acct_guid() {
            return Ok(owner);
        }
        return mailbox_by_guid_in(&owner, guid).await;
    }
    mailbox_by_guid_in(ctx, guid).await
}

/// The context of the real caller: the owner when the session is the owner's archive.
pub(crate) async fn owner_session(ctx: &Ctx) -> R<Ctx> {
    owner_ctx(ctx).await
}

async fn owner_ctx(ctx: &Ctx) -> R<Ctx> {
    if !ctx.caller_is_archive() {
        return Ok(ctx.clone());
    }
    let link = ctx.store().archive_owner(ctx.caller.id).await.ok().flatten().ok_or_else(no_mailbox_guid)?;
    let primary = ctx.store().account(link.primary_id).await.map_err(|_| no_mailbox_guid())?;
    let mut c = ctx.at(primary.clone());
    c.caller = primary;
    Ok(c)
}

async fn mailbox_by_guid_in(ctx: &Ctx, guid: &Uuid) -> R<Ctx> {
    if *guid == ctx.acct_guid() {
        return Ok(ctx.clone());
    }
    if *guid == crate::ids::public_guid() {
        let id = ctx.store().public_account_id().await.ok().flatten().ok_or_else(|| EwsError::new("ErrorNoPublicFolderReplicaAvailable"))?;
        return Ok(ctx.at_public(ctx.store().account(id).await.map_err(|_| no_mailbox_guid())?));
    }
    let snap = ctx.snapshot().await?;
    let found = snap.accounts().find(|a| a.kind != AccountKind::Public && ex_core::ids::mailbox_guid(&a.address) == *guid).map(|a| a.id);
    match found {
        Some(id) => Ok(ctx.at(ctx.store().account(id).await.map_err(|_| no_mailbox_guid())?)),
        None => Err(no_mailbox_guid()),
    }
}

impl Ctx {
    fn acct_guid(&self) -> Uuid {
        self.ids.guid
    }
}

/// Effective rights (folder-right bits) of the caller on `folder` of the mailbox `ctx` is at.
pub async fn folder_rights(ctx: &Ctx, folder: &Folder) -> R<u32> {
    if ctx.is_own() {
        return Ok(fr::ALL);
    }
    let snap = ctx.snapshot().await?;
    Ok(snap.folder_access(Some(ctx.caller.id), ctx.acct.id, folder.id, folder.role()).rights)
}

/// Fails with `ErrorAccessDenied` unless the caller has every bit of `bits` on the folder.
pub async fn require(ctx: &Ctx, folder: &Folder, bits: u32) -> R<()> {
    if ctx.is_own() {
        return Ok(());
    }
    if folder_rights(ctx, folder).await? & bits == bits { Ok(()) } else { Err(EwsError::new("ErrorAccessDenied")) }
}

/// True for the mailbox owner and FullAccess holders (every folder, hidden hierarchy included).
pub async fn full_access(ctx: &Ctx) -> R<bool> {
    if ctx.is_own() {
        return Ok(true);
    }
    let snap = ctx.snapshot().await?;
    let a = snap.mailbox_access(ctx.caller.id, ctx.acct.id);
    Ok(a.owner || a.full_access)
}

/// Exchange `EffectiveRightsProperty`: the MAPI access bits come from the folder rights
/// (`MapiFolder.CalculateSecurityRelatedProperty`).
pub struct Effective {
    pub create_associated: bool,
    pub create_contents: bool,
    pub create_hierarchy: bool,
    pub delete: bool,
    pub modify: bool,
    pub read: bool,
}

pub fn effective(rights: u32) -> Effective {
    let has = |b: u32| rights & b != 0;
    Effective {
        read: has(fr::READ_ANY),
        modify: has(fr::OWNER),
        delete: has(fr::OWNER),
        create_hierarchy: has(fr::CREATE_SUBFOLDER),
        create_contents: has(fr::CREATE),
        create_associated: has(fr::CREATE) && has(fr::OWNER),
    }
}

/// `ViewPrivateItems` of the caller for the mailbox: owner and FullAccess yes, delegates by their setting.
pub async fn view_private_items(ctx: &Ctx) -> R<bool> {
    if full_access(ctx).await? {
        return Ok(true);
    }
    Ok(crate::ops::delegate::delegate_settings(ctx, ctx.caller.id).await?.view_private)
}
