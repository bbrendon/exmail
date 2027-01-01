//! Folder ROPs (MS-OXCFOLD): open, create, delete, move, copy, empty, tables, message moves and deletes.

use crate::env::Env;
use crate::read_flag;
use crate::ids::StoreId;
use crate::objects::{FolderObj, Obj};
use crate::props::ec;
use crate::rights::sd;
use crate::rop::{EC_ACCESS_DENIED, EC_DUPLICATE_NAME, EC_NO_SUPPORT, EC_NOT_FOUND, EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::ropids as id;
use crate::table::{Source, TableObj};
use crate::wire::{Reader, WireResult, Writer};
use ex_store::{Flags, FolderRole, Item};

/// `ecFolderHasChildren` / `ecFolderHasContents`.
/// `ecBadFolderName`.
const EC_BAD_FOLDER_NAME: u32 = 0x0000_045C;
/// Most message ids a single request may name.
const MAX_IDS: usize = 100_000;

/// TableFlags.NoNotifications (MS-OXCFOLD RopGetContentsTable / RopGetHierarchyTable).
const TABLE_NO_NOTIFICATIONS: u8 = 0x10;
const DEL_MESSAGES: u8 = 0x01;
const DEL_FOLDERS: u8 = 0x04;
/// DELETE_HARD_DELETE (MS-OXCROPS RopDeleteFolder): Exchange `DeleteFolderFlags.HardDelete` -> ForceHardDelete.
const DEL_HARD: u8 = 0x10;

pub(crate) fn read_ids(r: &mut Reader<'_>, n: usize) -> WireResult<Vec<StoreId>> {
    r.check_count(n.min(MAX_IDS + 1), 8)?;
    r.check_count(n, 8)?;
    let mut v = Vec::with_capacity(n.min(MAX_IDS));
    for _ in 0..n {
        v.push(StoreId::read(r)?);
    }
    Ok(v)
}

/// A string that is UTF-16 when the request says so, else an 8-bit string in the client code page.
fn read_text(r: &mut Reader<'_>, unicode: bool, cpid: u32) -> WireResult<String> {
    if unicode { r.utf16z() } else { Ok(crate::props::decode_string8(r.cstr()?, cpid)) }
}

/// Creates a subfolder (in the public folders with the parent's permissions, [`ex_store::Store::create_client_folder`]).
/// A generic folder created through MAPI has no
/// container class (lab: PidTagContainerClass is ecNotFound until a client sets it).
async fn create_in(env: &Env, parent: i64, name: &str, search: bool) -> Result<ex_store::Folder, ex_store::Error> {
    if search {
        return env.store().create_search_folder(env.account(), parent, name).await;
    }
    env.store().create_client_folder(env.account(), parent, name, "", env.access.user).await
}

/// Removes a message the way the ROP asks. A message inside
/// Recoverable Items is destroyed either way (`Store::delete_item`).
pub(crate) async fn remove_message(env: &Env, it: &ex_store::Item, hard: bool) -> Result<(), ex_store::Error> {
    let junk_rule = crate::junk_rule::is_candidate(env, it);
    let res = remove_message_inner(env, it, hard).await;
    if junk_rule && res.is_ok() {
        crate::junk_rule::removed(env, it).await;
    }
    res
}

async fn remove_message_inner(env: &Env, it: &ex_store::Item, hard: bool) -> Result<(), ex_store::Error> {
    if hard && !it.flags.contains(Flags::ASSOCIATED) {
        env.store().purge_item(env.account(), it.id).await
    } else {
        env.store().delete_message(env.account(), it.id).await
    }
}

impl EmsmdbSession {
    /// The folder row an object handle stands for (a folder object, or the logon for the mailbox root).
    pub(crate) fn folder_at(&self, env: &Env, hs: &[u32], idx: u8) -> Option<i64> {
        let h = self.handle_at(hs, idx)?;
        match self.objects.get(&h)? {
            Obj::Folder(f) => Some(f.id),
            Obj::Logon { .. } => env.folders.role(ex_store::FolderRole::Root),
            _ => None,
        }
    }

    pub(crate) async fn dispatch_folder(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        match rop {
            id::OPEN_FOLDER => self.rop_open_folder(env, r, hs, w).await,
            id::CREATE_FOLDER => self.rop_create_folder(env, r, hs, w).await,
            id::DELETE_FOLDER => self.rop_delete_folder(env, r, hs, w).await,
            id::EMPTY_FOLDER | id::HARD_DELETE_MESSAGES_AND_SUBFOLDERS => self.rop_empty_folder(env, rop, r, hs, w).await,
            id::MOVE_FOLDER | id::COPY_FOLDER => self.rop_move_copy_folder(env, rop, r, hs, w).await,
            id::GET_HIERARCHY_TABLE | id::GET_CONTENTS_TABLE => self.rop_get_table(env, rop, r, hs, w).await,
            id::SET_SEARCH_CRITERIA => self.rop_set_search_criteria(env, r, hs, w).await,
            id::GET_SEARCH_CRITERIA => self.rop_get_search_criteria(env, r, hs, w),
            id::GET_RULES_TABLE => self.rop_get_rules_table(env, r, hs, w).await,
            id::MODIFY_RULES => self.rop_modify_rules(env, r, hs, w).await,
            id::GET_PERMISSIONS_TABLE => self.rop_get_permissions_table(env, r, hs, w).await,
            id::MODIFY_PERMISSIONS => self.rop_modify_permissions(env, r, hs, w).await,
            id::DELETE_MESSAGES | id::HARD_DELETE_MESSAGES => self.rop_delete_messages(env, rop, r, hs, w).await,
            id::MOVE_COPY_MESSAGES => self.rop_move_copy_messages(env, r, hs, w).await,
            id::SET_READ_FLAGS => self.rop_set_read_flags(env, r, hs, w).await,
            _ => self.rop_not_supported(rop, r, hs, w),
        }
    }

    async fn rop_open_folder(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let fid = StoreId::read(r)?;
        let _mode = r.u8()?;
        let rop = id::OPEN_FOLDER;
        if self.handle_at(hs, in_idx).is_none() {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        }
        let Some(folder) = env.folder_row(fid).await.filter(|f| env.folders.get(*f).is_some_and(|f| !f.deleted)) else {
            fail(w, rop, out_idx, EC_NOT_FOUND);
            return Ok(());
        };
        if env.folders.role(ex_store::FolderRole::Root) != Some(folder) && !env.folder_allows(folder, sd::VIEW_ITEM, true) {
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        match self.put_output(hs, out_idx, Obj::Folder(FolderObj { id: folder })) {
            Ok(_) => {
                ok(w, rop, out_idx);
                // HasRules, IsGhosted.
                let has_rules = env.store().rules(env.account(), folder).await.is_ok_and(|r| !r.is_empty());
                w.u8(u8::from(has_rules)).u8(0);
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    async fn rop_create_folder(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let folder_type = r.u8()?;
        let unicode = r.u8()? != 0;
        let open_existing = r.u8()? != 0;
        let _reserved = r.u8()?;
        let name = read_text(r, unicode, env.cpid)?;
        let _comment = read_text(r, unicode, env.cpid)?;
        let rop = id::CREATE_FOLDER;
        let Some(parent) = self.folder_at(env, hs, in_idx) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if folder_type != 1 && folder_type != 2 {
            fail(w, rop, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let search = folder_type == 2;
        // An empty display name is ecBadFolderName.
        if name.is_empty() {
            fail(w, rop, out_idx, EC_BAD_FOLDER_NAME);
            return Ok(());
        }
        let name = name.trim().to_owned();
        if name.is_empty() || name.len() > 255 || name.contains(['/', '\\']) {
            fail(w, rop, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        if !env.folder_allows(parent, sd::APPEND_MSG, true) {
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        // A search folder cannot have children (ErrorCodeValue.SearchFolder; lab: the client sees ecError).
        if env.folders.search(parent).is_some() {
            fail(w, rop, out_idx, ec::GENERAL_FAILURE);
            return Ok(());
        }
        // Search folders are not supported in the public folder store.
        if search && env.public {
            fail(w, rop, out_idx, EC_NO_SUPPORT);
            return Ok(());
        }
        let existing = env.folders.children(parent).into_iter().find(|f| f.display_name.eq_ignore_ascii_case(&name)).map(|f| f.id);
        let (folder_id, existed) = match existing {
            Some(id) if open_existing => (id, true),
            Some(_) => {
                fail(w, rop, out_idx, EC_DUPLICATE_NAME);
                return Ok(());
            }
            None => match create_in(env, parent, &name, search).await {
                Ok(f) => {
                    self.folders_dirty = true;
                    (f.id, false)
                }
                Err(ex_store::Error::Conflict(_)) => {
                    fail(w, rop, out_idx, EC_DUPLICATE_NAME);
                    return Ok(());
                }
                Err(e) => {
                    tracing::warn!(error = %e, "CreateFolder failed");
                    fail(w, rop, out_idx, ec::GENERAL_FAILURE);
                    return Ok(());
                }
            },
        };
        match self.put_output(hs, out_idx, Obj::Folder(FolderObj { id: folder_id })) {
            Ok(_) => {
                ok(w, rop, out_idx);
                crate::ids::fid_for_folder_row(folder_id).write(w);
                // Lab: for a search folder IsExistingFolder is 0 also when OpenExisting opened a folder that was there.
                let existed = existed && !search;
                w.u8(u8::from(existed));
                if existed {
                    w.u8(0).u8(0);
                }
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    /// Deletes everything inside a folder (items and, recursively, subfolders). Returns false if anything failed.
    async fn purge_folder(&mut self, env: &Env, folder: i64, messages: bool, folders: bool, associated: bool, hard: bool) -> bool {
        let mut all_ok = true;
        if messages {
            for assoc in [false, true] {
                if assoc && !associated {
                    continue;
                }
                match env.store().items_filtered(env.account(), folder, Some(assoc)).await {
                    Ok(items) => {
                        for it in items {
                            let creator = env.is_creator(it.id).await;
                            if !env.message_allows(folder, creator, sd::DELETE, true) || remove_message(env, &it, hard).await.is_err() {
                                all_ok = false;
                            }
                        }
                    }
                    Err(_) => all_ok = false,
                }
            }
        }
        if folders {
            // Leaves first so every delete sees an empty folder.
            let mut tree = env.folders.subtree(folder);
            tree.retain(|f| *f != folder);
            for f in tree.into_iter().rev() {
                if env.folders.get(f).is_some_and(|x| x.is_protected()) || !env.folder_allows(f, sd::DELETE, true) {
                    all_ok = false;
                    continue;
                }
                for assoc in [false, true] {
                    if let Ok(items) = env.store().items_filtered(env.account(), f, Some(assoc)).await {
                        for it in items {
                            let creator = env.is_creator(it.id).await;
                            if env.message_allows(f, creator, sd::DELETE, true) {
                                let _ = remove_message(env, &it, hard).await;
                            }
                        }
                    }
                }
                if env.store().delete_folder(env.account(), f).await.is_err() {
                    all_ok = false;
                }
            }
            self.folders_dirty = true;
        }
        all_ok
    }

    /// RopGetEffectiveRights.
    pub(crate) async fn rop_get_effective_rights(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let n = r.u32()? as usize;
        r.check_count(n, 1)?;
        r.skip(n)?;
        let fid = StoreId::read(r)?;
        let rop = id::GET_EFFECTIVE_RIGHTS;
        if self.handle_at(hs, idx).is_none() {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        let Some(folder) = env.folder_row(fid).await.filter(|f| env.folders.get(*f).is_some()) else {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        };
        ok(w, rop, idx);
        w.u32(env.folder_rights(folder));
        Ok(())
    }

    async fn rop_delete_folder(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let flags = r.u8()?;
        let fid = StoreId::read(r)?;
        let rop = id::DELETE_FOLDER;
        let Some(parent) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some(target) = env.folder_row(fid).await.filter(|f| env.folders.get(*f).is_some_and(|x| x.parent_id == Some(parent))) else {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        };
        if !env.folder_allows(target, sd::DELETE, true) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        // The operation skips such a folder as a soft error
        // (`ContinueOnError(.., Skip, Incomplete)`): the ROP succeeds with PartialCompletion = 1.
        let hard = flags & DEL_HARD != 0;
        let mut clean = true;
        if flags & (DEL_MESSAGES | DEL_FOLDERS) != 0 {
            clean = self.purge_folder(env, target, flags & DEL_MESSAGES != 0, flags & DEL_FOLDERS != 0, flags & DEL_MESSAGES != 0, hard).await;
        }
        let protected = env.folders.get(target).is_some_and(|f| f.is_protected()) || env.store().is_receive_folder(env.account(), target).await.unwrap_or(false);
        let left_children = flags & DEL_FOLDERS == 0 && env.folders.has_children(target);
        let left_messages = flags & DEL_MESSAGES == 0 && env.store().folder_counts(env.account(), target).await.map(|c| c.total).unwrap_or(0) > 0;
        if protected || left_children || left_messages || !clean || env.store().delete_folder(env.account(), target).await.is_err() {
            clean = false;
        }
        self.folders_dirty = true;
        ok(w, rop, idx);
        w.u8(u8::from(!clean));
        Ok(())
    }

    async fn rop_empty_folder(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let _async = r.u8()?;
        let delete_assoc = r.u8()? != 0;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        // The folder itself being a search folder is ecNotSupported.
        if env.folders.search(folder).is_some() {
            fail(w, rop, idx, EC_NO_SUPPORT);
            return Ok(());
        }
        let clean = self.purge_folder(env, folder, true, true, delete_assoc, rop == id::HARD_DELETE_MESSAGES_AND_SUBFOLDERS).await;
        ok(w, rop, idx);
        w.u8(u8::from(!clean));
        Ok(())
    }

    async fn rop_move_copy_folder(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let src_idx = r.u8()?;
        let dst_idx = r.u8()?;
        let _async = r.u8()?;
        let recursive = if rop == id::COPY_FOLDER { r.u8()? != 0 } else { false };
        let unicode = r.u8()? != 0;
        let fid = StoreId::read(r)?;
        let name = read_text(r, unicode, env.cpid)?;
        let Some(src_parent) = self.folder_at(env, hs, src_idx) else {
            fail(w, rop, src_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some(dest) = self.folder_at(env, hs, dst_idx) else {
            crate::rop::fail_dst_null(w, rop, src_idx, dst_idx);
            return Ok(());
        };
        let Some(target) = env.folder_row(fid).await.filter(|f| env.folders.get(*f).is_some_and(|x| x.parent_id == Some(src_parent))) else {
            fail(w, rop, src_idx, EC_NOT_FOUND);
            return Ok(());
        };
        let name = if name.trim().is_empty() { env.folders.get(target).map(|f| f.display_name.clone()).unwrap_or_default() } else { name.trim().to_owned() };
        if env.folders.get(target).is_some_and(|f| f.role().is_some() || f.special.is_some()) {
            fail(w, rop, src_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let (src_need, dst_need) = if rop == id::MOVE_FOLDER { (sd::DELETE, sd::WRITE_BODY) } else { (sd::READ_PROPERTY, sd::APPEND_MSG) };
        if !env.folder_allows(target, src_need, true) || !env.folder_allows(dest, dst_need, true) {
            fail(w, rop, src_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        if env.folders.children(dest).iter().any(|f| f.display_name.eq_ignore_ascii_case(&name) && f.id != target) {
            fail(w, rop, src_idx, EC_DUPLICATE_NAME);
            return Ok(());
        }
        if rop == id::MOVE_FOLDER {
            match env.store().update_folder(env.account(), target, Some(&name), Some(dest)).await {
                Ok(_) => {
                    self.folders_dirty = true;
                    ok(w, rop, src_idx);
                    w.u8(0);
                }
                Err(ex_store::Error::Conflict(_)) => fail(w, rop, src_idx, EC_DUPLICATE_NAME),
                Err(ex_store::Error::Invalid(_)) => fail(w, rop, src_idx, ec::INVALID_PARAMETER),
                Err(e) => {
                    tracing::warn!(error = %e, "MoveFolder failed");
                    fail(w, rop, src_idx, ec::GENERAL_FAILURE);
                }
            }
            return Ok(());
        }
        // CopyFolder: a new folder with copies of the items, and of the subtree when asked.
        if env.folders.is_descendant_of(dest, target) || dest == target {
            fail(w, rop, src_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let mut clean = true;
        let mut stack: Vec<(i64, i64, String)> = vec![(target, dest, name)];
        let mut made = 0usize;
        let mut copies = Vec::new();
        while let Some((from, to_parent, nm)) = stack.pop() {
            made += 1;
            if made > 1000 {
                clean = false;
                break;
            }
            let class = env.folders.get(from).map(|f| f.folder_class.clone()).unwrap_or_else(|| "IPF.Note".into());
            if !env.folder_allows(from, sd::READ_PROPERTY, true) {
                clean = false;
                continue;
            }
            let source_parent = env.folders.get(from).and_then(|f| f.parent_id).unwrap_or_default();
            let create = env.store().create_client_folder(env.account(), to_parent, &nm, &class, env.access.user);
            let Ok(nf) = ex_store::events::one_save(ex_store::events::copying(from, source_parent, create)).await else {
                clean = false;
                continue;
            };
            copies.push((from, nf.id));
            if recursive {
                for c in env.folders.children(from) {
                    if c.special.is_none() {
                        stack.push((c.id, nf.id, c.display_name.clone()));
                    }
                }
            }
        }
        // The folders first, then the items of the deepest ones (lab: the order of the copied events).
        for (from, to) in copies.into_iter().rev() {
            if let Ok(items) = env.store().items(env.account(), from).await {
                for it in items {
                    if env.store().copy_item(env.account(), it.id, to).await.is_err() {
                        clean = false;
                    }
                }
            }
        }
        self.folders_dirty = true;
        ok(w, rop, src_idx);
        w.u8(u8::from(!clean));
        Ok(())
    }

    async fn rop_get_table(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let logon_id = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let flags = r.u8()?;
        let Some(folder) = self.folder_at(env, hs, in_idx) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        // The contents table needs ReadBody and ViewItem on the folder (the rows are filtered by the
        // message's own ViewItem); the hierarchy table lists the child folders the user can see.
        if rop == id::GET_CONTENTS_TABLE && !env.folder_allows(folder, sd::READ_BODY | sd::VIEW_ITEM, true) {
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        // The Inbox's rule messages (`JunkEmailOptionsAssistant.EnsureJunkEmailRule`): the Junk E-mail Rule is there when a
        // client reads the Inbox's associated contents.
        if rop == id::GET_CONTENTS_TABLE && flags & 0x02 != 0 && env.folders.role(FolderRole::Inbox) == Some(folder) {
            crate::junk_rule::ensure(env).await;
        }
        let source = if rop == id::GET_HIERARCHY_TABLE { Source::Hierarchy { folder, deep: flags & 0x04 != 0 } } else { Source::Contents { folder, associated: flags & 0x02 != 0 } };
        match self.put_output(hs, out_idx, Obj::Table(Box::new(TableObj::new(source)))) {
            Ok(h) => {
                let mut rows = 0usize;
                if let Some(Obj::Table(mut t)) = self.objects.remove(&h) {
                    rows = t.len(env).await;
                    self.objects.insert(h, Obj::Table(t));
                }
                // Exchange (RopHandler.GetContentsTable / GetHierarchyTable): a table opened without NoNotifications
                // reports its row changes on its own handle; the client does not register for them.
                if flags & TABLE_NO_NOTIFICATIONS == 0 && self.regs.len() < crate::notify::MAX_REGISTRATIONS {
                    self.add_registration(env, crate::notify::Registration { handle: h, logon_id, types: crate::notify::FNEV_TABLE_MODIFIED, scope: crate::notify::Scope::Rows }).await;
                }
                ok(w, rop, out_idx);
                w.u32(rows.min(u32::MAX as usize) as u32);
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    /// Items of `ids` that live in `folder`, in the order of `ids` (an id named twice is listed twice).
    pub(crate) async fn items_in(&self, env: &Env, folder: i64, ids: &[StoreId]) -> Vec<Item> {
        let mut rows = Vec::with_capacity(ids.len());
        for mid in ids {
            if let Some(row) = env.item_row(*mid).await {
                rows.push(row);
            }
        }
        // The messages of a search folder live in the folders it searches.
        let search = env.folders.search(folder).is_some();
        let mut out = Vec::with_capacity(rows.len());
        // A statement per thousand ids, not one per id.
        for chunk in rows.chunks(1000) {
            let Ok(found) = env.store().items_by_ids(env.account(), chunk).await else { continue };
            for row in chunk {
                if let Some(it) = found.get(row).filter(|it| it.folder_id == folder || search) {
                    out.push(it.clone());
                }
            }
        }
        out
    }

    async fn rop_delete_messages(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let _async = r.u8()?;
        let notify = r.u8()?;
        let n = r.u16()? as usize;
        let mids = read_ids(r, n)?;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let hard = rop == id::HARD_DELETE_MESSAGES;
        let found = self.items_in(env, folder, &mids).await;
        // An id the folder does not hold leaves the operation incomplete.
        let mut partial = found.len() < mids.len();
        for it in found {
            let creator = env.is_creator(it.id).await;
            if !env.message_allows(folder, creator, sd::DELETE, true) {
                fail(w, rop, idx, EC_ACCESS_DENIED);
                return Ok(());
            }
            if notify != 0 && !env.public {
                let _ = ex_smtp::receipts::send_not_read_report(&env.state, env.account(), &it).await;
            }
            if remove_message(env, &it, hard).await.is_err() {
                partial = true;
            }
        }
        ok(w, rop, idx);
        w.u8(u8::from(partial));
        Ok(())
    }

    async fn rop_move_copy_messages(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let src_idx = r.u8()?;
        let dst_idx = r.u8()?;
        let n = r.u16()? as usize;
        let mids = read_ids(r, n)?;
        let _async = r.u8()?;
        let copy = r.u8()? != 0;
        let rop = id::MOVE_COPY_MESSAGES;
        let Some(src) = self.folder_at(env, hs, src_idx) else {
            fail(w, rop, src_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some(dst) = self.folder_at(env, hs, dst_idx) else {
            crate::rop::fail_dst_null(w, rop, src_idx, dst_idx);
            return Ok(());
        };
        // A search folder cannot be the destination (ecSearchFolder).
        if env.folders.search(dst).is_some() {
            fail(w, rop, src_idx, crate::search::EC_SEARCH_FOLDER);
            return Ok(());
        }
        if !env.folder_allows(dst, sd::WRITE_BODY, true) {
            fail(w, rop, src_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let mut partial = false;
        for it in self.items_in(env, src, &mids).await {
            let creator = env.is_creator(it.id).await;
            let need = if copy { sd::READ_PROPERTY } else { sd::READ_PROPERTY | sd::DELETE };
            if !env.message_allows(src, creator, need, true) {
                fail(w, rop, src_idx, EC_ACCESS_DENIED);
                return Ok(());
            }
            let res = if copy { env.store().copy_item(env.account(), it.id, dst).await } else { env.store().move_item(env.account(), it.id, dst).await };
            if res.is_err() {
                partial = true;
            }
        }
        ok(w, rop, src_idx);
        w.u8(u8::from(partial));
        Ok(())
    }

    async fn rop_set_read_flags(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let _async = r.u8()?;
        let read_flags = r.u8()?;
        let n = r.u16()? as usize;
        let mids = read_ids(r, n)?;
        let rop = id::SET_READ_FLAGS;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if read_flags & !read_flag::FOLDER_FLAGS_SUPPORTED != 0 {
            fail(w, rop, idx, ec::NOT_SUPPORTED);
            return Ok(());
        }
        let mut partial = false;
        // An empty list means the messages of the folder the flags can change: only their ids and flags are read.
        let items: Vec<(i64, Flags)> = if mids.is_empty() {
            let all = env.store().listed_id_flags(env.account(), folder).await.unwrap_or_default();
            // (In a public folder the read state the restriction looks at is the user's, not in these flags.)
            all.into_iter().filter(|(_, flags)| env.public || read_flag::selects(read_flags, *flags)).collect()
        } else {
            self.items_in(env, folder, &mids).await.into_iter().map(|it| (it.id, it.flags)).collect()
        };
        let mut updates: Vec<(i64, Flags)> = Vec::new();
        for (item, flags) in items {
            let creator = env.is_creator(item).await;
            if !env.message_allows(folder, creator, sd::READ_PROPERTY, true) {
                fail(w, rop, idx, EC_ACCESS_DENIED);
                return Ok(());
            }
            // The flags of the request are the same for every message, so the first one fails the operation.
            let plan = match read_flag::plan(read_flags) {
                Ok(plan) => plan,
                Err(code) => {
                    fail(w, rop, idx, code);
                    return Ok(());
                }
            };
            if env.public {
                // Per-user read state in public folders.
                if let Some(read) = plan.read
                    && env.store().set_public_read(env.access.user, item, read).await.is_err()
                {
                    partial = true;
                }
                continue;
            }
            let Ok(flags) = read_flag::receipts(env, item, flags, &plan).await else {
                partial = true;
                continue;
            };
            if let Some(read) = plan.read
                && read != flags.contains(Flags::SEEN)
            {
                updates.push((item, if read { flags.with(Flags::SEEN) } else { flags.without(Flags::SEEN) }));
            }
        }
        // The changes go in batches of one transaction each, not one transaction per message.
        for batch in updates.chunks(500) {
            if env.store().set_flags_many(env.account(), batch).await.is_err() {
                partial = true;
            }
        }
        ok(w, rop, idx);
        w.u8(u8::from(partial));
        Ok(())
    }
}
