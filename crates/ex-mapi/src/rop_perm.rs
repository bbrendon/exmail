//! Folder permissions over MAPI (MS-OXCPERM): RopGetPermissionsTable and RopModifyPermissions.
//!
//! The ACL is
//! the folder's ACE list of `ex-store`; users and groups are the directory's.

use crate::dir;
use crate::env::Env;
use crate::objects::Obj;
use crate::props::{PropValue, Style, ec};
use crate::rights::sd;
use crate::rop::{EC_ACCESS_DENIED, EC_NOT_FOUND, EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::ropids as id;
use crate::table::{MEMBER_ID, MEMBER_RIGHTS, PermRow, Source, TableObj};
use crate::wire::{Reader, WireResult, Writer};
use ex_store::{Trustee, folder_rights as fr};

/// ModifyPermissionsFlags.
const REPLACE_ROWS: u8 = 0x01;
const INCLUDE_FREE_BUSY: u8 = 0x02;
/// Row operations (MS-OXCPERM 2.2.7: `PermissionDataFlags`).
const ROW_ADD: u8 = 0x01;
const ROW_MODIFY: u8 = 0x02;
const ROW_REMOVE: u8 = 0x04;
/// PidTagEntryId.
const ENTRY_ID: u16 = 0x0FFF;
const FREE_BUSY_BITS: u32 = fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED;

fn fix_rights(mut rights: u32, member_id: i64, free_busy_aware: bool) -> u32 {
    if rights & fr::FREE_BUSY_DETAILED != 0 {
        rights |= fr::FREE_BUSY_SIMPLE;
    }
    if !free_busy_aware {
        if member_id == -1 {
            rights &= !FREE_BUSY_BITS;
        } else {
            rights |= fr::FREE_BUSY_SIMPLE;
            if rights & fr::READ_ANY != 0 {
                rights |= fr::FREE_BUSY_DETAILED;
            }
        }
    }
    if rights & (fr::READ_ANY | fr::OWNER) != 0 {
        rights |= fr::VISIBLE;
    }
    if rights & fr::DELETE_ANY != 0 {
        rights |= fr::DELETE_OWNED;
    }
    if rights & fr::EDIT_ANY != 0 {
        rights |= fr::EDIT_OWNED;
    }
    rights
}

struct Change {
    op: u8,
    member_id: Option<i64>,
    entry_id: Option<Vec<u8>>,
    rights: u32,
}

impl EmsmdbSession {
    /// RopGetPermissionsTable: a snapshot of the folder's ACL. The Default row always comes first.
    pub(crate) async fn rop_get_permissions_table(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        // TableFlags: the "Associated" bit (0x02) means the client knows the free/busy rights.
        let flags = r.u8()?;
        let rop = id::GET_PERMISSIONS_TABLE;
        let Some(folder) = self.folder_at(env, hs, in_idx) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !env.folder_allows(folder, sd::READ_CONTROL, true) {
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let aware = flags & 0x02 != 0;
        let rows = match self.permission_rows(env, folder, aware).await {
            Ok(r) => r,
            Err(code) => {
                fail(w, rop, out_idx, code);
                return Ok(());
            }
        };
        match self.put_output(hs, out_idx, Obj::Table(Box::new(TableObj::new(Source::Permissions(rows))))) {
            Ok(_) => ok(w, rop, out_idx),
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    async fn permission_rows(&self, env: &Env, folder: i64, aware: bool) -> Result<Vec<PermRow>, u32> {
        let aces = env.store().folder_acl(folder).await.map_err(|_| ec::GENERAL_FAILURE)?;
        let snap = dir::snapshot(&env.state).await.ok_or(ec::GENERAL_FAILURE)?;
        let hide = |rights: u32| if aware { rights } else { rights & !FREE_BUSY_BITS };
        let mut rows = Vec::new();
        // The Default entry is always there (Exchange `AclModifyTable.Load`): without a stored one it grants
        // nothing, except free/busy on a Calendar.
        let default = aces.iter().find(|a| a.trustee == Trustee::Default).map(|a| a.rights).unwrap_or_else(|| {
            if env.folders.get(folder).and_then(|f| f.role()) == Some(ex_store::FolderRole::Calendar) { fr::FREE_BUSY_SIMPLE } else { 0 }
        });
        rows.push(PermRow { member_id: 0, name: String::new(), entry_id: Vec::new(), rights: hide(default) });
        let mut users: Vec<PermRow> = Vec::new();
        let mut groups: Vec<PermRow> = Vec::new();
        let mut anonymous = None;
        for a in &aces {
            match a.trustee {
                Trustee::Default => {}
                Trustee::Anonymous => anonymous = Some(PermRow { member_id: -1, name: "Anonymous".into(), entry_id: Vec::new(), rights: hide(a.rights) }),
                t => {
                    let Some((name, entry_id)) = dir::trustee_entry(&snap, &env.state, t) else { continue };
                    let row = PermRow { member_id: dir::member_id(t), name, entry_id, rights: hide(a.rights) };
                    if matches!(t, Trustee::Group(_)) { groups.push(row) } else { users.push(row) }
                }
            }
        }
        rows.extend(users);
        rows.extend(groups);
        // The Anonymous row is shown as well, with no rights unless an entry says otherwise (lab: Get-MailboxFolderPermission).
        rows.push(anonymous.unwrap_or(PermRow { member_id: -1, name: "Anonymous".into(), entry_id: Vec::new(), rights: 0 }));
        Ok(rows)
    }

    /// RopModifyPermissions.
    pub(crate) async fn rop_modify_permissions(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let flags = r.u8()?;
        let n = r.u16()? as usize;
        r.check_count(n, 3)?;
        let mut changes = Vec::with_capacity(n.min(1024));
        let mut empty_row = false;
        for _ in 0..n {
            let op = r.u8()?;
            let nvals = r.u16()? as usize;
            r.check_count(nvals, 4)?;
            let mut c = Change { op, member_id: None, entry_id: None, rights: 0 };
            for _ in 0..nvals {
                let (tag, v) = PropValue::read_tagged(r, Style::Rop)?;
                match (tag.id(), v) {
                    (MEMBER_ID, PropValue::I64(m)) => c.member_id = Some(m),
                    (MEMBER_RIGHTS, PropValue::I32(x)) => c.rights = x as u32,
                    (ENTRY_ID, PropValue::Binary(b)) => c.entry_id = Some(b),
                    _ => {}
                }
            }
            empty_row |= nvals == 0;
            changes.push(c);
        }
        let rop = id::MODIFY_PERMISSIONS;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !env.folder_allows(folder, sd::WRITE_SD, true) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        // A row without property values is InvalidParam.
        if empty_row {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        match self.apply_permission_changes(env, folder, flags, changes).await {
            Ok(()) => ok(w, rop, idx),
            Err(code) => fail(w, rop, idx, code),
        }
        Ok(())
    }

    async fn apply_permission_changes(&self, env: &Env, folder: i64, flags: u8, changes: Vec<Change>) -> Result<(), u32> {
        let replace = flags & REPLACE_ROWS != 0;
        let aware = flags & INCLUDE_FREE_BUSY != 0;
        let store = env.store();
        let snap = dir::snapshot(&env.state).await.ok_or(ec::GENERAL_FAILURE)?;
        let before: Vec<(Trustee, u32)> = store.folder_acl(folder).await.map_err(|_| ec::GENERAL_FAILURE)?.into_iter().map(|a| (a.trustee, a.rights)).collect();
        let mut table: Vec<(Trustee, u32)> = if replace { Vec::new() } else { before.clone() };
        for (i, c) in changes.iter().enumerate() {
            if c.rights & (fr::FREE_BUSY_SIMPLE | fr::FREE_BUSY_DETAILED) != 0 && !aware {
                // "F/B unaware clients sent F/B rights"
                return Err(ec::INVALID_PARAMETER);
            }
            if c.rights & !fr::ALL != 0 {
                return Err(ec::INVALID_PARAMETER);
            }
            match c.op {
                ROW_ADD => {
                    // Exchange (AclHelper.LegacyDnFromEntryId): an empty entry id is an empty DN, which no recipient has, so
                    // the entry is skipped; Outlook adds two such rows to the Freebusy Data folder when it saves an appointment.
                    if c.entry_id.as_deref().is_some_and(<[u8]>::is_empty) {
                        continue;
                    }
                    let Some(dn) = c.entry_id.as_deref().and_then(dir::dn_from_entry_id) else {
                        return Err(ec::INVALID_PARAMETER);
                    };
                    // Exchange skips an entry whose recipient cannot be found.
                    let Some(t) = dir::trustee_for_dn(&snap, &env.state, &dn) else { continue };
                    let rights = fix_rights(c.rights, dir::member_id(t), aware);
                    table.retain(|(x, _)| *x != t);
                    table.push((t, rights));
                }
                ROW_MODIFY => {
                    let Some(m) = c.member_id else { return Err(ec::INVALID_PARAMETER) };
                    if replace && m != 0 && m != -1 {
                        return Err(ec::INVALID_PARAMETER);
                    }
                    let Some(t) = dir::trustee_of_member(m) else { return Err(EC_NOT_FOUND) };
                    let rights = fix_rights(c.rights, m, aware);
                    match table.iter_mut().find(|(x, _)| *x == t) {
                        Some(e) => e.1 = rights,
                        None if matches!(t, Trustee::Default | Trustee::Anonymous) => table.push((t, rights)),
                        None => return Err(EC_NOT_FOUND),
                    }
                }
                ROW_REMOVE => {
                    let Some(m) = c.member_id else { return Err(ec::INVALID_PARAMETER) };
                    if replace {
                        return Err(ec::INVALID_PARAMETER);
                    }
                    // A later Modify of the same member wins over the removal.
                    if changes[i + 1..].iter().any(|n| n.op == ROW_MODIFY && n.member_id == Some(m)) {
                        continue;
                    }
                    let Some(t) = dir::trustee_of_member(m) else { return Err(EC_NOT_FOUND) };
                    let before_len = table.len();
                    table.retain(|(x, _)| *x != t);
                    // The Default row is always shown, so removing it when none is stored is not an error.
                    if table.len() == before_len && t != Trustee::Default {
                        return Err(EC_NOT_FOUND);
                    }
                }
                _ => return Err(ec::INVALID_PARAMETER),
            }
        }
        // Save: bring the stored ACEs to the new table.
        for (t, _) in &before {
            if !table.iter().any(|(x, _)| x == t) {
                store.remove_folder_ace(folder, *t).await.map_err(|_| ec::GENERAL_FAILURE)?;
            }
        }
        for (t, rights) in &table {
            if before.iter().any(|(x, r)| x == t && r == rights) {
                continue;
            }
            store.set_folder_ace(folder, *t, *rights).await.map_err(|e| match e {
                ex_store::Error::NotFound => EC_NOT_FOUND,
                ex_store::Error::Invalid(_) => ec::INVALID_PARAMETER,
                _ => ec::GENERAL_FAILURE,
            })?;
        }
        Ok(())
    }
}
