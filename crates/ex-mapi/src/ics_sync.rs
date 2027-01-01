//! ICS download (MS-OXCFXICS 3.2.5): working out what changed against the client's uploaded state and
//! producing the FastTransfer stream for it.
//!
//! The plan is made once, from one consistent snapshot of the folder (rows plus the mailbox change number
//! `M` they were read at), when the client first asks for data:
//!
//! * a message is sent when its change number is not in CnsetSeen (CnsetSeenFAI for FAI);
//! * a message that only had a read flip is reported in IdsetRead/IdsetUnread when the client asked for read
//!   states, and is sent in full otherwise;
//! * objects in IdsetGiven that no longer exist are reported in IdsetDeleted (a message moved to another
//!   folder is simply gone from this one), objects that exist but no longer match the restriction in
//!   IdsetNoLongerInScope;
//! * the final state is the compact one real servers write: the Cnsets are `[1, M]` minus the change numbers
//!   of in-scope messages that were deliberately not sent, and IdsetGiven is `(Given + sent) - deleted`.
//!
//! Message bodies are serialized lazily, one message per step, so a mailbox of any size streams in buffers.

use crate::env::Env;
use crate::fx::{Atom, AtomQueue, FxWriter, mk};
use crate::ics::{IcsState, Idset, ReplGuidSets, ReplIdSets, write_replid};
use crate::ids::{StoreId, client_alias, fid_for_folder_row, mid_for_item_row};
use crate::mimeview::{Att, MimeDoc};
use crate::props::{PropTag, PropValue, pt};
use crate::pv::{self, PropMap};
use crate::restrict::{MapSource, Restriction};
use crate::view::{self, FolderView, ItemView, Recip, recip_prop};
use ex_store::{Flags, IcsFolder, IcsItem, IcsMeta, Item};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use uuid::Uuid;

// SynchronizationFlags (2.2.3.2.1.1.1).
pub const SYNC_UNICODE: u16 = 0x0001;
pub const SYNC_NO_DELETIONS: u16 = 0x0002;
pub const SYNC_IGNORE_NO_LONGER_IN_SCOPE: u16 = 0x0004;
pub const SYNC_READ_STATE: u16 = 0x0008;
pub const SYNC_FAI: u16 = 0x0010;
pub const SYNC_NORMAL: u16 = 0x0020;
pub const SYNC_ONLY_SPECIFIED: u16 = 0x0080;
pub const SYNC_NO_FOREIGN_IDS: u16 = 0x0100;
pub const SYNC_BEST_BODY: u16 = 0x2000;
pub const SYNC_IGNORE_SPECIFIED_ON_FAI: u16 = 0x4000;
pub const SYNC_PROGRESS: u16 = 0x8000;
/// Bits the protocol reserves; a request that sets them is invalid.
pub const SYNC_RESERVED: u16 = 0x1000;
// SynchronizationExtraFlags (2.2.3.2.1.1.2).
pub const EXTRA_EID: u32 = 0x1;
pub const EXTRA_MESSAGE_SIZE: u32 = 0x2;
pub const EXTRA_CN: u32 = 0x4;
pub const EXTRA_ORDER_BY_DELIVERY: u32 = 0x8;
// SendOptions (2.2.3.1.1.x).
pub const SEND_UNICODE: u8 = 0x01;
pub const SEND_USE_CPID: u8 = 0x02;
pub const SEND_FORCE_UNICODE: u8 = 0x08;

/// What RopSynchronizationConfigure asked for.
#[derive(Debug, Clone)]
pub struct SyncCfg {
    pub contents: bool,
    /// The folder the synchronization is rooted at.
    pub folder: i64,
    pub flags: u16,
    pub extra: u32,
    pub send_options: u8,
    pub restriction: Option<Restriction>,
    pub tags: Vec<PropTag>,
}

impl SyncCfg {
    fn writer(&self, env: &Env) -> FxWriter {
        let unicode = self.flags & SYNC_UNICODE != 0 || self.send_options & (SEND_UNICODE | SEND_FORCE_UNICODE) != 0;
        FxWriter::new(unicode, env.cpid, self.send_options & SEND_USE_CPID != 0)
    }

    fn listed_ids(&self) -> HashSet<u16> {
        self.tags.iter().map(|t| t.id()).collect()
    }
}

/// Properties never sent in a property list: they identify the object (and travel in the change header or
/// are recomputed by the receiver) or only make sense inside this server.
pub fn is_internal(id: u16) -> bool {
    matches!(
        id,
        0x0FFF | 0x0E09 | 0x0FF9 | 0x0FFA | 0x0FFB | 0x0FF6 | 0x0FFE | 0x0FF4 | 0x0FF7 | 0x0E08 | 0x0E69 | 0x0E21 | 0x3008 | 0x67AA | 0x674A | 0x6748 | 0x6749 | 0x67A4 | 0x65E0..=0x65E3
    ) || (0x6600..=0x67FF).contains(&id)
}

fn fx_tag(id: u16, ptype: u16) -> PropTag {
    PropTag::new(id, ptype)
}

// ---- stream generators --------------------------------------------------------------------------------------

/// What a FastTransfer source still has to produce.
pub enum Gen {
    Sync(Box<SyncGen>),
    Copy(Box<CopyGen>),
}

impl Gen {
    /// Produces the next piece of the stream. `true` when the stream is complete.
    pub async fn step(&mut self, env: &Env, q: &mut AtomQueue) -> bool {
        match self {
            Gen::Sync(g) => g.step(env, q).await,
            Gen::Copy(g) => g.step(env, q).await,
        }
    }

    pub fn steps_total(&self) -> u32 {
        match self {
            Gen::Sync(g) => (g.msgs.len() + g.lazy.len()) as u32 + 1,
            Gen::Copy(g) => g.total,
        }
    }
}

pub struct SyncGen {
    cfg: SyncCfg,
    msgs: VecDeque<IcsItem>,
    /// Messages still to be read from the store, in the order they are sent (a download that planned from the narrow
    /// rows of the messages: the content of each is read a few at a time, as the transfer asks for it).
    lazy: VecDeque<i64>,
    tail: Option<Vec<Atom>>,
    meta: HashMap<i64, IcsMeta>,
    /// What `fill` read with the messages, for each of them: the stored message size and the property overlay.
    pre: HashMap<i64, (i64, Vec<ex_store::PropBlob>)>,
}

/// Messages a download reads from the store at once.
const SYNC_CHUNK: usize = 32;

/// Test switch: read the size and the overlay of each message on its own (the reference for the batched reads).
#[cfg(test)]
pub(crate) static PER_MESSAGE_READS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl SyncGen {
    /// Reads the next messages to send (those that are gone from the folder since the plan are left out).
    async fn fill(&mut self, env: &Env) {
        while self.msgs.is_empty() && !self.lazy.is_empty() {
            let n = self.lazy.len().min(SYNC_CHUNK);
            let ids: Vec<i64> = self.lazy.drain(..n).collect();
            let mut rows = env.store().ics_items_by_ids(env.account(), self.cfg.folder, &ids).await.unwrap_or_default();
            // The size and the overlay of the chunk's messages in one query each, not two per message.
            #[cfg(test)]
            if PER_MESSAGE_READS.load(std::sync::atomic::Ordering::Relaxed) {
                self.msgs.extend(ids.iter().filter_map(|id| rows.remove(id)));
                continue;
            }
            let sizes = env.store().message_sizes(env.account(), &ids).await.unwrap_or_default();
            let mut overlays = env.store().item_overlays_by_ids(env.account(), &ids).await.unwrap_or_default();
            for id in &ids {
                if let Some(&size) = sizes.get(id) {
                    self.pre.insert(*id, (size, overlays.remove(id).unwrap_or_default()));
                }
            }
            self.msgs.extend(ids.iter().filter_map(|id| rows.remove(id)));
        }
    }

    async fn step(&mut self, env: &Env, q: &mut AtomQueue) -> bool {
        self.fill(env).await;
        if let Some(it) = self.msgs.pop_front() {
            let mut w = self.cfg.writer(env);
            let fai = it.item.flags.contains(Flags::ASSOCIATED);
            let (size, overlay) = match self.pre.remove(&it.item.id) {
                Some((size, blobs)) => (Some(size), pv::from_blobs(&blobs)),
                None => (
                    env.store().message_size(env.account(), it.item.id).await.ok(),
                    env.store().item_overlay(env.account(), it.item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default(),
                ),
            };
            if self.cfg.flags & SYNC_PROGRESS != 0 {
                w.marker(mk::INCR_SYNC_PROGRESS_PER_MSG);
                let size = size.unwrap_or(it.item.size);
                w.raw_fixed(0x0000_0003, &(size.clamp(0, i64::from(i32::MAX)) as i32).to_le_bytes());
                w.raw_fixed(0x0000_000B, &u16::from(fai).to_le_bytes());
            }
            let mut view = ItemView::new(it.item, overlay);
            if let Some(size) = size {
                view.set_msg_size(size);
            }
            view.set_ics(it.meta);
            write_message_change(env, &mut w, &mut view, &self.cfg).await;
            q.push_all(w.take());
            return false;
        }
        if let Some(t) = self.tail.take() {
            q.push_all(t);
        }
        let _ = &self.meta;
        true
    }
}

fn ids_prop(w: &mut FxWriter, tag: u32, sets: &ReplIdSets) {
    let b = write_replid(sets);
    if !b.is_empty() {
        w.raw_var(tag, &b);
    }
}

fn local_sets(set: Idset) -> ReplIdSets {
    let mut m = ReplIdSets::new();
    if !set.is_empty() {
        m.insert(crate::ids::LOCAL_REPLID, set);
    }
    m
}

fn write_state(w: &mut FxWriter, st: &IcsState, contents: bool) {
    w.marker(mk::INCR_SYNC_STATE_BEGIN);
    for (tag, bytes) in st.properties(contents) {
        if !bytes.is_empty() {
            w.raw_var(tag, &bytes);
        }
    }
    w.marker(mk::INCR_SYNC_STATE_END);
}

/// The state-only stream RopSynchronizationGetTransferState returns.
pub fn state_stream(env: &Env, st: &IcsState, contents: bool) -> Vec<Atom> {
    let mut w = FxWriter::new(true, env.cpid, false);
    write_state(&mut w, st, contents);
    w.take()
}

fn set_of(m: &ReplGuidSets, g: &Uuid) -> Idset {
    m.get(g).cloned().unwrap_or_default()
}

/// Sets the local entry of a GUID-keyed set map.
fn put(m: &mut ReplGuidSets, g: Uuid, s: Idset) {
    if s.is_empty() {
        m.remove(&g);
    } else {
        m.insert(g, s);
    }
}

/// Plans a synchronization download. Returns the generator, the atoms to send first, and the state the
/// client holds after receiving everything.
pub async fn plan(env: &Env, cfg: SyncCfg, state: &IcsState) -> Result<(Gen, Vec<Atom>, IcsState), u32> {
    if cfg.contents { plan_contents(env, cfg, state).await } else { plan_hierarchy(env, cfg, state).await }
}

/// The MID a client knows a message by: the id it gave a message it created (`ids::client_alias`), else the row's.
fn item_mid(g: &uuid::Uuid, it: &IcsItem) -> StoreId {
    client_alias(g, it.meta.src_key.as_deref()).unwrap_or_else(|| mid_for_item_row(it.item.id))
}

/// The FID a client knows a folder by (see `item_mid`).
fn folder_fid(g: &uuid::Uuid, f: &IcsFolder) -> StoreId {
    client_alias(g, f.meta.src_key.as_deref()).unwrap_or_else(|| fid_for_folder_row(f.folder.id))
}

/// A message to send, as the plan knows it.
struct ToSend {
    id: i64,
    mid: u64,
    fai: bool,
    size: i64,
    received_at: chrono::DateTime<chrono::Utc>,
    /// The message when the plan read it already.
    item: Option<IcsItem>,
}

/// What the classification of a folder's messages found, for the rest of the plan.
struct Found {
    modseq: i64,
    given: Idset,
    current: Idset,
    send: Vec<ToSend>,
    read_ids: Vec<u64>,
    unread_ids: Vec<u64>,
    no_longer: Vec<u64>,
    /// Change numbers of in-scope messages deliberately left out of the new state.
    skipped: (Vec<i64>, Vec<i64>, Vec<i64>),
}

/// The first change number that is not in the set (every number from 1 below it is).
fn first_hole(s: &Idset) -> u64 {
    match s.ranges().first() {
        Some(&(lo, hi)) if lo <= 1 => hi.saturating_add(1),
        _ => 1,
    }
}

async fn plan_contents(env: &Env, cfg: SyncCfg, state: &IcsState) -> Result<(Gen, Vec<Atom>, IcsState), u32> {
    // A download for a user who sees every message and without a restriction needs only the messages whose change
    // numbers the client's state does not cover (and the ids of the others), not every message of the folder.
    if env.access.full && cfg.restriction.is_none() { plan_contents_lean(env, cfg, state).await } else { plan_contents_full(env, cfg, state).await }
}

/// [`plan_contents`] from the narrow rows of the messages the client may lack (an index range on the modseq).
pub(crate) async fn plan_contents_lean(env: &Env, cfg: SyncCfg, state: &IcsState) -> Result<(Gen, Vec<Atom>, IcsState), u32> {
    let g = env.identity.repl_guid;
    let want_fai = cfg.flags & SYNC_FAI != 0;
    let want_normal = cfg.flags & SYNC_NORMAL != 0;
    let read_state = cfg.flags & SYNC_READ_STATE != 0;
    let given = set_of(&state.given, &g);
    let seen = set_of(&state.seen, &g);
    let seen_fai = set_of(&state.seen_fai, &g);
    let read = set_of(&state.read, &g);
    // A message whose change numbers are all in the client's sets is neither sent nor reported read or unread; those
    // numbers are at most the message's modseq, so a message below the first number missing from the sets is skipped.
    let mut floor = u64::MAX;
    if want_normal {
        floor = floor.min(first_hole(&seen));
        if read_state {
            floor = floor.min(first_hole(&read));
        }
    }
    if want_fai {
        floor = floor.min(first_hole(&seen_fai));
    }
    let floor = i64::try_from(floor).unwrap_or(i64::MAX);
    let snap = env.store().ics_snapshot(env.account(), cfg.folder, floor).await.map_err(|_| crate::rop::EC_NOT_FOUND)?;
    let aliased: HashMap<i64, &[u8]> = snap.aliased.iter().map(|(id, k)| (*id, k.as_slice())).collect();
    let mid_of = |id: i64, key: Option<&[u8]>| client_alias(&g, key).unwrap_or_else(|| mid_for_item_row(id)).globcnt;
    let current = Idset::from_values(snap.all_ids.iter().map(|id| mid_of(*id, aliased.get(id).copied())));
    let mut f = Found { modseq: snap.modseq, given, current, send: Vec::new(), read_ids: Vec::new(), unread_ids: Vec::new(), no_longer: Vec::new(), skipped: (Vec::new(), Vec::new(), Vec::new()) };
    for it in snap.changed {
        let fai = it.flags.contains(Flags::ASSOCIATED);
        if (fai && !want_fai) || (!fai && !want_normal) {
            continue;
        }
        let mid = mid_of(it.id, it.src_key.as_deref());
        let cns = if fai { &seen_fai } else { &seen };
        let changed = it.change_cn > 0 && !cns.contains(it.change_cn as u64);
        let read_unseen = it.read_cn > 0 && !cns.contains(it.read_cn as u64);
        if changed || (!read_state && read_unseen) {
            f.send.push(ToSend { id: it.id, mid, fai, size: it.size, received_at: it.received_at, item: None });
        } else if read_state && !fai && it.read_cn > 0 && !read.contains(it.read_cn as u64) && f.given.contains(mid) {
            if it.flags.contains(Flags::SEEN) { f.read_ids.push(mid) } else { f.unread_ids.push(mid) }
        }
    }
    prime_send_sizes(env, &mut f.send).await;
    finish_contents(env, cfg, state, f)
}

pub(crate) async fn plan_contents_full(env: &Env, cfg: SyncCfg, state: &IcsState) -> Result<(Gen, Vec<Atom>, IcsState), u32> {
    let g = env.identity.repl_guid;
    let want_fai = cfg.flags & SYNC_FAI != 0;
    let want_normal = cfg.flags & SYNC_NORMAL != 0;
    let read_state = cfg.flags & SYNC_READ_STATE != 0;
    let (modseq, mut items) = env.store().ics_items(env.account(), cfg.folder, None).await.map_err(|_| crate::rop::EC_NOT_FOUND)?;
    if !env.access.full {
        // Only the messages the user has ViewItem on take part.
        let mut keep = Vec::with_capacity(items.len());
        for it in items {
            let creator = env.is_creator(it.item.id).await;
            if env.message_allows(cfg.folder, creator, crate::rights::sd::VIEW_ITEM, true) {
                keep.push(it);
            }
        }
        items = keep;
    }

    let given = set_of(&state.given, &g);
    let seen = set_of(&state.seen, &g);
    let seen_fai = set_of(&state.seen_fai, &g);
    let read = set_of(&state.read, &g);

    let current = Idset::from_values(items.iter().map(|i| item_mid(&g, i).globcnt));

    let mut send: Vec<IcsItem> = Vec::new();
    let mut read_ids: Vec<u64> = Vec::new();
    let mut unread_ids: Vec<u64> = Vec::new();
    let mut no_longer: Vec<u64> = Vec::new();
    // Change numbers of in-scope messages deliberately left out of the new state.
    let mut skipped = (Vec::new(), Vec::new(), Vec::new());

    let mut restriction_tags = Vec::new();
    if let Some(r) = &cfg.restriction {
        r.tags(&mut restriction_tags);
    }

    for it in items {
        let fai = it.item.flags.contains(Flags::ASSOCIATED);
        if (fai && !want_fai) || (!fai && !want_normal) {
            continue;
        }
        let mid = item_mid(&g, &it).globcnt;
        if let Some(r) = &cfg.restriction {
            let overlay = env.store().item_overlay(env.account(), it.item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
            let mut view = ItemView::new(it.item.clone(), overlay);
            view.set_ics(it.meta.clone());
            let mut vals = Vec::new();
            for t in &restriction_tags {
                if let Some(v) = view.get(env, *t).await {
                    vals.push((*t, v));
                }
            }
            if !r.matches(&MapSource(&vals)) {
                if fai {
                    skipped.1.push(it.meta.change_cn);
                } else {
                    skipped.0.push(it.meta.change_cn);
                    skipped.2.push(it.meta.read_cn);
                }
                if given.contains(mid) {
                    no_longer.push(mid);
                }
                continue;
            }
        }
        let cns = if fai { &seen_fai } else { &seen };
        let changed = it.meta.change_cn > 0 && !cns.contains(it.meta.change_cn as u64);
        let read_unseen = it.meta.read_cn > 0 && !cns.contains(it.meta.read_cn as u64);
        if changed || (!read_state && read_unseen) {
            send.push(it);
        } else if read_state && !fai && it.meta.read_cn > 0 && !read.contains(it.meta.read_cn as u64) && given.contains(mid) {
            if it.item.flags.contains(Flags::SEEN) { read_ids.push(mid) } else { unread_ids.push(mid) }
        }
    }

    let send: Vec<ToSend> = send
        .into_iter()
        .map(|i| ToSend { id: i.item.id, mid: item_mid(&g, &i).globcnt, fai: i.item.flags.contains(Flags::ASSOCIATED), size: i.item.size, received_at: i.item.received_at, item: Some(i) })
        .collect();
    let mut send = send;
    prime_send_sizes(env, &mut send).await;
    finish_contents(env, cfg, state, Found { modseq, given, current, send, read_ids, unread_ids, no_longer, skipped })
}

/// The progress totals count `PidTagMessageSize`, the stored message size (`ex_store::msgsize`).
async fn prime_send_sizes(env: &Env, send: &mut [ToSend]) {
    let ids: Vec<i64> = send.iter().map(|s| s.id).collect();
    let sizes = env.store().message_sizes(env.account(), &ids).await.unwrap_or_default();
    for s in send {
        if let Some(&n) = sizes.get(&s.id) {
            s.size = n;
        }
    }
}

/// The state after the download and the stream's head and tail, from what the classification found.
fn finish_contents(env: &Env, cfg: SyncCfg, state: &IcsState, found: Found) -> Result<(Gen, Vec<Atom>, IcsState), u32> {
    let g = env.identity.repl_guid;
    let want_fai = cfg.flags & SYNC_FAI != 0;
    let want_normal = cfg.flags & SYNC_NORMAL != 0;
    let read_state = cfg.flags & SYNC_READ_STATE != 0;
    let Found { modseq, given, current, mut send, read_ids, unread_ids, no_longer, skipped } = found;
    if cfg.extra & EXTRA_ORDER_BY_DELIVERY != 0 {
        send.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id)));
    }

    let report_deleted = cfg.flags & SYNC_NO_DELETIONS == 0;
    let report_scope = report_deleted && cfg.flags & SYNC_IGNORE_NO_LONGER_IN_SCOPE == 0;
    let deleted = if report_deleted { given.subtract(&current) } else { Idset::new() };
    let no_longer = if report_scope { Idset::from_values(no_longer) } else { Idset::new() };
    let read_set = Idset::from_values(read_ids);
    let unread_set = Idset::from_values(unread_ids);

    // The state after this download.
    let sent_mids = Idset::from_values(send.iter().map(|i| i.mid));
    let mut st = state.clone();
    let all = if modseq >= 1 { Idset::from_ranges([(1, modseq as u64)]) } else { Idset::new() };
    let minus = |v: &[i64]| Idset::from_values(v.iter().filter(|c| **c > 0).map(|c| *c as u64));
    if want_normal {
        put(&mut st.seen, g, all.subtract(&minus(&skipped.0)));
    }
    if want_fai {
        put(&mut st.seen_fai, g, all.subtract(&minus(&skipped.1)));
    }
    if read_state {
        put(&mut st.read, g, all.subtract(&minus(&skipped.2)));
    }
    put(&mut st.given, g, given.union(&sent_mids).subtract(&deleted).subtract(&no_longer));

    // Stream head.
    let mut w = cfg.writer(env);
    if cfg.flags & SYNC_PROGRESS != 0 {
        let (mut fc, mut fs, mut nc, mut ns) = (0u32, 0u64, 0u32, 0u64);
        for i in &send {
            if i.fai {
                fc += 1;
                fs += i.size.max(0) as u64;
            } else {
                nc += 1;
                ns += i.size.max(0) as u64;
            }
        }
        let mut p = Vec::with_capacity(32);
        p.extend_from_slice(&0u16.to_le_bytes());
        p.extend_from_slice(&0u16.to_le_bytes());
        p.extend_from_slice(&fc.to_le_bytes());
        p.extend_from_slice(&fs.to_le_bytes());
        p.extend_from_slice(&nc.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p.extend_from_slice(&ns.to_le_bytes());
        w.marker(mk::INCR_SYNC_PROGRESS_MODE);
        w.raw_var(0x0000_0102, &p);
    }
    let head = w.take();

    // Stream tail: deletions, read states, state, end.
    let mut t = cfg.writer(env);
    if !deleted.is_empty() || !no_longer.is_empty() {
        t.marker(mk::INCR_SYNC_DEL);
        ids_prop(&mut t, crate::ics::TAG_IDSET_DELETED, &local_sets(deleted));
        ids_prop(&mut t, crate::ics::TAG_NO_LONGER_IN_SCOPE, &local_sets(no_longer));
    }
    if read_state && (!read_set.is_empty() || !unread_set.is_empty()) {
        t.marker(mk::INCR_SYNC_READ);
        ids_prop(&mut t, crate::ics::TAG_IDSET_READ, &local_sets(read_set));
        ids_prop(&mut t, crate::ics::TAG_IDSET_UNREAD, &local_sets(unread_set));
    }
    write_state(&mut t, &st, true);
    t.marker(mk::INCR_SYNC_END);

    // The messages the plan read go out as they are; the others are read as the transfer reaches them.
    let mut msgs = VecDeque::new();
    let mut lazy = VecDeque::new();
    for s in send {
        match s.item {
            Some(it) => msgs.push_back(it),
            None => lazy.push_back(s.id),
        }
    }
    Ok((Gen::Sync(Box::new(SyncGen { cfg, msgs, lazy, tail: Some(t.take()), meta: HashMap::new(), pre: HashMap::new() })), head, st))
}

/// The properties a folder change can carry, in property id order (the ones the folder has; see `plan_hierarchy`).
/// Exchange stores the well-known folder pointers (PidTagIpm*EntryId, PidTagIpmArchiveEntryId, PidTagAdditionalRenEntryIds
/// and ...Ex) on the Inbox, so a hierarchy download carries them (lab): a Cached Mode client finds Junk Email, Conflicts,
/// Sync Issues and the failure folders through its local copy of the Inbox.
const HIERARCHY_PROPS: &[(u16, u16)] = &[
    (0x0E23, pt::LONG),
    (0x0E58, pt::BINARY),
    (0x10F4, pt::BOOLEAN),
    (0x10F5, pt::BOOLEAN),
    (0x10F6, pt::BOOLEAN),
    (0x3001, pt::UNICODE),
    (0x3004, pt::UNICODE),
    (0x3007, pt::SYSTIME),
    (0x3008, pt::SYSTIME),
    (0x360A, pt::BOOLEAN),
    (0x3613, pt::UNICODE),
    (0x35E9, pt::BINARY),
    (0x35EA, pt::BINARY),
    (0x35EF, pt::BINARY),
    (0x35FD, pt::BINARY),
    (0x35FF, pt::BINARY),
    (0x3617, pt::LONG),
    (0x36D0, pt::BINARY),
    (0x36D1, pt::BINARY),
    (0x36D2, pt::BINARY),
    (0x36D3, pt::BINARY),
    (0x36D4, pt::BINARY),
    (0x36D7, pt::BINARY),
    (0x36D8, pt::BINARY | pt::MV),
    (0x36D9, pt::BINARY),
    (0x36DE, pt::LONG),
    (0x36E4, pt::BINARY | pt::MV),
    (0x36F0, pt::LONG),
    (0x36F6, pt::BOOLEAN),
    (0x3FFF, pt::LONG),
    (0x3FD6, pt::SYSTIME),
    (0x3FE4, pt::BOOLEAN),
    (0x3FE5, pt::BOOLEAN),
    (0x4082, pt::SYSTIME),
    (0x65E0, pt::BINARY),
    (0x65E1, pt::BINARY),
    (0x65E2, pt::BINARY),
    (0x65E3, pt::BINARY),
];

async fn plan_hierarchy(env: &Env, cfg: SyncCfg, state: &IcsState) -> Result<(Gen, Vec<Atom>, IcsState), u32> {
    let g = env.identity.repl_guid;
    let (modseq, folders) = env.store().ics_folders(env.account()).await.map_err(|_| crate::rop::EC_NOT_FOUND)?;
    let by_id: HashMap<i64, &IcsFolder> = folders.iter().map(|f| (f.folder.id, f)).collect();
    // Lab: a hierarchy download does not list search folders.
    let visible = |f: &IcsFolder| f.folder.visible_to_mapi() && !f.folder.is_search();

    // Folders below the root of the synchronization, parents before children.
    let depth_of = |id: i64| -> Option<usize> {
        let mut cur = by_id.get(&id)?.folder.parent_id;
        let mut d = 1;
        while let Some(p) = cur {
            if p == cfg.folder {
                return Some(d);
            }
            d += 1;
            if d > 64 {
                return None;
            }
            cur = by_id.get(&p)?.folder.parent_id;
        }
        None
    };
    let mut scope: Vec<(usize, &IcsFolder)> = folders.iter().filter(|f| visible(f) && env.folder_allows(f.folder.id, crate::rights::sd::VIEW_ITEM, true)).filter_map(|f| depth_of(f.folder.id).map(|d| (d, f))).collect();
    // By depth (parents first), then by change number.
    scope.sort_by_key(|(d, f)| (*d, f.folder.modseq, f.folder.id));

    let given = set_of(&state.given, &g);
    let seen = set_of(&state.seen, &g);
    let current = Idset::from_values(scope.iter().map(|(_, f)| folder_fid(&g, f).globcnt));

    let mut w = cfg.writer(env);
    let mut sent = Vec::new();
    for (_, f) in &scope {
        if f.folder.modseq > 0 && seen.contains(f.folder.modseq as u64) {
            continue;
        }
        sent.push(folder_fid(&g, f).globcnt);
        w.marker(mk::INCR_SYNC_CHG);
        let overlay = env.store().folder_overlay(env.account(), f.folder.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
        let mut fv = FolderView::new(f.folder.clone(), overlay);
        fv.set_ics(f.meta.clone());
        let no_foreign = cfg.flags & SYNC_NO_FOREIGN_IDS != 0;
        // The parent of a top level folder of the
        // synchronization is not part of it: empty ParentSourceKey. With NoForeignIdentifiers the SourceKey and the
        // ParentSourceKey are the 22 byte form of the folder ids.
        let parent_key = if f.folder.parent_id == Some(cfg.folder) {
            Vec::new()
        } else {
            match f.folder.parent_id.and_then(|p| by_id.get(&p)) {
                Some(p) if no_foreign => pv::xid(&g, folder_fid(&g, p).globcnt),
                Some(p) => p.meta.src_key.clone().unwrap_or_else(|| pv::xid(&g, fid_for_folder_row(p.folder.id).globcnt)),
                None => Vec::new(),
            }
        };
        let listed = cfg.listed_ids();
        let only = cfg.flags & SYNC_ONLY_SPECIFIED != 0;
        // Every stored property except the 0x6600..0x67FF range
        // (PidTagFolderId, ParentFolderId and ChangeNumber only on request, ParentFolderId also with NoForeignIdentifiers),
        // sorted by property id; the client's list excludes (or, with OnlySpecifiedProperties, selects).
        let mut cand: Vec<(u16, u16)> = HIERARCHY_PROPS.to_vec();
        for (id, v) in &fv.overlay {
            if !is_internal(*id) && *id < 0x8000 && !cand.iter().any(|(c, _)| c == id) {
                cand.push((*id, v.ptype()));
            }
        }
        cand.sort_by_key(|(id, _)| *id);
        for (id, ptype) in cand {
            if only != listed.contains(&id) {
                continue;
            }
            match id {
                0x65E0 => {
                    let key = if no_foreign { pv::xid(&g, folder_fid(&g, f).globcnt) } else { match fv.get(env, fx_tag(id, ptype)).await {
                        Some(PropValue::Binary(b)) => b,
                        _ => Vec::new(),
                    } };
                    w.prop(fx_tag(id, ptype), &PropValue::Binary(key), &*env.named);
                }
                0x65E1 => {
                    w.prop(fx_tag(id, ptype), &PropValue::Binary(parent_key.clone()), &*env.named);
                }
                _ => folder_prop(env, &mut w, &mut fv, id, ptype).await,
            }
        }
        if cfg.extra & EXTRA_EID != 0 {
            folder_prop(env, &mut w, &mut fv, 0x6748, pt::I8).await;
        }
        if cfg.extra & EXTRA_EID != 0 || cfg.flags & SYNC_NO_FOREIGN_IDS != 0 {
            folder_prop(env, &mut w, &mut fv, 0x6749, pt::I8).await;
        }
        if cfg.extra & EXTRA_CN != 0 {
            folder_prop(env, &mut w, &mut fv, 0x67A4, pt::I8).await;
        }
    }

    let report_deleted = cfg.flags & SYNC_NO_DELETIONS == 0;
    let deleted = if report_deleted { given.subtract(&current) } else { Idset::new() };
    let mut st = state.clone();
    if modseq >= 1 {
        put(&mut st.seen, g, Idset::from_ranges([(1, modseq as u64)]));
    }
    put(&mut st.given, g, given.union(&Idset::from_values(sent)).subtract(&deleted));

    let head = w.take();
    let mut t = cfg.writer(env);
    if !deleted.is_empty() {
        t.marker(mk::INCR_SYNC_DEL);
        ids_prop(&mut t, crate::ics::TAG_IDSET_DELETED, &local_sets(deleted));
    }
    write_state(&mut t, &st, false);
    t.marker(mk::INCR_SYNC_END);
    Ok((Gen::Sync(Box::new(SyncGen { cfg, msgs: VecDeque::new(), lazy: VecDeque::new(), tail: Some(t.take()), meta: HashMap::new(), pre: HashMap::new() })), head, st))
}

// ---- messages -------------------------------------------------------------------------------------------------

async fn folder_prop(env: &Env, w: &mut FxWriter, fv: &mut FolderView, id: u16, ptype: u16) {
    let t = fx_tag(id, ptype);
    if let Some(v) = fv.get(env, t).await {
        w.prop(t, &v, &*env.named);
    }
}

async fn header_prop(env: &Env, w: &mut FxWriter, view: &mut ItemView, id: u16, ptype: u16) {
    let t = fx_tag(id, ptype);
    if let Some(v) = view.get(env, t).await {
        w.prop(t, &v, &*env.named);
    }
}

/// A messageChangeFull element (2.2.4.3.13).
async fn write_message_change(env: &Env, w: &mut FxWriter, view: &mut ItemView, cfg: &SyncCfg) {
    w.marker(mk::INCR_SYNC_CHG);
    header_prop(env, w, view, 0x65E0, pt::BINARY).await;
    header_prop(env, w, view, 0x3008, pt::SYSTIME).await;
    header_prop(env, w, view, 0x65E2, pt::BINARY).await;
    header_prop(env, w, view, 0x65E3, pt::BINARY).await;
    let fai = view.item.flags.contains(Flags::ASSOCIATED);
    w.prop(fx_tag(0x67AA, pt::BOOLEAN), &PropValue::Bool(fai), &*env.named);
    if cfg.extra & EXTRA_EID != 0 {
        header_prop(env, w, view, 0x674A, pt::I8).await;
    }
    if cfg.extra & EXTRA_MESSAGE_SIZE != 0 {
        header_prop(env, w, view, 0x0E08, pt::LONG).await;
    }
    if cfg.extra & EXTRA_CN != 0 {
        header_prop(env, w, view, 0x67A4, pt::I8).await;
    }
    w.marker(mk::INCR_SYNC_MESSAGE);
    let ignore_list = fai && cfg.flags & SYNC_IGNORE_SPECIFIED_ON_FAI != 0;
    let filter = if ignore_list {
        None
    } else {
        let only = cfg.flags & SYNC_ONLY_SPECIFIED != 0;
        let mut ids = cfg.listed_ids();
        // The ContentSynchronizationScope constructor takes PidTagBody out of an exclusion list, so a message
        // whose native body is plain text still downloads it (Outlook in Cached Mode excludes PidTagBody; without this a
        // plain-text mail, e.g. a PBX voicemail, reaches Outlook with no body).
        if !only {
            ids.remove(&0x1000);
        }
        Some((ids, only))
    };
    write_message_content(env, w, view, filter.as_ref(), cfg.flags & SYNC_BEST_BODY != 0, 0, true).await;
}

/// The set of listed property ids and whether it is an inclusion list.
pub type PropFilter = (HashSet<u16>, bool);

fn allowed(f: Option<&PropFilter>, id: u16) -> bool {
    match f {
        None => true,
        Some((ids, only)) => ids.contains(&id) == *only,
    }
}

const RECIPIENTS_ID: u16 = 0x0E12;
/// `PropertyFilterFactory.ExcludePropertiesForFxMessageCommon` (by property id) that a message view can offer.
const EMBEDDED_EXCLUDED: [u16; 13] = [0x0FFE, 0x0FFF, 0x0FF9, 0x0FFB, 0x0FFA, 0x0E09, 0x0E02, 0x0E03, 0x0E04, 0x0E1B, 0x0FF4, 0x674A, 0x0E08];
const ATTACHMENTS_ID: u16 = 0x0E13;

/// The properties a stored message offers for a transfer: the generic list plus the bodies its content provides,
/// reduced to the best body when asked.
async fn content_tags(env: &Env, view: &mut ItemView, filter: Option<&PropFilter>, best_body: bool) -> Vec<PropTag> {
    let mut tags = view.tags(env).await;
    tags.retain(|t| !is_internal(t.id()) && allowed(filter, t.id()));
    if view.rtf_native(env).await {
        // Only the body the message stores goes out, the client converts it.
        tags.retain(|t| !matches!(t.id(), 0x1000 | 0x1013));
        return tags;
    }
    if best_body {
        let native = view.get(env, fx_tag(view::id::NATIVE_BODY, pt::LONG)).await;
        match native {
            Some(PropValue::I32(3)) => tags.retain(|t| t.id() != 0x1000),
            _ => tags.retain(|t| t.id() != 0x1013),
        }
    }
    // Bodies the content provides but the generic tag list does not announce.
    for (id, ptype) in [(0x1000u16, pt::UNICODE), (0x1013, pt::BINARY)] {
        if !tags.iter().any(|t| t.id() == id)
            && allowed(filter, id)
            && !(best_body && ((id == 0x1000) != !matches!(view.get(env, fx_tag(view::id::NATIVE_BODY, pt::LONG)).await, Some(PropValue::I32(3)))))
            && view.get(env, fx_tag(id, ptype)).await.is_some()
        {
            tags.push(fx_tag(id, ptype));
        }
    }
    tags
}

/// propList and children of a message (messageContent without the markers around it).
pub fn write_message_content<'a>(
    env: &'a Env,
    w: &'a mut FxWriter,
    view: &'a mut ItemView,
    filter: Option<&'a PropFilter>,
    best_body: bool,
    depth: usize,
    change: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let mut tags = content_tags(env, view, filter, best_body).await;
        if change {
            // The ICS message filter (`PropertyFilterFactory`) leaves the computed has-attachments flag out, and the
            // store writes the message's own times, priority, read-receipt flag and parent source key (lab: the stream of a
            // note lists PidTagLastModificationTime and PidTagParentSourceKey after the header, and the properties in
            // ascending property id order).
            // The display lists are left out too (`ExcludePropertiesForFxMessageCommon`), and MessageStatus (lab).
            tags.retain(|t| !matches!(t.id(), 0x0E1B | 0x0E02..=0x0E04 | 0x0E17));
            for (id, ptype) in [(0x0026u16, pt::LONG), (0x0029, pt::BOOLEAN), (0x3008, pt::SYSTIME), (0x65E1, pt::BINARY)] {
                if !tags.iter().any(|t| t.id() == id) && allowed(filter, id) {
                    tags.push(fx_tag(id, ptype));
                }
            }
            tags.sort_by_key(|t| t.id());
        } else if depth > 0 {
            tags.retain(|t| !EMBEDDED_EXCLUDED.contains(&t.id()));
            tags.sort_by_key(|t| t.id());
        }
        for t in tags {
            if let Some(v) = view.get(env, t).await {
                // An empty subject prefix is not stored (lab: absent).
                if change && t.id() == 0x003D && v.as_str().is_some_and(str::is_empty) {
                    continue;
                }
                w.prop(t, &v, &*env.named);
            }
        }
        if depth > 4 {
            return;
        }
        let doc = view.content_doc(env).await;
        // A message change of an ICS download
        // announces the recipient list and the attachment list with FXDelProp even when they are empty (the client
        // replaces what it has); other message copies (FastTransferMessage) write the lists only.
        if allowed(filter, RECIPIENTS_ID) {
            let recips = item_recipients(&view.item, doc.as_deref());
            write_recipients(env, w, &recips, change);
        }
        if allowed(filter, ATTACHMENTS_ID) {
            let atts: Vec<AttSnap> = match &doc {
                Some(d) => view.attachments(env, d).await.into_iter().map(|(_, a, extra)| (a, extra, None)).collect(),
                None => pim_attachments(&view.item),
            };
            write_attachments(env, w, &view.item, &atts, depth, change).await;
        }
    })
}

/// The recipients of a stored item: those of its content, or the attendees of an appointment (it has no message file).
fn item_recipients(item: &Item, doc: Option<&MimeDoc>) -> Vec<Recip> {
    match doc {
        Some(d) => view::recipients_of_item(d, &item.props),
        None if crate::pim::is_appointment(&item.item_class) => crate::rop_msg::attendee_recips(&ex_pim::CalendarItem::from_props(&item.props)),
        None => Vec::new(),
    }
}

pub fn write_recipients(env: &Env, w: &mut FxWriter, recips: &[Recip], del_prop: bool) {
    if recips.is_empty() && !del_prop {
        return;
    }
    if del_prop {
        w.meta_u32(mk::FX_DEL_PROP, 0x0E12_000D);
    }
    const COLS: [(u16, u16); 12] = [
        (0x3000, pt::LONG),
        (0x0C15, pt::LONG),
        (0x3001, pt::UNICODE),
        (0x5FF6, pt::UNICODE),
        (0x3002, pt::UNICODE),
        (0x3003, pt::UNICODE),
        (0x39FE, pt::UNICODE),
        (0x0FFE, pt::LONG),
        (0x3900, pt::LONG),
        (0x3905, pt::LONG),
        (0x0FFF, pt::BINARY),
        (0x300B, pt::BINARY),
    ];
    for r in recips {
        w.marker(mk::START_RECIP);
        for (id, ptype) in COLS {
            let t = fx_tag(id, ptype);
            if let Some(v) = recip_prop(r, t, env.cpid) {
                w.prop(t, &v, &*env.named);
            }
        }
        // What an attendee answered or proposed.
        for (id, ptype) in [(0x5FE1u16, pt::BOOLEAN), (0x5FE3, pt::SYSTIME), (0x5FE4, pt::SYSTIME), (0x5FFB, pt::SYSTIME), (0x5FFF, pt::LONG)] {
            let t = fx_tag(id, ptype);
            if let Some(v) = r.extra.get(&id).and_then(|v| pv::coerce(v, t, env.cpid)) {
                w.prop(t, &v, &*env.named);
            }
        }
        w.marker(mk::END_TO_RECIP);
    }
}

/// The files of an item without a message file: a contact's photo, then the attachments of the item.
fn pim_attachments(item: &Item) -> Vec<AttSnap> {
    let photo = crate::pim::contact_photo_attachments(&item.item_class, &item.props);
    let files = crate::pim::file_attachments(&item.item_class, &item.props, photo.len() as u32);
    photo.into_iter().chain(files).map(|(_, a, extra)| (a, extra, None)).collect()
}

/// An attachment as written to a transfer: the attachment, the properties the client set on it, and (for an attached
/// message the client wrote property by property) the properties of that message.
pub type AttSnap = (Att, PropMap, Option<PropMap>);

async fn write_attachments(env: &Env, w: &mut FxWriter, parent: &Item, atts: &[AttSnap], depth: usize, del_prop: bool) {
    if atts.is_empty() && !del_prop {
        return;
    }
    if del_prop {
        w.meta_u32(mk::FX_DEL_PROP, 0x0E13_000D);
    }
    const COLS: [(u16, u16); 15] = [
        (0x3705, pt::LONG),
        (0x3707, pt::UNICODE),
        (0x3704, pt::UNICODE),
        (0x3001, pt::UNICODE),
        (0x3703, pt::UNICODE),
        (0x370E, pt::UNICODE),
        (0x3712, pt::UNICODE),
        (0x3713, pt::UNICODE),
        (0x0E20, pt::LONG),
        (0x370B, pt::LONG),
        (0x3714, pt::LONG),
        (0x7FFE, pt::BOOLEAN),
        (0x7FFD, pt::LONG),
        (0x7FFF, pt::BOOLEAN),
        (0x3701, pt::BINARY),
    ];
    for (i, (a, extra, embedded)) in atts.iter().enumerate() {
        w.marker(mk::NEW_ATTACH);
        w.prop(fx_tag(0x0E21, pt::LONG), &PropValue::I32(i as i32), &*env.named);
        for (id, ptype) in COLS {
            let t = fx_tag(id, ptype);
            if let Some(v) = view::attach_prop(i as u32, a, extra, t, env.cpid) {
                w.prop(t, &v, &*env.named);
            }
        }
        if a.is_message && (!a.data.is_empty() || embedded.is_none()) {
            w.marker(mk::START_EMBED);
            write_embedded_mid(env, w);
            let mut ev = embedded_view(parent.account_id, parent.folder_id, parent.received_at, &a.data);
            write_message_content(env, w, &mut ev, None, false, depth + 1, false).await;
            w.marker(mk::END_EMBED);
        } else if let Some(props) = embedded {
            // An unsaved embedded message is transferred as it is in memory.
            w.marker(mk::START_EMBED);
            write_embedded_mid(env, w);
            write_prop_map(env, w, props, None);
            w.marker(mk::END_EMBED);
        }
        w.marker(mk::END_ATTACH);
    }
}

/// The message id an embedded message starts with: always 0.
// StartEmbed, before the property list (lab: `03000140 14004a67 0000000000000000`).
fn write_embedded_mid(env: &Env, w: &mut FxWriter) {
    w.prop(fx_tag(0x674A, pt::I8), &PropValue::I64(0), &*env.named);
}

/// A view over an attached message (not stored anywhere: its content is the attachment's bytes).
pub fn embedded_view(account_id: i64, folder_id: i64, received_at: chrono::DateTime<chrono::Utc>, raw: &[u8]) -> ItemView {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut h);
    let class = crate::smime::class_of(raw).unwrap_or_else(|| "IPM.Note".into());
    let doc = MimeDoc::parse_as(raw, &class);
    let item = Item {
        id: 0,
        account_id,
        folder_id,
        uid: 0,
        item_class: class,
        subject: doc.subject.clone(),
        from_addr: doc.from.as_ref().map(|p| p.email.clone()).unwrap_or_default(),
        to_addrs: doc.to.iter().map(|p| p.email.clone()).collect::<Vec<_>>().join(", "),
        message_id: doc.message_id.clone(),
        sent_at: doc.date.and_then(|d| chrono::DateTime::from_timestamp(d, 0)),
        received_at: doc.date.and_then(|d| chrono::DateTime::from_timestamp(d, 0)).unwrap_or(received_at),
        size: raw.len() as i64,
        flags: Flags::SEEN,
        keywords: Vec::new(),
        blob: Some(format!("embedded:{:016x}:{}", h.finish(), raw.len())),
        props: serde_json::json!({}),
        modseq: 0,
        created_modseq: 0,
        conv_id: None,
        conv_index: None,
    };
    let mut v = ItemView::new(item, PropMap::new());
    v.embedded = true;
    v.set_doc(Arc::new(doc));
    v.set_ics(IcsMeta { change_cn: 1, ..Default::default() });
    v
}

// ---- FastTransfer copy sources (CopyTo, CopyProperties, CopyMessages, CopyFolder) -----------------------------

/// What a copy operation transfers.
#[derive(Debug, Clone)]
pub enum CopySpec {
    /// The listed (or all but the listed) properties of a message with its children.
    Message { item: i64, tags: Vec<PropTag>, only: bool, children: bool, best_body: bool },
    /// A message object as it is in memory (unsaved changes, recipients and attachments included).
    Snapshot { snap: Box<MsgSnapshot>, tags: Vec<PropTag>, only: bool, children: bool, best_body: bool },
    /// Messages as a message list (RopFastTransferSourceCopyMessages).
    Messages { folder: i64, items: Vec<i64>, best_body: bool },
    /// A folder's properties and, for CopyFolder, its messages and subfolders.
    Folder { folder: i64, tags: Vec<PropTag>, only: bool, tree: bool, subfolders: bool },
}

pub struct CopyGen {
    spec: CopySpec,
    writer: (bool, u32, bool),
    queue: VecDeque<CopyStep>,
    pub total: u32,
}

enum CopyStep {
    Message(i64),
    Folder { id: i64, top: bool, with_content: bool },
    EndFolder,
    MessageContent { item: i64, tags: Vec<PropTag>, only: bool, children: bool, best_body: bool },
    SnapshotContent { snap: Box<MsgSnapshot>, tags: Vec<PropTag>, only: bool, children: bool, best_body: bool },
    FolderProps { folder: i64, tags: Vec<PropTag>, only: bool },
}

impl CopyGen {
    pub async fn new(env: &Env, spec: CopySpec, send_options: u8) -> Result<Self, u32> {
        let writer = (send_options & (SEND_UNICODE | SEND_FORCE_UNICODE) != 0, env.cpid, send_options & SEND_USE_CPID != 0);
        let mut queue = VecDeque::new();
        match &spec {
            CopySpec::Message { item, tags, only, children, best_body } => {
                queue.push_back(CopyStep::MessageContent { item: *item, tags: tags.clone(), only: *only, children: *children, best_body: *best_body });
            }
            CopySpec::Snapshot { snap, tags, only, children, best_body } => {
                queue.push_back(CopyStep::SnapshotContent { snap: snap.clone(), tags: tags.clone(), only: *only, children: *children, best_body: *best_body });
            }
            CopySpec::Messages { items, .. } => {
                for i in items {
                    queue.push_back(CopyStep::Message(*i));
                }
            }
            CopySpec::Folder { folder, tags, only, tree, subfolders } => {
                if !*tree {
                    queue.push_back(CopyStep::FolderProps { folder: *folder, tags: tags.clone(), only: *only });
                } else {
                    queue.push_back(CopyStep::Folder { id: *folder, top: true, with_content: true });
                    if *subfolders {
                        // Depth first, parents before their children, each closed by EndFolder.
                        let (_, all) = env.store().ics_folders(env.account()).await.map_err(|_| crate::rop::EC_NOT_FOUND)?;
                        fn walk(all: &[IcsFolder], parent: i64, q: &mut VecDeque<CopyStep>) {
                            for f in all.iter().filter(|f| f.folder.parent_id == Some(parent) && f.folder.visible_to_mapi() && !f.folder.is_search()) {
                                q.push_back(CopyStep::Folder { id: f.folder.id, top: false, with_content: true });
                                walk(all, f.folder.id, q);
                                q.push_back(CopyStep::EndFolder);
                            }
                        }
                        walk(&all, *folder, &mut queue);
                    }
                    queue.push_back(CopyStep::EndFolder);
                }
            }
        }
        let total = queue.len() as u32;
        Ok(Self { spec, writer, queue, total })
    }

    fn fx(&self) -> FxWriter {
        FxWriter::new(self.writer.0, self.writer.1, self.writer.2)
    }

    async fn step(&mut self, env: &Env, q: &mut AtomQueue) -> bool {
        let Some(s) = self.queue.pop_front() else { return true };
        let mut w = self.fx();
        match s {
            CopyStep::Message(id) => {
                if let Ok(it) = env.store().item(env.account(), id).await {
                    let best = matches!(&self.spec, CopySpec::Messages { best_body: true, .. });
                    write_message_element(env, &mut w, it, best).await;
                }
            }
            CopyStep::MessageContent { item, tags, only, children, best_body } => {
                if let Ok(it) = env.store().item(env.account(), item).await {
                    let overlay = env.store().item_overlay(env.account(), it.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
                    let mut view = ItemView::new(it, overlay);
                    let filter = copy_filter(&tags, only, children);
                    write_message_content(env, &mut w, &mut view, Some(&filter), best_body, 0, false).await;
                }
            }
            CopyStep::SnapshotContent { snap, tags, only, children, best_body } => {
                let filter = copy_filter(&tags, only, children);
                write_snapshot_content(env, &mut w, &snap, &filter, best_body).await;
            }
            CopyStep::FolderProps { folder, tags, only } => {
                write_folder_props(env, &mut w, folder, Some((tags.iter().map(|t| t.id()).collect(), only)).as_ref(), false).await;
            }
            CopyStep::Folder { id, top, with_content } => {
                w.marker(if top { mk::START_TOP_FLD } else { mk::START_SUB_FLD });
                write_folder_props(env, &mut w, id, None, !top).await;
                if with_content
                    && let Ok((_, items)) = env.store().ics_items(env.account(), id, None).await {
                        for it in items {
                            write_message_element(env, &mut w, it.item, false).await;
                        }
                    }
            }
            CopyStep::EndFolder => w.marker(mk::END_FOLDER),
        }
        q.push_all(w.take());
        self.queue.is_empty()
    }
}

/// message = (StartMessage / StartFAIMsg) messageContent EndMessage
async fn write_message_element(env: &Env, w: &mut FxWriter, item: Item, best_body: bool) {
    let fai = item.flags.contains(Flags::ASSOCIATED);
    let overlay = env.store().item_overlay(env.account(), item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
    let mut view = ItemView::new(item, overlay);
    w.marker(if fai { mk::START_FAI_MSG } else { mk::START_MESSAGE });
    header_prop(env, w, &mut view, 0x674A, pt::I8).await;
    let exclude: PropFilter = (EMBEDDED_EXCLUDED.iter().copied().collect(), false);
    write_message_content(env, w, &mut view, Some(&exclude), best_body, 0, false).await;
    w.marker(mk::END_MESSAGE);
}

async fn write_folder_props(env: &Env, w: &mut FxWriter, folder: i64, filter: Option<&PropFilter>, with_ids: bool) {
    let Ok(f) = env.store().folder(env.account(), folder).await else { return };
    let overlay = env.store().folder_overlay(env.account(), folder).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
    let mut fv = FolderView::new(f, overlay);
    let mut tags = fv.tags(env).await;
    tags.retain(|t| allowed(filter, t.id()) && !matches!(t.id(), 0x0FFF | 0x0E09 | 0x0FF9 | 0x0FFA | 0x0FFB | 0x0FF6 | 0x0FFE | 0x6748 | 0x6749 | 0x65E0..=0x65E3 | 0x67A4 | 0x3602 | 0x3603 | 0x360A | 0x0E08 | 0x0FF4 | 0x0FF7 | 0x3008 | 0x3007 | 0x3601 | 0x3617 | 0x0E69 | 0x6639 | 0x663E));
    let _ = with_ids;
    for t in tags {
        if let Some(v) = fv.get(env, t).await {
            w.prop(t, &v, &*env.named);
        }
    }
}

/// The property filter of a message CopyTo (`only` false: all but the listed tags) or CopyProperties (`only` true).
fn copy_filter(tags: &[PropTag], only: bool, children: bool) -> PropFilter {
    let mut ids: HashSet<u16> = tags.iter().map(|t| t.id()).collect();
    if !children {
        ids.insert(RECIPIENTS_ID);
        ids.insert(ATTACHMENTS_ID);
    }
    if only && children {
        ids.insert(RECIPIENTS_ID);
        ids.insert(ATTACHMENTS_ID);
    }
    (ids, only)
}

/// A message object as a transfer sees it: the stored message (if any) with the changes made since it was opened.
#[derive(Debug, Clone)]
pub struct MsgSnapshot {
    pub base: Option<(Item, PropMap)>,
    pub folder: i64,
    pub class: String,
    pub pending: PropMap,
    pub deleted: Vec<u16>,
    /// `None`: the stored message's recipients stand.
    pub recips: Option<Vec<Recip>>,
    /// `None`: the stored message's attachments stand.
    pub atts: Option<Vec<AttSnap>>,
}

fn write_prop_map(env: &Env, w: &mut FxWriter, props: &PropMap, filter: Option<&PropFilter>) {
    for (id, v) in props {
        if !is_internal(*id) && allowed(filter, *id) {
            w.prop(PropTag::new(*id, v.ptype()), v, &*env.named);
        }
    }
}

/// propList and children of a message object in memory.
async fn write_snapshot_content(env: &Env, w: &mut FxWriter, snap: &MsgSnapshot, filter: &PropFilter, best_body: bool) {
    let filter = Some(filter);
    let mut view = snap.base.as_ref().map(|(item, overlay)| ItemView::new(item.clone(), overlay.clone()));
    let mut props: Vec<(PropTag, PropValue)> = Vec::new();
    if let Some(v) = view.as_mut() {
        let subject_set = snap.pending.contains_key(&0x0037);
        for t in content_tags(env, v, filter, best_body).await {
            let id = t.id();
            if snap.deleted.contains(&id) || snap.pending.contains_key(&id) || (subject_set && matches!(id, 0x0E1D | 0x003D)) {
                continue;
            }
            if let Some(val) = v.get(env, t).await {
                props.push((t, val));
            }
        }
    }
    for (id, v) in &snap.pending {
        if !is_internal(*id) && allowed(filter, *id) {
            props.push((PropTag::new(*id, v.ptype()), v.clone()));
        }
    }
    if best_body && (view.is_none() || snap.pending.contains_key(&0x1000) || snap.pending.contains_key(&0x1013) || snap.deleted.iter().any(|d| matches!(d, 0x1000 | 0x1013))) {
        // The best body is the HTML body when there is one, else the text body.
        let html = props.iter().any(|(t, v)| t.id() == 0x1013 && !matches!(v, PropValue::Binary(b) if b.is_empty()));
        props.retain(|(t, _)| if html { t.id() != 0x1000 } else { t.id() != 0x1013 });
    }
    if !props.iter().any(|(t, _)| t.id() == 0x001A) && allowed(filter, 0x001A) {
        props.push((PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode(snap.class.clone())));
    }
    if view.is_none() {
        props.sort_by_key(|(t, _)| t.id());
    }
    for (t, v) in &props {
        w.prop(*t, v, &*env.named);
    }
    if allowed(filter, RECIPIENTS_ID) {
        let recips = match (&snap.recips, view.as_mut()) {
            (Some(r), _) => r.clone(),
            (None, Some(v)) => {
                let doc = v.content_doc(env).await;
                item_recipients(&v.item, doc.as_deref())
            }
            (None, None) => Vec::new(),
        };
        write_recipients(env, w, &recips, false);
    }
    if allowed(filter, ATTACHMENTS_ID) {
        let atts: Vec<AttSnap> = match (&snap.atts, view.as_mut()) {
            (Some(a), _) => a.clone(),
            (None, Some(v)) => match v.content_doc(env).await {
                Some(d) => v.attachments(env, &d).await.into_iter().map(|(_, a, extra)| (a, extra, None)).collect(),
                None => pim_attachments(&v.item),
            },
            (None, None) => Vec::new(),
        };
        let parent = match &snap.base {
            Some((item, _)) => item.clone(),
            None => blank_item(env.account(), snap.folder),
        };
        write_attachments(env, w, &parent, &atts, 0, false).await;
    }
}

/// The stand-in parent of the attached messages of a message that was never saved.
fn blank_item(account_id: i64, folder_id: i64) -> Item {
    Item {
        id: 0,
        account_id,
        folder_id,
        uid: 0,
        item_class: "IPM.Note".into(),
        subject: String::new(),
        from_addr: String::new(),
        to_addrs: String::new(),
        message_id: None,
        sent_at: None,
        received_at: chrono::Utc::now(),
        size: 0,
        flags: Flags::default(),
        keywords: Vec::new(),
        blob: None,
        props: serde_json::json!({}),
        modseq: 0,
        created_modseq: 0,
        conv_id: None,
        conv_index: None,
    }
}
