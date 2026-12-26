//! Folder and message rights of a logon.
//!
//! Exchange evaluates a Windows security descriptor per folder (`AccessCheckState`, `FolderSecurity`): rights
//! come from the logon itself (the mailbox owner, or a FullAccess delegate, holds every right) or from the folder's
//! ACL. The ACL's MAPI rights (`ExchangeFolderRights`) are translated into security descriptor rights
//! (`ExchangeSecurityDescriptorFolderRights`), the operation asks for some of those, and the result is "all of
//! them" or "any of them" depending on the call. This module ports that translation and the check itself; the
//! ACL entries and group membership come from `ex-directory`.

use ex_directory::Snapshot;
use ex_store::{FolderRole, folder_rights as fr};
use std::sync::Arc;

/// `ExchangeSecurityDescriptorFolderRights` (the bits an operation asks for).
pub mod sd {
    pub const READ_BODY: u32 = 0x1;
    pub const WRITE_BODY: u32 = 0x2;
    pub const APPEND_MSG: u32 = 0x4;
    pub const READ_PROPERTY: u32 = 0x8;
    pub const WRITE_PROPERTY: u32 = 0x10;
    pub const EXECUTE: u32 = 0x20;
    pub const READ_ATTRIBUTES: u32 = 0x80;
    pub const WRITE_ATTRIBUTES: u32 = 0x100;
    pub const WRITE_OWN_PROPERTY: u32 = 0x200;
    pub const DELETE_OWN_ITEM: u32 = 0x400;
    pub const VIEW_ITEM: u32 = 0x800;
    pub const OWNER: u32 = 0x4000;
    pub const CONTACT: u32 = 0x8000;
    pub const DELETE: u32 = 0x10000;
    pub const READ_CONTROL: u32 = 0x20000;
    pub const WRITE_SD: u32 = 0x40000;
    pub const WRITE_OWNER: u32 = 0x80000;
    pub const SYNCHRONIZE: u32 = 0x100000;
    pub const GENERIC_READ: u32 = READ_BODY | READ_PROPERTY | READ_ATTRIBUTES | VIEW_ITEM | READ_CONTROL | SYNCHRONIZE;
    /// `FolderOwner`.
    pub const FOLDER_OWNER: u32 = 0xD4110;
    /// `WriteAnyAccess`.
    pub const WRITE_ANY: u32 = 0xC0116;
}

/// What the folder's own ACEs grant.
pub fn folder_sd(r: u32) -> u32 {
    let mut s = 0;
    if r & fr::CREATE_SUBFOLDER != 0 {
        s |= sd::APPEND_MSG;
    }
    if r & fr::OWNER != 0 {
        s |= sd::FOLDER_OWNER;
    }
    if r & fr::CONTACT != 0 {
        s |= sd::CONTACT;
    }
    if r & fr::CREATE != 0 {
        s |= sd::WRITE_BODY;
    }
    if r & fr::VISIBLE != 0 {
        s |= sd::GENERIC_READ | sd::EXECUTE;
    }
    if r & (fr::READ_ANY | fr::OWNER) != 0 {
        s |= sd::VIEW_ITEM;
    }
    s
}

/// What the ACEs grant on a message (message target). The "owned" rights apply to the creator of the message
/// only. Exchange does not derive them from the "any" rights here: the ACL writers store DeleteOwned with DeleteAny
/// and EditOwned with EditAny (`AclModifyTable.FixRightsIfNeeded`, see [`any_implies_owned`]).
pub fn message_sd(r: u32, owner: bool) -> u32 {
    let mut s = 0;
    if r & fr::EDIT_ANY != 0 {
        s |= sd::WRITE_ANY | sd::READ_CONTROL | sd::SYNCHRONIZE;
    }
    if r & fr::DELETE_ANY != 0 {
        s |= sd::DELETE;
    }
    if r & fr::EDIT_OWNED != 0 && owner {
        s |= sd::WRITE_OWN_PROPERTY;
    }
    if r & fr::DELETE_OWNED != 0 && owner {
        s |= sd::DELETE_OWN_ITEM;
    }
    if r & fr::READ_ANY != 0 {
        s |= sd::READ_BODY | sd::READ_PROPERTY | sd::EXECUTE | sd::READ_ATTRIBUTES | sd::READ_CONTROL | sd::SYNCHRONIZE | sd::VIEW_ITEM;
    }
    s
}

/// Entries written by the
/// ACL writers carry this already; this covers the rows stored before the rule was applied.
pub fn any_implies_owned(mut rights: u32) -> u32 {
    if rights & fr::DELETE_ANY != 0 {
        rights |= fr::DELETE_OWNED;
    }
    if rights & fr::EDIT_ANY != 0 {
        rights |= fr::EDIT_OWNED;
    }
    if rights & (fr::READ_ANY | fr::OWNER) != 0 {
        rights |= fr::VISIBLE;
    }
    rights
}

pub fn mapi_folder_access(rights: u32) -> i32 {
    let mut a = 0;
    if rights & fr::READ_ANY != 0 {
        a |= 0x2; // MAPI_ACCESS_READ
    }
    if rights & fr::OWNER != 0 {
        a |= 0x1 | 0x4; // MODIFY | DELETE
    }
    if rights & fr::CREATE_SUBFOLDER != 0 {
        a |= 0x8; // CREATE_HIERARCHY
    }
    if rights & fr::CREATE != 0 {
        a |= 0x10; // CREATE_CONTENTS
        if rights & fr::OWNER != 0 {
            a |= 0x20; // CREATE_ASSOCIATED
        }
    }
    a
}

/// All (or, with `all == false`, any) of `requested` must be held.
pub fn holds(current: u32, requested: u32, all: bool) -> bool {
    let got = current & requested;
    if got == requested { true } else if got != 0 { !all } else { false }
}

/// A creator asking to delete or write is held to the "own"
/// rights instead, and may always read what they created.
pub fn message_allowed(rights: u32, owner: bool, mut requested: u32, all: bool) -> bool {
    if owner {
        if requested & sd::DELETE != 0 {
            requested = requested & !sd::DELETE | sd::DELETE_OWN_ITEM;
        }
        if requested & sd::WRITE_ANY != 0 {
            requested = requested & !sd::WRITE_ANY | sd::WRITE_OWN_PROPERTY;
        }
        requested &= !sd::READ_PROPERTY;
        if requested == 0 {
            return true;
        }
    }
    holds(message_sd(rights, owner), requested, all)
}

/// The rights of the user behind a logon, resolved against the directory.
pub struct Access {
    /// The authenticated account.
    pub user: i64,
    /// The mailbox the logon is on.
    pub mailbox: i64,
    /// The user owns the mailbox or has FullAccess to it: every right on every folder (`HasMailboxFullRights`).
    pub full: bool,
    pub send_as: bool,
    pub send_on_behalf: bool,
    /// The user's display name and address book EntryID: stamped on the messages the user creates
    /// (PidTagCreatorName/EntryId) and compared to find out whether they are the creator.
    pub user_name: String,
    pub user_entry_id: Vec<u8>,
    snapshot: Option<Arc<Snapshot>>,
}

impl Access {
    /// The user's own mailbox.
    pub fn owner(user: i64, user_name: String, user_entry_id: Vec<u8>) -> Self {
        Self { user, mailbox: user, full: true, send_as: true, send_on_behalf: true, user_name, user_entry_id, snapshot: None }
    }

    /// The owner's logon on the owner's In-Place Archive mailbox: full rights there, none to send (an archive session lacks
    /// `CanSend`: `SessionCapabilities.ArchiveSessionCapabilities`).
    pub fn archive_owner(user: i64, archive: i64, user_name: String, user_entry_id: Vec<u8>) -> Self {
        Self { user, mailbox: archive, full: true, send_as: false, send_on_behalf: false, user_name, user_entry_id, snapshot: None }
    }

    /// A logon on another mailbox (or the public folder store): rights come from the directory snapshot.
    pub fn delegate(user: i64, mailbox: i64, user_name: String, user_entry_id: Vec<u8>, snapshot: Arc<Snapshot>) -> Self {
        let m = snapshot.mailbox_access(user, mailbox);
        Self {
            user,
            mailbox,
            full: m.owner || m.full_access,
            send_as: m.send_as || m.owner,
            send_on_behalf: m.send_on_behalf || m.send_as || m.owner,
            user_name,
            user_entry_id,
            snapshot: Some(snapshot),
        }
    }

    /// The same logon with the directory's current state: grants and ACLs changed since the logon apply to the
    /// requests that follow. The user's own mailbox never changes.
    pub fn refreshed(&self, snapshot: Arc<Snapshot>) -> Self {
        if self.snapshot.is_none() {
            return Self { user_name: self.user_name.clone(), user_entry_id: self.user_entry_id.clone(), snapshot: None, ..*self };
        }
        Self::delegate(self.user, self.mailbox, self.user_name.clone(), self.user_entry_id.clone(), snapshot)
    }

    /// MAPI rights (`frights*`) on a folder.
    pub fn rights(&self, folder: i64, role: Option<FolderRole>) -> u32 {
        if self.full {
            return fr::ALL;
        }
        match &self.snapshot {
            Some(s) => any_implies_owned(s.folder_access(Some(self.user), self.mailbox, folder, role).rights),
            None => 0,
        }
    }
}
