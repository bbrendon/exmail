//! ICS and FastTransfer ROPs (MS-OXCFXICS, MS-OXCROPS 2.2.12 and 2.2.13): download contexts, state upload,
//! transfer state, FastTransfer sources and replica ids. The per-user ROPs are in [`crate::rop_logon_misc`]. The upload side
//! imports and FastTransfer destinations) is in [`crate::rop_ics_up`].

use crate::env::Env;
use crate::fx::{Atom, AtomQueue};
use crate::ics::IcsState;
use crate::ics_sync::{self, CopyGen, CopySpec, Gen, MsgSnapshot, SYNC_RESERVED, SyncCfg};
use crate::ids::StoreId;
use crate::objects::Obj;
use crate::props::{PropTag, ec};
use crate::restrict::Restriction;
use crate::rop::{EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::ropids as id;
use crate::wire::{Reader, WireResult, Writer};

/// TransferStatus values (2.2.3.1.1.5.2).
const STATUS_PARTIAL: u16 = 1;
const STATUS_NO_ROOM: u16 = 2;
const STATUS_DONE: u16 = 3;

/// Bytes of a GetBuffer response besides the transfer data.
const GET_BUFFER_OVERHEAD: usize = 15;
/// Largest state property accepted from a client.
const MAX_STATE: usize = 32 * 1024 * 1024;

/// A state property being uploaded (RopSynchronizationUploadStateStream*).
#[derive(Debug)]
pub struct StateUpload {
    pub tag: u32,
    pub buf: Vec<u8>,
}

pub enum SourceKind {
    /// ICS download: the plan is made when the first buffer is requested.
    Sync(SyncCfg),
    /// RopFastTransferSourceCopy*: the spec and the SendOptions.
    Copy(CopySpec, u8),
    /// A stream that was complete from the start (a transfer state).
    Static,
}

/// A FastTransfer source object.
pub struct FxSource {
    pub kind: SourceKind,
    pub queue: AtomQueue,
    pub stream_gen: Option<Gen>,
    pub started: bool,
    pub finished: bool,
    pub done_steps: u32,
    pub total_steps: u32,
    /// The state uploaded before the download starts.
    pub state: IcsState,
    /// The state the client has after the whole stream was received (once planned).
    pub final_state: Option<IcsState>,
    pub upload: Option<StateUpload>,
}

impl FxSource {
    pub fn new(kind: SourceKind) -> Self {
        Self { kind, queue: AtomQueue::default(), stream_gen: None, started: false, finished: false, done_steps: 0, total_steps: 1, state: IcsState::default(), final_state: None, upload: None }
    }

    pub fn from_atoms(atoms: Vec<Atom>) -> Self {
        let mut s = Self::new(SourceKind::Static);
        s.queue.push_all(atoms);
        s.started = true;
        s.finished = true;
        s
    }

    fn contents(&self) -> bool {
        matches!(&self.kind, SourceKind::Sync(c) if c.contents)
    }

    /// Plans the stream on first use.
    async fn prepare(&mut self, env: &Env) -> Result<(), u32> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        match &self.kind {
            SourceKind::Sync(cfg) => {
                let (stream_gen, head, st) = ics_sync::plan(env, cfg.clone(), &self.state).await?;
                self.queue.push_all(head);
                self.total_steps = stream_gen.steps_total().max(1);
                self.stream_gen = Some(stream_gen);
                self.final_state = Some(st);
            }
            SourceKind::Copy(spec, so) => {
                let g = CopyGen::new(env, spec.clone(), *so).await?;
                self.total_steps = g.total.max(1);
                self.stream_gen = Some(Gen::Copy(Box::new(g)));
            }
            SourceKind::Static => self.finished = true,
        }
        Ok(())
    }
}

/// An ICS upload context (RopSynchronizationOpenCollector).
pub struct Collector {
    pub contents: bool,
    /// The folder the upload is rooted at.
    pub folder: i64,
    /// The uploaded state plus every change number the server allocated for the client's own uploads, so
    /// the next download does not send the client's changes back.
    pub state: IcsState,
    pub upload: Option<StateUpload>,
}

fn state_slot(objects: &mut std::collections::HashMap<u32, Obj>, h: u32) -> Option<(&mut Option<StateUpload>, &mut IcsState)> {
    match objects.get_mut(&h)? {
        Obj::Source(s) => Some((&mut s.upload, &mut s.state)),
        Obj::Collector(c) => Some((&mut c.upload, &mut c.state)),
        _ => None,
    }
}

impl EmsmdbSession {
    pub(crate) async fn dispatch_ics(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        match rop {
            id::SYNCHRONIZATION_CONFIGURE => self.rop_sync_configure(env, r, hs, w),
            id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_BEGIN | id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_CONTINUE | id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_END => self.rop_upload_state(rop, r, hs, w),
            id::SYNCHRONIZATION_GET_TRANSFER_STATE => self.rop_transfer_state(env, r, hs, w),
            id::FAST_TRANSFER_SOURCE_GET_BUFFER => self.rop_get_buffer(env, r, hs, w).await,
            id::FAST_TRANSFER_SOURCE_COPY_MESSAGES | id::FAST_TRANSFER_SOURCE_COPY_FOLDER | id::FAST_TRANSFER_SOURCE_COPY_TO | id::FAST_TRANSFER_SOURCE_COPY_PROPERTIES => self.rop_copy_source(env, rop, r, hs, w).await,
            id::TELL_VERSION => {
                let _logon = r.u8()?;
                let idx = r.u8()?;
                r.skip(6)?;
                ok(w, rop, idx);
                Ok(())
            }
            id::GET_LOCAL_REPLICA_IDS => self.rop_local_replica_ids(env, r, hs, w).await,
            id::SET_LOCAL_REPLICA_MIDSET_DELETED => {
                // The client tells which of its own allocated ids it deleted again; nothing here depends on it.
                let _logon = r.u8()?;
                let idx = r.u8()?;
                let n = r.u16()? as usize;
                r.skip(n)?;
                ok(w, rop, idx);
                Ok(())
            }
            id::FAST_TRANSFER_DESTINATION_CONFIGURE | id::FAST_TRANSFER_DESTINATION_PUT_BUFFER | id::FAST_TRANSFER_DESTINATION_PUT_BUFFER_EXTENDED => self.dispatch_fx_dest(env, rop, r, hs, w).await,
            _ => self.dispatch_ics_up(env, rop, r, hs, w).await,
        }
    }

    fn rop_sync_configure(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let sync_type = r.u8()?;
        let send_options = r.u8()?;
        let flags = r.u16()?;
        let rsize = r.u16()? as usize;
        let rdata = r.bytes(rsize)?;
        let extra = r.u32()?;
        let n = r.u16()? as usize;
        r.check_count(n, 4)?;
        let tags: Vec<PropTag> = (0..n).map(|_| r.u32().map(PropTag)).collect::<WireResult<_>>()?;
        let rop = id::SYNCHRONIZATION_CONFIGURE;
        let folder = match self.handle_at(hs, in_idx).and_then(|h| self.objects.get(&h)) {
            Some(Obj::Folder(f)) => f.id,
            _ => {
                fail(w, rop, out_idx, EC_NULL_OBJECT);
                return Ok(());
            }
        };
        if !matches!(sync_type, 1 | 2) || flags & SYNC_RESERVED != 0 {
            fail(w, rop, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        // A contents download needs ReadBody and ViewItem on the folder, a hierarchy download ViewItem.
        let need = if sync_type == 1 { crate::rights::sd::READ_BODY | crate::rights::sd::VIEW_ITEM } else { crate::rights::sd::VIEW_ITEM };
        if !env.folder_allows(folder, need, true) {
            fail(w, rop, out_idx, crate::rop::EC_ACCESS_DENIED);
            return Ok(());
        }
        let restriction = if rsize == 0 {
            None
        } else {
            match Restriction::read(&mut Reader::new(rdata)) {
                Ok(r) => Some(r),
                Err(_) => {
                    fail(w, rop, out_idx, ec::INVALID_PARAMETER);
                    return Ok(());
                }
            }
        };
        let cfg = SyncCfg { contents: sync_type == 1, folder, flags, extra, send_options, restriction, tags };
        match self.put_output(hs, out_idx, Obj::Source(Box::new(FxSource::new(SourceKind::Sync(cfg))))) {
            Ok(_) => ok(w, rop, out_idx),
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    fn rop_upload_state(&mut self, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let h = self.handle_at(hs, idx);
        let slot = h.and_then(|h| state_slot(&mut self.objects, h));
        match rop {
            id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_BEGIN => {
                let tag = r.u32()?;
                let size = r.u32()? as usize;
                match slot {
                    Some((up, _)) if size <= MAX_STATE => {
                        *up = Some(StateUpload { tag, buf: Vec::with_capacity(size.min(1 << 20)) });
                        ok(w, rop, idx);
                    }
                    Some(_) => fail(w, rop, idx, ec::INVALID_PARAMETER),
                    None => fail(w, rop, idx, EC_NULL_OBJECT),
                }
            }
            id::SYNCHRONIZATION_UPLOAD_STATE_STREAM_CONTINUE => {
                let n = r.u32()? as usize;
                let data = r.bytes(n)?;
                match slot {
                    Some((Some(up), _)) if up.buf.len() + n <= MAX_STATE => {
                        up.buf.extend_from_slice(data);
                        ok(w, rop, idx);
                    }
                    Some(_) => fail(w, rop, idx, ec::INVALID_PARAMETER),
                    None => fail(w, rop, idx, EC_NULL_OBJECT),
                }
            }
            _ => match slot {
                Some((up, state)) => match up.take() {
                    Some(u) => match state.set_property(u.tag, &u.buf) {
                        Ok(_) => ok(w, rop, idx),
                        Err(_) => fail(w, rop, idx, ec::INVALID_PARAMETER),
                    },
                    None => fail(w, rop, idx, ec::INVALID_PARAMETER),
                },
                None => fail(w, rop, idx, EC_NULL_OBJECT),
            },
        }
        Ok(())
    }

    fn rop_transfer_state(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let rop = id::SYNCHRONIZATION_GET_TRANSFER_STATE;
        let (state, contents) = match self.handle_at(hs, in_idx).and_then(|h| self.objects.get(&h)) {
            Some(Obj::Source(s)) => (s.final_state.clone().unwrap_or_else(|| s.state.clone()), s.contents()),
            Some(Obj::Collector(c)) => {
                // The server ignores IdsetGiven on uploads and does not hand it back.
                let mut st = c.state.clone();
                st.given.clear();
                (st, c.contents)
            }
            _ => {
                fail(w, rop, out_idx, EC_NULL_OBJECT);
                return Ok(());
            }
        };
        let atoms = ics_sync::state_stream(env, &state, contents);
        match self.put_output(hs, out_idx, Obj::Source(Box::new(FxSource::from_atoms(atoms)))) {
            Ok(_) => ok(w, rop, out_idx),
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    async fn rop_get_buffer(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let size = r.u16()?;
        let max = if size == 0xBABE { r.u16()? } else { 0 };
        let rop = id::FAST_TRANSFER_SOURCE_GET_BUFFER;
        let Some(h) = self.handle_at(hs, idx).filter(|h| matches!(self.objects.get(h), Some(Obj::Source(_)))) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some(Obj::Source(mut src)) = self.objects.remove(&h) else { return Ok(()) };
        let room = self.room_after(r).saturating_sub(GET_BUFFER_OVERHEAD).min(0xFFFF);
        let want = if size == 0xBABE { usize::from(max).min(room) } else { usize::from(size).min(room) };
        let res = fill_and_take(env, &mut src, want).await;
        self.objects.insert(h, Obj::Source(src));
        match res {
            Ok((chunk, status, done, total)) => {
                ok(w, rop, idx);
                w.u16(status).u16(done).u16(total).u8(0).u16(chunk.len() as u16).bytes(&chunk);
            }
            Err(code) => fail(w, rop, idx, code),
        }
        Ok(())
    }

    async fn rop_copy_source(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let (spec, send_options) = match rop {
            id::FAST_TRANSFER_SOURCE_COPY_MESSAGES => {
                let n = r.u16()? as usize;
                r.check_count(n, 8)?;
                let mids: Vec<StoreId> = (0..n).map(|_| StoreId::read(r)).collect::<WireResult<_>>()?;
                let flags = r.u8()?;
                let so = r.u8()?;
                let Some(folder) = self.folder_obj(hs, in_idx) else {
                    fail(w, rop, out_idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                let mut items = Vec::new();
                for m in mids {
                    if let Some(row) = env.item_row(m).await
                        && env.store().item(env.account(), row).await.is_ok_and(|i| i.folder_id == folder)
                    {
                        items.push(row);
                    }
                }
                (CopySpec::Messages { folder, items, best_body: flags & 0x10 != 0 }, so)
            }
            id::FAST_TRANSFER_SOURCE_COPY_FOLDER => {
                let flags = r.u8()?;
                let so = r.u8()?;
                let Some(folder) = self.folder_obj(hs, in_idx) else {
                    fail(w, rop, out_idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                (CopySpec::Folder { folder, tags: Vec::new(), only: false, tree: true, subfolders: flags & 0x10 != 0 }, so)
            }
            _ => {
                let (level, flags) = if rop == id::FAST_TRANSFER_SOURCE_COPY_TO {
                    let level = r.u8()?;
                    (level, r.u32()?)
                } else {
                    let level = r.u8()?;
                    (level, u32::from(r.u8()?))
                };
                let so = r.u8()?;
                let n = r.u16()? as usize;
                r.check_count(n, 4)?;
                let tags: Vec<PropTag> = (0..n).map(|_| r.u32().map(PropTag)).collect::<WireResult<_>>()?;
                let only = rop == id::FAST_TRANSFER_SOURCE_COPY_PROPERTIES;
                // CopyProperties always downloads all body properties.
                let best_body = !only && flags & 0x2000 != 0;
                let spec = match self.handle_at(hs, in_idx).and_then(|h| self.objects.get(&h)) {
                    Some(Obj::Message(m)) => {
                        let snap = MsgSnapshot {
                            base: m.item.as_ref().map(|v| (v.item.clone(), v.overlay.clone())),
                            folder: m.folder,
                            class: m.class.clone(),
                            pending: m.pending.clone(),
                            deleted: m.deleted.clone(),
                            recips: (m.recips_dirty || m.item.is_none()).then(|| m.recips.clone()),
                            atts: (m.atts_dirty || m.item.is_none()).then(|| {
                                m.atts.iter().map(|(num, a, extra)| (a.clone(), extra.clone(), m.embedded.get(num).cloned())).collect()
                            }),
                        };
                        let children = level == 0 && !only;
                        if m.is_dirty() {
                            CopySpec::Snapshot { snap: Box::new(snap), tags, only, children, best_body }
                        } else {
                            CopySpec::Message { item: m.item.as_ref().map_or(0, |v| v.item.id), tags, only, children, best_body }
                        }
                    }
                    Some(Obj::Folder(f)) => CopySpec::Folder { folder: f.id, tags, only, tree: !only && level == 0, subfolders: !only && level == 0 },
                    _ => {
                        fail(w, rop, out_idx, if self.handle_at(hs, in_idx).is_none() { EC_NULL_OBJECT } else { crate::rop::EC_NO_SUPPORT });
                        return Ok(());
                    }
                };
                (spec, so)
            }
        };
        match self.put_output(hs, out_idx, Obj::Source(Box::new(FxSource::new(SourceKind::Copy(spec, send_options))))) {
            Ok(_) => ok(w, rop, out_idx),
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    fn folder_obj(&self, hs: &[u32], idx: u8) -> Option<i64> {
        match self.handle_at(hs, idx).and_then(|h| self.objects.get(&h))? {
            Obj::Folder(f) => Some(f.id),
            _ => None,
        }
    }

    async fn rop_local_replica_ids(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let count = r.u32()?;
        let rop = id::GET_LOCAL_REPLICA_IDS;
        if self.handle_at(hs, idx).is_none() {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        if count == 0 || count > 0x00FF_FFFF {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        match env.store().allocate_replica_ids(env.account(), count).await {
            Ok(first) => {
                ok(w, rop, idx);
                w.guid(&env.identity.repl_guid).bytes(&crate::ids::client_globcnt(first).to_be_bytes()[2..]);
            }
            Err(_) => fail(w, rop, idx, crate::rop::EC_ERROR),
        }
        Ok(())
    }
}

/// Produces up to `want` bytes of the stream. Returns the bytes, the TransferStatus and the step counters.
async fn fill_and_take(env: &Env, src: &mut FxSource, want: usize) -> Result<(Vec<u8>, u16, u16, u16), u32> {
    src.prepare(env).await?;
    while src.queue.pending_bytes() < want && !src.finished {
        let fin = match src.stream_gen.as_mut() {
            Some(g) => g.step(env, &mut src.queue).await,
            None => true,
        };
        src.done_steps = (src.done_steps + 1).min(src.total_steps);
        if fin {
            src.finished = true;
        }
    }
    let chunk = src.queue.take(want);
    let more = !src.queue.is_empty() || !src.finished;
    let status = if !more {
        STATUS_DONE
    } else if chunk.is_empty() {
        STATUS_NO_ROOM
    } else {
        STATUS_PARTIAL
    };
    let total = src.total_steps.min(0xFFFF) as u16;
    let done = if more { src.done_steps.min(u32::from(total)) as u16 } else { total };
    Ok((chunk, status, done, total))
}
