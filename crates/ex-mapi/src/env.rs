//! The environment ROP handlers and property views work in: who the mailbox is, the store, the folder
//! index and the named property map. Cheap to clone (everything heavy is behind an `Arc`).

use crate::ids::{MailboxIdentity, StoreId, fid_for_folder_row, mid_for_item_row};
use crate::named::NamedMap;
use ex_http::AppState;
use ex_store::{Folder, FolderRole, Store};
use std::collections::HashMap;
use std::sync::Arc;

/// PidTagCreatorEntryId / PidTagCreatorName (property ids): computed from the creator the store recorded.
pub const CREATOR_ENTRY_ID: u16 = 0x3FF9;
pub const CREATOR_NAME: u16 = 0x3FF8;

/// All folders of the mailbox including the internal ones only MAPI lists.
#[derive(Debug, Default)]
pub struct Folders {
    pub by_id: HashMap<i64, Folder>,
    roles: HashMap<FolderRole, i64>,
    specials: HashMap<String, i64>,
    /// The criteria of the search folders (the QueryCriteria / ScopeFolders / SearchState columns).
    searches: HashMap<i64, ex_store::SearchCriteria>,
}

impl Folders {
    pub async fn load(store: &Store, account_id: i64) -> Result<Self, ex_store::Error> {
        // Accounts created before the internal folders existed get them now (idempotent).
        store.ensure_special_folders(account_id).await?;
        // ActiveSync list it from then on (Store::reveal_logon_folders). The Sync Issues tree is not here: Exchange never creates
        // it (`DefaultFoldersCatalog`: FolderNoCreator); Outlook creates the folders and records them in 0x36D8.
        store.reveal_logon_folders(account_id).await?;
        let all = store.folders_all(account_id).await?;
        let mut f = Folders::default();
        for folder in all {
            if let Some(r) = folder.role() {
                f.roles.insert(r, folder.id);
            }
            if let Some(s) = folder.special.as_ref().filter(|_| !folder.is_search()) {
                f.specials.insert(s.clone(), folder.id);
            }
            f.by_id.insert(folder.id, folder);
        }
        for c in store.search_folders(account_id).await? {
            f.searches.insert(c.folder_id, c);
        }
        Ok(f)
    }

    pub fn role(&self, r: FolderRole) -> Option<i64> {
        self.roles.get(&r).copied()
    }

    pub fn special(&self, key: &str) -> Option<i64> {
        self.specials.get(key).copied()
    }

    pub fn get(&self, id: i64) -> Option<&Folder> {
        self.by_id.get(&id)
    }

    /// All search folders' criteria.
    pub fn searches(&self) -> impl Iterator<Item = &ex_store::SearchCriteria> {
        self.searches.values()
    }

    /// The search criteria when the folder is a search folder.
    pub fn search(&self, id: i64) -> Option<&ex_store::SearchCriteria> {
        self.searches.get(&id)
    }

    /// Folders MAPI shows: everything the user has not hidden, plus the internal ones.
    pub fn visible(&self, f: &Folder) -> bool {
        f.visible_to_mapi()
    }

    /// Visible children of a folder, ordered by id (creation order).
    pub fn children(&self, parent: i64) -> Vec<&Folder> {
        let mut v: Vec<&Folder> = self.by_id.values().filter(|f| f.parent_id == Some(parent) && self.visible(f)).collect();
        v.sort_by_key(|f| f.id);
        v
    }

    pub fn has_children(&self, parent: i64) -> bool {
        self.by_id.values().any(|f| f.parent_id == Some(parent) && self.visible(f))
    }

    /// The folder and all its descendants (visible or not), for recursive operations.
    pub fn subtree(&self, root: i64) -> Vec<i64> {
        let mut out = vec![root];
        let mut i = 0;
        while i < out.len() {
            let p = out[i];
            out.extend(self.by_id.values().filter(|f| f.parent_id == Some(p)).map(|f| f.id));
            i += 1;
            if out.len() > 100_000 {
                break;
            }
        }
        out
    }

    /// Distance from the root folder (the root itself is 0).
    pub fn depth(&self, id: i64) -> usize {
        let mut d = 0;
        let mut cur = self.get(id).and_then(|f| f.parent_id);
        while let Some(p) = cur {
            d += 1;
            if d > 64 {
                break;
            }
            cur = self.get(p).and_then(|f| f.parent_id);
        }
        d
    }

    pub fn is_descendant_of(&self, id: i64, ancestor: i64) -> bool {
        let mut cur = self.get(id).and_then(|f| f.parent_id);
        let mut n = 0;
        while let Some(p) = cur {
            if p == ancestor {
                return true;
            }
            n += 1;
            if n > 64 {
                break;
            }
            cur = self.get(p).and_then(|f| f.parent_id);
        }
        false
    }

    /// The 13 FIDs of the RopLogon response, in wire order: Root, Deferred Action, Spooler Queue, IPM subtree,
    /// Inbox, Outbox, Sent Items, Deleted Items, Common Views, Schedule, Search, Views, Shortcuts.
    pub fn logon_folder_ids(&self) -> Option<[StoreId; 13]> {
        let r = |role| self.role(role).map(fid_for_folder_row);
        let s = |key| self.special(key).map(fid_for_folder_row);
        Some([
            r(FolderRole::Root)?,
            s("deferredaction")?,
            s("spoolerqueue")?,
            r(FolderRole::MsgFolderRoot)?,
            r(FolderRole::Inbox)?,
            r(FolderRole::Outbox)?,
            r(FolderRole::SentItems)?,
            r(FolderRole::DeletedItems)?,
            s("commonviews")?,
            s("schedule")?,
            s("finder")?,
            s("views")?,
            s("shortcuts")?,
        ])
    }
}

#[derive(Clone)]
pub struct Env {
    pub state: AppState,
    pub identity: Arc<MailboxIdentity>,
    pub named: Arc<NamedMap>,
    pub folders: Arc<Folders>,
    pub cpid: u32,
    /// What the logged-on user may do in this mailbox.
    pub access: Arc<crate::rights::Access>,
    /// The logon is a public folder logon: the read state of an item is per user.
    pub public: bool,
}

impl Env {
    /// MAPI rights (`frights*`) of the logged-on user on a folder of this mailbox.
    pub fn folder_rights(&self, folder: i64) -> u32 {
        let role = self.folders.get(folder).and_then(|f| f.role());
        self.access.rights(folder, role)
    }

    /// Does the user hold the security descriptor rights
    /// `requested` (all of them, or any) on the folder? Owners and FullAccess users hold every right.
    pub fn folder_allows(&self, folder: i64, requested: u32, all: bool) -> bool {
        self.access.full || crate::rights::holds(crate::rights::folder_sd(self.folder_rights(folder)), requested, all)
    }

    /// Did the logged-on user create this message?
    pub async fn is_creator(&self, item: i64) -> bool {
        if self.access.full {
            return false;
        }
        self.state.store.item_creator(self.account(), item).await.ok().flatten() == Some(self.access.user)
    }

    /// The same for a message of the folder; `creator` says whether
    /// the user created the message.
    pub fn message_allows(&self, folder: i64, creator: bool, requested: u32, all: bool) -> bool {
        self.access.full || crate::rights::message_allowed(self.folder_rights(folder), creator, requested, all)
    }

    /// In a public folder every user has their own read state
    /// (the item's own flag is not used). Replaces the SEEN flag of `item` by the logged-on user's state.
    pub async fn apply_read_state(&self, item: &mut ex_store::Item) {
        if self.public && let Ok(read) = self.store().public_item_read(self.access.user, item.id).await {
            item.flags = if read { item.flags.with(ex_store::Flags::SEEN) } else { item.flags.without(ex_store::Flags::SEEN) };
        }
    }

    pub fn store(&self) -> &Store {
        &self.state.store
    }

    pub fn account(&self) -> i64 {
        self.identity.account_id
    }

    pub fn fid(&self, folder_row: i64) -> StoreId {
        fid_for_folder_row(folder_row)
    }

    /// The folder a FID from a client names: a row-derived id, or the id the client gave a folder it created
    /// (its reserved range; the folder's SourceKey, see `ids::client_alias`).
    pub async fn folder_row(&self, id: StoreId) -> Option<i64> {
        if let Some(row) = crate::ids::folder_from_fid(id) {
            return Some(row);
        }
        let key = crate::ids::client_source_key(&self.identity.repl_guid, id)?;
        self.store().folder_by_source_key(self.account(), &key).await.ok().flatten()
    }

    /// The MID a client knows a message by: the id it gave a message it imported (see `ids::client_alias`), else the
    /// row-derived one.
    pub async fn item_mid(&self, row: i64) -> StoreId {
        let key = self.store().item_ics(self.account(), row).await.ok().and_then(|i| i.meta.src_key);
        crate::ids::client_alias(&self.identity.repl_guid, key.as_deref()).unwrap_or_else(|| crate::ids::mid_for_item_row(row))
    }

    /// The message a MID from a client names (row-derived, or a client-created message's own id; see `folder_row`).
    pub async fn item_row(&self, id: StoreId) -> Option<i64> {
        if let Some(row) = crate::ids::item_from_mid(id) {
            return Some(row);
        }
        let key = crate::ids::client_source_key(&self.identity.repl_guid, id)?;
        self.store().item_by_source_key(self.account(), &key).await.ok().flatten()
    }

    pub fn folder_entry_id(&self, folder_row: i64) -> Vec<u8> {
        self.identity.folder_entry_id(fid_for_folder_row(folder_row))
    }

    pub fn message_entry_id(&self, folder_row: i64, item_row: i64) -> Vec<u8> {
        self.identity.message_entry_id(fid_for_folder_row(folder_row), mid_for_item_row(item_row))
    }

    /// EntryID of a well-known folder by role.
    pub fn role_entry_id(&self, role: FolderRole) -> Option<Vec<u8>> {
        self.folders.role(role).map(|id| self.folder_entry_id(id))
    }

    pub fn special_entry_id(&self, key: &str) -> Option<Vec<u8>> {
        self.folders.special(key).map(|id| self.folder_entry_id(id))
    }

    /// The account record of the mailbox owner.
    pub async fn account_record(&self) -> Option<ex_store::Account> {
        self.store().account(self.account()).await.ok()
    }
}
