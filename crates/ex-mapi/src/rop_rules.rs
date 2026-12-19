//! Inbox rules over MAPI (MS-OXORULE): RopGetRulesTable and RopModifyRules.
//!
//! The rule table is `ex-store`'s `rule` table.

use crate::env::Env;
use crate::objects::Obj;
use crate::props::ec;
use crate::rights::sd;
use crate::rop::{EC_ACCESS_DENIED, EC_NOT_FOUND, EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::ropids as id;
use crate::table::{Source, TableObj};
use crate::wire::{Reader, WireResult, Writer};
use crate::ids::{client_alias, fid_for_folder_row};
use ex_rules::props::ServerId;
use ex_rules::rule::{self, ActionData, RuleProps, op};
use ex_store::RuleRow;

/// `ModifyRulesFlags.ReplaceRows`.
const REPLACE_ROWS: u8 = 0x01;
/// `ModifyTableFlags`.
const ROW_ADD: u8 = 0x01;
const ROW_MODIFY: u8 = 0x02;
const ROW_REMOVE: u8 = 0x04;
/// TableFlags a rules view accepts: NoNotifications, UseUnicode, SuppressNotifications.
const VIEW_FLAGS: u8 = 0x10 | 0x40 | 0x80;
/// The rules of a folder may not occupy more than this (MS-OXORULE: the default `RulesQuota` is 256 KB).
pub const RULES_QUOTA: usize = 256 * 1024;

fn row_size(r: &RuleRow) -> usize {
    r.name.len() + r.provider.len() + r.provider_data.len() + r.condition.as_ref().map_or(0, Vec::len) + r.actions.as_ref().map_or(0, Vec::len)
}

impl EmsmdbSession {
    /// RopGetRulesTable: a snapshot of the folder's rules in sequence order.
    pub(crate) async fn rop_get_rules_table(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let flags = r.u8()?;
        let rop = id::GET_RULES_TABLE;
        let Some(folder) = self.folder_at(env, hs, in_idx) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if flags & !VIEW_FLAGS != 0 {
            fail(w, rop, out_idx, ec::NOT_SUPPORTED);
            return Ok(());
        }
        if !env.folder_allows(folder, sd::READ_PROPERTY, true) {
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let rows = match env.store().rules(env.account(), folder).await {
            Ok(mut r) => {
                for row in &mut r {
                    if let Some(a) = &row.actions {
                        row.actions = Some(client_view_actions(env, a).await);
                    }
                }
                r
            }
            Err(_) => {
                fail(w, rop, out_idx, ec::GENERAL_FAILURE);
                return Ok(());
            }
        };
        match self.put_output(hs, out_idx, Obj::Table(Box::new(TableObj::new(Source::Rules(rows))))) {
            Ok(_) => ok(w, rop, out_idx),
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    /// RopModifyRules.
    pub(crate) async fn rop_modify_rules(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let flags = r.u8()?;
        let n = r.u16()? as usize;
        r.check_count(n, 3)?;
        let mut rows: Vec<(u8, RuleProps)> = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let rf = r.u8()?;
            let nvals = r.u16()? as usize;
            rows.push((rf, rule::read_rule_props(r, nvals)?));
        }
        let rop = id::MODIFY_RULES;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !env.folder_allows(folder, sd::OWNER, true) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        match apply(env, folder, flags, rows).await {
            Ok(()) => ok(w, rop, idx),
            Err(code) => fail(w, rop, idx, code),
        }
        Ok(())
    }
}

/// Checks the actions of a rule: they must parse, and a folder in this store must exist
/// Returns the actions to store:
/// a FID a client allocated itself (a folder it created offline and uploaded through ICS, see `ids::client_alias`)
/// is replaced by the folder's canonical row-derived FID; in Exchange that FID simply is the id, here the store
/// keeps row-derived ids so delivery and EWS find the folder. Everything else is kept as sent.
async fn check_actions(env: &Env, actions: &[u8]) -> Result<Vec<u8>, u32> {
    let mut list = rule::parse_actions(actions).map_err(|_| ec::INVALID_PARAMETER)?;
    let mut changed = false;
    for a in &mut list {
        if let ActionData::Folder { in_store: true, folder, .. } = &mut a.data {
            let mut sid = ServerId::decode(folder).map_err(|_| ec::INVALID_PARAMETER)?;
            let Some(row) = env.folder_row(sid.fid).await else { return Err(ec::INVALID_PARAMETER) };
            if !env.folders.get(row).is_some_and(|f| !f.deleted) && env.store().folder_ics(env.account(), row).await.is_err() {
                return Err(ec::INVALID_PARAMETER);
            }
            let canon = fid_for_folder_row(row);
            if sid.fid != canon {
                sid.fid = canon;
                *folder = sid.encode();
                changed = true;
            }
        }
        if !matches!(a.kind, op::MOVE..=op::MARK_AS_READ) {
            return Err(ec::INVALID_PARAMETER);
        }
    }
    Ok(if changed { rule::encode_actions(&list) } else { actions.to_vec() })
}

/// The reverse for reads: a folder the client knows by an id of its own range is reported by that id, so
/// the client reads back exactly the FID it wrote (as `PidTagFolderId` does, view.rs).
pub(crate) async fn client_view_actions(env: &Env, actions: &[u8]) -> Vec<u8> {
    let Ok(mut list) = rule::parse_actions(actions) else { return actions.to_vec() };
    let mut changed = false;
    for a in &mut list {
        let ActionData::Folder { in_store: true, folder, .. } = &mut a.data else { continue };
        let Ok(mut sid) = ServerId::decode(folder) else { continue };
        let Some(row) = ex_rules::ids::folder_from_fid(sid.fid) else { continue };
        let Ok(ics) = env.store().folder_ics(env.account(), row).await else { continue };
        if let Some(alias) = client_alias(&env.identity.repl_guid, ics.meta.src_key.as_deref()) {
            sid.fid = alias;
            *folder = sid.encode();
            changed = true;
        }
    }
    if changed { rule::encode_actions(&list) } else { actions.to_vec() }
}

async fn apply(env: &Env, folder: i64, flags: u8, rows: Vec<(u8, RuleProps)>) -> Result<(), u32> {
    if flags & !REPLACE_ROWS != 0 {
        return Err(ec::INVALID_PARAMETER);
    }
    let replace = flags & REPLACE_ROWS != 0;
    let store = env.store();
    let before = store.rules(env.account(), folder).await.map_err(|_| ec::GENERAL_FAILURE)?;
    let mut upserts: Vec<RuleRow> = Vec::new();
    let mut removes: Vec<i64> = Vec::new();
    for (rf, p) in &rows {
        match *rf {
            ROW_ADD => {
                // An added rule without actions is "Incomplete rule parameters on RowOp.Add".
                let Some(actions) = p.actions.clone() else { return Err(ec::INVALID_PARAMETER) };
                let actions = check_actions(env, &actions).await?;
                upserts.push(RuleRow {
                    id: 0,
                    folder_id: folder,
                    sequence: p.sequence.unwrap_or(0),
                    state: p.state.unwrap_or(0),
                    user_flags: p.user_flags.unwrap_or(0),
                    level: p.level.unwrap_or(0),
                    provider: p.provider.clone().unwrap_or_default(),
                    name: p.name.clone().unwrap_or_default(),
                    provider_data: p.provider_data.clone().unwrap_or_default(),
                    condition: p.condition.clone(),
                    actions: Some(actions),
                });
            }
            ROW_MODIFY => {
                if replace {
                    return Err(ec::INVALID_PARAMETER);
                }
                let Some(rid) = p.id.filter(|i| *i != 0) else { return Err(ec::INVALID_PARAMETER) };
                let Some(old) = before.iter().find(|b| b.id == rid) else { return Err(EC_NOT_FOUND) };
                let new_actions = match &p.actions {
                    Some(a) => Some(check_actions(env, a).await?),
                    None => None,
                };
                upserts.push(RuleRow {
                    id: rid,
                    folder_id: folder,
                    sequence: p.sequence.unwrap_or(old.sequence),
                    state: p.state.unwrap_or(old.state),
                    user_flags: p.user_flags.unwrap_or(old.user_flags),
                    level: p.level.unwrap_or(old.level),
                    provider: p.provider.clone().unwrap_or_else(|| old.provider.clone()),
                    name: p.name.clone().unwrap_or_else(|| old.name.clone()),
                    provider_data: p.provider_data.clone().unwrap_or_else(|| old.provider_data.clone()),
                    condition: p.condition.clone().or_else(|| old.condition.clone()),
                    actions: new_actions.or_else(|| old.actions.clone()),
                });
            }
            ROW_REMOVE => {
                if replace {
                    return Err(ec::INVALID_PARAMETER);
                }
                let Some(rid) = p.id.filter(|i| *i != 0) else { return Err(ec::INVALID_PARAMETER) };
                if !before.iter().any(|b| b.id == rid) {
                    return Err(EC_NOT_FOUND);
                }
                removes.push(rid);
            }
            _ => return Err(ec::INVALID_PARAMETER),
        }
    }
    // A modified rule must not also be removed.
    upserts.retain(|u| u.id == 0 || !removes.contains(&u.id));
    // Rules quota.
    let mut total: usize = if replace { 0 } else { before.iter().filter(|b| !removes.contains(&b.id) && !upserts.iter().any(|u| u.id == b.id)).map(row_size).sum() };
    total += upserts.iter().map(row_size).sum::<usize>();
    if total > RULES_QUOTA {
        return Err(ec::OUT_OF_MEMORY);
    }
    store.apply_rules(env.account(), folder, replace, &upserts, &removes).await.map_err(|e| match e {
        ex_store::Error::NotFound => EC_NOT_FOUND,
        _ => ec::GENERAL_FAILURE,
    })?;
    Ok(())
}
