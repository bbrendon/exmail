//! Notifications (MS-OXCNOTIF): the store's change events are turned into `RopNotify` responses.
//!
//! The store only says "folder X changed"; the session remembers the mailbox change number it last
//! reported and asks the store what happened since (`changes`, `folder_changes`), so created, modified and
//! deleted objects can be told apart. A small pump task per session records dirty folders and wakes
//! `NotificationWait` requests without holding the session lock.

use crate::env::Env;
use crate::ids::{fid_for_folder_row, mid_for_item_row};
use crate::objects::Obj;
use crate::table::{Source, TableObj};
use crate::pv;
use crate::ropids;
use crate::wire::Writer;
use ex_store::{ChangeCursor, Flags, Store};
use std::collections::{BTreeMap, BTreeSet, HashMap};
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

/// Where the pump continues one folder's change stream after a bounded batch (see `Store::changes_after`).
#[derive(Debug, Clone)]
struct PendingFolder {
    /// The session's change baseline when this folder's stream started (decides created vs modified).
    base: i64,
    /// The next changed item, `None` once that list is exhausted.
    changed: Option<ChangeCursor>,
    /// The next removal, `None` once that list is exhausted.
    removed: Option<ChangeCursor>,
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
    /// Folders whose changes did not fit one batch; the next collection continues from these cursors.
    partial: Mutex<BTreeMap<i64, PendingFolder>>,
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
        self.partial.lock().map(|p| !p.is_empty()).unwrap_or(false)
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

    fn take_partial(&self) -> BTreeMap<i64, PendingFolder> {
        self.partial.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default()
    }

    fn keep_partial(&self, folder: i64, p: PendingFolder) {
        if let Ok(mut m) = self.partial.lock() {
            m.insert(folder, p);
        }
    }

    /// An unfinished folder keeps the session polling (`NotificationWait` reports EventPending) and the next
    /// Execute collects its next batch.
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

    /// Test hook: pretends the store reported a change. `None` is the "everything may have changed" the caller
    /// uses when it drops a notification buffer: an unfinished folder starts over from the caller's baseline.
    pub fn poke(&self, folder: Option<i64>) {
        if folder.is_none()
            && let Ok(mut p) = self.partial.lock()
        {
            p.clear();
        }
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

/// Changed rows one collection reads from one folder before it continues in the next collection. Exchange hands the
/// client a bounded notification queue too (`RpcClientAccess.Handler.NotificationDataQueue`); this side reads the
/// store's changes in bounded batches instead of materialising every row of a mass change.
const MAX_CHANGE_ROWS: i64 = MAX_EVENTS as i64 + 1;

/// The newest `MAX_EVENTS` changed rows of a folder after `cursor`, in change order: the older ones are what a full
/// queue drops. Pages through the listing, keeping a bounded window.
async fn newest_changed(store: &Store, account: i64, folder: i64, mut cursor: ChangeCursor) -> ex_store::Result<ex_store::ChangesPage> {
    let mut keep: std::collections::VecDeque<ex_store::Item> = std::collections::VecDeque::new();
    loop {
        let page = store.changes_after(account, folder, Some(cursor), None, MAX_CHANGE_ROWS).await?;
        let n = page.changed.len() as i64;
        for it in page.changed {
            cursor = ChangeCursor { modseq: it.modseq, id: it.id };
            if keep.len() >= MAX_EVENTS {
                keep.pop_front();
            }
            keep.push_back(it);
        }
        if n < MAX_CHANGE_ROWS {
            return Ok(ex_store::ChangesPage { changed: keep.into(), ..Default::default() });
        }
    }
}

/// The removal counterpart of [`newest_changed`].
async fn newest_removed(store: &Store, account: i64, folder: i64, mut cursor: ChangeCursor) -> ex_store::Result<ex_store::ChangesPage> {
    let mut keep: std::collections::VecDeque<ex_store::Tombstone> = std::collections::VecDeque::new();
    loop {
        let page = store.changes_after(account, folder, None, Some(cursor), MAX_CHANGE_ROWS).await?;
        let n = page.removed.len() as i64;
        for t in page.removed {
            cursor = ChangeCursor { modseq: t.modseq, id: t.item_id };
            if keep.len() >= MAX_EVENTS {
                keep.pop_front();
            }
            keep.push_back(t);
        }
        if n < MAX_CHANGE_ROWS {
            return Ok(ex_store::ChangesPage { removed: keep.into(), ..Default::default() });
        }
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
    let mut partial = shared.take_partial();
    let store = env.store();
    let account = env.account();
    let now = store.modseq(account).await.unwrap_or(since);
    let mut work: BTreeSet<i64> = dirty.iter().flatten().copied().collect();
    work.extend(partial.keys().copied());
    if regs.is_empty() {
        // Nothing is registered: unfinished folders are dropped, as the old code dropped the dirty set.
        return now.max(since);
    }
    if work.is_empty() && !dirty.contains(&None) && searched.is_empty() && transport.is_empty() {
        for (f, p) in partial {
            shared.keep_partial(f, p);
        }
        return now.max(since);
    }
    let mut events = 0usize;

    // Search folders that finished populating. The folder is modified when the criteria are set, when the population starts
    // and when it ends (the lab's order; no counts, which a client would take for the number of hits), and a table that shows
    // the folder changes if messages were found: Outlook shows hits only after that.
    for f in &searched {
        work.remove(f);
        let fid = fid_for_folder_row(*f).to_wire();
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
        let fid = fid_for_folder_row(ev.folder);
        let mid = mid_for_item_row(ev.item);
        for r in regs.iter().filter(|r| wants(r, FNEV_NEW_MAIL) && (matches!(r.scope, Scope::Store) || matches!(r.scope, Scope::Folder(f) if f == ev.folder))) {
            if full(out, events, budget) {
                break;
            }
            events += 1;
            header(out, r.handle, r.logon_id);
            out.u16(0x8000 | FNEV_NEW_MAIL).bytes(&fid.to_wire()).bytes(&mid.to_wire());
            out.u32(ev.flags).u8(1).utf16z(&ev.class);
        }
    }

    // Hierarchy changes.
    let hierarchy = if dirty.contains(&None) { store.folder_changes(account, since).await.ok().map(|(f, _)| f) } else { None };
    if let Some(folders) = &hierarchy {
        for f in folders.iter().filter(|f| f.special.is_none()) {
            let parent = f.parent_id.map(fid_for_folder_row);
            let ty = if f.deleted {
                FNEV_OBJECT_DELETED
            } else if f.modseq > since && f.uid_next <= 1 && f.id > 0 && created_since(f, since) {
                FNEV_OBJECT_CREATED
            } else {
                FNEV_OBJECT_MODIFIED
            };
            for r in regs.iter().filter(|r| wants(r, ty) && matches!(r.scope, Scope::Store | Scope::Folder(_))) {
                if let Scope::Folder(only) = r.scope
                    && only != f.id
                    && Some(only) != f.parent_id
                {
                    continue;
                }
                if full(out, events, budget) {
                    break;
                }
                events += 1;
                header(out, r.handle, r.logon_id);
                out.u16(ty);
                out.bytes(&fid_for_folder_row(f.id).to_wire());
                if ty != FNEV_OBJECT_MODIFIED {
                    out.bytes(&parent.unwrap_or(fid_for_folder_row(f.id)).to_wire());
                }
                if ty != FNEV_OBJECT_DELETED {
                    out.u16(0);
                }
            }
        }
    }

    // Item changes of the folders that were reported.
    for folder in work {
        if full(out, events, budget) {
            // Leave the folder (and everything after it) for the next collection, so a folder that was marked in
            // this one is not skipped when the caller advances the baseline.
            if dirty.contains(&Some(folder)) && !partial.contains_key(&folder) {
                partial.insert(
                    folder,
                    PendingFolder { base: since, changed: Some(ChangeCursor::before(since)), removed: Some(ChangeCursor::before(since)) },
                );
            }
            continue;
        }
        // A folder not continued from an earlier collection starts with the whole backlog since `since`, which the
        // queue cannot hold beyond its cap: only the newest entries are left (`NotificationDataQueue.AddNotificationData`).
        let fresh = !partial.contains_key(&folder);
        let mut p = partial.remove(&folder).unwrap_or_else(|| PendingFolder {
            base: since,
            changed: Some(ChangeCursor::before(since)),
            removed: Some(ChangeCursor::before(since)),
        });
        let fid = fid_for_folder_row(folder);
        // Whether a store event for this folder arrived since the last collection: the folder-level events
        // (table changed, counts) belong to that event, exactly one report per event.
        let marked = dirty.contains(&Some(folder));
        // Table registrations only need to know the table changed.
        if marked {
            for r in regs {
                if let Scope::Table { handle, folder: f } = r.scope
                    && f == folder
                    && wants(r, FNEV_TABLE_MODIFIED)
                {
                    events += 1;
                    header(out, handle, r.logon_id);
                    out.u16(FNEV_TABLE_MODIFIED).u16(0x0001);
                }
            }
        }
        let is_inbox = env.folders.role(ex_store::FolderRole::Inbox) == Some(folder);
        // No registration can hear about a message of this folder: its change rows are of no interest.
        let item_scope = regs.iter().any(|r| match r.scope {
            Scope::Store => true,
            Scope::Folder(f) => f == folder,
            Scope::Message(f, _) => f == folder,
            _ => false,
        });
        if !item_scope {
            p.changed = None;
            p.removed = None;
        } else {
            if let Some(cursor) = p.changed {
                // One page per collection: a mass change is reported over as many collections as it takes, every row
                // exactly once (the cursor is the last row written to the response).
                let mut stopped = false;
                if !full(out, events, budget)
                    && let Ok(page) = if fresh { newest_changed(store, account, folder, cursor).await } else { store.changes_after(account, folder, Some(cursor), None, MAX_CHANGE_ROWS).await }
                {
                    for it in &page.changed {
                        if full(out, events, budget) {
                            stopped = true;
                            break;
                        }
                        let created = it.created_modseq > p.base;
                        let mid = mid_for_item_row(it.id);
                        let ty = if created { FNEV_OBJECT_CREATED } else { FNEV_OBJECT_MODIFIED };
                        for r in regs.iter().filter(|r| match r.scope {
                            Scope::Store => true,
                            Scope::Folder(f) => f == folder,
                            Scope::Message(f, m) => f == folder && m == it.id,
                            Scope::Table { .. } | Scope::Rows => false,
                        }) {
                            if full(out, events, budget) {
                                break;
                            }
                            if wants(r, ty) {
                                events += 1;
                                header(out, r.handle, r.logon_id);
                                out.u16(0x8000 | ty).bytes(&fid.to_wire()).bytes(&mid.to_wire()).u16(0);
                            }
                            if created && is_inbox && wants(r, FNEV_NEW_MAIL) && !it.flags.contains(Flags::SEEN) && !it.flags.contains(Flags::DRAFT) {
                                events += 1;
                                header(out, r.handle, r.logon_id);
                                out.u16(0x8000 | FNEV_NEW_MAIL).bytes(&fid.to_wire()).bytes(&mid.to_wire());
                                out.u32(0).u8(1).utf16z(&it.item_class);
                            }
                        }
                        p.changed = Some(ChangeCursor { modseq: it.modseq, id: it.id });
                    }
                    // A short page is the end of the changed items; a full one may have more behind it.
                    if !stopped && (fresh || (page.changed.len() as i64) < MAX_CHANGE_ROWS) {
                        p.changed = None;
                    }
                } else {
                    p.changed = None;
                }
            }
            // Removals follow the changed items in the same collection once that list is exhausted.
            if p.changed.is_none()
                && let Some(cursor) = p.removed
            {
                let mut stopped = false;
                if !full(out, events, budget)
                    && let Ok(page) = if fresh { newest_removed(store, account, folder, cursor).await } else { store.changes_after(account, folder, None, Some(cursor), MAX_CHANGE_ROWS).await }
                {
                    for tomb in &page.removed {
                        if full(out, events, budget) {
                            stopped = true;
                            break;
                        }
                        let mid = mid_for_item_row(tomb.item_id);
                        for r in regs.iter().filter(|r| matches!(r.scope, Scope::Store) || matches!(r.scope, Scope::Folder(f) if f == folder) || matches!(r.scope, Scope::Message(f, m) if f == folder && m == tomb.item_id)) {
                            if full(out, events, budget) {
                                break;
                            }
                            if wants(r, FNEV_OBJECT_DELETED) {
                                events += 1;
                                header(out, r.handle, r.logon_id);
                                out.u16(0x8000 | FNEV_OBJECT_DELETED).bytes(&fid.to_wire()).bytes(&mid.to_wire());
                            }
                        }
                        p.removed = Some(ChangeCursor { modseq: tomb.modseq, id: tomb.item_id });
                    }
                    if !stopped && (fresh || (page.removed.len() as i64) < MAX_CHANGE_ROWS) {
                        p.removed = None;
                    }
                } else {
                    p.removed = None;
                }
            }
        }
        // The folder itself: counts changed (with the change that marked it, as before).
        // A search folder holds no messages itself, so the store would count none.
        if marked && env.folders.search(folder).is_some() {
            for r in regs.iter().filter(|r| wants(r, FNEV_OBJECT_MODIFIED) && (matches!(r.scope, Scope::Store) || matches!(r.scope, Scope::Folder(f) if f == folder))) {
                if full(out, events, budget) {
                    break;
                }
                events += 1;
                header(out, r.handle, r.logon_id);
                out.u16(FNEV_OBJECT_MODIFIED).bytes(&fid.to_wire()).u16(0);
            }
        } else if marked && let Ok(c) = store.folder_counts(account, folder).await {
            for r in regs.iter().filter(|r| matches!(r.scope, Scope::Store) || matches!(r.scope, Scope::Folder(f) if f == folder)) {
                if full(out, events, budget) {
                    break;
                }
                if wants(r, FNEV_OBJECT_MODIFIED) {
                    events += 1;
                    header(out, r.handle, r.logon_id);
                    out.u16(FNEV_OBJECT_MODIFIED | 0x1000 | 0x2000).bytes(&fid.to_wire()).u16(0);
                    out.u32(c.total.clamp(0, i64::from(u32::MAX)) as u32).u32(c.unread.clamp(0, i64::from(u32::MAX)) as u32);
                }
            }
        }
        if p.changed.is_some() || p.removed.is_some() {
            partial.insert(folder, p);
        }
    }
    // Unfinished folders continue with the next collection and keep the session polling.
    let unfinished = !partial.is_empty();
    for (f, p) in partial {
        shared.keep_partial(f, p);
    }
    if unfinished {
        shared.still_pending();
    }
    // Tables: their row changes (Exchange MapiViewMessage / MapiViewFolder.OnNotification).
    let mut changes: HashMap<i64, Option<ex_store::Changes>> = HashMap::new();
    for r in regs.iter().filter(|r| r.scope == Scope::Rows) {
        if full(out, events, budget) {
            break;
        }
        if let Some(Obj::Table(t)) = objects.get_mut(&r.handle) {
            table_rows(env, t, r, &dirty, hierarchy.as_deref(), since, &mut changes, budget, out, &mut events).await;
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
            for f in hierarchy.unwrap_or_default().iter().filter(|f| f.special.is_none() && in_scope(f.id, f.parent_id)) {
                let ev = if f.deleted {
                    TABLE_ROW_DELETED
                } else if created_since(f, since) {
                    TABLE_ROW_ADDED
                } else {
                    TABLE_ROW_MODIFIED
                };
                evs.push((ev, f.id, None));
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
            if !dirty.contains(&Some(folder)) {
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
    // The ids of a row: (fid, mid) of a message row, (fid, 0) of a folder row.
    let ids = |key: i64, folder: Option<i64>| match folder {
        Some(f) => (fid_for_folder_row(f).to_wire(), mid_for_item_row(key).to_wire()),
        None => (fid_for_folder_row(key).to_wire(), [0u8; 8]),
    };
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
        let (fid, mid) = ids(key, folder);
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
            Some((k, f)) => ids(k, if is_hierarchy { None } else { f }),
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

/// A folder is "new" when its row was written after the baseline and nothing but its creation can have
/// produced that change number; without a created-at column this is approximated by the uid counter.
fn created_since(f: &ex_store::Folder, since: i64) -> bool {
    f.modseq > since && f.uid_next <= 1
}
