//! Notifications (MS-OXCNOTIF): what happened in the mailbox is turned into `RopNotify` responses.
//!
//! A small pump task per session records dirty folders and wakes `NotificationWait` requests without holding the
//! session lock. Object notifications (new mail, created, modified, deleted, moved, copied) are read from the
//! store's event history, from the counter the session last saw, and queued like Exchange's
//! (`RpcClientAccess.Handler.NotificationQueue`). Folder counts and table rows come from the folders' changes
//! since the change number the session last reported.

use crate::env::Env;
use crate::ids::{client_alias, fid_for_folder_row};
use crate::objects::Obj;
use crate::table::{Source, TableObj};
use crate::pv;
use crate::ropids;
use crate::wire::Writer;
use ex_store::{Store, events};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub const FNEV_NEW_MAIL: u16 = 0x0002;
pub const FNEV_OBJECT_CREATED: u16 = 0x0004;
pub const FNEV_OBJECT_DELETED: u16 = 0x0008;
pub const FNEV_OBJECT_MODIFIED: u16 = 0x0010;
pub const FNEV_OBJECT_MOVED: u16 = 0x0020;
pub const FNEV_OBJECT_COPIED: u16 = 0x0040;
pub const FNEV_SEARCH_COMPLETE: u16 = 0x0080;
pub const FNEV_TABLE_MODIFIED: u16 = 0x0100;

/// Most registrations one session may hold.
pub const MAX_REGISTRATIONS: usize = 256;
/// The notification queue of a session holds this many entries. A response carries
/// what the queue holds, so at most this many events.
pub(crate) const MAX_EVENTS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Store,
    Folder(i64),
    Message(i64, i64),
    /// A table object: reports `TableChanged` when its folder changes.
    Table { handle: u32, folder: i64 },
    /// A contents or hierarchy table opened without `NoNotifications`: Exchange reports its row changes on the
    /// table's own handle (the registration's handle is the table's).
    Rows,
}

#[derive(Debug, Clone)]
pub struct Registration {
    /// The notification object's handle (what RopNotify carries).
    pub handle: u32,
    pub logon_id: u8,
    pub types: u16,
    pub scope: Scope,
}

/// One NewMail event of `RopTransportNewMail`: the folder row, the item row, the class (upper case) and the flags the
/// spooler gave.
#[derive(Debug, Clone)]
pub struct TransportMail {
    pub folder: i64,
    pub item: i64,
    pub class: String,
    pub flags: u32,
}

/// State shared between the session, its pump task and `NotificationWait`.
#[derive(Default)]
pub struct NotifyShared {
    dirty: Mutex<BTreeSet<Option<i64>>>,
    /// The account whose events are told and the event counter up to which they have been queued.
    seen: Mutex<Option<(i64, i64)>>,
    /// The serialized notifications that are not yet in a response, each with its registration's handle.
    queue: Mutex<VecDeque<(u32, Vec<u8>)>>,
    /// Search folders whose population just ended.
    searched: Mutex<Vec<i64>>,
    /// `RopTransportNewMail` events raised on the mailbox, until collected.
    new_mail: Mutex<Vec<TransportMail>>,
    pending: AtomicBool,
    started: AtomicBool,
    wake: tokio::sync::Notify,
}

impl NotifyShared {
    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// Whether notifications are still queued after a collection (the next one continues with them).
    pub fn has_queued(&self) -> bool {
        self.queue.lock().map(|q| !q.is_empty()).unwrap_or(false)
    }

    /// Waits until something is pending or `limit` elapsed. Returns whether events are pending.
    pub async fn wait(&self, limit: std::time::Duration) -> bool {
        if self.is_pending() {
            return true;
        }
        let notified = self.wake.notified();
        tokio::pin!(notified);
        // Register interest before the second check so a wake-up in between is not lost.
        notified.as_mut().enable();
        if self.is_pending() {
            return true;
        }
        let _ = tokio::time::timeout(limit, notified).await;
        self.is_pending()
    }

    fn mark(&self, folder: Option<i64>) {
        if let Ok(mut d) = self.dirty.lock() {
            d.insert(folder);
        }
        self.pending.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }

    fn take(&self) -> Vec<Option<i64>> {
        self.pending.store(false, Ordering::Release);
        self.dirty.lock().map(|mut d| std::mem::take(&mut *d).into_iter().collect()).unwrap_or_default()
    }

    /// Events from now on are told. Called with the first registration; a later call changes nothing.
    pub async fn watch(&self, store: &Store, account_id: i64) {
        if self.seen.lock().map(|s| s.is_some()).unwrap_or(true) {
            return;
        }
        match store.last_event().await {
            Ok(seq) => {
                if let Ok(mut s) = self.seen.lock() {
                    s.get_or_insert((account_id, seq));
                }
            }
            Err(e) => tracing::warn!(error = %e, "the event counter is unavailable"),
        }
    }

    /// Drops what was queued for registrations that are all gone: the next one starts from its own time.
    pub fn forget(&self) {
        if let Ok(mut s) = self.seen.lock() {
            *s = None;
        }
        if let Ok(mut q) = self.queue.lock() {
            q.clear();
        }
    }

    /// Puts notifications at the end of the queue; a full queue drops the oldest.
    fn enqueue(&self, notes: impl IntoIterator<Item = (u32, Vec<u8>)>) {
        if let Ok(mut q) = self.queue.lock() {
            q.extend(notes);
            let excess = q.len().saturating_sub(MAX_EVENTS);
            q.drain(..excess);
        }
    }

    /// Something left over keeps the session polling (`NotificationWait` reports EventPending) and the next
    /// Execute collects it.
    fn still_pending(&self) {
        self.pending.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }

    /// A search folder finished populating: registrations for search-complete events hear about it.
    pub fn search_complete(&self, folder: i64) {
        if let Ok(mut v) = self.searched.lock()
            && !v.contains(&folder)
        {
            v.push(folder);
        }
        self.still_pending();
    }

    /// A spooler told the store about new mail: registrations for new-mail events hear about it, whoever raised it.
    pub fn transport_new_mail(&self, ev: TransportMail) {
        let folder = ev.folder;
        if let Ok(mut v) = self.new_mail.lock() {
            // The session queue holds MAX_EVENTS entries; the oldest go.
            if v.len() >= MAX_EVENTS {
                v.remove(0);
            }
            v.push(ev);
        }
        self.mark(Some(folder));
    }

    fn take_new_mail(&self) -> Vec<TransportMail> {
        self.new_mail.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
    }

    fn take_search_complete(&self) -> Vec<i64> {
        self.searched.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
    }

    /// Pretends the store reported a change. `None` is the "everything may have changed" the caller
    /// uses when it drops a notification buffer.
    pub fn poke(&self, folder: Option<i64>) {
        self.mark(folder);
    }

    /// Starts the pump task once. It ends when the session (the only other owner of `self`) is gone.
    pub fn start(self: &Arc<Self>, store: &Store, account_id: i64) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let mut rx = store.subscribe();
        tokio::spawn(async move {
            loop {
                match tokio::time::timeout(std::time::Duration::from_secs(60), rx.recv()).await {
                    Ok(Ok(ev)) => {
                        let Some(me) = weak.upgrade() else { break };
                        if ev.account_id == account_id {
                            me.mark(ev.folder_id);
                        }
                    }
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                        // Missed events: everything may have changed.
                        let Some(me) = weak.upgrade() else { break };
                        me.mark(None);
                    }
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                    Err(_) => {
                        if weak.strong_count() == 0 {
                            break;
                        }
                    }
                }
            }
        });
    }
}

fn header(w: &mut Writer, handle: u32, logon_id: u8) {
    w.u8(ropids::NOTIFY).u32(handle).u8(logon_id);
}

fn wants(r: &Registration, ty: u16) -> bool {
    r.types & ty != 0
}

/// Events (and changed rows) one query reads.
const MAX_CHANGE_ROWS: i64 = MAX_EVENTS as i64 + 1;
/// Folder tree events one collection tells a hierarchy table about.
const MAX_TREE_EVENTS: u32 = 1000;

/// The FIDs and MIDs notifications name: the ones the client knows the objects by.
struct Ids<'a> {
    env: &'a Env,
    folders: HashMap<i64, [u8; 8]>,
    items: HashMap<i64, [u8; 8]>,
}

impl<'a> Ids<'a> {
    fn new(env: &'a Env) -> Self {
        Self { env, folders: HashMap::new(), items: HashMap::new() }
    }

    /// A folder a client created with an id of its own keeps it, as in the hierarchy tables and the sync stream.
    async fn fid(&mut self, row: i64) -> [u8; 8] {
        if let Some(id) = self.folders.get(&row) {
            return *id;
        }
        let key = self.env.store().folder_source_key(self.env.account(), row).await.ok().flatten();
        let id = client_alias(&self.env.identity.repl_guid, key.as_deref()).unwrap_or_else(|| fid_for_folder_row(row)).to_wire();
        self.folders.insert(row, id);
        id
    }

    /// The same for a message (`Env::item_mid`). One that no longer exists is named by its row.
    async fn mid(&mut self, row: i64) -> [u8; 8] {
        if let Some(id) = self.items.get(&row) {
            return *id;
        }
        let id = self.env.item_mid(row).await.to_wire();
        self.items.insert(row, id);
        id
    }
}

/// Whether a registration is told of an event.
fn hears(scope: &Scope, ev: &events::Event) -> bool {
    match *scope {
        Scope::Store => true,
        Scope::Folder(f) => match ev.kind {
            events::NEW_MAIL | events::CREATED => ev.parent_id == f,
            events::DELETED | events::MODIFIED => ev.is_folder && ev.object_id == f,
            _ => ev.parent_id == f || (ev.is_folder && ev.old_object_id == Some(f)) || ev.old_parent_id == Some(f),
        },
        Scope::Message(f, m) => {
            !ev.is_folder
                && match ev.kind {
                    events::DELETED | events::MODIFIED => ev.parent_id == f && ev.object_id == m,
                    events::MOVED | events::COPIED => ev.old_parent_id == Some(f) && ev.old_object_id == Some(m),
                    _ => false,
                }
        }
        Scope::Table { .. } | Scope::Rows => false,
    }
}

/// The notification type of an event kind.
fn fnev(kind: i64) -> Option<u16> {
    Some(match kind {
        events::NEW_MAIL => FNEV_NEW_MAIL,
        events::CREATED => FNEV_OBJECT_CREATED,
        events::DELETED => FNEV_OBJECT_DELETED,
        events::MODIFIED => FNEV_OBJECT_MODIFIED,
        events::MOVED => FNEV_OBJECT_MOVED,
        events::COPIED => FNEV_OBJECT_COPIED,
        _ => return None,
    })
}

/// One RopNotify of an event. `None`: a NewMail of a message that is gone.
async fn object_note(ids: &mut Ids<'_>, r: &Registration, ev: &events::Event, ty: u16) -> Option<Vec<u8>> {
    let mut w = Writer::new();
    header(&mut w, r.handle, r.logon_id);
    let moved = matches!(ev.kind, events::MOVED | events::COPIED);
    if ev.is_folder {
        let fid = ids.fid(ev.object_id).await;
        let parent = if ev.parent_id > 0 { ids.fid(ev.parent_id).await } else { fid };
        w.u16(ty).bytes(&fid);
        if moved || matches!(ev.kind, events::CREATED | events::DELETED) {
            w.bytes(&parent);
        }
        if moved {
            let old = ids.fid(ev.old_object_id.unwrap_or(ev.object_id)).await;
            let old_parent = ids.fid(ev.old_parent_id.unwrap_or(ev.parent_id)).await;
            w.bytes(&old).bytes(&old_parent);
        }
    } else {
        let fid = ids.fid(ev.parent_id).await;
        let mid = ids.mid(ev.object_id).await;
        w.u16(0x8000 | ty).bytes(&fid).bytes(&mid);
        if moved {
            let old_fid = ids.fid(ev.old_parent_id.unwrap_or(ev.parent_id)).await;
            let old_mid = ids.mid(ev.old_object_id.unwrap_or(ev.object_id)).await;
            w.bytes(&old_fid).bytes(&old_mid);
        }
        if ev.kind == events::NEW_MAIL {
            let item = ids.env.store().item(ids.env.account(), ev.object_id).await.ok()?;
            w.u32(0).u8(1).utf16z(&item.item_class.to_ascii_uppercase());
        }
    }
    if matches!(ev.kind, events::CREATED | events::MODIFIED) {
        w.u16(0);
    }
    Some(w.into_vec())
}

/// The folders whose number of subfolders an event changed: each is a modified folder too.
fn count_changed(ev: &events::Event) -> impl Iterator<Item = i64> {
    let tree = ev.is_folder && matches!(ev.kind, events::CREATED | events::DELETED | events::MOVED | events::COPIED);
    let old = ev.old_parent_id.filter(|_| ev.kind == events::MOVED);
    [tree.then_some(ev.parent_id), old.filter(|_| tree)].into_iter().flatten().filter(|p| *p > 0)
}

/// Queues the object notifications of the events after the counter the session has seen.
async fn queue_events(env: &Env, regs: &[Registration], shared: &NotifyShared, account: i64, after: i64) {
    let store = env.store();
    // A session with tables only has no use for the events: it skips to the newest.
    if regs.iter().all(|r| matches!(r.scope, Scope::Table { .. } | Scope::Rows)) {
        if let Ok(seq) = store.last_event().await
            && let Ok(mut s) = shared.seen.lock()
        {
            *s = Some((account, seq.max(after)));
        }
        return;
    }
    let mut ids = Ids::new(env);
    // Newest first, until the queue would be full: the older ones are what it drops.
    let mut picked: Vec<(u32, Vec<u8>)> = Vec::new();
    let (mut before, mut newest) = (i64::MAX, after);
    // One change of a folder's subfolder count is told once.
    let mut counted: HashSet<(u32, i64)> = HashSet::new();
    'read: loop {
        let page = match store.events_newest(account, after, before, MAX_CHANGE_ROWS as u32).await {
            Ok(page) => page,
            Err(e) => {
                tracing::warn!(error = %e, "the event history is unavailable");
                return;
            }
        };
        let Some(last) = page.last() else { break };
        before = last.seq;
        newest = newest.max(page.first().map_or(after, |e| e.seq));
        for ev in &page {
            let Some(ty) = fnev(ev.kind) else { continue };
            // The parents' notifications follow the event; the list is built backwards.
            for parent in count_changed(ev).collect::<Vec<_>>().into_iter().rev() {
                let modified = events::Event { kind: events::MODIFIED, object_id: parent, parent_id: 0, old_object_id: None, old_parent_id: None, ..ev.clone() };
                for r in regs.iter().rev().filter(|r| wants(r, FNEV_OBJECT_MODIFIED) && hears(&r.scope, &modified)) {
                    if picked.len() >= MAX_EVENTS {
                        break 'read;
                    }
                    if counted.insert((r.handle, parent))
                        && let Some(note) = object_note(&mut ids, r, &modified, FNEV_OBJECT_MODIFIED).await
                    {
                        picked.push((r.handle, note));
                    }
                }
            }
            for r in regs.iter().rev().filter(|r| wants(r, ty) && hears(&r.scope, ev)) {
                if picked.len() >= MAX_EVENTS {
                    break 'read;
                }
                if let Some(note) = object_note(&mut ids, r, ev, ty).await {
                    picked.push((r.handle, note));
                }
            }
        }
        if page.len() < MAX_CHANGE_ROWS as usize {
            break;
        }
    }
    picked.reverse();
    shared.enqueue(picked);
    if let Ok(mut s) = shared.seen.lock() {
        *s = Some((account, newest));
    }
}

/// Room one notification may need beyond what is written before it (the largest fixed-size event).
const EVENT_MARGIN: usize = 256;

/// Whether the response is full: the event cap, or less room than one more notification may need. Exchange
/// collects notifications into the room the ROP response has left (`RopDriver`: `NotificationCollector(maxOutputSize -
/// outputSize - PendingResult.Size)`); `NotificationCollector.TryAddNotification` stops at the first that does not fit
/// and the rest stays queued, so nothing that was collected is thrown away and regenerated.
fn full(out: &Writer, events: usize, budget: usize) -> bool {
    events >= MAX_EVENTS || out.len() + EVENT_MARGIN > budget
}

/// Everything RopNotify responses for the dirty folders, appended to `out`; `budget` is the room the response has
/// for notifications. Returns the new change baseline.
pub async fn collect(env: &Env, regs: &[Registration], objects: &mut HashMap<u32, Obj>, shared: &NotifyShared, since: i64, budget: usize, out: &mut Writer) -> i64 {
    let dirty = shared.take();
    let searched = shared.take_search_complete();
    let transport = shared.take_new_mail();
    let store = env.store();
    let account = env.account();
    let now = store.modseq(account).await.unwrap_or(since);
    let mut work: BTreeSet<i64> = dirty.iter().flatten().copied().collect();
    if regs.is_empty() {
        // Nothing is registered: what is dirty or queued is of no interest.
        shared.forget();
        return now.max(since);
    }
    if dirty.is_empty() && searched.is_empty() && transport.is_empty() && !shared.has_queued() {
        return now.max(since);
    }
    let seen = shared.seen.lock().ok().and_then(|s| *s);
    let mut events = 0usize;
    let mut ids = Ids::new(env);

    // Search folders that finished populating. The folder is modified when the criteria are set, when the population starts
    // and when it ends (the lab's order; no counts, which a client would take for the number of hits), and a table that shows
    // the folder changes if messages were found: Outlook shows hits only after that.
    for f in &searched {
        work.remove(f);
        let fid = ids.fid(*f).await;
        let hears = |r: &Registration, ty: u16| wants(r, ty) && (matches!(r.scope, Scope::Store) || matches!(r.scope, Scope::Folder(x) if x == *f));
        let mut body = Writer::new();
        let mut count = 0usize;
        for step in 0..4 {
            if step == 2 {
                for r in regs.iter().filter(|r| wants(r, FNEV_TABLE_MODIFIED)) {
                    let handle = match r.scope {
                        Scope::Table { handle, folder } if folder == *f => handle,
                        Scope::Rows => r.handle,
                        _ => continue,
                    };
                    let Some(Obj::Table(t)) = objects.get_mut(&handle) else { continue };
                    if t.columns_set && matches!(t.source, Source::Contents { folder, .. } if folder == *f) {
                        t.refresh(env).await;
                        // Later changes are told against these rows.
                        t.take_notified();
                        if !t.visible_keys().is_empty() {
                            count += 1;
                            header(&mut body, handle, r.logon_id);
                            body.u16(FNEV_TABLE_MODIFIED).u16(TABLE_CHANGED);
                        }
                    }
                }
            }
            for r in regs.iter().filter(|r| step < 3 && hears(r, FNEV_OBJECT_MODIFIED)) {
                count += 1;
                header(&mut body, r.handle, r.logon_id);
                body.u16(FNEV_OBJECT_MODIFIED).bytes(&fid).u16(0);
            }
            for r in regs.iter().filter(|r| step == 3 && hears(r, FNEV_SEARCH_COMPLETE)) {
                count += 1;
                header(&mut body, r.handle, r.logon_id);
                body.u16(FNEV_SEARCH_COMPLETE).bytes(&fid);
            }
        }
        if events + count > MAX_EVENTS || out.len() + body.len() + EVENT_MARGIN > budget {
            // Not half of it: the next collection has the room (unless no response could hold it).
            if count <= MAX_EVENTS {
                shared.search_complete(*f);
            }
            continue;
        }
        events += count;
        out.bytes(body.as_slice());
    }

    // `RopTransportNewMail`: the NewMail event carries the class and flags the spooler named. Exchange's advisors
    // match on the folder (a store or folder registration); a message registration never gets one.
    for ev in &transport {
        let fid = ids.fid(ev.folder).await;
        let mid = ids.mid(ev.item).await;
        for r in regs.iter().filter(|r| wants(r, FNEV_NEW_MAIL) && (matches!(r.scope, Scope::Store) || matches!(r.scope, Scope::Folder(f) if f == ev.folder))) {
            if full(out, events, budget) {
                break;
            }
            events += 1;
            header(out, r.handle, r.logon_id);
            out.u16(0x8000 | FNEV_NEW_MAIL).bytes(&fid).bytes(&mid);
            out.u32(ev.flags).u8(1).utf16z(&ev.class);
        }
    }

    // What happened to folders and messages, in the order it happened.
    if let Some((event_account, after)) = seen
        && !dirty.is_empty()
    {
        queue_events(env, regs, shared, event_account, after).await;
    }
    // The folders whose contents changed: their tables and their counts.
    for folder in std::mem::take(&mut work) {
        let mut notes: Vec<(u32, Vec<u8>)> = Vec::new();
        // Table registrations only need to know the table changed.
        for r in regs {
            if let Scope::Table { handle, folder: f } = r.scope
                && f == folder
                && wants(r, FNEV_TABLE_MODIFIED)
            {
                let mut w = Writer::new();
                header(&mut w, handle, r.logon_id);
                w.u16(FNEV_TABLE_MODIFIED).u16(TABLE_CHANGED);
                notes.push((r.handle, w.into_vec()));
            }
        }
        let watchers: Vec<&Registration> = regs.iter().filter(|r| wants(r, FNEV_OBJECT_MODIFIED) && (matches!(r.scope, Scope::Store) || matches!(r.scope, Scope::Folder(f) if f == folder))).collect();
        if !watchers.is_empty() {
            let fid = ids.fid(folder).await;
            // A search folder holds no messages itself, so the store would count none.
            let counts = if env.folders.search(folder).is_some() { Some(None) } else { store.folder_counts(account, folder).await.ok().map(Some) };
            if let Some(counts) = counts {
                for r in watchers {
                    let mut w = Writer::new();
                    header(&mut w, r.handle, r.logon_id);
                    match &counts {
                        None => {
                            w.u16(FNEV_OBJECT_MODIFIED).bytes(&fid).u16(0);
                        }
                        Some(c) => {
                            w.u16(FNEV_OBJECT_MODIFIED | 0x1000 | 0x2000).bytes(&fid).u16(0);
                            w.u32(c.total.clamp(0, i64::from(u32::MAX)) as u32).u32(c.unread.clamp(0, i64::from(u32::MAX)) as u32);
                        }
                    }
                    notes.push((r.handle, w.into_vec()));
                }
            }
        }
        // Counts do not push older notifications out of a full queue.
        if let Ok(mut q) = shared.queue.lock() {
            let room = MAX_EVENTS.saturating_sub(q.len());
            q.extend(notes.into_iter().take(room));
        }
    }
    // As much of the queue as the response has room for; the rest follows.
    if let Ok(mut q) = shared.queue.lock() {
        while let Some((handle, note)) = q.front() {
            if events >= MAX_EVENTS || out.len() + note.len() + EVENT_MARGIN > budget {
                break;
            }
            // A registration released since then is told nothing.
            if regs.iter().any(|r| r.handle == *handle) {
                out.bytes(note);
                events += 1;
            }
            q.pop_front();
        }
    }
    if shared.has_queued() {
        shared.still_pending();
    }
    // A change that gives a message no change number (`Store::clear_receipt_flags`) names no folder: the event tells
    // which rows it modified.
    let modified = match seen {
        Some((event_account, after)) if dirty.contains(&None) => {
            let mut page = store.events_after(event_account, after, MAX_EVENTS as u32).await.unwrap_or_default();
            page.retain(|e| e.kind == events::MODIFIED && !e.is_folder);
            page
        }
        _ => Vec::new(),
    };
    // Tables: their row changes (Exchange MapiViewMessage / MapiViewFolder.OnNotification).
    let mut changes: HashMap<i64, Option<ex_store::Changes>> = HashMap::new();
    let folders_changed = dirty.contains(&None) && regs.iter().any(|r| r.scope == Scope::Rows);
    let hierarchy = if folders_changed { store.folder_changes(account, since).await.ok().map(|(f, _)| f) } else { None };
    // The folders that were created, deleted, moved or copied: what a hierarchy table gets or loses as a row, and
    // whose parents' rows change.
    let tree = match seen {
        Some((event_account, after)) if folders_changed => store.folder_tree_events_after(event_account, after, MAX_TREE_EVENTS).await.unwrap_or_default(),
        _ => Vec::new(),
    };
    for r in regs.iter().filter(|r| r.scope == Scope::Rows) {
        if full(out, events, budget) {
            break;
        }
        if let Some(Obj::Table(t)) = objects.get_mut(&r.handle) {
            table_rows(env, t, r, &dirty, hierarchy.as_deref(), &tree, &modified, since, &mut changes, budget, out, &mut events).await;
        }
    }
    let _ = pv::filetime;
    now
}

/// Table event types (MS-OXCNOTIF `TableEventType`).
const TABLE_CHANGED: u16 = 1;
const TABLE_ROW_ADDED: u16 = 3;
const TABLE_ROW_DELETED: u16 = 4;
const TABLE_ROW_MODIFIED: u16 = 5;
/// NotificationModifiers: the event is about a message row (`Message`) / in a search folder (`SearchFolder`).
const MOD_MESSAGE: u16 = 0x8000;
const MOD_SEARCH_FOLDER: u16 = 0x4000;

/// The row events of one table since `since`, written as RopNotify on the table's handle.
///
/// Exchange (`MapiViewMessage.OnNotification`): a message created in, copied or moved into the folder is
/// `RowAdded`, one modified is `RowModified`, one deleted or moved out is `RowDeleted`. An added or modified row
/// carries the row in the table's columns and the row before it in the view (`GetTableNotificationInfo`; zero
/// ids for the first row); a row the view does not show is not reported. A categorized view, or one without
/// columns, gets `TableChanged`. `MapiViewFolder.OnNotification` does the same for the folders of a hierarchy
/// table: a folder whose contents changed is modified. The modifiers are those of
/// `RpcClientAccess.Handler.NotificationQueue.CreateTableNotification` (the path Outlook's notifications take): the
/// message id is always written (zero for a folder row), so Message is always set; SearchFolder is set when the row's
/// folder is not the table's folder, which is every row of a hierarchy table and of a search folder (lab: 0xC100
/// for hierarchy rows, 0x8100 for a folder's own messages).
#[allow(clippy::too_many_arguments)]
async fn table_rows(
    env: &Env,
    t: &mut TableObj,
    r: &Registration,
    dirty: &[Option<i64>],
    hierarchy: Option<&[ex_store::Folder]>,
    tree: &[events::Event],
    modified: &[events::Event],
    since: i64,
    changes: &mut HashMap<i64, Option<ex_store::Changes>>,
    budget: usize,
    out: &mut Writer,
    events: &mut usize,
) {
    // (event, key, folder of a message row)
    let mut evs: Vec<(u16, i64, Option<i64>)> = Vec::new();
    let (is_hierarchy, search) = match t.source {
        Source::Hierarchy { folder, deep } => {
            let in_scope = |id: i64, parent: Option<i64>| {
                parent == Some(folder) || (deep && (under(env, id, folder) || parent.is_some_and(|p| under(env, p, folder))))
            };
            for f in hierarchy.unwrap_or_default().iter().filter(|f| f.special.is_none()) {
                // Where it was before its first move since the last collection, and whether it is new.
                let mut moves = tree.iter().filter(|a| a.object_id == f.id && a.kind != events::DELETED);
                let first = moves.next();
                let new = first.is_some_and(|a| a.kind != events::MOVED);
                let was = first.filter(|_| !new).and_then(|a| a.old_parent_id);
                let is_in = in_scope(f.id, f.parent_id);
                // (`in_scope` of the old parent alone: `under` of the folder itself would answer for where it is now.)
                let was_in = was.is_some_and(|p| p == folder || (deep && under(env, p, folder)));
                let ev = match (was.is_some(), was_in, is_in) {
                    (true, true, false) => TABLE_ROW_DELETED,
                    (true, false, true) if !f.deleted => TABLE_ROW_ADDED,
                    (true, false, _) => continue,
                    (_, _, false) => continue,
                    _ if f.deleted => TABLE_ROW_DELETED,
                    _ if new => TABLE_ROW_ADDED,
                    _ => TABLE_ROW_MODIFIED,
                };
                evs.push((ev, f.id, None));
            }
            // A folder that got or lost a subfolder is modified: its row carries `PidTagSubfolders`.
            let mut parents = HashSet::new();
            for p in tree.iter().flat_map(count_changed).filter(|p| parents.insert(*p)) {
                if let Some(f) = env.folders.get(p)
                    && in_scope(p, f.parent_id)
                    && !evs.iter().any(|(_, k, _)| *k == p)
                {
                    evs.push((TABLE_ROW_MODIFIED, p, None));
                }
            }
            // A folder whose messages changed is modified (its counts).
            for d in dirty.iter().flatten() {
                if !evs.iter().any(|e| e.1 == *d) && env.folders.get(*d).is_some_and(|f| in_scope(f.id, f.parent_id)) {
                    evs.push((TABLE_ROW_MODIFIED, *d, None));
                }
            }
            (true, false)
        }
        Source::Contents { folder, .. } if env.folders.search(folder).is_some() => {
            // A search folder's rows come and go with what matches it: compare with what the client was told.
            if dirty.iter().flatten().next().is_none() {
                return;
            }
            t.refresh(env).await;
            let old = t.take_notified();
            let now = t.visible_keys();
            for d in dirty.iter().flatten() {
                let Some(ch) = folder_changes(env, *d, since, changes, None).await else { continue };
                for it in &ch.changed {
                    if now.contains(&it.id) {
                        evs.push((if old.contains(&it.id) { TABLE_ROW_MODIFIED } else { TABLE_ROW_ADDED }, it.id, Some(it.folder_id)));
                    } else if old.contains(&it.id) {
                        evs.push((TABLE_ROW_DELETED, it.id, Some(it.folder_id)));
                    }
                }
                for tomb in ch.removed.iter().filter(|tb| old.contains(&tb.item_id) && !now.contains(&tb.item_id)) {
                    evs.push((TABLE_ROW_DELETED, tomb.item_id, Some(tomb.folder_id)));
                }
            }
            (false, true)
        }
        Source::Contents { folder, .. } => {
            let touched = || modified.iter().filter(move |e| e.parent_id == folder);
            if !dirty.contains(&Some(folder)) && touched().next().is_none() {
                return;
            }
            // A contents table reports one event per changed row and the response carries at most MAX_EVENTS, so
            // reading a page is enough to produce exactly what the unbounded read would have written.
            let Some(ch) = folder_changes(env, folder, since, changes, Some(MAX_CHANGE_ROWS)).await else { return };
            for tomb in &ch.removed {
                evs.push((TABLE_ROW_DELETED, tomb.item_id, Some(folder)));
            }
            for it in &ch.changed {
                evs.push((if it.created_modseq > since { TABLE_ROW_ADDED } else { TABLE_ROW_MODIFIED }, it.id, Some(folder)));
            }
            for e in touched() {
                if !evs.iter().any(|(_, k, _)| *k == e.object_id) {
                    evs.push((TABLE_ROW_MODIFIED, e.object_id, Some(folder)));
                }
            }
            (false, false)
        }
        _ => return,
    };
    if evs.is_empty() {
        return;
    }
    let changed = |out: &mut Writer, events: &mut usize| {
        *events += 1;
        header(out, r.handle, r.logon_id);
        out.u16(FNEV_TABLE_MODIFIED).u16(TABLE_CHANGED);
    };
    // Exchange (`NotificationDataQueue.Enqueue`): a full queue collapses the table's row events into one TableChanged.
    if t.is_categorized() || !t.columns_set || evs.len() > MAX_EVENTS {
        changed(out, events);
        return;
    }
    t.refresh(env).await;
    // The rows the events carry are read in two statements (items, overlays), not two per event.
    let keys: Vec<i64> = evs.iter().filter(|(ev, _, _)| *ev != TABLE_ROW_DELETED).map(|(_, key, _)| *key).take(MAX_EVENTS).collect();
    t.prefetch(env, &keys).await;
    let table_fid = t.folder().map(|f| fid_for_folder_row(f).to_wire());
    let flags = |fid: &[u8; 8]| FNEV_TABLE_MODIFIED | MOD_MESSAGE | if Some(*fid) != table_fid { MOD_SEARCH_FOLDER } else { 0 };
    let mut names = Ids::new(env);
    let mut body = Writer::new();
    let mut count = 0usize;
    // Exchange (`NotificationDataQueue.CollapseTableNotifications`): when the queue cannot hold the table's row
    // events they are replaced by one `TableChanged`, never silently dropped.
    let mut collapse = false;
    for (ev, key, folder) in evs {
        if *events + count >= MAX_EVENTS || out.len() + body.len() + EVENT_MARGIN > budget {
            collapse = true;
            break;
        }
        let (fid, mid) = row_ids(&mut names, key, folder).await;
        if ev == TABLE_ROW_DELETED {
            header(&mut body, r.handle, r.logon_id);
            body.u16(flags(&fid)).u16(ev).bytes(&fid).bytes(&mid).u32(0);
            count += 1;
            continue;
        }
        let Some((prev, row)) = t.notification_row(env, key).await else { continue };
        // Exchange (`NotificationHandler`): a row notification that does not fit even an empty response is dropped
        // ("DROPPED TOO LARGE"); only a table opened with NoColumnTruncation may shrink it first (its longest value
        // becomes ecNotEnoughMemory, `MapiViewTableBase.EliminateLongestValue`), and exmail's tables always truncate their
        // values (`pv::truncate_table_value`). The u16 row size is the wire limit. A row that fits an empty response but
        // not what is left behind other notifications waits for the next one there, which here is a TableChanged.
        let empty_room = budget.saturating_sub(EVENT_MARGIN).min(usize::from(u16::MAX));
        if budget > 16384 && row.len() > empty_room {
            continue;
        }
        let Ok(size) = u16::try_from(row.len()) else {
            collapse = true;
            break;
        };
        if out.len() + body.len() + row.len() + EVENT_MARGIN > budget {
            collapse = true;
            break;
        }
        let (pfid, pmid) = match prev {
            Some((k, f)) => row_ids(&mut names, k, if is_hierarchy { None } else { f }).await,
            None => ([0u8; 8], [0u8; 8]),
        };
        header(&mut body, r.handle, r.logon_id);
        body.u16(flags(&fid)).u16(ev).bytes(&fid).bytes(&mid).u32(0).bytes(&pfid).bytes(&pmid).u32(0).u16(size).bytes(&row);
        count += 1;
    }
    if !search {
        t.take_notified();
    }
    if collapse {
        changed(out, events);
        return;
    }
    *events += count;
    out.bytes(body.as_slice());
}

/// The ids of a table row: (FID, MID) of a message row, (FID, 0) of a folder row, as the rows' own columns give them
/// (a message row's `PidTagFolderId` is the row-derived one).
async fn row_ids(ids: &mut Ids<'_>, key: i64, folder: Option<i64>) -> ([u8; 8], [u8; 8]) {
    match folder {
        Some(f) => (fid_for_folder_row(f).to_wire(), ids.mid(key).await),
        None => (ids.fid(key).await, [0u8; 8]),
    }
}

/// Whether `id` is `root` or lies below it.
fn under(env: &Env, mut id: i64, root: i64) -> bool {
    for _ in 0..64 {
        if id == root {
            return true;
        }
        match env.folders.get(id).and_then(|f| f.parent_id) {
            Some(p) => id = p,
            None => return false,
        }
    }
    false
}

/// The changes of `folder` since `since`, asked of the store once per collection. `limit`: at most that many
/// changed items and that many removals (a table whose events are capped anyway); `None`: all of them (a search
/// folder filters rows, so a page could hide rows that would have produced events).
async fn folder_changes<'a>(
    env: &Env,
    folder: i64,
    since: i64,
    cache: &'a mut HashMap<i64, Option<ex_store::Changes>>,
    limit: Option<i64>,
) -> Option<&'a ex_store::Changes> {
    if let std::collections::hash_map::Entry::Vacant(slot) = cache.entry(folder) {
        let ch = match limit {
            Some(n) => env.store().changes_limited(env.account(), folder, since, n).await.ok(),
            None => env.store().changes(env.account(), folder, since).await.ok(),
        };
        slot.insert(ch);
    }
    cache.get(&folder).and_then(Option::as_ref)
}
