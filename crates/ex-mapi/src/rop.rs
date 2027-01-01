//! ROP dispatcher and the per-session server object (handle) table.
//!
//! A ROP buffer ([`crate::ext::RopBuffer`]) holds ROP requests back to back plus the client's server object
//! handle table. Responses are written in the same order into a response buffer; handle table slots named by
//! `OutputHandleIndex` receive the handles of newly created objects.
//!
//! The handlers live in `rop_*.rs` (folders, tables, properties and streams, messages); this module holds the
//! session state, the dispatch loop and the store-level ROPs (logon, receive folders, ids).

use crate::env::{Env, Folders};
use crate::ids::{MailboxIdentity, StoreId, fid_for_folder_row};
use crate::named::NamedMap;
use crate::notify::{self, NotifyShared, Registration, Scope};
use crate::rights::Access;
use crate::objects::Obj;
use crate::props::{Cell, PropTag, PropValue, Style, ec, encode_string8, pt, write_row};
use crate::ropids as id;
use crate::wire::{Reader, WireResult, Writer};
use ex_http::AppState;
use ex_store::FolderRole;
use std::collections::HashMap;
use std::sync::Arc;

pub use crate::ropids::{BUFFER_TOO_SMALL as ROP_BUFFER_TOO_SMALL, LOGON as ROP_LOGON, RELEASE as ROP_RELEASE};

/// `ecNullObject`: the handle does not refer to a live object.
pub const EC_NULL_OBJECT: u32 = 0x0000_04B9;
/// `ecNotFound` as used for missing messages and folders.
pub const EC_NOT_FOUND: u32 = ec::NOT_FOUND;
/// `ecError` for unspecific failures.
pub const EC_ERROR: u32 = 0x8000_4005;
/// `ecAccessDenied`.
pub const EC_ACCESS_DENIED: u32 = ec::ACCESS_DENIED;
/// `ecDuplicateName`.
pub const EC_DUPLICATE_NAME: u32 = 0x8004_0604;
/// `ecNoSupport` (MAPI_E_NO_SUPPORT): the object cannot do this.
pub const EC_NO_SUPPORT: u32 = ec::NOT_SUPPORTED;
/// `ecTooBig`.
pub const EC_TOO_BIG: u32 = 0x8004_0305;
/// The value of an unused slot in the server object handle table.
pub const INVALID_HANDLE: u32 = 0xFFFF_FFFF;

/// LogonFlags (MS-OXCSTOR 2.2.1.1.1).
const LOGON_PRIVATE: u8 = 0x01;
/// ResponseFlags: Reserved | OwnerRight | SendAsRight (MS-OXCSTOR 2.2.1.1.3).
/// LogonResponseFlags.
const RESPONSE_LOCALIZED: u8 = 0x01;
const RESPONSE_OWNER: u8 = 0x02;
const RESPONSE_SEND_AS: u8 = 0x04;
/// OpenFlags.Public of RopLogon.
const OPEN_FLAG_PUBLIC: u32 = 0x0000_0002;
const OPEN_FLAG_ALTERNATE_SERVER: u32 = 0x0000_0100;
const OPEN_FLAG_IGNORE_HOME_MDB: u32 = 0x0000_0200;
const OPEN_FLAG_NO_LOCALIZATION: u32 = 0x0008_0000;
const OPEN_FLAG_XFOREST_MOVE: u32 = 0x0020_0000;
const OPEN_FLAG_MAILBOX_GUID: u32 = 0x0040_0000;
const OPEN_FLAG_CLI_WITH_PER_MDB_FIX: u32 = 0x0100_0000;
const LOGON_GHOSTED: u8 = 0x04;
const LOGON_MBX_GUIDS: u8 = 0x20;

fn validate_private_logon(logon_flags: u8, open_flags: u32, essdn: &str) -> Result<(), u32> {
    if logon_flags & LOGON_GHOSTED != 0 && open_flags & OPEN_FLAG_MAILBOX_GUID != 0 {
        return Err(ec::INVALID_PARAMETER);
    }
    if open_flags & (OPEN_FLAG_PUBLIC | OPEN_FLAG_ALTERNATE_SERVER | OPEN_FLAG_IGNORE_HOME_MDB) != 0 {
        return Err(ec::INVALID_PARAMETER);
    }
    if open_flags & OPEN_FLAG_CLI_WITH_PER_MDB_FIX == 0 {
        return Err(ec::INVALID_PARAMETER);
    }
    if open_flags & (OPEN_FLAG_NO_LOCALIZATION | OPEN_FLAG_XFOREST_MOVE) != 0 {
        return Err(ec::NOT_IMPLEMENTED);
    }
    // Lookups by mailbox GUID are not implemented either.
    if logon_flags & LOGON_MBX_GUIDS != 0 || open_flags & OPEN_FLAG_MAILBOX_GUID != 0 {
        return Err(ec::NOT_IMPLEMENTED);
    }
    // `LegacyDN.IsValidLegacyDN`; the empty DN stays "my own mailbox" for clients that omit it.
    if !essdn.is_empty() && !(essdn.starts_with('/') && essdn.to_ascii_lowercase().contains("/cn=")) {
        return Err(ec::INVALID_PARAMETER);
    }
    Ok(())
}
/// At most this many live server objects per session.
pub const MAX_OBJECTS: usize = 4096;

/// Key of the session's own mailbox in [`EmsmdbSession::parked`]: what a ROP with an unknown LogonId runs against.
const PRIMARY: u16 = 0x100;

/// What belongs to one logon (RopLogon): the mailbox it is on, its folder index and named property map, and
/// what the authenticated user may do there.
#[derive(Clone)]
pub struct LogonState {
    pub identity: Arc<MailboxIdentity>,
    pub named: Arc<NamedMap>,
    pub folders: Arc<Folders>,
    pub folders_modseq: Option<i64>,
    pub access: Arc<Access>,
    /// A public folder logon (the public pseudo-account) rather than a mailbox.
    pub public: bool,
}

/// State of one EMSMDB session: who is logged in and which server objects the client holds.
///
/// A session can hold several logons (MS-OXCROPS: LogonId in every ROP). `identity`, `named`, `folders`,
/// `folders_modseq` and `access` are the working copy of the logon being served right now; the others are
/// parked in `parked` and swapped in when a ROP names them.
pub struct EmsmdbSession {
    pub identity: Arc<MailboxIdentity>,
    /// The authenticated user's own mailbox (never changes).
    pub own: Arc<MailboxIdentity>,
    /// Code page of the client (from Connect), used for PtypString8 values.
    pub cpid: u32,
    pub(crate) objects: HashMap<u32, Obj>,
    next_handle: u32,
    pub(crate) named: Arc<NamedMap>,
    pub(crate) folders: Arc<Folders>,
    folders_modseq: Option<i64>,
    pub(crate) access: Arc<Access>,
    pub(crate) cur_key: u16,
    parked: HashMap<u16, LogonState>,
    pub(crate) regs: Vec<Registration>,
    pub(crate) notify_since: Option<i64>,
    pub notify: Arc<NotifyShared>,
    /// Bytes still available in the response of the ROP being executed.
    pub(crate) room: usize,
    /// The data of the chained request buffers, which the last ROP of the request continues with ([`Self::take_chained`]).
    pub(crate) chained: Vec<Vec<u8>>,
    /// Set by handlers that changed folders; the folder index is reloaded before the next ROP.
    pub(crate) folders_dirty: bool,
    /// Logon of the session, once done (needed by notification handling).
    pub(crate) logged_on: bool,
    /// The low 16 bits of the connection id: what `RopPending` carries.
    pub(crate) session_id: u16,
    /// Spooler rights, spooler locks and per-user transfers of the logons.
    pub(crate) misc: crate::rop_logon_misc::LogonMisc,
    /// The mailbox each private logon recorded a `LastLogonTime` for; the logoff time is written when it ends.
    activity: HashMap<u8, (ex_store::Store, i64)>,
}

impl Drop for EmsmdbSession {
    fn drop(&mut self) {
        // An abandoned `MapiLogon` releases its spooler locks.
        self.misc.drop_all();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            for (_, (store, account)) in std::mem::take(&mut self.activity) {
                rt.spawn(async move {
                    let _ = store.record_logoff(account).await;
                });
            }
        }
    }
}

/// Size of `RopPending`: RopId and the session id.
const PENDING_SIZE: usize = 3;

/// The connection ids of this process.
static LAST_CONNECTION_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn next_session_id() -> u16 {
    let n = LAST_CONNECTION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1);
    ((1 + n % 268_435_456) & 0xFFFF) as u16
}

/// Result of executing a ROP buffer.
#[derive(Debug, Default)]
pub struct Executed {
    /// Concatenated ROP responses.
    pub rops: Vec<u8>,
    /// The server object handle table to return.
    pub handles: Vec<u32>,
    /// The request a further pass of a chained Execute runs (`RopDriver.CreateFakeRopRequest`): the last ROP again,
    /// when it can hand out more (see [`fake_request`]).
    pub fake: Option<Vec<u8>>,
    /// The RopId of every ROP executed in this pass, for the completion log line.
    pub rop_ids: Vec<u8>,
}

/// After the ROPs, the last one may make a "fake" request that a chained Execute
/// runs as a further pass (ExchangeDispatch.Execute). RopFastTransferSourceGetBufferBase.CreateFakeRopRequest: a
/// successful RopFastTransferSourceGetBuffer that asked with BufferSize 0xBABE (ReadMaximum) and left the transfer
/// Partial or NoRoom asks again, with the same input.
// RopQueryRows and RopReadStream chain too in Exchange (not done here).
fn fake_request(req: &[u8], resp: &[u8]) -> Option<Vec<u8>> {
    const STATUS_PARTIAL: u16 = 1;
    const STATUS_NO_ROOM: u16 = 2;
    if req.first() != Some(&id::FAST_TRANSFER_SOURCE_GET_BUFFER) || req.get(3..5) != Some(&[0xBE, 0xBA][..]) {
        return None;
    }
    if resp.first() != Some(&id::FAST_TRANSFER_SOURCE_GET_BUFFER) || resp.get(2..6) != Some(&[0, 0, 0, 0][..]) {
        return None;
    }
    let status = u16::from_le_bytes(resp.get(6..8)?.try_into().ok()?);
    matches!(status, STATUS_PARTIAL | STATUS_NO_ROOM).then(|| req.to_vec())
}

pub(crate) fn fail(w: &mut Writer, rop: u8, idx: u8, code: u32) {
    w.u8(rop).u8(idx).u32(code);
}

/// `ecDstNullObject`: the destination handle of a dual-input ROP (CopyTo, CopyProperties, CopyToStream, MoveCopyMessages,
/// MoveFolder, CopyFolder) is not an object.
pub(crate) const EC_DST_NULL_OBJECT: u32 = 0x0000_0503;

/// The failure of a dual-input ROP whose destination handle is missing: the destination handle index (four bytes)
/// follows the code (`FailedCopyToResult`, `MoveCopyMessagesResult` and the others). The result's own handle index is
/// the source's (`DualInputRop.SourceHandleTableIndex`).
pub(crate) fn fail_dst_null(w: &mut Writer, rop: u8, src_idx: u8, dst_idx: u8) {
    w.u8(rop).u8(src_idx).u32(EC_DST_NULL_OBJECT).u32(u32::from(dst_idx));
}

/// The bytes a failed response carries after the code, for the ROPs whose result classes serialize their payload
/// whatever the code is. The `CreateStandardFailedResult` / `CreateFailedResult` of `MoveCopyMessagesResult`,
/// `MoveFolderResult`, `CopyFolderResult`, `DeleteMessagesResult`, `HardDeleteMessagesResult`, `EmptyFolderResult`,
/// `HardEmptyFolderResult`, `DeleteFolderResult`, `SetReadFlagsResult` (PartialCompletion), `ReadStreamResult`,
/// `WriteStreamResult`, `WriteCommitStreamResult` (a zero 16-bit count), `WriteStreamExtendedResult` (32-bit count),
/// `CopyToStreamResult` (BytesRead and BytesWritten), `FailedFastTransferSourceGetBufferResult` (an Error transfer
/// status, progress, steps, move-user flag and data size) and `FastTransferDestinationPutBufferResult`.
fn failed_tail(rop: u8) -> &'static [u8] {
    match rop {
        id::MOVE_COPY_MESSAGES
        | id::MOVE_FOLDER
        | id::COPY_FOLDER
        | id::DELETE_MESSAGES
        | id::HARD_DELETE_MESSAGES
        | id::EMPTY_FOLDER
        | id::HARD_DELETE_MESSAGES_AND_SUBFOLDERS
        | id::DELETE_FOLDER
        | id::SET_READ_FLAGS => &[0],
        id::READ_STREAM | id::WRITE_STREAM | id::WRITE_AND_COMMIT_STREAM => &[0, 0],
        id::WRITE_STREAM_EXTENDED => &[0; 4],
        id::COPY_TO_STREAM => &[0; 16],
        id::FAST_TRANSFER_SOURCE_GET_BUFFER | id::FAST_TRANSFER_DESTINATION_PUT_BUFFER => &[0; 9],
        _ => &[],
    }
}

/// Completes a bare failure response (RopId, handle index, code) with the payload Exchange serializes after it.
fn pad_failed_result(rop: u8, resp: &mut Writer) {
    let b = resp.as_slice();
    let code = match b {
        [r, _, c0, c1, c2, c3] if *r == rop => u32::from_le_bytes([*c0, *c1, *c2, *c3]),
        // With ecDstNullObject the destination handle index is already there.
        [r, _, c0, c1, c2, c3, _, _, _, _] if *r == rop && u32::from_le_bytes([*c0, *c1, *c2, *c3]) == EC_DST_NULL_OBJECT => EC_DST_NULL_OBJECT,
        _ => return,
    };
    if code != 0 {
        resp.bytes(failed_tail(rop));
    }
}

pub(crate) fn ok(w: &mut Writer, rop: u8, idx: u8) {
    w.u8(rop).u8(idx).u32(ec::SUCCESS);
}

/// `EmsmdbConstants.MaxRopBufferSize`: one pass of the ROP driver never writes more.
const PASS_BUFFER: usize = 32767;

impl EmsmdbSession {
    /// Room for the response of the ROP just parsed: the pass room less the input still to execute.
    pub(crate) fn room_after(&self, r: &Reader<'_>) -> usize {
        self.room.saturating_sub(r.remaining())
    }

    /// The further data chunks of the ROP just parsed: those of the chained buffers when it is the last of the request.
    pub(crate) fn take_chained(&mut self, r: &Reader<'_>) -> Vec<Vec<u8>> {
        if r.is_empty() { std::mem::take(&mut self.chained) } else { Vec::new() }
    }

    pub fn new(identity: MailboxIdentity, cpid: u32) -> Self {
        let identity = Arc::new(identity);
        let access = Arc::new(Access::owner(identity.account_id, identity.display_name.clone(), identity.address_book_entry_id()));
        let primary = LogonState {
            identity: identity.clone(),
            named: Arc::new(NamedMap::default()),
            folders: Arc::new(Folders::default()),
            folders_modseq: None,
            access: access.clone(),
            public: false,
        };
        Self {
            identity: identity.clone(),
            own: identity,
            cpid,
            objects: HashMap::new(),
            next_handle: 1,
            named: primary.named.clone(),
            folders: primary.folders.clone(),
            folders_modseq: None,
            access,
            cur_key: PRIMARY,
            parked: HashMap::from([(PRIMARY, primary)]),
            regs: Vec::new(),
            notify_since: None,
            notify: Arc::new(NotifyShared::default()),
            room: 0,
            chained: Vec::new(),
            folders_dirty: false,
            logged_on: false,
            session_id: next_session_id(),
            misc: Default::default(),
            activity: HashMap::new(),
        }
    }

    pub fn object_count(&self) -> usize {
        self.objects.len()
    }

    pub(crate) fn alloc(&mut self, obj: Obj) -> Option<u32> {
        if self.objects.len() >= MAX_OBJECTS {
            return None;
        }
        let mut h = self.next_handle;
        while self.objects.contains_key(&h) || h == INVALID_HANDLE || h == 0 {
            h = h.wrapping_add(1);
        }
        self.next_handle = h.wrapping_add(1);
        self.objects.insert(h, obj);
        Some(h)
    }

    /// The live handle in table slot `idx`.
    pub(crate) fn handle_at(&self, hs: &[u32], idx: u8) -> Option<u32> {
        let h = *hs.get(idx as usize)?;
        self.objects.contains_key(&h).then_some(h)
    }

    /// Stores a new object and puts its handle in slot `idx`.
    pub(crate) fn put_output(&mut self, hs: &mut [u32], idx: u8, obj: Obj) -> Result<u32, u32> {
        if idx as usize >= hs.len() {
            return Err(ec::INVALID_PARAMETER);
        }
        let h = self.alloc(obj).ok_or(ec::OUT_OF_MEMORY)?;
        // The slot previously held another object of the client's: that one stays alive until released.
        hs[idx as usize] = h;
        Ok(h)
    }

    /// Writes the working copy back to the parked table.
    fn sync_out(&mut self) {
        let st = LogonState {
            identity: self.identity.clone(),
            named: self.named.clone(),
            folders: self.folders.clone(),
            folders_modseq: self.folders_modseq,
            access: self.access.clone(),
            public: self.parked.get(&self.cur_key).is_some_and(|p| p.public),
        };
        self.parked.insert(self.cur_key, st);
    }

    /// Makes the logon `key` the one ROPs run against.
    fn activate(&mut self, key: u16) {
        let key = if self.parked.contains_key(&key) { key } else { PRIMARY };
        if key == self.cur_key {
            return;
        }
        self.sync_out();
        if let Some(st) = self.parked.get(&key).cloned() {
            self.identity = st.identity;
            self.named = st.named;
            self.folders = st.folders;
            self.folders_modseq = st.folders_modseq;
            self.access = st.access;
            self.cur_key = key;
            self.folders_dirty = false;
        }
    }

    /// The parked key a ROP's LogonId runs against (the primary logon for ids nobody logged on with).
    fn key_for(&self, logon_id: u8) -> u16 {
        if self.parked.contains_key(&u16::from(logon_id)) { u16::from(logon_id) } else { PRIMARY }
    }

    /// Ends the logon `logon_id` (released or replaced).
    fn drop_logon(&mut self, logon_id: u8) {
        let key = u16::from(logon_id);
        self.misc.drop_logon(key);
        if self.parked.remove(&key).is_some() && self.cur_key == key {
            // Fall back to the primary state; the working copy is reloaded from it.
            self.cur_key = u16::MAX;
            self.activate(PRIMARY);
        }
    }

    /// Loads (or reloads) what handlers need to know about the active logon's mailbox.
    async fn make_env(&mut self, state: &AppState) -> Env {
        let account = self.identity.account_id;
        self.named.load(&state.store, account).await;
        let modseq = state.store.modseq(account).await.ok();
        if self.folders_dirty || self.folders_modseq.is_none() || modseq != self.folders_modseq {
            match Folders::load(&state.store, account).await {
                Ok(f) => {
                    self.folders = Arc::new(f);
                    self.folders_modseq = modseq;
                    self.folders_dirty = false;
                }
                Err(e) => tracing::error!(error = %e, "folder index unavailable"),
            }
        }
        // Rights granted or withdrawn since the logon apply to the next request.
        if (self.access.user != self.access.mailbox || self.parked.get(&self.cur_key).is_some_and(|p| p.public))
            && let Some(snap) = crate::dir::snapshot(state).await
        {
            self.access = Arc::new(self.access.refreshed(snap));
        }
        Env {
            state: state.clone(),
            identity: self.identity.clone(),
            named: self.named.clone(),
            folders: self.folders.clone(),
            cpid: self.cpid,
            access: self.access.clone(),
            public: self.parked.get(&self.cur_key).is_some_and(|p| p.public),
        }
    }

    /// Executes the ROPs of one request buffer. `max_out` bounds the response ROP bytes (`cbMaxRopOut`).
    /// `is_fake`: a further pass of a chained Execute (the request is [`Executed::fake`] of the pass before).
    pub async fn execute(&mut self, state: &AppState, rops: &[u8], mut handles: Vec<u32>, max_out: usize, is_fake: bool) -> Executed {
        let mut env = self.make_env(state).await;
        let mut out = Writer::new();
        let mut r = Reader::new(rops);
        let mut too_small = false;
        let mut rop_ids: Vec<u8> = Vec::new();
        // The last ROP executed and its response, while every ROP so far succeeded in being parsed.
        let mut last: Option<(usize, Vec<u8>)> = None;
        while !r.is_empty() {
            let start = r.pos();
            let mut resp = Writer::new();
            // Every ROP gets what is left of the pass buffer (at most 32767 bytes, minus the
            // two-byte size, the handle table and the three bytes RopBufferTooSmall needs) and must leave room for the
            // unexecuted input of the buffer; handlers subtract that with `room_after`.
            let pass_cap = PASS_BUFFER.saturating_sub(2 + 4 * handles.len());
            let pass_used = if out.len() < pass_cap { out.len() } else { 0 };
            self.room = max_out.saturating_sub(out.len()).min(pass_cap - pass_used).saturating_sub(3);
            // The ROP's LogonId (the byte after the RopId) selects the mailbox it runs against.
            if let Some(&lid) = rops.get(start + 1) {
                let key = self.key_for(lid);
                if key != self.cur_key {
                    self.activate(key);
                    env = self.make_env(state).await;
                }
            }
            let step = self.one_rop(&env, &mut r, &mut handles, &mut resp).await;
            if step.is_ok() {
                pad_failed_result(rops.get(start).copied().unwrap_or(0), &mut resp);
            }
            rop_ids.extend(rops.get(start).copied());
            log_rop(rops.get(start).copied(), resp.as_slice(), &step);
            if self.folders_dirty || env.identity.account_id != self.identity.account_id {
                env = self.make_env(state).await;
            }
            // Space for what the server could not do: tell the client how much room is needed.
            if out.len() + resp.len() > max_out {
                let rest = &rops[start..];
                // RopBufferTooSmall is 3 bytes; the rest of the space carries the unexecuted request.
                let room = max_out.saturating_sub(out.len() + 3);
                let mut w = Writer::new();
                w.u8(id::BUFFER_TOO_SMALL).u16(resp.len().min(u16::MAX as usize) as u16);
                w.bytes(&rest[..rest.len().min(room)]);
                out.bytes(w.as_slice());
                too_small = true;
                break;
            }
            out.bytes(resp.as_slice());
            if step.is_err() {
                last = None;
                break;
            }
            last = Some((start, resp.into_vec()));
        }
        let fake = match &last {
            Some((start, resp)) if !too_small => fake_request(&rops[*start..r.pos()], resp),
            _ => None,
        };
        // Pending notifications ride along with the responses (RopNotify), if there is room.
        // The
        // queue belongs to the whole connection (any logon), so it is the session's, whatever logon the ROPs used.
        // Not in a fake pass, nor when the pass makes a fake request.
        if !is_fake && fake.is_none() && self.logged_on && !self.regs.is_empty() && !too_small && max_out.saturating_sub(out.len()) >= PENDING_SIZE {
            let mut n = Writer::new();
            let since = self.notify_since.unwrap_or(0);
            let budget = max_out - out.len() - PENDING_SIZE;
            let now = notify::collect(&env, &self.regs, &mut self.objects, &self.notify, since, budget, &mut n).await;
            self.notify_since = Some(now);
            if out.len() + n.len() + PENDING_SIZE <= max_out {
                out.bytes(n.as_slice());
                if self.notify.has_queued() {
                    out.u8(id::PENDING).u16(self.session_id);
                }
            } else if !n.is_empty() {
                // Keep them for the next request: mark everything dirty again.
                self.notify.poke(None);
                self.notify_since = Some(since);
            }
        }
        self.chained = Vec::new();
        Executed { rops: out.into_vec(), handles, fake, rop_ids }
    }

    /// Parses and executes one ROP. `Err` means the remaining buffer cannot be walked any further.
    async fn one_rop(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = r.u8()?;
        match rop {
            id::RELEASE => self.rop_release(env, r, hs).await,
            id::LOGON => self.rop_logon(env, r, hs, w).await,
            id::GET_RECEIVE_FOLDER => self.rop_get_receive_folder(env, r, hs, w).await,
            id::SET_RECEIVE_FOLDER => self.rop_set_receive_folder(env, r, hs, w).await,
            id::GET_RECEIVE_FOLDER_TABLE => self.rop_get_receive_folder_table(env, r, hs, w).await,
            id::SET_SPOOLER => self.rop_set_spooler(env, r, hs, w),
            id::GET_STORE_STATE => self.rop_get_store_state(r, hs, w),
            id::GET_EFFECTIVE_RIGHTS => self.rop_get_effective_rights(env, r, hs, w).await,
            id::LONG_TERM_ID_FROM_ID => self.rop_long_term_id_from_id(env, r, hs, w),
            id::ID_FROM_LONG_TERM_ID => self.rop_id_from_long_term_id(env, r, hs, w),
            id::GET_ADDRESS_TYPES => self.rop_get_address_types(r, hs, w),
            id::SET_TRANSPORT => self.rop_set_transport(env, r, hs, w),
            id::GET_OWNING_SERVERS => self.rop_get_owning_servers(env, r, hs, w).await,
            id::PUBLIC_FOLDER_IS_GHOSTED => self.rop_public_folder_is_ghosted(env, r, hs, w).await,
            id::GET_OPTIONS_DATA => self.rop_get_options_data(env, r, hs, w),
            id::UPDATE_DEFERRED_ACTION_MESSAGES => self.rop_update_deferred_action_messages(env, r, hs, w).await,
            id::SPOOLER_LOCK_MESSAGE => self.rop_spooler_lock_message(env, r, hs, w).await,
            id::TRANSPORT_NEW_MAIL => self.rop_transport_new_mail(env, r, hs, w).await,
            id::GET_PER_USER_LONG_TERM_IDS => self.rop_get_per_user_long_term_ids(env, r, hs, w).await,
            id::GET_PER_USER_GUID => self.rop_get_per_user_guid(env, r, hs, w).await,
            id::GET_ALL_PER_USER_LONG_TERM_IDS => self.rop_get_all_per_user_long_term_ids(env, r, hs, w).await,
            id::READ_PER_USER_INFORMATION => self.rop_read_per_user_information(env, r, hs, w).await,
            id::WRITE_PER_USER_INFORMATION => self.rop_write_per_user_information(env, r, hs, w).await,
            id::REGISTER_NOTIFICATION => self.rop_register_notification(env, r, hs, w).await,
            id::OPEN_FOLDER | id::CREATE_FOLDER | id::DELETE_FOLDER | id::MOVE_FOLDER | id::COPY_FOLDER | id::EMPTY_FOLDER | id::HARD_DELETE_MESSAGES_AND_SUBFOLDERS | id::GET_HIERARCHY_TABLE
            | id::GET_CONTENTS_TABLE | id::DELETE_MESSAGES | id::HARD_DELETE_MESSAGES | id::MOVE_COPY_MESSAGES | id::SET_SEARCH_CRITERIA | id::GET_SEARCH_CRITERIA | id::SET_READ_FLAGS
            | id::GET_RULES_TABLE | id::GET_PERMISSIONS_TABLE | id::MODIFY_PERMISSIONS | id::MODIFY_RULES => self.dispatch_folder(env, rop, r, hs, w).await,
            id::SET_COLUMNS | id::SORT_TABLE | id::RESTRICT | id::QUERY_ROWS | id::GET_STATUS | id::QUERY_POSITION | id::SEEK_ROW | id::SEEK_ROW_BOOKMARK | id::SEEK_ROW_FRACTIONAL
            | id::CREATE_BOOKMARK | id::FREE_BOOKMARK | id::FIND_ROW | id::ABORT | id::RESET_TABLE | id::QUERY_COLUMNS_ALL | id::EXPAND_ROW | id::COLLAPSE_ROW | id::GET_COLLAPSE_STATE
            | id::SET_COLLAPSE_STATE => self.dispatch_table(env, rop, r, hs, w).await,
            id::GET_PROPERTIES_SPECIFIC | id::GET_PROPERTIES_ALL | id::GET_PROPERTIES_LIST | id::SET_PROPERTIES | id::SET_PROPERTIES_NO_REPLICATE | id::DELETE_PROPERTIES
            | id::DELETE_PROPERTIES_NO_REPLICATE | id::GET_PROPERTY_IDS_FROM_NAMES | id::GET_NAMES_FROM_PROPERTY_IDS | id::QUERY_NAMED_PROPERTIES | id::COPY_PROPERTIES | id::COPY_TO
            | id::OPEN_STREAM | id::READ_STREAM | id::WRITE_STREAM | id::WRITE_AND_COMMIT_STREAM | id::WRITE_STREAM_EXTENDED | id::SEEK_STREAM | id::SET_STREAM_SIZE | id::GET_STREAM_SIZE | id::COMMIT_STREAM
            | id::CLONE_STREAM | id::COPY_TO_STREAM | id::LOCK_REGION_STREAM | id::UNLOCK_REGION_STREAM => self.dispatch_prop(env, rop, r, hs, w).await,
            id::OPEN_MESSAGE | id::CREATE_MESSAGE | id::SAVE_CHANGES_MESSAGE | id::REMOVE_ALL_RECIPIENTS | id::MODIFY_RECIPIENTS | id::READ_RECIPIENTS | id::RELOAD_CACHED_INFORMATION
            | id::SET_MESSAGE_READ_FLAG | id::SET_MESSAGE_FLAGS | id::GET_MESSAGE_STATUS | id::SET_MESSAGE_STATUS | id::GET_ATTACHMENT_TABLE | id::OPEN_ATTACHMENT | id::CREATE_ATTACHMENT | id::DELETE_ATTACHMENT
            | id::SAVE_CHANGES_ATTACHMENT | id::OPEN_EMBEDDED_MESSAGE | id::GET_VALID_ATTACHMENTS | id::SUBMIT_MESSAGE | id::TRANSPORT_SEND | id::ABORT_SUBMIT => {
                self.dispatch_msg(env, rop, r, hs, w).await
            }
            id::SYNCHRONIZATION_CONFIGURE
            | id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_BEGIN
            | id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_CONTINUE
            | id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_END
            | id::SYNCHRONIZATION_GET_TRANSFER_STATE
            | id::SYNCHRONIZATION_OPEN_COLLECTOR
            | id::SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE
            | id::SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE
            | id::SYNCHRONIZATION_IMPORT_DELETES
            | id::SYNCHRONIZATION_IMPORT_MESSAGE_MOVE
            | id::SYNCHRONIZATION_IMPORT_READ_STATE_CHANGES
            | id::GET_LOCAL_REPLICA_IDS
            | id::SET_LOCAL_REPLICA_MIDSET_DELETED
            | id::TELL_VERSION
            | id::FAST_TRANSFER_SOURCE_GET_BUFFER
            | id::FAST_TRANSFER_SOURCE_COPY_MESSAGES
            | id::FAST_TRANSFER_SOURCE_COPY_FOLDER
            | id::FAST_TRANSFER_SOURCE_COPY_TO
            | id::FAST_TRANSFER_SOURCE_COPY_PROPERTIES
            | id::FAST_TRANSFER_DESTINATION_CONFIGURE
            | id::FAST_TRANSFER_DESTINATION_PUT_BUFFER
            | id::FAST_TRANSFER_DESTINATION_PUT_BUFFER_EXTENDED => self.dispatch_ics(env, rop, r, hs, w).await,
            other => self.rop_not_supported(other, r, hs, w),
        }
    }

    /// Answers a ROP this server does not implement with `ecNotSupported`, consuming exactly its request.
    pub(crate) fn rop_not_supported(&mut self, rop: u8, r: &mut Reader<'_>, _hs: &[u32], w: &mut Writer) -> WireResult<()> {
        let mut probe = r.clone();
        id::skip_request(rop, &mut probe)?;
        let used = probe.pos() - r.pos();
        let req = r.bytes(used)?;
        // Request layout after the RopId: LogonId, then handle indexes. The echoed index is the output index for
        // ROPs that create an object, otherwise the (first) input index.
        let creates = matches!(
            rop,
            id::SYNCHRONIZATION_CONFIGURE
                | id::SYNCHRONIZATION_OPEN_COLLECTOR
                | id::SYNCHRONIZATION_GET_TRANSFER_STATE
                | id::FAST_TRANSFER_SOURCE_COPY_MESSAGES
                | id::FAST_TRANSFER_SOURCE_COPY_FOLDER
                | id::FAST_TRANSFER_SOURCE_COPY_TO
                | id::FAST_TRANSFER_SOURCE_COPY_PROPERTIES
                | id::FAST_TRANSFER_DESTINATION_CONFIGURE
                | id::OPEN_EMBEDDED_MESSAGE
                | id::CLONE_STREAM
        );
        let echoed = if creates { req.get(2).copied() } else { req.get(1).copied() }.unwrap_or(0);
        w.u8(rop).u8(echoed).u32(ec::NOT_SUPPORTED);
        Ok(())
    }

    async fn rop_release(&mut self, _env: &Env, r: &mut Reader<'_>, hs: &mut [u32]) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        if let Some(h) = hs.get(idx as usize).copied() {
            self.release_handle(h).await;
        }
        Ok(())
    }

    /// Frees an object (committing streams that were written to).
    pub(crate) async fn release_handle(&mut self, h: u32) {
        if let Some(Obj::Stream(_)) = self.objects.get(&h) {
            self.commit_stream_handle(h);
        }
        if let Some(Obj::Logon { logon_id }) = self.objects.remove(&h) {
            if let Some((store, account)) = self.activity.remove(&logon_id) {
                let _ = store.record_logoff(account).await;
            }
            // A released (abandoned) `MapiLogon` loses its spooler rights and releases its spooler locks.
            self.misc.drop_logon(u16::from(logon_id));
            // Releasing the logon object ends the logon (the primary one stays as the fallback state).
            if logon_id != 0 || self.cur_key != 0 {
                self.drop_logon(logon_id);
            }
        }
        self.regs.retain(|r| r.handle != h && !matches!(r.scope, Scope::Table { handle, .. } if handle == h));
        // Attachments and streams of a message die with it.
        let orphans: Vec<u32> = self
            .objects
            .iter()
            .filter(|(_, o)| match o {
                Obj::Attachment(a) => a.msg == h,
                Obj::Stream(s) => s.owner == h,
                _ => false,
            })
            .map(|(k, _)| *k)
            .collect();
        for o in orphans {
            self.objects.remove(&o);
        }
    }

    /// RopLogon. Every logon id of the session has its
    /// own mailbox, folder index and access; the ROPs that follow name the logon they run against.
    async fn rop_logon(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let logon_id = r.u8()?;
        let out_idx = r.u8()?;
        let logon_flags = r.u8()?;
        let open_flags = r.u32()?;
        let _store_state = r.u32()?;
        let essdn_size = r.u16()? as usize;
        let essdn = r.bytes(essdn_size)?;
        let essdn = String::from_utf8_lossy(essdn.strip_suffix(&[0]).unwrap_or(essdn)).into_owned();

        if out_idx as usize >= hs.len() {
            fail(w, id::LOGON, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let private = logon_flags & LOGON_PRIVATE != 0;
        // A public logon needs OpenFlags.Public and no Private flag.
        if !private && open_flags & OPEN_FLAG_PUBLIC == 0 {
            fail(w, id::LOGON, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        if private && let Err(code) = validate_private_logon(logon_flags, open_flags, &essdn) {
            fail(w, id::LOGON, out_idx, code);
            return Ok(());
        }
        let own = self.own.clone();
        let opened = if private { crate::logon::private(&env.state, &own, &essdn).await } else { crate::logon::public(&env.state, &own).await };
        let opened = match opened {
            Ok(o) => o,
            Err(code) => {
                fail(w, id::LOGON, out_idx, code);
                return Ok(());
            }
        };
        if !private && let Err(e) = env.store().ensure_public_system_folders().await {
            tracing::error!(error = %e, "public folder system folders unavailable");
            fail(w, id::LOGON, out_idx, ec::LOGON_FAILED);
            return Ok(());
        }
        // "If the client specifies an active LogonID, the current logon is released and replaced."
        let old: Vec<u32> = self.objects.iter().filter(|(_, o)| matches!(o, Obj::Logon { logon_id: l } if *l == logon_id)).map(|(h, _)| *h).collect();
        for h in old {
            self.release_handle(h).await;
        }
        self.drop_logon(logon_id);
        let key = u16::from(logon_id);
        self.sync_out();
        let identity = Arc::new(opened.identity);
        self.parked.insert(
            key,
            LogonState {
                identity: identity.clone(),
                named: Arc::new(NamedMap::default()),
                folders: Arc::new(Folders::default()),
                folders_modseq: None,
                access: Arc::new(opened.access),
                public: !private,
            },
        );
        self.cur_key = u16::MAX;
        self.activate(key);
        let state = env.state.clone();
        let new_env = self.make_env(&state).await;
        let folder_ids: Vec<StoreId> = if private {
            match new_env.folders.logon_folder_ids() {
                Some(f) => f.to_vec(),
                None => {
                    tracing::error!("RopLogon: special folders unavailable");
                    self.drop_logon(logon_id);
                    fail(w, id::LOGON, out_idx, ec::GENERAL_FAILURE);
                    return Ok(());
                }
            }
        } else {
            let f = &new_env.folders;
            let fid = |v: Option<i64>| v.map_or(StoreId::new(0, 0), fid_for_folder_row);
            vec![
                fid(f.role(FolderRole::Root)),
                fid(f.role(FolderRole::MsgFolderRoot)),
                fid(f.special("nonipm")),
                fid(f.special("eforms")),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
                StoreId::new(0, 0),
            ]
        };
        if let Err(code) = self.put_output(hs, out_idx, Obj::Logon { logon_id }) {
            self.drop_logon(logon_id);
            fail(w, id::LOGON, out_idx, code);
            return Ok(());
        }
        if private && let Err(e) = new_env.store().send_quota_report(new_env.account()).await {
            tracing::warn!(error = %e, "quota report at logon failed");
        }
        if private {
            let _ = new_env.store().record_logon(new_env.account()).await;
            self.activity.insert(logon_id, (new_env.store().clone(), new_env.account()));
        }
        self.logged_on = true;
        w.u8(id::LOGON).u8(out_idx).u32(ec::SUCCESS).u8(logon_flags & LOGON_PRIVATE);
        for fid in &folder_ids {
            fid.write(w);
        }
        if private {
            // Owner rights mean FullAccess (or the own mailbox), SendAs comes from the directory.
            let flags = RESPONSE_LOCALIZED | if self.access.full { RESPONSE_OWNER } else { 0 } | if self.access.send_as { RESPONSE_SEND_AS } else { 0 };
            w.u8(flags).guid(&self.identity.mailbox_guid);
            w.u16(crate::ids::LOCAL_REPLID).guid(&self.identity.repl_guid);
            write_logon_time(w, chrono::Utc::now());
            // GwartTime: no routing table, a constant is fine ("the client does not interpret it").
            w.u64(1).u32(0);
        } else {
            w.u16(crate::ids::LOCAL_REPLID).guid(&self.identity.repl_guid).guid(&self.identity.mailbox_guid);
        }
        Ok(())
    }

    /// RopGetReceiveFolder: the folder a message class is delivered to and the stored class that matched.
    // The class returned is the stored (upper-case) one.
    async fn rop_get_receive_folder(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let class = r.cstr()?;
        if !matches!(self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)), Some(Obj::Logon { .. })) {
            fail(w, id::GET_RECEIVE_FOLDER, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        if !valid_receive_class(class, 256) {
            fail(w, id::GET_RECEIVE_FOLDER, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let found = match env.store().receive_folder(env.account(), &String::from_utf8_lossy(class)).await {
            Ok(f) => f,
            Err(_) => {
                fail(w, id::GET_RECEIVE_FOLDER, idx, EC_ERROR);
                return Ok(());
            }
        };
        let Some(entry) = found else {
            fail(w, id::GET_RECEIVE_FOLDER, idx, EC_NOT_FOUND);
            return Ok(());
        };
        ok(w, id::GET_RECEIVE_FOLDER, idx);
        fid_for_folder_row(entry.folder_id).write(w);
        w.cstr(&entry.message_class);
        Ok(())
    }

    /// RopSetReceiveFolder: FolderId, then the message class.
    async fn rop_set_receive_folder(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::SET_RECEIVE_FOLDER;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let folder = StoreId::read(r)?;
        let class = r.cstr()?;
        if !matches!(self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)), Some(Obj::Logon { .. })) {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        if !valid_receive_class(class, 256) {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
        } else if class.eq_ignore_ascii_case(b"IPM") || class.eq_ignore_ascii_case(b"Report.IPM") {
            fail(w, rop, idx, EC_ACCESS_DENIED);
        } else if folder.raw() == 0 && class.is_empty() {
            fail(w, rop, idx, EC_ERROR);
        } else if !env.access.full {
            fail(w, rop, idx, EC_ACCESS_DENIED);
        } else {
            // A zero folder id removes the class; any other id must name a folder of this mailbox.
            let row = if folder.raw() == 0 {
                None
            } else {
                match env.folder_row(folder).await {
                    Some(row) => Some(row),
                    None => {
                        fail(w, rop, idx, EC_NOT_FOUND);
                        return Ok(());
                    }
                }
            };
            match env.store().set_receive_folder(env.account(), &String::from_utf8_lossy(class), row).await {
                Ok(()) => ok(w, rop, idx),
                Err(ex_store::Error::NotFound) => fail(w, rop, idx, EC_NOT_FOUND),
                Err(_) => fail(w, rop, idx, EC_ERROR),
            }
        }
        Ok(())
    }

    /// RopGetReceiveFolderTable: one row per stored class: PidTagFolderId, PidTagMessageClass (ANSI), PidTagLastModificationTime.
    async fn rop_get_receive_folder_table(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        if !matches!(self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)), Some(Obj::Logon { .. })) {
            fail(w, id::GET_RECEIVE_FOLDER_TABLE, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        let Ok(table) = env.store().receive_folders(env.account()).await else {
            fail(w, id::GET_RECEIVE_FOLDER_TABLE, idx, EC_ERROR);
            return Ok(());
        };
        ok(w, id::GET_RECEIVE_FOLDER_TABLE, idx);
        w.u32(table.len() as u32);
        let cols = [PropTag::new(0x6748, pt::I8), PropTag::new(0x001A, pt::STRING8), PropTag::new(0x3008, pt::SYSTIME)];
        for e in table {
            let cells = [
                Cell::Value(PropValue::I64(fid_for_folder_row(e.folder_id).raw() as i64)),
                Cell::Value(PropValue::Str8(e.message_class.into_bytes())),
                Cell::Value(PropValue::SysTime(crate::pv::filetime(e.modified))),
            ];
            write_row(w, &cols, &cells, Style::Rop);
        }
        Ok(())
    }

    /// RopSetSpooler: marks the logon as the spooler's.
    fn rop_set_spooler(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        if !matches!(self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)), Some(Obj::Logon { .. })) {
            fail(w, id::SET_SPOOLER, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        if !env.access.full {
            fail(w, id::SET_SPOOLER, idx, ec::LOGON_FAILED);
            return Ok(());
        }
        self.note_spooler();
        ok(w, id::SET_SPOOLER, idx);
        Ok(())
    }

    fn rop_get_store_state(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        if self.handle_at(hs, idx).is_none() {
            fail(w, id::GET_STORE_STATE, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        ok(w, id::GET_STORE_STATE, idx);
        w.u32(0);
        Ok(())
    }

    fn rop_long_term_id_from_id(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let oid = StoreId::read(r)?;
        if self.handle_at(hs, idx).is_none() {
            fail(w, id::LONG_TERM_ID_FROM_ID, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        match env.identity.long_term_id(oid) {
            Some(l) => {
                ok(w, id::LONG_TERM_ID_FROM_ID, idx);
                l.write(w);
            }
            None => fail(w, id::LONG_TERM_ID_FROM_ID, idx, EC_NOT_FOUND),
        }
        Ok(())
    }

    fn rop_id_from_long_term_id(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let l = crate::ids::LongTermId::read(r)?;
        if self.handle_at(hs, idx).is_none() {
            fail(w, id::ID_FROM_LONG_TERM_ID, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        match env.identity.id_from_long_term(&l) {
            Some(s) => {
                ok(w, id::ID_FROM_LONG_TERM_ID, idx);
                s.write(w);
            }
            None => fail(w, id::ID_FROM_LONG_TERM_ID, idx, EC_NOT_FOUND),
        }
        Ok(())
    }

    fn rop_get_address_types(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        if self.handle_at(hs, idx).is_none() {
            fail(w, id::GET_ADDRESS_TYPES, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        // AddressTypeCount (2), AddressTypeSize (2), AddressTypes: null-terminated strings.
        let types = ["EX", "SMTP", "X400"];
        let size: usize = types.iter().map(|t| t.len() + 1).sum();
        ok(w, id::GET_ADDRESS_TYPES, idx);
        w.u16(types.len() as u16).u16(size as u16);
        for t in types {
            w.cstr(t);
        }
        Ok(())
    }

    /// RopSetTransport (0x6D): the folder the transport takes submitted messages from.
    // The result is the folder id (SuccessfulSetTransportResult).
    fn rop_set_transport(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        if let Err(code) = self.private_logon_at(env, hs, idx) {
            fail(w, id::SET_TRANSPORT, idx, code);
            return Ok(());
        }
        let Some(fid) = env.folders.role(FolderRole::Outbox).map(fid_for_folder_row) else {
            fail(w, id::SET_TRANSPORT, idx, EC_NOT_FOUND);
            return Ok(());
        };
        ok(w, id::SET_TRANSPORT, idx);
        fid.write(w);
        Ok(())
    }

    async fn rop_register_notification(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let logon_id = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let types = r.u16()?;
        if types & 0x0400 != 0 {
            r.skip(1)?;
        }
        let whole = r.u8()? != 0;
        let (fid, mid) = if whole { (None, None) } else { (Some(StoreId::read(r)?), Some(StoreId::read(r)?)) };
        let rop = id::REGISTER_NOTIFICATION;
        let Some(input) = self.handle_at(hs, in_idx) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if self.regs.len() >= notify::MAX_REGISTRATIONS {
            fail(w, rop, out_idx, ec::OUT_OF_MEMORY);
            return Ok(());
        }
        let scope = match (self.objects.get(&input), fid, mid) {
            (Some(Obj::Table(t)), _, _) => match t.folder() {
                Some(folder) => Scope::Table { handle: 0, folder },
                None => {
                    fail(w, rop, out_idx, EC_NO_SUPPORT);
                    return Ok(());
                }
            },
            (_, None, _) => Scope::Store,
            (_, Some(f), m) => {
                let Some(folder) = env.folder_row(f).await else {
                    fail(w, rop, out_idx, EC_NOT_FOUND);
                    return Ok(());
                };
                if env.folders.get(folder).is_none() {
                    fail(w, rop, out_idx, EC_NOT_FOUND);
                    return Ok(());
                }
                let item = match m {
                    Some(m) => env.item_row(m).await,
                    None => None,
                };
                match item {
                    Some(item) => Scope::Message(folder, item),
                    None => Scope::Folder(folder),
                }
            }
        };
        let h = match self.put_output(hs, out_idx, Obj::Notify) {
            Ok(h) => h,
            Err(code) => {
                fail(w, rop, out_idx, code);
                return Ok(());
            }
        };
        let scope = match scope {
            Scope::Table { folder, .. } => Scope::Table { handle: h, folder },
            s => s,
        };
        self.add_registration(env, Registration { handle: h, logon_id, types, scope }).await;
        ok(w, rop, out_idx);
        Ok(())
    }

    /// Starts reporting the changes `reg` asks for.
    pub(crate) async fn add_registration(&mut self, env: &Env, reg: Registration) {
        if self.regs.is_empty() {
            self.notify.forget();
        }
        self.notify.watch(env.store(), env.account()).await;
        if self.notify_since.is_none() {
            // Cannot await here; the baseline is taken lazily by the first collection (modseq 0 would replay
            // history), so use the account change counter captured when the environment was built.
            self.notify_since = Some(env_modseq_hint(self, env));
        }
        self.regs.push(reg);
        self.notify.start(env.store(), env.account());
    }
}

/// The change counter the environment was built at (the folder index remembers it).
fn env_modseq_hint(s: &EmsmdbSession, _env: &Env) -> i64 {
    s.folders_modseq.unwrap_or(0)
}

/// The LogonTime structure (MS-OXCROPS 2.2.3.1.2.1).
pub fn write_logon_time(w: &mut Writer, t: chrono::DateTime<chrono::Utc>) {
    use chrono::{Datelike, Timelike};
    w.u8(t.second() as u8).u8(t.minute() as u8).u8(t.hour() as u8);
    w.u8(t.weekday().num_days_from_sunday() as u8).u8(t.day() as u8).u8(t.month() as u8).u16(t.year() as u16);
}

/// Size, count and quota properties of the private store object, from what the store counts. The `Mailbox`
/// properties `MessageSize`, `DeletedMessageSize`, `DeletedNormalMessageSize`, `DeletedMessageCount` and the quota values in
/// KB (`ProhibitReceiveQuota`, `ProhibitSendQuota`, `StorageQuotaLimit` = the warning quota; an unlimited quota is not set),
/// `StorageLimitInformation` (0x66A4) is not here: the store never sets it (nothing in `Microsoft.Exchange.Server.Storage.*`
/// references it besides its definition; the lab prints `StorageLimitStatus` empty above and below the limits), so it is not found.
pub async fn store_usage_property(env: &Env, tag: PropTag) -> Option<PropValue> {
    let id = tag.id();
    if !matches!(id, 0x0E08 | 0x6640 | 0x669B | 0x669C | 0x3FF5 | 0x666A | 0x666D | 0x666E | 0x682D | 0x3430 | 0x3431) {
        return None;
    }
    let store = env.store();
    let kb = |l: ex_store::Limit| l.0.map(|b| PropValue::I32(i32::try_from(b / 1024).unwrap_or(i32::MAX)));
    let sized = |n: u64| match tag.ptype() {
        pt::I8 => Some(PropValue::I64(i64::try_from(n).unwrap_or(i64::MAX))),
        pt::LONG | pt::UNSPECIFIED => Some(PropValue::I32(i32::try_from(n).unwrap_or(i32::MAX))),
        _ => None,
    };
    match id {
        0x3430 | 0x3431 if matches!(tag.ptype(), pt::SYSTIME | pt::UNSPECIFIED) => {
            let oof = ex_pim::Oof::load(store, env.account()).await.ok()?;
            let at = match (oof.state, oof.start, oof.end) {
                (ex_pim::OofState::Scheduled, Some(s), Some(e)) => Some(if id == 0x3430 { s } else { e }),
                _ => None,
            };
            Some(PropValue::SysTime(at.map_or(0, crate::pv::filetime)))
        }
        0x0E08 => sized(store.usage(env.account()).await.ok()?.size),
        0x669B | 0x669C => sized(store.usage(env.account()).await.ok()?.deleted_size),
        0x6640 if matches!(tag.ptype(), pt::LONG | pt::UNSPECIFIED) => Some(PropValue::I32(i32::try_from(store.usage(env.account()).await.ok()?.deleted_items).unwrap_or(i32::MAX))),
        0x3FF5 => kb(store.effective_quotas(env.account()).await.ok()?.issue_warning),
        0x666A => kb(store.effective_quotas(env.account()).await.ok()?.prohibit_send_receive),
        // The send quota, never above the one that stops receiving too.
        0x666E => {
            let q = store.effective_quotas(env.account()).await.ok()?;
            kb(ex_store::Limit(match (q.prohibit_send.0, q.prohibit_send_receive.0) {
                (Some(send), Some(all)) => Some(send.min(all)),
                (send, all) => send.or(all),
            }))
        }
        // PidTagMaxMessageSize (0x682D) MailboxInfo.MaxMessageSize, both in KB.
        0x666D | 0x682D if matches!(tag.ptype(), pt::LONG | pt::UNSPECIFIED) => {
            let own = ex_http::directory(&env.state).snapshot().await.ok()?.mailbox_limits(env.account());
            let sizes = ex_directory::mailboxlimits::MessageSizes::load(store, own).await.ok()?;
            let bytes = if id == 0x666D { sizes.send } else { sizes.message() };
            Some(PropValue::I32(i32::try_from(bytes / 1024).unwrap_or(i32::MAX)))
        }
        _ => None,
    }
}

/// Properties of the private mailbox store object (MS-OXCSTOR 2.2.2). Anything not listed is not found.
// TODO(M1): mailbox sizes/counts and quotas from ex-store; OOF state from the stored settings.
pub fn store_property(identity: &MailboxIdentity, cpid: u32, tag: PropTag) -> Cell {
    let id = identity;
    let v = match tag.id() {
        0x3001 | 0x661C => PropValue::Unicode(id.display_name.clone()),
        0x0FFE => PropValue::I32(1), // PidTagObjectType: MAPI_STORE
        0x0FFB => PropValue::Binary(id.store_entry_id()),
        0x661B | 0x6619 => PropValue::Binary(id.address_book_entry_id()),
        0x0FF8..=0x0FFA => PropValue::Binary(id.mailbox_guid.as_bytes().to_vec()),
        0x340E => PropValue::I32(0), // PidTagStoreState: no restrictions
        // STORE_ENTRYID_UNIQUE | STORE_RTF_OK | STORE_UNICODE_OK | STORE_HTML_OK | STORE_LOCAL_STORE-less.
        // TODO(live): confirm the mask Outlook expects from a 2016+ server.
        0x340D => PropValue::I32(0x0005_0011u32 as i32),
        0x66A1 | 0x6705 => PropValue::I32(0x0409),
        0x66C3 => PropValue::I32(cpid as i32),
        0x661D => PropValue::Bool(false),
        0x6638 => {
            let mut b = crate::ids::LOCAL_REPLID.to_le_bytes().to_vec();
            b.extend_from_slice(&id.repl_guid.to_bytes_le());
            PropValue::Binary(b)
        }
        // PidTagMailboxDSGuid (a mailbox property, the GUID of the mailbox in the directory).
        0x6707 => PropValue::Binary(id.mailbox_guid.to_bytes_le().to_vec()),
        0x0E5C => PropValue::Bool(true),
        _ => return Cell::not_found(),
    };
    // The caller may ask for the 8-bit variant of a string property.
    match (&v, tag.ptype()) {
        (PropValue::Unicode(s), pt::STRING8) => Cell::Value(PropValue::Str8(encode_string8(s, cpid))),
        (_, t) if t == v.ptype() || t == pt::UNSPECIFIED => Cell::Value(v),
        _ => Cell::not_found(),
    }
}

/// One log line per ROP for diagnosing clients: a failed ROP (non-zero ReturnValue) at debug, the others at trace, and a
/// ROP the server could not parse (the rest of the request is dropped) as a warning.
fn log_rop(rop: Option<u8>, resp: &[u8], step: &WireResult<()>) {
    let rop = rop.unwrap_or(0xFF);
    if let Err(e) = step {
        tracing::warn!(rop = format_args!("0x{rop:02X}"), error = %e, "ROP could not be parsed; rest of the request dropped");
        return;
    }
    // Response layout of almost every ROP: RopId, handle index, ReturnValue (u32).
    let Some(ec) = resp.get(2..6).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) else {
        tracing::trace!(rop = format_args!("0x{rop:02X}"), "ROP");
        return;
    };
    if ec != 0 {
        tracing::debug!(rop = format_args!("0x{rop:02X}"), ec = format_args!("0x{ec:08X}"), "ROP failed");
    } else {
        tracing::trace!(rop = format_args!("0x{rop:02X}"), "ROP ok");
    }
}

/// MS-OXCSTOR 2.2.1.2.1 (`MessageClassHelper.IsValidMessageClass`): printable ASCII, no leading, trailing or adjacent
/// periods, shorter than `limit` bytes.
pub(crate) fn valid_receive_class(class: &[u8], limit: usize) -> bool {
    class.len() < limit
        && class.iter().all(|b| (32..=126).contains(b))
        && !class.starts_with(b".")
        && !class.ends_with(b".")
        && !class.windows(2).any(|w| w == b"..")
}
