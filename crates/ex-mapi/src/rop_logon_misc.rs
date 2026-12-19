//! ROPs on the logon object that Outlook's cached mode does not use but Exchange answers: the spooler and transport
//! ROPs, per-user information, deferred action messages, owning servers and options data.
//!

use crate::env::Env;
use crate::ics::{Idset, ReplGuidSets, parse_replguid, write_replguid};
use crate::ids::StoreId;
use crate::objects::Obj;
use crate::props::{PropValue, ec};
use crate::rop::{EC_ERROR, EC_NOT_FOUND, EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::ropids as id;
use crate::wire::{Reader, WireResult, Writer};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use uuid::Uuid;

/// `ecNotInQueue`, `ecCorruptData`.
const EC_NOT_IN_QUEUE: u32 = 0x8004_0601;
const EC_CORRUPT_DATA: u32 = 0x8004_011B;
const EC_OBJECT_DELETED: u32 = 0x8004_010A;
/// `MapiLogon.WritePerUserInformation`: `dataOffset + buffer.Length > 52428800` is `ecNotEnoughMemory`.
const MAX_PER_USER_DATA: usize = 52_428_800;
/// `MapiLogon.ReadPerUserInformation`: a request for no bytes or more than 4096 gets 4096.
const MAX_PER_USER_READ: usize = 4096;
/// The longest list of per-user long term ids one GetPerUserLongTermIds answers (a 16-bit count).
const MAX_PER_USER_IDS: i64 = 0xFFFF;
/// Messages one logon may hold spooler locks on. Exchange keeps an unbounded set; a client is bounded here.
const MAX_SPOOLER_LOCKS: usize = 4096;
/// `SpoolerLockMessage` states (`RpcClientAccess.Parser.LockState`).
const LOCK_LOCKED: u8 = 0;
const LOCK_UNLOCKED: u8 = 1;
const LOCK_FINISHED: u8 = 2;
/// `MessageFlags` bits Exchange's `EnumValidator` accepts (everything but 0x4000).
const MESSAGE_FLAGS_VALID: u32 = 0x0001_BFFF;
/// `OptionsInfo.OptionsInfoHeaderSize`.
const OPTIONS_INFO_HEADER: usize = 300;
/// The ids of PidTagDamOriginalEntryId (`OriginalMessageSvrEId`), `OriginalMessageEntryId` (`HiddenPromotedProperties`) and
/// `DeferredActionMessageBackPatched`.
const DAM_ORIGINAL_SVR_EID: u16 = 0x6741;
const DAM_ORIGINAL_ENTRY_ID: u16 = 0x6646;
const DAM_BACK_PATCHED: u16 = 0x6647;

/// `Globals.GetSpoolerLockList(mailbox)`: the messages some logon holds a spooler lock on, by mailbox.
/// A mailbox is told apart by its store (the blob root) and account: two stores in one process (the tests) share account ids.
type MailboxKey = (std::path::PathBuf, i64);
static SPOOLER_LOCKS: LazyLock<Mutex<HashMap<MailboxKey, HashSet<StoreId>>>> = LazyLock::new(Default::default);

fn mailbox_key(env: &Env) -> MailboxKey {
    (env.state.store.blobs().root().to_path_buf(), env.account())
}

fn global_locks() -> std::sync::MutexGuard<'static, HashMap<MailboxKey, HashSet<StoreId>>> {
    SPOOLER_LOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The transfer state of RopReadPerUserInformation / RopWritePerUserInformation of one logon.
#[derive(Default)]
pub(crate) struct PerUserXfer {
    folder: Option<[u8; 22]>,
    data: Option<Vec<u8>>,
    pos: usize,
    replica: Option<Uuid>,
}

/// The per-logon state of the ROPs in this module, keyed like `EmsmdbSession::parked`.
#[derive(Default)]
pub(crate) struct LogonMisc {
    /// The logons RopSetSpooler succeeded on (`MapiLogon.SpoolerRights`).
    pub(crate) spooler: HashSet<u16>,
    /// The spooler locks each logon holds (`MapiLogon.spoolerLockList`), with the mailbox they are in.
    locks: HashMap<u16, HashSet<(MailboxKey, StoreId)>>,
    per_user: HashMap<u16, PerUserXfer>,
}

impl LogonMisc {
    /// Ends a logon: its spooler locks are released.
    pub(crate) fn drop_logon(&mut self, key: u16) {
        self.spooler.remove(&key);
        self.per_user.remove(&key);
        if let Some(mine) = self.locks.remove(&key) {
            release(&mine);
        }
    }

    /// Ends the session: every logon's locks go.
    pub(crate) fn drop_all(&mut self) {
        for (_, mine) in std::mem::take(&mut self.locks) {
            release(&mine);
        }
    }
}

fn release(locks: &HashSet<(MailboxKey, StoreId)>) {
    let mut g = global_locks();
    for (account, m) in locks {
        if let Some(set) = g.get_mut(account) {
            set.remove(m);
            if set.is_empty() {
                g.remove(account);
            }
        }
    }
}

/// The 22 bytes of a long term id without its two padding bytes (`StoreLongTermId.ToBytes(includePadding: false)`).
fn ltid22(l: &crate::ids::LongTermId) -> [u8; 22] {
    let mut b = [0u8; 22];
    b[..16].copy_from_slice(&l.guid.to_bytes_le());
    b[16..].copy_from_slice(&l.globcnt.to_be_bytes()[2..]);
    b
}

fn ltid_from22(b: &[u8]) -> Option<crate::ids::LongTermId> {
    if b.len() != 22 {
        return None;
    }
    let mut g = [0u8; 8];
    g[2..].copy_from_slice(&b[16..]);
    Some(crate::ids::LongTermId { guid: Uuid::from_bytes_le(b[..16].try_into().ok()?), globcnt: u64::from_be_bytes(g) })
}

fn sized<'a>(r: &mut Reader<'a>) -> WireResult<&'a [u8]> {
    let n = r.u16()? as usize;
    r.bytes(n)
}

impl EmsmdbSession {
    /// `RopHandler.Downcast<PrivateLogon>`: an empty handle slot is `ecNullObject`, any other object than a private
    /// logon `ecNotSupported`.
    pub(crate) fn private_logon_at(&self, env: &Env, hs: &[u32], idx: u8) -> Result<(), u32> {
        match self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)) {
            None => Err(EC_NULL_OBJECT),
            Some(Obj::Logon { .. }) if !env.public => Ok(()),
            Some(_) => Err(ec::NOT_SUPPORTED),
        }
    }

    /// `RopHandler.Downcast<Logon>` (a private or a public logon).
    pub(crate) fn any_logon_at(&self, hs: &[u32], idx: u8) -> Result<(), u32> {
        match self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)) {
            None => Err(EC_NULL_OBJECT),
            Some(Obj::Logon { .. }) => Ok(()),
            Some(_) => Err(ec::NOT_SUPPORTED),
        }
    }

    /// `PublicLogon` only (`Downcast<PublicLogon>`).
    pub(crate) fn public_logon_at(&self, env: &Env, hs: &[u32], idx: u8) -> Result<(), u32> {
        match self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)) {
            None => Err(EC_NULL_OBJECT),
            Some(Obj::Logon { .. }) if env.public => Ok(()),
            Some(_) => Err(ec::NOT_SUPPORTED),
        }
    }

    fn has_spooler_rights(&self) -> bool {
        self.misc.spooler.contains(&self.cur_key)
    }

    /// RopGetOwningServers.
    pub(crate) async fn rop_get_owning_servers(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::GET_OWNING_SERVERS;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let folder = StoreId::read(r)?;
        if let Err(code) = self.public_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        if folder.globcnt == 0 {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        if env.folder_row(folder).await.is_none_or(|f| env.folders.get(f).is_none()) {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        }
        ok(w, rop, idx);
        w.u16(1).u16(1).cstr(&public_replica_dn(env));
        Ok(())
    }

    /// RopPublicFolderIsGhosted. A private logon answers "not ghosted"; a
    /// public logon validates the folder like GetOwningServers and answers "not ghosted" for a folder whose content is
    /// here (all of them: this server holds every replica).
    pub(crate) async fn rop_public_folder_is_ghosted(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::PUBLIC_FOLDER_IS_GHOSTED;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let folder = StoreId::read(r)?;
        if let Err(code) = self.any_logon_at(hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        if env.public {
            if folder.globcnt == 0 {
                fail(w, rop, idx, ec::INVALID_PARAMETER);
                return Ok(());
            }
            if env.folder_row(folder).await.is_none_or(|f| env.folders.get(f).is_none()) {
                fail(w, rop, idx, EC_NOT_FOUND);
                return Ok(());
            }
        }
        ok(w, rop, idx);
        w.u8(0);
        Ok(())
    }

    /// RopGetOptionsData: the per-message and per-recipient options dialog of an address type.
    // OptionsDataBuilder: the display tables are attributes of the address template in Active Directory
    // (`CN=<type>,CN=<lcid>,CN=Address-Templates`). A type without a template answers `default(RoutingTypeOptionsData)`:
    // OptionsInfo is its 300 byte header (both sizes zero), no help data and no help file name.
    pub(crate) fn rop_get_options_data(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::GET_OPTIONS_DATA;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let address_type = r.cstr()?;
        let want_win32 = r.u8()? != 0;
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        if !want_win32 {
            fail(w, rop, idx, ec::NOT_SUPPORTED);
            return Ok(());
        }
        // `OptionsDataBuilder.QueryOptionsData` cuts the type at "=" and refuses an empty one (an ArgumentException
        // there; ecInvalidParam here rather than a dead session).
        let routing_type = address_type.split(|b| *b == b'=').next().unwrap_or_default();
        if routing_type.is_empty() {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        ok(w, rop, idx);
        // HasHelpFile-style flag byte (always 1), OptionsInfo, help data.
        w.u8(1).u16(OPTIONS_INFO_HEADER as u16).zeros(OPTIONS_INFO_HEADER).u16(0);
        Ok(())
    }

    /// RopUpdateDeferredActionMessages: the client has filed the message a deferred action message (DAM) refers to under
    /// its own entry id; the DAMs are back-patched with it and the server's copy of the message is deleted.
    // The client entry id
    // is `IdConverter.CreateEntryIdFromForeignServerId` (a first byte of 0 and at least one more byte, else CorruptData,
    // which reaches the client as ecError); an empty id from the wire is not null, so it is an error too. The `finally`
    // block soft-deletes the original message (`CreateMessageIdFromSvrEId`: 21 bytes, first byte 1, last four 0) whatever
    // happened before.
    pub(crate) async fn rop_update_deferred_action_messages(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::UPDATE_DEFERRED_ACTION_MESSAGES;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let server_id = sized(r)?;
        let client_id = sized(r)?;
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        let mut code = ec::SUCCESS;
        if client_id.len() > 1 && client_id[0] == 0 {
            if let Err(c) = back_patch(env, server_id, &client_id[1..]).await {
                code = c;
            }
        } else {
            code = EC_ERROR;
        }
        // The `finally` block.
        let original = ex_rules::props::ServerId::decode(server_id)
            .ok()
            .filter(|s| server_id.len() == 21 && s.instance == 0 && s.fid.globcnt != 0 && s.mid.globcnt != 0);
        match original {
            None => code = EC_ERROR,
            Some(s) => {
                if let Some(row) = env.item_row(s.mid).await
                    && let Ok(it) = env.store().item(env.account(), row).await
                    && env.folder_row(s.fid).await == Some(it.folder_id)
                {
                    // The store checks the delegate's right to delete the message (`MapiFolder.DeleteMessages`); an error in
                    // the `finally` block replaces the one before it.
                    let creator = env.is_creator(it.id).await;
                    if !env.message_allows(it.folder_id, creator, crate::rights::sd::DELETE, true) {
                        code = crate::rop::EC_ACCESS_DENIED;
                    } else if let Err(e) = crate::rop_folder::remove_message(env, &it, false).await {
                        tracing::warn!(error = %e, "UpdateDeferredActionMessages: the original message was not deleted");
                        code = EC_ERROR;
                    }
                }
            }
        }
        if code == ec::SUCCESS {
            ok(w, rop, idx);
        } else {
            fail(w, rop, idx, code);
        }
        Ok(())
    }

    /// RopSetSpooler: see `rop_set_spooler`; the lock state lives here.
    pub(crate) fn note_spooler(&mut self) {
        self.misc.spooler.insert(self.cur_key);
    }

    /// RopSpoolerLockMessage: MessageId, LockState.
    // SetSpooler ecNotSupported; `MapiLogon.SpoolerLockMessage` keeps the locks of the mailbox (`Globals`) and of the
    // logon: locking a held message, or releasing one this logon does not hold, is ecNotInQueue; Finished needs the message
    // in the spooler queue search folder (`FidSpoolerQ`) and clears its Submit and Unsent flags.
    pub(crate) async fn rop_spooler_lock_message(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::SPOOLER_LOCK_MESSAGE;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let message = StoreId::read(r)?;
        let state = r.u8()?;
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        if state > LOCK_FINISHED {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        if !self.has_spooler_rights() {
            fail(w, rop, idx, ec::NOT_SUPPORTED);
            return Ok(());
        }
        match self.spooler_lock(env, message, state).await {
            Ok(()) => ok(w, rop, idx),
            Err(code) => fail(w, rop, idx, code),
        }
        Ok(())
    }

    /// `MapiLogon.SpoolerLockMessage`.
    pub(crate) async fn spooler_lock(&mut self, env: &Env, message: StoreId, state: u8) -> Result<(), u32> {
        let account = mailbox_key(env);
        let key = self.cur_key;
        if state == LOCK_LOCKED {
            if self.misc.locks.get(&key).map_or(0, HashSet::len) >= MAX_SPOOLER_LOCKS {
                return Err(ec::OUT_OF_MEMORY);
            }
            let mut g = global_locks();
            if !g.entry(account.clone()).or_default().insert(message) {
                return Err(EC_NOT_IN_QUEUE);
            }
            self.misc.locks.entry(key).or_default().insert((account.clone(), message));
            return Ok(());
        }
        if !self.misc.locks.get(&key).is_some_and(|s| s.contains(&(account.clone(), message))) {
            return Err(EC_NOT_IN_QUEUE);
        }
        // Finished: Exchange's Spooler Queue is a search folder over the whole mailbox (`MapiMailbox.CreateSystemFolders`:
        // MessageFlagsActual has MSGFLAG_SUBMIT and SubmitResponsibility bit 1 is clear); the message is looked up there and
        // its Submit and Unsent flags are cleared. exmail hands a submitted message to the queue at once and never stores
        // MSGFLAG_SUBMIT, so the search folder would never hold a message: the answer is always ecNotInQueue.
        let result = if state == LOCK_FINISHED {
            let queue_is_search = env.folders.special("spoolerqueue").is_some_and(|f| env.folders.search(f).is_some());
            if queue_is_search { Ok(()) } else { Err(EC_NOT_IN_QUEUE) }
        } else {
            Ok(())
        };
        // The `finally` block: the lock goes, whatever the outcome.
        let mut g = global_locks();
        if let Some(set) = g.get_mut(&account) {
            set.remove(&message);
            if set.is_empty() {
                g.remove(&account);
            }
        }
        if let Some(mine) = self.misc.locks.get_mut(&key) {
            mine.remove(&(account, message));
            if mine.is_empty() {
                self.misc.locks.remove(&key);
            }
        }
        result
    }

    /// Releases the spooler lock of a message when the spooler aborts its submission.
    pub(crate) async fn unlock_after_abort(&mut self, env: &Env, message: StoreId) {
        if self.has_spooler_rights() {
            let _ = self.spooler_lock(env, message, LOCK_UNLOCKED).await;
        }
    }

    /// RopTransportNewMail: MessageId, FolderId, MessageClass, MessageFlags.
    pub(crate) async fn rop_transport_new_mail(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::TRANSPORT_NEW_MAIL;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let message = StoreId::read(r)?;
        let folder = StoreId::read(r)?;
        let class = r.cstr()?;
        let flags = r.u32()?;
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        if folder.globcnt == 0 || message.globcnt == 0 || !crate::rop::valid_receive_class(class, 256) || flags & !MESSAGE_FLAGS_VALID != 0 {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        if !self.has_spooler_rights() {
            fail(w, rop, idx, ec::NOT_SUPPORTED);
            return Ok(());
        }
        let found = match env.folder_row(folder).await {
            Some(f) => self.items_in(env, f, &[message]).await.into_iter().next().map(|it| (f, it)),
            None => None,
        };
        if let Some((f, it)) = found {
            // `NotificationEvents.CreateNewMailEvent`: the class is upper-cased, the flags are the spooler's.
            let ev = crate::notify::TransportMail { folder: f, item: it.id, class: String::from_utf8_lossy(class).to_uppercase(), flags };
            for n in crate::session::SESSIONS.notifiers(env.account()) {
                n.transport_new_mail(ev.clone());
            }
            ok(w, rop, idx);
        } else {
            fail(w, rop, idx, EC_NOT_FOUND);
        }
        Ok(())
    }

    /// RopGetPerUserLongTermIds: DatabaseGuid.
    pub(crate) async fn rop_get_per_user_long_term_ids(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::GET_PER_USER_LONG_TERM_IDS;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let replica = r.guid()?;
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        let Ok(rows) = env.store().per_user_foreign_of_replica(env.account(), &replica.to_bytes_le(), MAX_PER_USER_IDS).await else {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        };
        ok(w, rop, idx);
        let ids: Vec<_> = rows.iter().filter_map(|b| ltid_from22(b)).collect();
        w.u16(ids.len() as u16);
        for l in &ids {
            l.write(w);
        }
        Ok(())
    }

    /// RopGetPerUserGuid: the long term id of a public folder.
    pub(crate) async fn rop_get_per_user_guid(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::GET_PER_USER_GUID;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let l = crate::ids::LongTermId::read(r)?;
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        match env.store().per_user_foreign(env.account(), &ltid22(&l)).await {
            Ok(Some((guid, _))) if guid.len() == 16 => {
                ok(w, rop, idx);
                w.bytes(&guid);
            }
            Ok(_) => fail(w, rop, idx, EC_NOT_FOUND),
            Err(_) => fail(w, rop, idx, EC_ERROR),
        }
        Ok(())
    }

    /// RopGetAllPerUserLongTermIds: StoreLongTermId to start after.
    pub(crate) async fn rop_get_all_per_user_long_term_ids(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::GET_ALL_PER_USER_LONG_TERM_IDS;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let start = crate::ids::LongTermId::read(r)?;
        let room = self.room_after(r);
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        let start_key = ltid22(&start);
        let max = room.saturating_sub(6);
        // Each entry takes 40 bytes after the 2 byte count; one more is fetched to know whether the list went on.
        let limit = (max.saturating_sub(2) / 40 + 2).min(0xFFFF) as i64;
        let Ok(rows) = env.store().per_user_foreign_from(env.account(), &start_key, limit).await else {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        };
        let mut used = 2usize;
        let mut entries = Vec::new();
        let mut finished = true;
        for e in rows.iter().filter(|e| e.folder_ltid != start_key) {
            used += 40;
            if used > max {
                finished = false;
                break;
            }
            if let (Some(l), Ok(g)) = (ltid_from22(&e.folder_ltid), <[u8; 16]>::try_from(e.replica_guid.as_slice())) {
                entries.push((l, Uuid::from_bytes_le(g)));
            }
        }
        ok(w, rop, idx);
        w.u8(u8::from(finished)).u16(entries.len() as u16);
        for (l, g) in &entries {
            l.write(w);
            w.guid(g);
        }
        Ok(())
    }

    /// RopReadPerUserInformation: FolderId (long term), WantIfChanged, DataOffset, MaxDataSize.
    pub(crate) async fn rop_read_per_user_information(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::READ_PER_USER_INFORMATION;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let l = crate::ids::LongTermId::read(r)?;
        let _want_if_changed = r.u8()?;
        let offset = r.u32()? as usize;
        let max = r.u16()? as usize;
        if let Err(code) = self.any_logon_at(hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        let max = if max == 0 || max > MAX_PER_USER_READ { MAX_PER_USER_READ } else { max };
        let key = ltid22(&l);
        let st = self.misc.per_user.entry(self.cur_key).or_default();
        if st.folder != Some(key) || st.data.is_none() || st.pos != offset {
            *st = PerUserXfer::default();
            st.folder = Some(key);
            let loaded = if env.public { resident_per_user(env, &l).await.map(|d| Some((Vec::new(), d))) } else { env.store().per_user_foreign(env.account(), &key).await.map_err(|_| ()) };
            match loaded {
                Ok(found) => st.data = Some(found.map(|(_, idset)| idset).unwrap_or_default()),
                Err(_) => {
                    *st = PerUserXfer::default();
                    fail(w, rop, idx, EC_ERROR);
                    return Ok(());
                }
            }
        }
        let data = st.data.as_deref().unwrap_or_default();
        if offset != st.pos {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        }
        let n = max.min(data.len() - st.pos);
        let chunk = data[st.pos..st.pos + n].to_vec();
        st.pos += n;
        let finished = st.pos == data.len();
        if finished {
            *st = PerUserXfer::default();
        }
        ok(w, rop, idx);
        w.u8(u8::from(finished)).u16(chunk.len() as u16).bytes(&chunk);
        Ok(())
    }

    /// RopWritePerUserInformation: FolderId (long term), HasFinished, DataOffset, Data, and for a private logon at offset 0
    /// the ReplicaGuid.
    // RopHandler.WritePerUserInformation: ecInvalidParam for a missing or empty replica GUID at offset 0 on a private
    // logon (the wire carries it nowhere else); MapiLogon.WritePerUserInformation: the transfer restarts for another folder or
    // offset, an offset that is not where the transfer is is ecError, 52428800 bytes at most (ecNotEnoughMemory), and when
    // HasFinished is set the data is parsed as a REPLGUID IDSET (ecCorruptData) and saved as the foreign entry.
    pub(crate) async fn rop_write_per_user_information(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::WRITE_PER_USER_INFORMATION;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let l = crate::ids::LongTermId::read(r)?;
        let finished = r.u8()? != 0;
        let offset = r.u32()? as usize;
        let data = sized(r)?;
        let replica = if offset == 0 && !env.public { Some(r.guid()?) } else { None };
        if let Err(code) = self.any_logon_at(hs, idx) {
            fail(w, rop, idx, code);
            return Ok(());
        }
        if offset == 0 && !env.public && replica.is_none_or(|g| g.is_nil()) {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let key = ltid22(&l);
        let st = self.misc.per_user.entry(self.cur_key).or_default();
        if offset == 0 {
            st.replica = replica;
        }
        if st.folder != Some(key) || st.data.is_none() || st.pos != offset {
            st.folder = Some(key);
            st.data = Some(Vec::new());
            st.pos = 0;
        }
        if offset != st.pos {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        }
        if offset + data.len() > MAX_PER_USER_DATA {
            fail(w, rop, idx, ec::OUT_OF_MEMORY);
            return Ok(());
        }
        if let Some(buf) = st.data.as_mut() {
            // MemoryStream.Write at the position: overwrites what is there and extends.
            let end = st.pos + data.len();
            if buf.len() < end {
                buf.resize(end, 0);
            }
            buf[st.pos..end].copy_from_slice(data);
            st.pos = end;
        }
        if !finished {
            ok(w, rop, idx);
            return Ok(());
        }
        let buf = st.data.take().unwrap_or_default();
        let replica_guid = st.replica.unwrap_or_default();
        let sets: ReplGuidSets = match parse_replguid(&buf) {
            Ok(s) => s,
            Err(_) => {
                fail(w, rop, idx, EC_CORRUPT_DATA);
                return Ok(());
            }
        };
        if env.public {
            *st = PerUserXfer::default();
            match save_resident_per_user(env, &l, &sets).await {
                Ok(()) => ok(w, rop, idx),
                Err(code) => fail(w, rop, idx, code),
            }
            return Ok(());
        }
        let idset = write_replguid(&sets);
        let same = matches!(
            env.store().per_user_foreign(env.account(), &key).await,
            Ok(Some((g, old))) if g == replica_guid.to_bytes_le() && old == idset
        );
        if !same && env.store().per_user_foreign_put(env.account(), &key, &replica_guid.to_bytes_le(), &idset).await.is_err() {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        }
        *st = PerUserXfer::default();
        ok(w, rop, idx);
        Ok(())
    }
}

/// `PerUser.LoadResident(mailbox, user, folder).ReadUnreadIdSetBytes` of a public logon: a REPLGUID IDSET of the change
/// numbers of the messages the user has read (what exmail keeps per user is the read flag of the message). An unknown
/// folder or a user without state is the empty set.
async fn resident_per_user(env: &Env, l: &crate::ids::LongTermId) -> Result<Vec<u8>, ()> {
    let Some(folder) = public_folder_of(env, l).await else { return Ok(Vec::new()) };
    let store = env.store();
    let read = store.public_read_items(env.access.user, folder).await.map_err(|_| ())?;
    let (_, items) = store.ics_items(env.account(), folder, None).await.map_err(|_| ())?;
    let cns = Idset::from_values(items.iter().filter(|i| read.contains(&i.item.id) && i.meta.change_cn > 0).map(|i| i.meta.change_cn as u64));
    let mut sets = ReplGuidSets::new();
    sets.insert(env.identity.repl_guid, cns);
    Ok(write_replguid(&sets))
}

/// The `PerUser.CreateResident` half of `MapiLogon.WritePerUserInformation` on a public logon: every message of the
/// folder is read for the user exactly when its change number is in the uploaded set.
async fn save_resident_per_user(env: &Env, l: &crate::ids::LongTermId, sets: &ReplGuidSets) -> Result<(), u32> {
    let Some(folder) = public_folder_of(env, l).await else { return Err(EC_OBJECT_DELETED) };
    let store = env.store();
    let user = env.access.user;
    let read = store.public_read_items(user, folder).await.map_err(|_| EC_ERROR)?;
    let (_, items) = store.ics_items(env.account(), folder, None).await.map_err(|_| EC_ERROR)?;
    let uploaded = sets.get(&env.identity.repl_guid);
    for it in items.iter().filter(|i| i.meta.change_cn > 0) {
        let want = uploaded.is_some_and(|s| s.contains(it.meta.change_cn as u64));
        if want != read.contains(&it.item.id) {
            store.set_public_read(user, it.item.id, want).await.map_err(|_| EC_ERROR)?;
        }
    }
    Ok(())
}

async fn public_folder_of(env: &Env, l: &crate::ids::LongTermId) -> Option<i64> {
    let row = env.folder_row(env.identity.id_from_long_term(l)?).await?;
    env.store().folder(env.account(), row).await.ok().map(|f| f.id)
}

/// `PublicLogon.GetReplicaServerInfo`: the personalized server redirect DN of the public folder mailbox with the
/// "Microsoft Public MDB" database below it (`ExchangeRpcClientAccess.CreatePersonalizedServer`: `<mailbox guid>@<domain>`).
fn public_replica_dn(env: &Env) -> String {
    let domain = env.identity.address.rsplit('@').next().unwrap_or_default();
    let server = format!("{}@{}", env.identity.mailbox_guid.hyphenated(), domain).to_lowercase();
    let dn = env.identity.server_dn();
    let parent = dn.rsplit_once('/').map_or(dn.as_str(), |(p, _)| p);
    format!("{parent}/cn={server}/cn=Microsoft Public MDB")
}

/// The first half of `MailboxSession.UpdateDeferredActionMessages`: every message of the Deferred Action folder whose
/// original message server id is `server_id` gets the client's entry id and is marked back-patched.
async fn back_patch(env: &Env, server_id: &[u8], client_entry_id: &[u8]) -> Result<(), u32> {
    let Some(folder) = env.folders.special("deferredaction") else { return Err(EC_NOT_FOUND) };
    // The DAMs are written through the caller's session: a delegate needs the right to change them.
    if !env.folder_allows(folder, crate::rights::sd::WRITE_PROPERTY, true) {
        return Err(crate::rop::EC_ACCESS_DENIED);
    }
    let overlays = env.store().folder_item_overlays(env.account(), folder).await.map_err(|_| EC_ERROR)?;
    let mut hits: Vec<i64> = overlays
        .iter()
        .filter(|(_, blobs)| {
            crate::pv::from_blobs(blobs)
                .get(&DAM_ORIGINAL_SVR_EID)
                .is_some_and(|v| matches!(v, PropValue::Binary(b) | PropValue::ServerId(b) if b == server_id))
        })
        .map(|(item, _)| *item)
        .collect();
    hits.sort_unstable();
    for item in hits {
        let set = [crate::pv::to_blob(DAM_ORIGINAL_ENTRY_ID, &PropValue::Binary(client_entry_id.to_vec())), crate::pv::to_blob(DAM_BACK_PATCHED, &PropValue::Bool(true))];
        env.store().set_item_overlay(env.account(), item, &set, &[]).await.map_err(|_| EC_ERROR)?;
    }
    Ok(())
}
