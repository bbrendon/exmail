//! ICS upload (MS-OXCFXICS 3.3.5): the synchronization upload context ("collector") with its import ROPs, and
//! FastTransfer destinations.
//!
//! An imported folder or message change is compared with the server's version (`rop_import_hierarchy`, `versus`). The imported SourceKey, ChangeKey and PredecessorChangeList are stored with
//! the object so the client's identity for it stays stable, and the change number the store allocates is recorded in the collector's
//! state so the next download does not send the client its own change back.

use crate::read_flag;
use crate::env::Env;
use crate::fx::{FxParser, Tok, mk};
use crate::ics::{pcl_merge, xid_local};
use crate::ids::{StoreId, folder_from_fid, item_from_mid};
use crate::mimeview::{Att, MimeDoc};
use crate::objects::{FolderObj, ImportInfo, MsgObj, Obj};
use crate::props::{PropTag, PropValue, Style, ec};
use crate::pv::{self, PropMap};
use crate::rop::{EC_ERROR, EC_NOT_FOUND, EC_NULL_OBJECT, EC_NO_SUPPORT, EmsmdbSession, fail, ok};
use crate::rop_ics::Collector;
use crate::rop_msg::{load_message, resolve_dn};
use crate::rop_prop::Target;
use crate::ropids as id;
use crate::view::{RCPT_TO, Recip};
use crate::wire::{Reader, WireResult, Writer};
use ex_store::Flags;

type Tp = (PropTag, PropValue);

fn read_tagged_values(r: &mut Reader<'_>, n: usize) -> WireResult<Vec<Tp>> {
    r.check_count(n, 4)?;
    (0..n).map(|_| PropValue::read_tagged(r, Style::Rop)).collect()
}

fn binary_of(vals: &[Tp], id: u16) -> Option<Vec<u8>> {
    vals.iter().find(|(t, _)| t.id() == id).and_then(|(_, v)| match v {
        PropValue::Binary(b) => Some(b.clone()),
        _ => None,
    })
}

fn text_of(vals: &[Tp], id: u16) -> Option<String> {
    vals.iter().find(|(t, _)| t.id() == id).and_then(|(_, v)| match v {
        PropValue::Unicode(s) => Some(s.clone()),
        PropValue::Str8(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    })
}

fn int_of(vals: &[Tp], id: u16) -> Option<i64> {
    vals.iter().find(|(t, _)| t.id() == id).and_then(|(_, v)| match v {
        PropValue::I32(n) => Some(i64::from(*n)),
        PropValue::I16(n) => Some(i64::from(*n)),
        PropValue::I64(n) => Some(*n),
        PropValue::Bool(b) => Some(i64::from(*b)),
        _ => None,
    })
}

/// The message a SourceKey names: the row an id we handed out encodes, or an identity a client imported.
async fn resolve_item(env: &Env, key: &[u8]) -> Option<i64> {
    if let Some((g, local)) = crate::ics::parse_xid(key)
        && g == env.identity.repl_guid
        && let Some(row) = item_from_mid(StoreId::new(crate::ids::LOCAL_REPLID, xid_local(local)))
        && env.store().item(env.account(), row).await.is_ok()
    {
        return Some(row);
    }
    env.store().item_by_source_key(env.account(), key).await.ok().flatten()
}

/// What the server's version of a message says about an imported change of it.
enum Versus {
    /// The server has every change of the client's: a stale copy.
    Stale,
    /// The client's change is taken, with this PredecessorChangeList.
    Client(Vec<u8>),
    /// Both changed it and the server's version stays, with this PredecessorChangeList.
    Server(Vec<u8>),
}

// MapiMessage.PickConflictWinner: the later LastModificationTime, on a tie the greater change key. With
// FailOnConflict a conflict is an error whichever is later.
fn versus(guid: &uuid::Uuid, cur: &ex_store::IcsItem, info: &ImportInfo) -> Result<Versus, u32> {
    let cn = cur.meta.change_cn;
    let server = crate::ics::pcl_of(guid, &cur.meta, cn);
    if crate::ics::pcl_covers(&server, &info.pcl) {
        return Ok(Versus::Stale);
    }
    let union = crate::ics::pcl_union(&server, &info.pcl);
    if crate::ics::pcl_covers(&info.pcl, &server) {
        return Ok(Versus::Client(union));
    }
    if info.fail_on_conflict {
        return Err(ec::SYNC_CONFLICT);
    }
    let server_time = chrono::DateTime::from_timestamp_millis(cur.meta.modified_ms).map_or(0, pv::filetime);
    let server_key = crate::ics::change_key_of(guid, &cur.meta, cn);
    Ok(if (info.time, &info.chg_key) > (server_time, &server_key) { Versus::Client(union) } else { Versus::Server(union) })
}

/// [`resolve_item`], taking the message of the folder when the key names several.
async fn resolve_item_in(env: &Env, folder: i64, key: &[u8]) -> Option<i64> {
    match env.store().item_by_source_key_in(env.account(), folder, key).await {
        Ok(Some(row)) => Some(row),
        _ => resolve_item(env, key).await,
    }
}

async fn resolve_folder(env: &Env, key: &[u8]) -> Option<i64> {
    if let Some((g, local)) = crate::ics::parse_xid(key)
        && g == env.identity.repl_guid
        && let Some(row) = folder_from_fid(StoreId::new(crate::ids::LOCAL_REPLID, xid_local(local)))
        && env.store().folder(env.account(), row).await.is_ok()
    {
        return Some(row);
    }
    env.store().folder_by_source_key(env.account(), key).await.ok().flatten()
}

fn note_cn(c: &mut Collector, guid: uuid::Uuid, cn: i64, fai: bool) {
    if cn <= 0 {
        return;
    }
    let sets = if fai { &mut c.state.seen_fai } else { &mut c.state.seen };
    sets.entry(guid).or_default().insert(cn as u64);
}

impl EmsmdbSession {
    fn collector_at(&self, hs: &[u32], idx: u8) -> Option<(u32, i64, bool)> {
        let h = self.handle_at(hs, idx)?;
        match self.objects.get(&h)? {
            Obj::Collector(c) => Some((h, c.folder, c.contents)),
            _ => None,
        }
    }

    fn collector_mut(&mut self, h: u32) -> Option<&mut Collector> {
        match self.objects.get_mut(&h)? {
            Obj::Collector(c) => Some(c),
            _ => None,
        }
    }

    pub(crate) async fn dispatch_ics_up(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        match rop {
            id::SYNCHRONIZATION_OPEN_COLLECTOR => {
                let _logon = r.u8()?;
                let in_idx = r.u8()?;
                let out_idx = r.u8()?;
                let contents = r.u8()? != 0;
                let folder = match self.handle_at(hs, in_idx).and_then(|h| self.objects.get(&h)) {
                    Some(Obj::Folder(f)) => f.id,
                    _ => {
                        fail(w, rop, out_idx, EC_NULL_OBJECT);
                        return Ok(());
                    }
                };
                // Importing messages needs WriteBody on the folder, importing folders AppendMsg.
                let need = if contents { crate::rights::sd::WRITE_BODY } else { crate::rights::sd::APPEND_MSG };
                if !env.folder_allows(folder, need, true) {
                    fail(w, rop, out_idx, crate::rop::EC_ACCESS_DENIED);
                    return Ok(());
                }
                let c = Collector { contents, folder, state: Default::default(), upload: None };
                match self.put_output(hs, out_idx, Obj::Collector(Box::new(c))) {
                    Ok(_) => ok(w, rop, out_idx),
                    Err(code) => fail(w, rop, out_idx, code),
                }
                Ok(())
            }
            id::SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE => self.rop_import_message(env, r, hs, w).await,
            id::SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE => self.rop_import_hierarchy(env, r, hs, w).await,
            id::SYNCHRONIZATION_IMPORT_DELETES => self.rop_import_deletes(env, r, hs, w).await,
            id::SYNCHRONIZATION_IMPORT_MESSAGE_MOVE => self.rop_import_move(env, r, hs, w).await,
            id::SYNCHRONIZATION_IMPORT_READ_STATE_CHANGES => self.rop_import_read(env, r, hs, w).await,
            other => self.rop_not_supported(other, r, hs, w),
        }
    }

    async fn rop_import_message(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let flags = r.u8()?;
        let n = r.u16()? as usize;
        let vals = read_tagged_values(r, n)?;
        let rop = id::SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE;
        let Some((collector, folder, contents)) = self.collector_at(hs, in_idx) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        // IcsContentUploadContext.ValidateMessageChangeParams: these four values in this order, a change key and a
        // source key longer than 16 bytes; IcsUploadContext.MessageIdFromSourceKey: 22 bytes, a counter.
        const HEADER: [u32; 4] = [0x65E0_0102, 0x3008_0040, 0x65E2_0102, 0x65E3_0102];
        let in_order = vals.len() == HEADER.len() && vals.iter().zip(HEADER).all(|((t, _), want)| t.0 == want);
        let header = in_order.then(|| (binary_of(&vals, 0x65E0), vals[1].1.clone(), binary_of(&vals, 0x65E2), binary_of(&vals, 0x65E3)));
        let Some((Some(src_key), PropValue::SysTime(time), Some(chg_key), Some(pcl))) = header else {
            fail(w, rop, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        };
        let numbered = src_key.len() == 22 && src_key[16..].iter().any(|b| *b != 0);
        if !contents || flags & !0x50 != 0 || !(17..256).contains(&chg_key.len()) || !numbered || (!pcl.is_empty() && crate::ics::parse_pcl(&pcl).is_none()) {
            fail(w, rop, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let pcl = pcl_merge(&pcl, &chg_key);
        let mut info = ImportInfo { src_key: src_key.clone(), chg_key, pcl, collector, time, fail_on_conflict: flags & 0x40 != 0, compared: None };
        let account = env.account();
        let mut existing = None;
        // A key of an id of ours names its row, which may be gone by now.
        let ours = crate::ics::parse_xid(&src_key).filter(|(g, _)| *g == env.identity.repl_guid).and_then(|(_, local)| item_from_mid(StoreId::new(crate::ids::LOCAL_REPLID, xid_local(local))));
        let row = resolve_item_in(env, folder, &src_key).await.or(ours);
        if let Some(row) = row {
            let there = env.store().item(account, row).await.is_ok_and(|i| i.folder_id == folder);
            if there {
                existing = load_message(env, folder, row).await.ok();
            } else if env.store().deleted_from_folder(account, folder, row).await.unwrap_or(false) {
                // The folder's MidsetDeleted holds it: deleted or moved away meanwhile.
                fail(w, rop, out_idx, ec::SYNC_OBJECT_DELETED);
                return Ok(());
            }
        }
        if let Some(row) = existing.as_ref().and_then(|m| m.item.as_ref()).map(|v| v.item.id) {
            let Ok(cur) = env.store().item_ics(account, row).await else {
                fail(w, rop, out_idx, EC_ERROR);
                return Ok(());
            };
            match versus(&env.identity.repl_guid, &cur, &info) {
                Ok(Versus::Stale) => {
                    fail(w, rop, out_idx, ec::SYNC_IGNORE);
                    return Ok(());
                }
                Ok(_) => info.compared = Some((row, cur.meta.change_cn)),
                Err(code) => {
                    fail(w, rop, out_idx, code);
                    return Ok(());
                }
            }
        }
        let mut m = match existing {
            Some(mut m) => {
                crate::rop_msg::scrub(env, &mut m).await;
                m
            }
            None => {
                let class = match env.folders.get(folder) {
                    Some(f) if f.folder_class.to_ascii_lowercase().starts_with("ipf.contact") => "IPM.Contact",
                    Some(f) if f.folder_class.to_ascii_lowercase().starts_with("ipf.appointment") => "IPM.Appointment",
                    Some(f) if f.folder_class.to_ascii_lowercase().starts_with("ipf.task") => "IPM.Task",
                    _ => "IPM.Note",
                };
                MsgObj {
                    folder,
                    item: None,
                    class: class.to_owned(),
                    associated: flags & 0x10 != 0,
                    pending: PropMap::new(),
                    deleted: Vec::new(),
                    recips: Vec::new(),
                    recips_dirty: false,
                    atts: Vec::new(),
                    atts_dirty: false,
                    next_attach: 0,
                    read_only: false, ro_mode: false,
                    scrubbed: false, import: None,
                    embedded_of: None,
                    embedded: Default::default(), recip_cols: Vec::new(),
                }
            }
        };
        m.import = Some(info);
        match self.put_output(hs, out_idx, Obj::Message(Box::new(m))) {
            Ok(_) => {
                ok(w, rop, out_idx);
                w.u64(0);
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    /// What the save of an imported message does with the server's version: `Ok(Some)` when it stays, with the
    /// merged PredecessorChangeList stored and the client's content to be dropped. `info.pcl` takes the merge.
    // A message changed again since the import is compared again.
    pub(crate) async fn import_conflict(&mut self, env: &Env, info: &mut ImportInfo) -> Result<Option<i64>, u32> {
        let Some((row, cn)) = info.compared else { return Ok(None) };
        let (store, guid, account) = (env.store(), env.identity.repl_guid, env.account());
        let cur = store.item_ics(account, row).await.map_err(|_| EC_NOT_FOUND)?;
        let union = match versus(&guid, &cur, info)? {
            Versus::Client(union) => {
                info.pcl = union;
                return Ok(None);
            }
            // The first comparison saw a change of the client's: a stale answer now means the server took it since.
            Versus::Stale => crate::ics::pcl_of(&guid, &cur.meta, cur.meta.change_cn),
            Versus::Server(union) => union,
        };
        tracing::debug!(row, cn, "ImportMessageChange: conflict, the server's version stays");
        let key = crate::ics::change_key_of(&guid, &cur.meta, cur.meta.change_cn);
        store.set_item_versions(account, row, &key, &union).await.map_err(|_| EC_ERROR)?;
        Ok(Some(row))
    }

    /// Called after an imported message was saved: keeps the client's identity and tells the collector which
    /// change numbers are the client's own.
    pub(crate) async fn after_import_save(&mut self, env: &Env, info: &ImportInfo, item_id: i64) {
        let store = env.store();
        let guid = env.identity.repl_guid;
        let Ok(it) = store.item_ics(env.account(), item_id).await else { return };
        if let Err(e) = store.set_item_identity(env.account(), item_id, &info.src_key, &info.chg_key, &info.pcl).await {
            tracing::warn!(error = %e, "storing imported identity failed");
        }
        let time = info.time.checked_sub(116_444_736_000_000_000).and_then(|t| i64::try_from(t / 10_000).ok()).filter(|t| *t > 0);
        if let Err(e) = store.set_item_times(env.account(), item_id, None, time).await {
            tracing::warn!(error = %e, "storing imported time failed");
        }
        let fai = it.item.flags.contains(Flags::ASSOCIATED);
        if let Some(c) = self.collector_mut(info.collector) {
            note_cn(c, guid, it.meta.change_cn, fai);
            if it.meta.read_cn > 0 && !fai {
                c.state.read.entry(guid).or_default().insert(it.meta.read_cn as u64);
            }
        }
    }

    async fn rop_import_hierarchy(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let hn = r.u16()? as usize;
        let hv = read_tagged_values(r, hn)?;
        let pn = r.u16()? as usize;
        let props = read_tagged_values(r, pn)?;
        let rop = id::SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE;
        let Some((collector, root, contents)) = self.collector_at(hs, in_idx) else {
            fail(w, rop, in_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        // These six values in this order, a name and a
        // change key of 17 to 255 bytes; FolderIdFromSourceKey: source keys of 22 bytes (the parent's may be empty).
        const HEADER: [u32; 6] = [0x65E1_0102, 0x65E0_0102, 0x3008_0040, 0x65E2_0102, 0x65E3_0102, 0x3001_001F];
        // (A string of the code page is the same property.)
        let in_order = hv.len() == HEADER.len() && hv.iter().zip(HEADER).all(|((t, _), want)| t.0 == want || (want == 0x3001_001F && t.0 == 0x3001_001E));
        let header = in_order.then(|| (binary_of(&hv, 0x65E1), binary_of(&hv, 0x65E0), hv[2].1.clone(), binary_of(&hv, 0x65E2), binary_of(&hv, 0x65E3), text_of(&hv, 0x3001)));
        let Some((Some(parent_key), Some(src_key), PropValue::SysTime(client_time), Some(chg_key), Some(client_pcl), Some(name))) = header else {
            fail(w, rop, in_idx, ec::INVALID_PARAMETER);
            return Ok(());
        };
        if contents || name.is_empty() || !(17..256).contains(&chg_key.len()) || !(parent_key.is_empty() || parent_key.len() == 22) || src_key.len() != 22 {
            fail(w, rop, in_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let parent = if parent_key.is_empty() { Some(root) } else { resolve_folder(env, &parent_key).await };
        let Some(parent) = parent else {
            fail(w, rop, in_idx, ec::SYNC_NO_PARENT);
            return Ok(());
        };
        if !client_pcl.is_empty() && crate::ics::parse_pcl(&client_pcl).is_none() {
            fail(w, rop, in_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let client_pcl = pcl_merge(&client_pcl, &chg_key);
        let guid = env.identity.repl_guid;
        let store = env.store();
        let account = env.account();
        let class = text_of(&props, 0x3613).unwrap_or_default();
        let mut pcl = client_pcl.clone();
        let mut conflict = false;
        let mut existing = resolve_folder(env, &src_key).await;
        if let Some(fid) = existing {
            let Ok(cur) = store.folder_ics(account, fid).await else {
                fail(w, rop, in_idx, EC_ERROR);
                return Ok(());
            };
            let server_pcl = crate::ics::pcl_of(&guid, &cur.meta, cur.folder.modseq);
            // The server has every change the client's copy holds: a stale copy.
            if crate::ics::pcl_covers(&server_pcl, &client_pcl) {
                fail(w, rop, in_idx, ec::SYNC_IGNORE);
                return Ok(());
            }
            // Each side has a change the other lacks: the later modification wins, the server's on a tie. The loser's
            // change is then only entered in the server's PCL, which takes no new change number.
            if !crate::ics::pcl_covers(&client_pcl, &server_pcl) {
                conflict = true;
                pcl = crate::ics::pcl_union(&server_pcl, &client_pcl);
                let server_time = chrono::DateTime::from_timestamp_millis(cur.meta.modified_ms).map_or(0, pv::filetime);
                if client_time <= server_time {
                    let key = crate::ics::change_key_of(&guid, &cur.meta, cur.folder.modseq);
                    if let Err(e) = store.set_folder_versions(account, fid, &key, &pcl).await {
                        tracing::warn!(error = %e, "ImportHierarchyChange: storing the merged change list failed");
                        fail(w, rop, in_idx, EC_ERROR);
                        return Ok(());
                    }
                    ok(w, rop, in_idx);
                    w.u64(0);
                    return Ok(());
                }
            }
        }
        let mut created = false;
        if existing.is_none() {
            // A deleted folder comes back under its id; any other is new.
            let row = crate::ics::parse_xid(&src_key).filter(|(g, _)| *g == guid).and_then(|(_, local)| folder_from_fid(StoreId::new(crate::ids::LOCAL_REPLID, xid_local(local))));
            let made = match store.revive_client_folder(account, row, &src_key, parent, &name, &class, env.access.user).await {
                Ok(Some(f)) => Ok(f),
                Ok(None) => store.create_client_folder(account, parent, &name, &class, env.access.user).await,
                Err(e) => Err(e),
            };
            existing = match made {
                Ok(f) => {
                    created = true;
                    Some(f.id)
                }
                // A sibling of that name exists: the client's folder is that one.
                Err(ex_store::Error::Conflict(_)) => {
                    created = true;
                    store.folders_all(account).await.ok().and_then(|all| all.into_iter().find(|f| f.parent_id == Some(parent) && f.display_name.eq_ignore_ascii_case(&name))).map(|f| f.id)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "ImportHierarchyChange: create failed");
                    None
                }
            };
        }
        let Some(fid) = existing else {
            fail(w, rop, in_idx, EC_ERROR);
            return Ok(());
        };
        let cur = store.folder(account, fid).await.ok();
        // Default folders keep their name and place.
        let ordinary = cur.as_ref().is_some_and(|f| f.role().is_none() && f.special.is_none());
        if let Some(f) = cur.as_ref().filter(|_| ordinary) {
            let reparent = (f.parent_id != Some(parent)).then_some(parent);
            let rename = (f.display_name != name).then_some(name.as_str());
            if (reparent.is_some() || rename.is_some())
                && let Err(e) = store.update_folder(account, fid, rename, reparent).await
            {
                tracing::warn!(error = %e, "ImportHierarchyChange: update failed");
                fail(w, rop, in_idx, EC_ERROR);
                return Ok(());
            }
        }
        // Remaining properties (container class, comment, anything else the client keeps on folders).
        let set: Vec<Tp> = props.into_iter().filter(|(t, _)| !matches!(t.id(), 0x65E0..=0x65E3 | 0x3001 | 0x3008 | 0x6748 | 0x6749)).collect();
        if !set.is_empty() {
            self.write_props(env, Target::Folder(fid), set, Vec::new()).await;
        }
        // The client's change key and time, and the change list of both sides.
        if let Ok(f) = store.folder(account, fid).await {
            let stored = if created && ordinary { store.set_folder_identity(account, fid, &src_key, &chg_key, &pcl).await } else { store.set_folder_versions(account, fid, &chg_key, &pcl).await };
            let time = client_time.checked_sub(116_444_736_000_000_000).and_then(|t| i64::try_from(t / 10_000).ok()).filter(|t| *t > 0);
            if let Err(e) = stored.and(store.set_folder_times(account, fid, None, time).await) {
                tracing::warn!(error = %e, "ImportHierarchyChange: storing the folder's version failed");
            }
            // A client that overwrote a newer server version gets the folder back in its next download.
            if !conflict && let Some(c) = self.collector_mut(collector) {
                note_cn(c, guid, f.modseq, false);
            }
        }
        self.folders_dirty = true;
        ok(w, rop, in_idx);
        // The spec fixes FolderId at zero; the client identifies the folder by its SourceKey.
        w.u64(0);
        Ok(())
    }

    async fn rop_import_deletes(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let flags = r.u8()?;
        let n = r.u16()? as usize;
        let vals = read_tagged_values(r, n)?;
        let rop = id::SYNCHRONIZATION_IMPORT_DELETES;
        let Some((_, root, _)) = self.collector_at(hs, in_idx) else {
            fail(w, rop, in_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let hierarchy = flags & 0x01 != 0;
        // ImportDeleteFlags.HardDelete: the messages are destroyed instead of going to Recoverable Items.
        let hard = flags & 0x02 != 0;
        let keys: Vec<Vec<u8>> = vals
            .into_iter()
            .flat_map(|(_, v)| match v {
                PropValue::MvBinary(l) => l,
                PropValue::Binary(b) => vec![b],
                _ => Vec::new(),
            })
            .collect();
        let mut partial = false;
        for k in keys {
            if hierarchy {
                if let Some(fid) = resolve_folder(env, &k).await
                    && env.folder_allows(fid, crate::rights::sd::DELETE, true)
                    && env.store().delete_folder(env.account(), fid).await.is_ok() {
                        self.folders_dirty = true;
                    }
            } else {
                let mut done = false;
                if let Some(row) = resolve_item_in(env, root, &k).await {
                    let creator = env.is_creator(row).await;
                    if env.message_allows(root, creator, crate::rights::sd::DELETE, true)
                        && let Ok(item) = env.store().item(env.account(), row).await
                        && item.folder_id == root
                    {
                        done = crate::rop_folder::remove_message(env, &item, hard).await.is_ok();
                    }
                }
                partial |= !done;
            }
        }
        if partial {
            fail(w, rop, in_idx, ec::PARTIAL_COMPLETION);
        } else {
            ok(w, rop, in_idx);
        }
        Ok(())
    }

    async fn rop_import_move(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let mut parts: Vec<Vec<u8>> = Vec::with_capacity(5);
        for _ in 0..5 {
            let n = r.u32()? as usize;
            parts.push(r.bytes(n)?.to_vec());
        }
        let rop = id::SYNCHRONIZATION_IMPORT_MESSAGE_MOVE;
        let Some((collector, dest, _)) = self.collector_at(hs, in_idx) else {
            fail(w, rop, in_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let (src_folder_key, src_msg_key, pcl, new_key, chg) = (&parts[0], &parts[1], &parts[2], &parts[3], &parts[4]);
        let store = env.store();
        let account = env.account();
        // Outlook in Cached Mode moves the Outbox copy of a message it sent
        // with TransportSend to Sent Items this way; that copy only ever existed in its OST.
        let src_folder = resolve_folder(env, src_folder_key).await;
        // A source folder the source key does not name (FolderIdFromSourceKey null or zero) is ecNotFound,
        // checked before the message is looked up (LID 58264).
        let Some(src_folder) = src_folder else {
            fail(w, rop, in_idx, EC_NOT_FOUND);
            return Ok(());
        };
        let cur = match resolve_item(env, src_msg_key).await {
            Some(row) => store.item(account, row).await.ok().filter(|c| src_folder == c.folder_id),
            None => None,
        };
        let Some(cur) = cur else {
            fail(w, rop, in_idx, ec::SYNC_OBJECT_DELETED);
            return Ok(());
        };
        let row = cur.id;
        let guid = env.identity.repl_guid;
        // The server's PCL is compared with the client's both ways (PCL.IgnoreChange). The client's change key
        // is kept only when they hold the same changes; the client has seen the new change only when its PCL holds all
        // of the server's; and when the server's copy lacks some of the client's changes the move is still done but
        // answered with SyncClientChangeNewer (LID 54168).
        let server_pcl = match store.item_ics(account, row).await {
            Ok(it) => crate::ics::pcl_of(&guid, &it.meta, it.meta.change_cn),
            Err(_) => Vec::new(),
        };
        let client_has_server = crate::ics::pcl_covers(pcl, &server_pcl);
        let server_has_client = crate::ics::pcl_covers(&server_pcl, pcl);
        if store.move_item(account, row, dest).await.is_err() {
            fail(w, rop, in_idx, EC_ERROR);
            return Ok(());
        }
        if let Ok(it) = store.item_ics(account, row).await {
            let keep_client_key = client_has_server && server_has_client && !chg.is_empty();
            let chg_key = if keep_client_key { chg.clone() } else { pv::xid(&guid, it.meta.change_cn.max(0) as u64) };
            let list = pcl_merge(&server_pcl, &chg_key);
            let src = if new_key.is_empty() { src_msg_key.clone() } else { new_key.clone() };
            let _ = store.set_item_identity(account, row, &src, &chg_key, &list).await;
            let fai = it.item.flags.contains(Flags::ASSOCIATED);
            if client_has_server && let Some(c) = self.collector_mut(collector) {
                note_cn(c, guid, it.meta.change_cn, fai);
            }
        }
        if !server_has_client {
            fail(w, rop, in_idx, ec::SYNC_CLIENT_CHANGE_NEWER);
            return Ok(());
        }
        ok(w, rop, in_idx);
        w.u64(0);
        Ok(())
    }

    async fn rop_import_read(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let size = r.u16()? as usize;
        let mut body = r.sub(size)?;
        let rop = id::SYNCHRONIZATION_IMPORT_READ_STATE_CHANGES;
        let Some((collector, folder, _)) = self.collector_at(hs, in_idx) else {
            fail(w, rop, in_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let guid = env.identity.repl_guid;
        let store = env.store();
        let mut cns = Vec::new();
        while !body.is_empty() {
            let n = body.u16()? as usize;
            let key = body.bytes(n)?.to_vec();
            let mark_read = body.u8()? != 0;
            let Some(row) = resolve_item_in(env, folder, &key).await else { continue };
            let Ok(it) = store.item(env.account(), row).await else { continue };
            // FAI messages
            // have no read state.
            if it.folder_id != folder || it.flags.contains(Flags::ASSOCIATED) {
                continue;
            }
            let Ok(plan) = read_flag::plan(if mark_read { 0 } else { 0x04 }) else { continue };
            if env.public {
                let _ = store.set_public_read(env.access.user, row, mark_read).await;
                continue;
            }
            let Ok(now) = read_flag::receipts(env, row, it.flags, &plan).await else { continue };
            if now.contains(Flags::SEEN) == mark_read {
                continue;
            }
            let flags = if mark_read { now.with(Flags::SEEN) } else { now.without(Flags::SEEN) };
            if store.set_flags(env.account(), row, flags, None).await.is_ok()
                && let Ok(i) = store.item_ics(env.account(), row).await
            {
                cns.push(i.meta.read_cn);
            }
        }
        if let Some(c) = self.collector_mut(collector) {
            for cn in cns {
                if cn > 0 {
                    c.state.read.entry(guid).or_default().insert(cn as u64);
                }
            }
        }
        ok(w, rop, in_idx);
        Ok(())
    }
}

// ---- FastTransfer destinations ------------------------------------------------------------------------------

/// How deep attached messages may be nested; what lies deeper is left out.
const MAX_NESTING: usize = 16;

/// An embedded message under construction.
#[derive(Default)]
struct EmbedBuild {
    props: Vec<Tp>,
    recips: Vec<Vec<Tp>>,
    atts: Vec<(Vec<Tp>, Option<Box<EmbedBuild>>)>,
    /// The recipient (true) or attachment being read.
    cur: Option<(bool, Vec<Tp>)>,
    /// The message attached to this one while it is read, and once it is complete.
    inner: Option<Box<EmbedBuild>>,
    done: Option<Box<EmbedBuild>>,
    /// Messages below `MAX_NESTING` that are open.
    skip: u32,
}

impl EmbedBuild {
    /// Takes a marker that follows this message's start; `true` when it ends the message.
    fn marker(&mut self, m: u32, depth: usize) -> bool {
        if let Some(i) = &mut self.inner {
            if i.marker(m, depth + 1) {
                self.done = self.inner.take();
            }
            return false;
        }
        if self.skip > 0 {
            match m {
                mk::START_EMBED => self.skip += 1,
                mk::END_EMBED => self.skip -= 1,
                _ => {}
            }
            return false;
        }
        match m {
            mk::START_RECIP => self.cur = Some((true, Vec::new())),
            mk::END_TO_RECIP => {
                if let Some((true, p)) = self.cur.take() {
                    self.recips.push(p);
                }
            }
            mk::NEW_ATTACH => {
                self.cur = Some((false, Vec::new()));
                self.done = None;
            }
            mk::END_ATTACH => {
                if let Some((false, p)) = self.cur.take() {
                    self.atts.push((p, self.done.take()));
                }
            }
            mk::START_EMBED if depth >= MAX_NESTING => self.skip = 1,
            mk::START_EMBED => self.inner = Some(Box::default()),
            mk::END_EMBED => return true,
            _ => {}
        }
        false
    }

    fn prop(&mut self, tag: PropTag, value: PropValue) {
        match (&mut self.inner, &mut self.cur) {
            (Some(i), _) => i.prop(tag, value),
            _ if self.skip > 0 => {}
            (None, Some((_, p))) => p.push((tag, value)),
            (None, None) => self.props.push((tag, value)),
        }
    }
}

enum Mode {
    Top,
    Recip(Vec<Tp>),
    Attach { props: Vec<Tp>, embed: Option<EmbedBuild> },
}

/// A FastTransfer destination (RopFastTransferDestinationConfigure).
pub struct FxDest {
    /// Handle of the object the stream is applied to.
    pub target: u32,
    pub parser: FxParser,
    mode: Mode,
    /// Messages created from a stream into a folder: handle of the one being built.
    building: Option<u32>,
    steps: u32,
    failed: bool,
}

fn recip_from_props(props: &[Tp], row: u32) -> Recip {
    let name = text_of(props, 0x3001).or_else(|| text_of(props, 0x5FF6)).unwrap_or_default();
    let email = text_of(props, 0x39FE).filter(|e| !e.is_empty()).or_else(|| text_of(props, 0x3003)).unwrap_or_default();
    let mut extra = PropMap::new();
    for (t, v) in props {
        if !matches!(t.id(), 0x3000 | 0x0C15 | 0x3001 | 0x5FF6 | 0x3002 | 0x3003 | 0x39FE | 0x0FFF | 0x0FFE | 0x300B | 0x0FF6) {
            extra.insert(t.id(), v.clone());
        }
    }
    Recip { row_id: int_of(props, 0x3000).map_or(row, |n| n as u32), rtype: int_of(props, 0x0C15).map_or(RCPT_TO, |n| n as u8), name, email, extra }
}

fn att_from_props(props: &[Tp]) -> Att {
    let flags = int_of(props, 0x3714).unwrap_or(0);
    Att {
        name: text_of(props, 0x3707).or_else(|| text_of(props, 0x3704)).or_else(|| text_of(props, 0x3001)).unwrap_or_default(),
        content_type: text_of(props, 0x370E).unwrap_or_default(),
        content_id: text_of(props, 0x3712),
        content_location: text_of(props, 0x3713),
        inline: int_of(props, 0x7FFE).is_some_and(|v| v != 0) || flags & 4 != 0,
        is_message: int_of(props, 0x3705) == Some(5),
        data: binary_of(props, 0x3701).unwrap_or_default(),
    }
}

/// The `message/rfc822` content of an embedded message the client uploaded.
async fn build_embedded(env: &Env, e: &EmbedBuild) -> Vec<u8> {
    let mut atts = Vec::new();
    for (props, inner) in &e.atts {
        let mut a = att_from_props(props);
        if let Some(inner) = inner {
            a.data = Box::pin(build_embedded(env, inner)).await;
            a.content_type = "message/rfc822".into();
            a.is_message = true;
        }
        atts.push(a);
    }
    let recips: Vec<Recip> = e.recips.iter().enumerate().map(|(i, p)| recip_from_props(p, i as u32)).collect();
    let props: PropMap = e.props.iter().map(|(t, v)| (t.id(), v.clone())).collect();
    crate::embedded::build(env, MimeDoc::default(), None, &props, Some(&recips), Some(atts)).await
}

impl EmsmdbSession {
    pub(crate) async fn dispatch_fx_dest(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        if rop == id::FAST_TRANSFER_DESTINATION_CONFIGURE {
            let _logon = r.u8()?;
            let in_idx = r.u8()?;
            let out_idx = r.u8()?;
            let op = r.u8()?;
            let _flags = r.u8()?;
            let Some(h) = self.handle_at(hs, in_idx) else {
                fail(w, rop, out_idx, EC_NULL_OBJECT);
                return Ok(());
            };
            let supported = match (self.objects.get(&h), op) {
                (Some(Obj::Message(m)), 1 | 2) => !m.read_only,
                (Some(Obj::Folder(_)), 1..=3) => true,
                _ => false,
            };
            if !supported {
                fail(w, rop, out_idx, EC_NO_SUPPORT);
                return Ok(());
            }
            let d = FxDest { target: h, parser: FxParser::default(), mode: Mode::Top, building: None, steps: 0, failed: false };
            match self.put_output(hs, out_idx, Obj::Dest(Box::new(d))) {
                Ok(_) => ok(w, rop, out_idx),
                Err(code) => fail(w, rop, out_idx, code),
            }
            return Ok(());
        }
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let n = r.u16()? as usize;
        let mut data = r.bytes(n)?.to_vec();
        let chained = self.take_chained(r);
        let n = chained.last().map_or(n, Vec::len);
        data.extend(chained.into_iter().flatten());
        let extended = rop == id::FAST_TRANSFER_DESTINATION_PUT_BUFFER_EXTENDED;
        let Some(h) = self.handle_at(hs, idx).filter(|h| matches!(self.objects.get(h), Some(Obj::Dest(_)))) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some(Obj::Dest(mut d)) = self.objects.remove(&h) else { return Ok(()) };
        let res = self.apply_stream(env, &mut d, &data).await;
        let (steps, pending) = (d.steps, d.parser.pending());
        self.objects.insert(h, Obj::Dest(d));
        match res {
            Ok(()) => {
                ok(w, rop, idx);
                // TransferStatus: Done when every byte sent so far was consumed, Partial while an element is incomplete.
                w.u16(if pending == 0 { 3 } else { 1 });
                if extended {
                    w.u32(steps).u32(steps);
                } else {
                    w.u16(steps.min(0xFFFF) as u16).u16(steps.min(0xFFFF) as u16);
                }
                w.u8(0).u16(n as u16);
            }
            Err(code) => fail(w, rop, idx, code),
        }
        Ok(())
    }

    async fn apply_stream(&mut self, env: &Env, d: &mut FxDest, data: &[u8]) -> Result<(), u32> {
        if d.failed {
            return Err(EC_ERROR);
        }
        d.parser.push(data);
        let mut top: Vec<Tp> = Vec::new();
        let mut deletes: Vec<PropTag> = Vec::new();
        loop {
            let tok = match d.parser.next() {
                Ok(Some(t)) => t,
                Ok(None) => break,
                Err(_) => {
                    d.failed = true;
                    return Err(ec::INVALID_PARAMETER);
                }
            };
            d.steps += 1;
            let cur = d.building.unwrap_or(d.target);
            match tok {
                Tok::Marker(m) => {
                    // Inside an embedded message the markers build the embedded message, not the target.
                    if let Mode::Attach { props, embed } = &mut d.mode
                        && let Some(e) = embed
                    {
                        if e.marker(m, 1) {
                            let raw = build_embedded(env, e).await;
                            props.retain(|(t, _)| !matches!(t.id(), 0x3701 | 0x3705));
                            props.push((PropTag::new(0x3701, crate::props::pt::BINARY), PropValue::Binary(raw)));
                            props.push((PropTag::new(0x3705, crate::props::pt::LONG), PropValue::I32(5)));
                            *embed = None;
                        }
                        continue;
                    }
                    match m {
                    mk::START_MESSAGE | mk::START_FAI_MSG => {
                        // A message list into a folder: build the message in a scratch object, save at the end.
                        self.flush_top(env, d, cur, &mut top, &mut deletes).await;
                        let folder = match self.objects.get(&d.target) {
                            Some(Obj::Folder(f)) => f.id,
                            _ => {
                                d.failed = true;
                                return Err(EC_NO_SUPPORT);
                            }
                        };
                        let class = if m == mk::START_FAI_MSG { "IPM.Configuration" } else { "IPM.Note" };
                        let msg = MsgObj {
                            folder,
                            item: None,
                            class: class.into(),
                            associated: m == mk::START_FAI_MSG,
                            pending: PropMap::new(),
                            deleted: Vec::new(),
                            recips: Vec::new(),
                            recips_dirty: false,
                            atts: Vec::new(),
                            atts_dirty: false,
                            next_attach: 0,
                            read_only: false, ro_mode: false,
                            scrubbed: false, import: None,
                            embedded_of: None,
                            embedded: Default::default(), recip_cols: Vec::new(),
                        };
                        d.building = self.alloc(Obj::Message(Box::new(msg)));
                        d.mode = Mode::Top;
                    }
                    mk::END_MESSAGE => {
                        if let Some(h) = d.building.take() {
                            self.flush_top(env, d, h, &mut top, &mut deletes).await;
                            let saved = self.save_message(env, h, true).await;
                            self.objects.remove(&h);
                            if saved.is_err() {
                                d.failed = true;
                                return Err(EC_ERROR);
                            }
                        }
                    }
                    mk::START_RECIP => d.mode = Mode::Recip(Vec::new()),
                    mk::END_TO_RECIP => {
                        if let Mode::Recip(p) = std::mem::replace(&mut d.mode, Mode::Top) {
                            self.flush_top(env, d, cur, &mut top, &mut deletes).await;
                            self.add_recipient(env, cur, p).await;
                        }
                    }
                    mk::NEW_ATTACH => d.mode = Mode::Attach { props: Vec::new(), embed: None },
                    mk::START_EMBED => {
                        if let Mode::Attach { embed, .. } = &mut d.mode {
                            *embed = Some(EmbedBuild::default());
                        }
                    }
                    mk::END_ATTACH => {
                        if let Mode::Attach { props, .. } = std::mem::replace(&mut d.mode, Mode::Top) {
                            self.flush_top(env, d, cur, &mut top, &mut deletes).await;
                            if let Some(Obj::Message(m)) = self.objects.get_mut(&cur) {
                                let att = att_from_props(&props);
                                let num = int_of(&props, 0x0E21).map_or(m.next_attach, |n| n as u32);
                                m.next_attach = m.next_attach.max(num + 1);
                                m.atts.retain(|(n, _, _)| *n != num);
                                // What tells the attachment of a modified occurrence from a file, and where an attachment stands in
                                // a Rich Text body.
                                let extra = props.iter().filter(|(t, _)| matches!(t.id(), 0x370B | 0x7FFA..=0x7FFD)).map(|(t, v)| (t.id(), v.clone())).collect();
                                m.atts.push((num, att, extra));
                                m.atts_dirty = true;
                            }
                        }
                    }
                    mk::START_TOP_FLD | mk::START_SUB_FLD | mk::END_FOLDER => {
                        d.failed = true;
                        return Err(EC_NO_SUPPORT);
                    }
                    _ => {}
                    }
                }
                Tok::Prop { tag, value, .. } if tag.0 == mk::FX_DEL_PROP => {
                    let which = match value {
                        PropValue::I32(v) => v as u32,
                        _ => 0,
                    };
                    if let Some(Obj::Message(m)) = self.objects.get_mut(&cur) {
                        match which {
                            0x0E12_000D => {
                                m.recips.clear();
                                m.recips_dirty = true;
                            }
                            0x0E13_000D => {
                                m.atts = m.item.as_ref().filter(|v| v.item.blob.is_none()).map(|v| crate::pim::unseen_files(&v.item.item_class, &v.item.props)).unwrap_or_default();
                                m.atts_dirty = true;
                            }
                            _ => {}
                        }
                    }
                }
                Tok::Prop { tag, name, value } => {
                    // Meta-properties and the IncrSync headers carry no object state.
                    if (tag.id() >= 0x4000 && tag.id() < 0x4100) || tag.id() == 0 {
                        continue;
                    }
                    // The shared map is updated in place, so the PIM apply
                    // for this message and later ROPs of the session resolve it.
                    let tag = match name {
                        Some(key) => {
                            match env.named.ids_for(env.store(), env.account(), &[key], true).await.into_iter().next().flatten() {
                                Some(id) => PropTag::new(id, tag.ptype()),
                                // The id range is full: Exchange answers 0 and the property is not stored.
                                None => continue,
                            }
                        }
                        None => tag,
                    };
                    match &mut d.mode {
                        Mode::Top => top.push((tag, value)),
                        Mode::Recip(p) => p.push((tag, value)),
                        Mode::Attach { props, embed } => match embed {
                            Some(e) => e.prop(tag, value),
                            None => props.push((tag, value)),
                        },
                    }
                }
            }
        }
        let cur = d.building.unwrap_or(d.target);
        self.flush_top(env, d, cur, &mut top, &mut deletes).await;
        Ok(())
    }

    /// Applies the properties collected for the object the stream currently targets.
    async fn flush_top(&mut self, env: &Env, _d: &mut FxDest, target: u32, top: &mut Vec<Tp>, deletes: &mut Vec<PropTag>) {
        if top.is_empty() && deletes.is_empty() {
            return;
        }
        let t = match self.objects.get(&target) {
            Some(Obj::Message(_)) => Target::Message(target),
            Some(Obj::Folder(FolderObj { id })) => Target::Folder(*id),
            _ => return,
        };
        let set = std::mem::take(top);
        let del = std::mem::take(deletes);
        let problems = self.write_props(env, t, set, del).await;
        if !problems.is_empty() {
            tracing::debug!(count = problems.len(), "FastTransfer destination: some properties were not accepted");
        }
    }

    async fn add_recipient(&mut self, env: &Env, target: u32, props: Vec<Tp>) {
        let row = match self.objects.get(&target) {
            Some(Obj::Message(m)) => m.recips.len() as u32,
            _ => return,
        };
        let mut r = recip_from_props(&props, row);
        // An Exchange address resolves to the directory entry's SMTP address.
        if text_of(&props, 0x3002).is_some_and(|t| t.eq_ignore_ascii_case("EX"))
            && text_of(&props, 0x39FE).is_none_or(|e| e.is_empty())
            && let Some((name, email)) = resolve_dn(env, &r.email).await
        {
            if r.name.is_empty() {
                r.name = name;
            }
            r.email = email;
        }
        if let Some(Obj::Message(m)) = self.objects.get_mut(&target) {
            m.recips.push(r);
            m.recips_dirty = true;
        }
    }
}
