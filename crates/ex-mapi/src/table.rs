//! The table engine (MS-OXCTABL): hierarchy, contents and attachment tables over store data.
//!
//! A table is materialised when first used and again whenever the mailbox has changed since (the cursor
//! follows its row by key). Sorting and restrictions work on values computed up front for the properties
//! they mention, so comparisons themselves are synchronous.

use crate::env::Env;
use crate::mimeview::Att;
use crate::props::{Cell, PropTag, PropValue, Style, ec, pt, write_row};
use crate::pv::{self, PropMap};
use crate::restrict::{MapSource, Restriction, compare_values};
use crate::view::{self, FolderView, ItemView};
use crate::wire::Writer;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// Most rows a table holds; larger folders are cut (the newest rows are kept by the store order).
pub const MAX_ROWS: usize = 500_000;
// Tests: counters of the paths a table took. They are per thread (a test runs on one thread), so what a test reads does
// not depend on which other tests share its process.
#[cfg(test)]
thread_local! {
    /// Tables brought up to date from the folder's changes instead of loaded again (the tests check the path is taken).
    pub(crate) static PATCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many times a lazy table was patched from the folder's changes.
    pub(crate) static LAZY_PATCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many times a table was loaded lazily.
    pub(crate) static LAZY_LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// Rows of a lazily loaded table read from the store in one statement.
const LAZY_CHUNK: usize = 500;
/// Rows a QueryRows reads from the store at a time on a lazily loaded table (it stops when its byte budget is full).
const LAZY_QUERY_STEP: usize = 100;
// Tests: tables created while this is set (on this thread) are always fully loaded, to compare them with lazy ones.
#[cfg(test)]
thread_local! {
    pub(crate) static FORCE_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Most bookmarks a client may hold on one table.
pub const MAX_BOOKMARKS: usize = 1024;

/// What a bookmark on the position after the last row remembers.
const BOOKMARK_PAST_END: i64 = i64::MIN;

pub const BOOKMARK_BEGINNING: u8 = 0;
pub const BOOKMARK_CURRENT: u8 = 1;
pub const BOOKMARK_END: u8 = 2;

/// `ecInvalidBookmark`.
pub const EC_INVALID_BOOKMARK: u32 = 0x8004_0405;
/// `ecTooComplex`.
pub const EC_TOO_COMPLEX: u32 = 0x8004_0117;
/// `ecInvalidCollapseState`, `ecNotVisible`, `ecNotExpanded`, `ecNotCollapsed`.
pub const EC_INVALID_COLLAPSE_STATE: u32 = 0x0000_045E;
pub const EC_NOT_VISIBLE: u32 = 0x0000_04F6;
pub const EC_NOT_EXPANDED: u32 = 0x0000_04F7;
pub const EC_NOT_COLLAPSED: u32 = 0x0000_04F8;
/// `ecLeaf`: the view has no header rows.
pub const EC_LEAF: u32 = 0x0000_04F9;
/// `ecNotSupported`.
pub const EC_NOT_SUPPORTED: u32 = ec::NOT_SUPPORTED;
/// `ecTableEmpty` is not used: an empty table returns zero rows.
pub const EC_NOT_FOUND: u32 = ec::NOT_FOUND;

#[derive(Debug, Clone)]
pub enum Source {
    Hierarchy { folder: i64, deep: bool },
    Contents { folder: i64, associated: bool },
    /// Attachments snapshot of a message: `(attach num, attachment, client-set extra props)`.
    Attachments(Vec<(u32, Att, PropMap)>),
    /// A snapshot of a folder's permissions (MS-OXCPERM).
    Permissions(Vec<PermRow>),
    /// A snapshot of a folder's rules (MS-OXORULE), in evaluation order.
    Rules(Vec<ex_store::RuleRow>),
    /// Nothing to list.
    Empty,
}

/// One row of a permissions table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermRow {
    pub member_id: i64,
    pub name: String,
    pub entry_id: Vec<u8>,
    pub rights: u32,
}

/// PidTagMemberId, PidTagMemberName, PidTagMemberRights.
pub const MEMBER_ID: u16 = 0x6671;
pub const MEMBER_NAME: u16 = 0x6672;
pub const MEMBER_RIGHTS: u16 = 0x6673;

fn perm_prop(p: &PermRow, tag: PropTag) -> Option<PropValue> {
    let v = match tag.id() {
        MEMBER_ID => PropValue::I64(p.member_id),
        MEMBER_NAME => PropValue::Unicode(p.name.clone()),
        MEMBER_RIGHTS => PropValue::I32(p.rights as i32),
        0x0FFF => PropValue::Binary(p.entry_id.clone()),
        _ => return None,
    };
    (v.ptype() == tag.ptype() || tag.ptype() == pt::UNSPECIFIED).then_some(v)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortKey {
    pub tag: PropTag,
    pub descending: bool,
}

/// A category header sort override (SortOrderFlags CategoryMaximum/CategoryMinimum following a category key).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeaderOverride {
    pub tag: PropTag,
    pub ascending: bool,
    pub maximum: bool,
}

/// How a sort table call categorizes the view (RopSortTable cCategories/cExpanded).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CategorySpec {
    pub count: usize,
    pub expanded: usize,
    pub overrides: Vec<Option<HeaderOverride>>,
}

/// Which headers are collapsed or hidden.
#[derive(Debug, Clone)]
struct CollapseState {
    initially_expanded: usize,
    visible: Vec<HashSet<i64>>,
    collapsed: Vec<HashSet<i64>>,
}

impl CollapseState {
    fn new(levels: usize, initially_expanded: usize) -> Self {
        Self { initially_expanded, visible: vec![HashSet::new(); levels], collapsed: vec![HashSet::new(); levels] }
    }

    fn visible_by_default(&self, level: usize) -> bool {
        level <= self.initially_expanded
    }

    fn expanded_by_default(&self, level: usize) -> bool {
        level < self.initially_expanded
    }

    fn is_expanded(&self, level: usize, id: i64) -> bool {
        let d = self.expanded_by_default(level);
        if self.collapsed[level].contains(&id) { !d } else { d }
    }

    fn is_visible(&self, level: usize, id: i64) -> bool {
        if level == 0 {
            return true;
        }
        let d = self.visible_by_default(level);
        if self.visible[level].contains(&id) { !d } else { d }
    }

    fn set_expanded(&mut self, level: usize, id: i64, expanded: bool) {
        let d = self.expanded_by_default(level);
        if if d { !expanded } else { expanded } {
            self.collapsed[level].insert(id);
        } else {
            self.collapsed[level].remove(&id);
        }
    }

    fn set_visible(&mut self, level: usize, id: i64, visible: bool) {
        if level == 0 {
            return;
        }
        let d = self.visible_by_default(level);
        if if d { !visible } else { visible } {
            self.visible[level].insert(id);
        } else {
            self.visible[level].remove(&id);
        }
    }

    /// The wire form inside a collapse state blob (same layout as the reference server's).
    fn serialize(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.collapsed.len() as i32).to_le_bytes());
        out.extend_from_slice(&(self.initially_expanded as i32).to_le_bytes());
        let mut sets: Vec<&HashSet<i64>> = self.visible.iter().skip(1).collect();
        sets.extend(self.collapsed.iter());
        for set in sets {
            let mut ids: Vec<i64> = set.iter().copied().collect();
            ids.sort_unstable();
            out.extend_from_slice(&(ids.len() as i32).to_le_bytes());
            for id in ids {
                out.extend_from_slice(&id.to_le_bytes());
            }
        }
    }

    /// Parses what `serialize` wrote; returns the bytes used.
    fn deserialize(&mut self, buf: &[u8]) -> Result<usize, u32> {
        let levels = self.collapsed.len();
        let int = |at: usize| -> Result<i32, u32> { buf.get(at..at + 4).map(|b| i32::from_le_bytes(b.try_into().unwrap_or([0; 4]))).ok_or(EC_INVALID_COLLAPSE_STATE) };
        if int(0)? as usize != levels || int(4)? as usize != self.initially_expanded {
            return Err(EC_INVALID_COLLAPSE_STATE);
        }
        let mut at = 8;
        let mut sets: Vec<HashSet<i64>> = Vec::with_capacity(levels * 2);
        for _ in 0..(levels.saturating_sub(1) + levels) {
            let n = int(at)?;
            at += 4;
            if !(0..268_435_455).contains(&n) || buf.len().saturating_sub(at) < n as usize * 8 {
                return Err(EC_INVALID_COLLAPSE_STATE);
            }
            let mut set = HashSet::new();
            for _ in 0..n {
                set.insert(i64::from_le_bytes(buf[at..at + 8].try_into().unwrap_or([0; 8])));
                at += 8;
            }
            sets.push(set);
        }
        let mut it = sets.into_iter();
        let mut visible = vec![HashSet::new()];
        visible.extend(it.by_ref().take(levels.saturating_sub(1)));
        self.visible = visible;
        self.collapsed = it.collect();
        Ok(at)
    }
}

/// The categorization of a view.
#[derive(Debug, Clone)]
struct Categories {
    spec: CategorySpec,
    state: CollapseState,
}

/// A category header row.
struct Header {
    /// The folder id of the view.
    fid: i64,
    level: usize,
    /// The category values from level 0 to this level.
    values: Vec<Option<PropValue>>,
    count: i32,
    unread: i32,
    id: i64,
    /// The columns the categories are made of (the first sort keys).
    tags: Vec<PropTag>,
    expanded: bool,
}

/// Magic of a collapse state blob.
const COLLAPSE_STATE_MAGIC: i32 = 173_302_083;

enum RowData {
    Folder(Box<FolderView>),
    Item(Box<ItemView>),
    Attach(u32, Att, PropMap),
    Perm(PermRow),
    Rule(Box<ex_store::RuleRow>),
    Header(Header),
    /// A message row of a lazily loaded table that is not in memory: only its id (the row key) is known.
    Pending,
}

struct Row {
    key: i64,
    /// Extra column: depth in a deep hierarchy table.
    depth: i32,
    data: RowData,
    /// Values computed for sorting and restricting (by tag).
    cache: Vec<(PropTag, Option<PropValue>)>,
}

pub struct TableObj {
    pub source: Source,
    pub columns: Vec<PropTag>,
    /// RopSetColumns ran: a table has no columns before (`QueryRows` is `ecNotInitialized`).
    pub columns_set: bool,
    pub sort: Vec<SortKey>,
    pub restriction: Option<Restriction>,
    /// Categorized view (SortTable with categories).
    categories: Option<Categories>,
    /// The sort order cannot be evaluated by the store: every read fails (`ecTooComplex`).
    unsortable: bool,
    /// All rows, header rows included; a categorized view shows only some of them.
    rows: Vec<Row>,
    /// Indexes into `rows` of the rows a categorized view shows (None: all).
    shown: Option<Vec<usize>>,
    loaded_modseq: Option<i64>,
    /// The rows are the ids of the folder's messages in the order the store's index gives them (a contents table of
    /// normal messages without restriction, sorted by delivery time or not at all); a row's message is read from the
    /// store when a ROP needs its columns (`load_rows`) and let go of afterwards (`drop_rows`).
    lazy: bool,
    /// The direction of delivery time the rows of a lazily loaded table are in (the store's index order).
    lazy_desc: bool,
    #[cfg(test)]
    force_full: bool,
    /// The rows the client was last told about by notifications (set when the table is first loaded).
    notified: Option<HashSet<i64>>,
    pub cursor: usize,
    bookmarks: HashMap<u32, i64>,
    next_bookmark: u32,
}

/// What a row query returned.
pub struct QueryResult {
    pub origin: u8,
    pub rows: Vec<Vec<u8>>,
}

impl TableObj {
    pub fn new(source: Source) -> Self {
        let columns = default_columns(&source);
        Self { source, columns, columns_set: false, sort: Vec::new(), restriction: None, categories: None, unsortable: false, rows: Vec::new(), shown: None, loaded_modseq: None, lazy: false, lazy_desc: true, #[cfg(test)] force_full: FORCE_FULL.with(|f| f.get()), notified: None, cursor: 0, bookmarks: HashMap::new(), next_bookmark: 1 }
    }

    pub fn is_attachments(&self) -> bool {
        matches!(self.source, Source::Attachments(_))
    }

    /// The folder whose changes affect this table.
    pub fn folder(&self) -> Option<i64> {
        match self.source {
            Source::Hierarchy { folder, .. } | Source::Contents { folder, .. } => Some(folder),
            _ => None,
        }
    }

    pub fn reset(&mut self) {
        self.columns = default_columns(&self.source);
        self.columns_set = false;
        self.sort.clear();
        self.restriction = None;
        self.categories = None;
        self.unsortable = false;
        self.shown = None;
        self.bookmarks.clear();
        self.cursor = 0;
        self.loaded_modseq = None;
        self.lazy = false;
    }

    /// All columns the table can report (RopQueryColumnsAll).
    pub fn all_columns(&self) -> Vec<PropTag> {
        default_columns(&self.source)
    }

    pub async fn len(&mut self, env: &Env) -> usize {
        self.refresh(env).await;
        self.count()
    }

    /// Rows a client sees (header rows of a categorized view included, hidden rows not).
    fn count(&self) -> usize {
        self.shown.as_ref().map_or(self.rows.len(), Vec::len)
    }

    /// The index into `rows` of the `i`th visible row.
    fn ix(&self, i: usize) -> usize {
        self.shown.as_ref().map_or(i, |s| s[i])
    }

    /// The key of the row under the cursor.
    fn cursor_key(&self) -> Option<i64> {
        (self.cursor < self.count()).then(|| self.rows[self.ix(self.cursor)].key)
    }

    /// Where the row with `key` is in the visible rows.
    fn position_of(&self, key: i64) -> Option<usize> {
        (0..self.count()).find(|i| self.rows[self.ix(*i)].key == key)
    }

    /// The read ROPs fail while the sort order is one the store cannot evaluate.
    pub fn check_readable(&self) -> Result<(), u32> {
        if self.unsortable { Err(EC_TOO_COMPLEX) } else { Ok(()) }
    }

    /// (Re)materialises the table when it has not been loaded or the mailbox changed since.
    pub async fn refresh(&mut self, env: &Env) {
        let modseq = env.store().modseq(env.account()).await.ok();
        if self.loaded_modseq.is_some() && (modseq == self.loaded_modseq || matches!(self.source, Source::Attachments(_) | Source::Permissions(_) | Source::Rules(_) | Source::Empty)) {
            return;
        }
        // A change elsewhere in the mailbox leaves the rows of an ordinary folder as they are: only its own messages (an
        // index probe) decide whether the table is loaded again. Delegates and public folders keep reloading (their
        // rights and read state are not message changes).
        if let (Some(loaded), Some(now), Source::Contents { folder, .. }) = (self.loaded_modseq, modseq, &self.source)
            && loaded >= 0
            && env.access.full
            && !env.public
            && env.folders.search(*folder).is_none()
            && matches!(env.store().folder_touched_since(env.account(), *folder, loaded).await, Ok(false))
        {
            self.loaded_modseq = Some(now);
            return;
        }
        let anchor = self.cursor_key();
        // The few messages that changed since the table was loaded are put in place; a larger change reloads it.
        if self.patch(env).await {
            self.cursor = match anchor {
                Some(k) => self.position_of(k).unwrap_or(self.cursor.min(self.count())),
                None => 0,
            };
            return;
        }
        self.load(env).await;
        self.loaded_modseq = modseq.or(Some(-1));
        self.apply(env).await;
        self.cursor = match anchor {
            Some(k) => self.position_of(k).unwrap_or(self.cursor.min(self.count())),
            None => 0,
        };
        if self.notified.is_none() {
            self.notified = Some(self.visible_keys());
        }
    }

    /// Brings a loaded contents table of normal messages up to date from the folder's changes since it was loaded
    /// (`Store::changes_limited`): the rows of changed and removed messages leave, the changed ones that still belong
    /// (restriction) come back at their place in the sort order. `false`: not applicable (another kind of table, a
    /// categorized view, too many changes), nothing was touched and the table has to be loaded again.
    async fn patch(&mut self, env: &Env) -> bool {
        const MAX_PATCH: i64 = 200;
        let (Some(loaded), Source::Contents { folder, associated: false }) = (self.loaded_modseq, &self.source) else { return false };
        let folder = *folder;
        if self.lazy {
            return self.patch_lazy(env, folder, loaded).await;
        }
        if loaded < 0 || self.categories.is_some() || self.unsortable || !env.access.full || env.public || env.folders.search(folder).is_some() {
            return false;
        }
        let Ok(ch) = env.store().changes_limited(env.account(), folder, loaded, MAX_PATCH).await else { return false };
        if ch.changed.len() as i64 >= MAX_PATCH || ch.removed.len() as i64 >= MAX_PATCH {
            return false;
        }
        let mut fresh: Vec<Row> = Vec::with_capacity(ch.changed.len());
        for it in ch.changed {
            let ov = env.store().item_overlay(env.account(), it.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
            fresh.push(Row { key: it.id, depth: 0, data: RowData::Item(Box::new(ItemView::new(it, ov))), cache: Vec::new() });
        }
        let gone: HashSet<i64> = ch.removed.iter().map(|t| t.item_id).chain(fresh.iter().map(|r| r.key)).collect();
        // A removal in the changes can be a message that moved away and back: it is a changed one then, still listed.
        let mut keep_fresh = Vec::with_capacity(fresh.len());
        if let Some(r) = self.restriction.clone() {
            let mut tags: Vec<PropTag> = Vec::new();
            r.tags(&mut tags);
            for mut row in fresh {
                let mut vals: Vec<(PropTag, PropValue)> = Vec::with_capacity(tags.len());
                for t in &tags {
                    if let Some(v) = row_value(env, &mut row, *t).await {
                        vals.push((*t, v));
                    }
                }
                if r.matches(&MapSource(&vals)) {
                    keep_fresh.push(row);
                }
            }
        } else {
            keep_fresh = fresh;
        }
        let default_order = [SortKey { tag: crate::ptags::MESSAGE_DELIVERY_TIME, descending: true }];
        let sort: Vec<SortKey> = if self.sort.is_empty() { default_order.to_vec() } else { self.sort.clone() };
        let id_descending = sort[0].descending;
        let mut rows = std::mem::take(&mut self.rows);
        rows.retain(|r| !gone.contains(&r.key));
        // Where each new row goes: the sort keys of the new row against those of the rows already there.
        let mut new_keys: Vec<Vec<Option<PropValue>>> = Vec::with_capacity(keep_fresh.len());
        for row in &mut keep_fresh {
            let mut v = Vec::with_capacity(sort.len());
            for k in &sort {
                v.push(row_value(env, row, k.tag).await);
            }
            new_keys.push(v);
        }
        let mut order: Vec<usize> = (0..keep_fresh.len()).collect();
        let cmp_keys = |a: &[Option<PropValue>], ak: i64, b: &[Option<PropValue>], bk: i64| -> Ordering {
            for (n, k) in sort.iter().enumerate() {
                let ord = cmp_opt(a[n].as_ref(), b[n].as_ref());
                let ord = if k.descending { ord.reverse() } else { ord };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            let ord = ak.cmp(&bk);
            if id_descending { ord.reverse() } else { ord }
        };
        order.sort_by(|&x, &y| cmp_keys(&new_keys[x], keep_fresh[x].key, &new_keys[y], keep_fresh[y].key));
        let mut slots: Vec<Option<Row>> = keep_fresh.into_iter().map(Some).collect();
        for i in order {
            let mut row = slots[i].take().expect("each new row once");
            let (mut lo, mut hi) = (0usize, rows.len());
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let mut mv = Vec::with_capacity(sort.len());
                for k in &sort {
                    mv.push(row_value(env, &mut rows[mid], k.tag).await);
                }
                if cmp_keys(&mv, rows[mid].key, &new_keys[i], row.key) == Ordering::Less {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            row.cache.clear();
            rows.insert(lo, row);
        }
        self.rows = rows;
        self.shown = None;
        self.loaded_modseq = Some(ch.modseq);
        #[cfg(test)]
        PATCHED.with(|c| c.set(c.get() + 1));
        true
    }

    /// [`TableObj::patch`] for a lazily loaded table: its rows are message ids in the store's index order, so a change of
    /// the folder only adds ids, removes ids or moves an id (a message delivered again): the ids of the changed messages
    /// leave the list and those that are still listed go back at the place the index gives them (`listed_ranks_by_received`:
    /// the number of listed messages before each). No message is read; a message's columns are read when a ROP asks.
    async fn patch_lazy(&mut self, env: &Env, folder: i64, loaded: i64) -> bool {
        // Each moved id costs an index range count: past a few, reading the id list again is cheaper.
        const MAX_LAZY_PATCH: i64 = 16;
        if loaded < 0 {
            return false;
        }
        let Ok(ch) = env.store().changes_limited(env.account(), folder, loaded, MAX_LAZY_PATCH + 1).await else { return false };
        if ch.changed.len() as i64 > MAX_LAZY_PATCH || ch.removed.len() as i64 > MAX_LAZY_PATCH {
            return false;
        }
        let changed: Vec<i64> = ch.changed.iter().map(|i| i.id).collect();
        let Ok(ranks) = env.store().listed_ranks_by_received(env.account(), folder, self.lazy_desc, &changed).await else { return false };
        // The ranks are those of the mailbox as the changes were read: another change in between sends the table to a reload.
        if env.store().modseq(env.account()).await.ok() != Some(ch.modseq) {
            return false;
        }
        let gone: HashSet<i64> = ch.removed.iter().map(|t| t.item_id).chain(changed.iter().copied()).collect();
        self.rows.retain(|r| !gone.contains(&r.key));
        // Lowest rank first: when an id goes in at its rank, every message before it is in the list already.
        let mut back: Vec<(i64, i64)> = changed.iter().filter_map(|id| ranks.get(id).map(|r| (*r, *id))).collect();
        back.sort_unstable();
        for (rank, key) in back {
            let at = usize::try_from(rank).unwrap_or(usize::MAX).min(self.rows.len());
            self.rows.insert(at, Row { key, depth: 0, data: RowData::Pending, cache: Vec::new() });
        }
        self.shown = None;
        self.loaded_modseq = Some(ch.modseq);
        #[cfg(test)]
        LAZY_PATCHED.with(|c| c.set(c.get() + 1));
        true
    }

    // ---- notifications ----------------------------------------------------------------------------------------

    /// A categorized view (Exchange reports most changes of one as `TableChanged`).
    pub fn is_categorized(&self) -> bool {
        self.categories.is_some()
    }

    /// The keys of the rows a client sees.
    pub fn visible_keys(&self) -> HashSet<i64> {
        (0..self.count()).map(|i| self.rows[self.ix(i)].key).collect()
    }

    /// The rows the client was last told about; the table remembers the current ones from now on.
    pub fn take_notified(&mut self) -> HashSet<i64> {
        let old = self.notified.take().unwrap_or_default();
        self.notified = Some(self.visible_keys());
        old
    }

    /// The row with `key` as a table notification carries it (Exchange `MapiViewTableBase.GetTableNotificationInfo`):
    /// the row before it (key and, for a message, its folder) and the row in the table's columns. `None`: the row
    /// is not in the view.
    pub async fn notification_row(&mut self, env: &Env, key: i64) -> Option<(Option<(i64, Option<i64>)>, Vec<u8>)> {
        let pos = self.position_of(key)?;
        let prev = pos.checked_sub(1).map(|p| {
            let row = &self.rows[self.ix(p)];
            let folder = match &row.data {
                RowData::Item(iv) => Some(iv.item.folder_id),
                // A row of a lazily loaded table that is not in memory is a message of the table's folder.
                RowData::Pending => self.folder(),
                _ => None,
            };
            (row.key, folder)
        });
        let cols = self.columns.clone();
        self.load_rows(env, pos, pos + 1).await;
        let cells = self.cells(env, pos, &cols).await;
        self.drop_rows(pos, pos + 1);
        let mut w = Writer::new();
        write_row(&mut w, &cols, &cells, Style::Rop);
        Some((prev, w.into_vec()))
    }

    /// The folder a message row lives in (a search folder's rows live in the folders it searches).
    pub fn row_folder(&self, key: i64) -> Option<i64> {
        self.rows.iter().find(|r| r.key == key).and_then(|r| match &r.data {
            RowData::Item(iv) => Some(iv.item.folder_id),
            RowData::Pending => self.folder(),
            _ => None,
        })
    }

    /// Whether the table can be a list of ids read from the store's index, and in which direction of delivery time.
    /// Exactly the tables whose order the index gives (`Store::items_page_by_received`): normal messages of an ordinary
    /// folder, all of them (the user may see every message), no restriction, no categories, ordered by delivery time
    /// (the order of a table nobody sorted).
    fn lazy_order(&self, env: &Env) -> Option<bool> {
        #[cfg(test)]
        if self.force_full {
            return None;
        }
        let Source::Contents { folder, associated: false } = &self.source else { return None };
        if env.folders.search(*folder).is_some() || !env.access.full || env.public || self.restriction.is_some() || self.categories.is_some() || self.unsortable {
            return None;
        }
        match self.sort.as_slice() {
            [] => Some(true),
            [k] if k.tag == crate::ptags::MESSAGE_DELIVERY_TIME => Some(k.descending),
            _ => None,
        }
    }

    /// Reads the messages of the rows `from..to` (positions in the visible rows) of a lazily loaded table.
    async fn load_rows(&mut self, env: &Env, from: usize, to: usize) {
        let Source::Contents { folder, .. } = self.source else { return };
        if !self.lazy {
            return;
        }
        let need: Vec<usize> = (from..to.min(self.count())).map(|i| self.ix(i)).filter(|&r| matches!(self.rows[r].data, RowData::Pending)).collect();
        for chunk in need.chunks(LAZY_CHUNK) {
            let ids: Vec<i64> = chunk.iter().map(|&r| self.rows[r].key).collect();
            let mut items = env.store().listed_items_by_ids(env.account(), folder, &ids).await.unwrap_or_default();
            let mut overlays = env.store().item_overlays_by_ids(env.account(), &ids).await.unwrap_or_default();
            let sizes = env.store().message_sizes(env.account(), &ids).await.unwrap_or_default();
            for &r in chunk {
                let key = self.rows[r].key;
                if let Some(it) = items.remove(&key) {
                    let ov = overlays.remove(&key).map(|b| pv::from_blobs(&b)).unwrap_or_default();
                    let mut v = ItemView::new(it, ov);
                    if let Some(&sz) = sizes.get(&key) {
                        v.set_msg_size(sz);
                    }
                    self.rows[r].data = RowData::Item(Box::new(v));
                }
            }
        }
    }

    /// Reads the messages of `keys` that the table holds as ids (`load_rows` for scattered rows): one store query
    /// for the items and one for their MAPI overlays, instead of two statements per row. Only a lazily loaded
    /// contents table; a materialised one already has the rows.
    pub async fn prefetch(&mut self, env: &Env, keys: &[i64]) {
        if !self.lazy || keys.is_empty() {
            return;
        }
        let Source::Contents { folder, .. } = &self.source else { return };
        let folder = *folder;
        let want: HashSet<i64> = keys.iter().copied().collect();
        let mut pending: Vec<(usize, i64)> = Vec::new();
        for i in 0..self.count() {
            let r = self.ix(i);
            if matches!(self.rows[r].data, RowData::Pending) && want.contains(&self.rows[r].key) {
                pending.push((r, self.rows[r].key));
            }
        }
        if pending.is_empty() {
            return;
        }
        let ids: Vec<i64> = pending.iter().map(|(_, key)| *key).collect();
        let mut items = env.store().listed_items_by_ids(env.account(), folder, &ids).await.unwrap_or_default();
        let mut overlays = env.store().item_overlays_by_ids(env.account(), &ids).await.unwrap_or_default();
        let sizes = env.store().message_sizes(env.account(), &ids).await.unwrap_or_default();
        for (r, key) in pending {
            let Some(it) = items.remove(&key) else { continue };
            let ov = overlays.remove(&key).map(|b| pv::from_blobs(&b)).unwrap_or_default();
            let mut v = ItemView::new(it, ov);
            if let Some(&sz) = sizes.get(&key) {
                v.set_msg_size(sz);
            }
            self.rows[r].data = RowData::Item(Box::new(v));
        }
    }

    /// Lets go of the messages of the rows `from..to` of a lazily loaded table (a row keeps only its id).
    fn drop_rows(&mut self, from: usize, to: usize) {
        if !self.lazy {
            return;
        }
        for i in from..to.min(self.count()) {
            let r = self.ix(i);
            if matches!(self.rows[r].data, RowData::Item(_)) {
                self.rows[r].data = RowData::Pending;
            }
        }
    }

    async fn load(&mut self, env: &Env) {
        self.lazy = false;
        if let (Some(desc), Source::Contents { folder, .. }) = (self.lazy_order(env), &self.source)
            && let Ok(ids) = env.store().listed_ids_by_received(env.account(), *folder, desc).await
            && ids.len() <= MAX_ROWS
        {
            self.rows = ids.into_iter().map(|key| Row { key, depth: 0, data: RowData::Pending, cache: Vec::new() }).collect();
            self.lazy = true;
            self.lazy_desc = desc;
            #[cfg(test)]
            LAZY_LOADS.with(|c| c.set(c.get() + 1));
            return;
        }
        let mut rows: Vec<Row> = Vec::new();
        match &self.source {
            Source::Empty => {}
            Source::Rules(list) => {
                for (i, p) in list.iter().enumerate() {
                    rows.push(Row { key: i as i64, depth: 0, data: RowData::Rule(Box::new(p.clone())), cache: Vec::new() });
                }
            }
            Source::Permissions(list) => {
                for (i, p) in list.iter().enumerate() {
                    rows.push(Row { key: i as i64, depth: 0, data: RowData::Perm(p.clone()), cache: Vec::new() });
                }
            }
            Source::Attachments(list) => {
                for (num, att, extra) in list {
                    rows.push(Row { key: i64::from(*num), depth: 0, data: RowData::Attach(*num, att.clone(), extra.clone()), cache: Vec::new() });
                }
            }
            // A search folder lists the messages of its scope that match its restriction (and no associated ones).
            Source::Contents { folder, associated } if env.folders.search(*folder).is_some() => {
                if !*associated {
                    for iv in crate::search::results(env, *folder).await.into_iter().take(MAX_ROWS) {
                        rows.push(Row { key: iv.item.id, depth: 0, data: RowData::Item(Box::new(iv)), cache: Vec::new() });
                    }
                }
            }
            Source::Contents { folder, associated } => match env.store().items_filtered(env.account(), *folder, Some(*associated)).await {
                Ok(items) => {
                    let mut overlays = env.store().folder_item_overlays(env.account(), *folder).await.unwrap_or_default();
                    let creators = if env.access.full { Default::default() } else { env.store().folder_item_creators(env.account(), *folder).await.unwrap_or_default() };
                    let read_by_user = if env.public { env.store().public_read_items(env.access.user, *folder).await.ok() } else { None };
                    for mut it in items.into_iter().take(MAX_ROWS) {
                        if let Some(read) = &read_by_user {
                            it.flags = if read.contains(&it.id) { it.flags.with(ex_store::Flags::SEEN) } else { it.flags.without(ex_store::Flags::SEEN) };
                        }
                        let ov = overlays.remove(&it.id).map(|b| pv::from_blobs(&b)).unwrap_or_default();
                        // The contents table lists the messages the user has ViewItem on.
                        let creator = !env.access.full && creators.get(&it.id) == Some(&env.access.user);
                        if !env.message_allows(*folder, creator, crate::rights::sd::VIEW_ITEM, true) {
                            continue;
                        }
                        rows.push(Row { key: it.id, depth: 0, data: RowData::Item(Box::new(ItemView::new(it, ov))), cache: Vec::new() });
                    }
                }
                Err(e) => tracing::warn!(error = %e, "contents table: folder unavailable"),
            },
            Source::Hierarchy { folder, deep } => {
                // Every folder's overlay in one query: a per-folder lookup made a folder list of thousands of
                // folders thousands of statements.
                let mut overlays = env.store().folder_overlays(env.account()).await.unwrap_or_default();
                let mut stack: Vec<(i64, i32)> = Vec::new();
                let push_children = |parent: i64, depth: i32, stack: &mut Vec<(i64, i32)>| {
                    let mut kids: Vec<i64> = env.folders.children(parent).iter().map(|f| f.id).collect();
                    kids.reverse();
                    stack.extend(kids.into_iter().map(|k| (k, depth)));
                };
                push_children(*folder, 1, &mut stack);
                while let Some((id, depth)) = stack.pop() {
                    let Some(f) = env.folders.get(id) else { continue };
                    if *deep && rows.len() < MAX_ROWS {
                        push_children(id, depth + 1, &mut stack);
                    }
                    // The hierarchy table lists the folders the user has ViewItem on.
                    if !env.folder_allows(id, crate::rights::sd::VIEW_ITEM, true) {
                        continue;
                    }
                    let ov = overlays.remove(&id).map(|b| pv::from_blobs(&b)).unwrap_or_default();
                    rows.push(Row { key: id, depth, data: RowData::Folder(Box::new(FolderView::new(f.clone(), ov))), cache: Vec::new() });
                }
            }
        }
        prime_sizes(env, rows.iter_mut().filter_map(|r| if let RowData::Item(v) = &mut r.data { Some(&mut **v) } else { None })).await;
        self.rows = rows;
    }

    /// Applies the restriction and the sort order to the loaded rows.
    async fn apply(&mut self, env: &Env) {
        // The rows of a lazily loaded table are in order already (the store's index gives it).
        if self.lazy {
            self.shown = None;
            return;
        }
        let mut tags: Vec<PropTag> = Vec::new();
        if let Some(r) = &self.restriction {
            r.tags(&mut tags);
        }
        let restriction = self.restriction.clone();
        if let Some(r) = restriction {
            let mut keep = Vec::with_capacity(self.rows.len());
            let all = std::mem::take(&mut self.rows);
            for mut row in all {
                let mut vals: Vec<(PropTag, PropValue)> = Vec::with_capacity(tags.len());
                for t in &tags {
                    if let Some(v) = row_value(env, &mut row, *t).await {
                        vals.push((*t, v));
                    }
                }
                if r.matches(&MapSource(&vals)) {
                    keep.push(row);
                }
            }
            self.rows = keep;
        }
        self.shown = None;
        // A contents table nobody sorted lists the newest message
        // first (DateReceived descending); ViewTable.SortTable then adds the logical key (the item id) after the
        // sort columns, in the direction of the first column.
        let default_order = [SortKey { tag: crate::ptags::MESSAGE_DELIVERY_TIME, descending: true }];
        let sort: Vec<SortKey> = if !self.sort.is_empty() {
            self.sort.clone()
        } else if matches!(self.source, Source::Contents { .. }) {
            default_order.to_vec()
        } else {
            Vec::new()
        };
        if !sort.is_empty() {
            let id_descending = sort[0].descending;
            for i in 0..self.rows.len() {
                let mut cache = Vec::with_capacity(sort.len());
                for k in &sort {
                    let v = row_value(env, &mut self.rows[i], k.tag).await;
                    cache.push((k.tag, v));
                }
                self.rows[i].cache = cache;
            }
            self.rows.sort_by(|a, b| {
                for (n, k) in sort.iter().enumerate() {
                    let ord = cmp_opt(a.cache[n].1.as_ref(), b.cache[n].1.as_ref());
                    let ord = if k.descending { ord.reverse() } else { ord };
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                let ord = a.key.cmp(&b.key);
                if id_descending { ord.reverse() } else { ord }
            });
        }
        if self.categories.is_some() {
            self.categorize(env).await;
        }
        for row in &mut self.rows {
            row.cache.clear();
        }
    }

    // ---- categorized views -------------------------------------------------------------------------------

    /// Puts header rows between the sorted rows.
    async fn categorize(&mut self, env: &Env) {
        let Some(cat) = self.categories.clone() else { return };
        let n = cat.spec.count;
        let mut leaves = std::mem::take(&mut self.rows);
        let mut vals: Vec<Vec<Option<PropValue>>> = Vec::with_capacity(leaves.len());
        let mut overrides: Vec<Vec<Option<PropValue>>> = vec![Vec::new(); n];
        let mut unread: Vec<bool> = Vec::with_capacity(leaves.len());
        for row in &mut leaves {
            let mut v = Vec::with_capacity(n);
            for k in &self.sort[..n] {
                v.push(row_value(env, row, k.tag).await);
            }
            vals.push(v);
            for (level, o) in cat.spec.overrides.iter().enumerate().take(n) {
                if let Some(o) = o {
                    overrides[level].push(row_value(env, row, o.tag).await);
                }
            }
            unread.push(matches!(row_value(env, row, crate::ptags::READ).await, Some(PropValue::Bool(false))));
        }
        let idxs: Vec<usize> = (0..leaves.len()).collect();
        let tree = build_groups(0, &idxs, n, &vals, &cat.spec.overrides, &overrides);
        let mut out: Vec<Row> = Vec::with_capacity(leaves.len() + tree.len());
        let mut slots: Vec<Option<Row>> = leaves.into_iter().map(Some).collect();
        let tags: Vec<PropTag> = self.sort[..n].iter().map(|k| k.tag).collect();
        let fid = self.folder().map_or(0, |f| crate::ids::fid_for_folder_row(f).raw() as i64);
        flatten(fid, &tree, &tags, &unread, &mut slots, &mut out);
        self.rows = out;
        self.compute_shown();
    }

    /// Decides which rows of the categorized view are visible from the collapse state.
    fn compute_shown(&mut self) {
        let Some(cat) = &self.categories else {
            self.shown = None;
            return;
        };
        let n = cat.spec.count;
        let mut shown = Vec::with_capacity(self.rows.len());
        // For the deepest header seen so far: (visible, expanded).
        let mut deepest = (true, true);
        let state = cat.state.clone();
        for (i, row) in self.rows.iter_mut().enumerate() {
            match &mut row.data {
                RowData::Header(h) => {
                    h.expanded = state.is_expanded(h.level, h.id);
                    let visible = state.is_visible(h.level, h.id);
                    if h.level + 1 == n {
                        deepest = (visible, h.expanded);
                    }
                    if visible {
                        shown.push(i);
                    }
                }
                _ => {
                    if deepest.0 && deepest.1 {
                        shown.push(i);
                    }
                }
            }
        }
        self.shown = Some(shown);
    }

    /// Rows below a header: indexes of the headers of deeper levels and the leaves up to the next header at the same
    /// level or above.
    fn descendants(&self, at: usize, level: usize) -> std::ops::Range<usize> {
        let mut end = at + 1;
        while end < self.rows.len() {
            if matches!(&self.rows[end].data, RowData::Header(h) if h.level <= level) {
                break;
            }
            end += 1;
        }
        at + 1..end
    }

    /// RopExpandRow.
    pub async fn expand_row(&mut self, env: &Env, category: i64) -> Result<u32, u32> {
        self.refresh(env).await;
        let Some(cat) = self.categories.as_mut() else { return Err(EC_LEAF) };
        let Some(at) = self.rows.iter().position(|r| matches!(&r.data, RowData::Header(h) if h.id == category)) else { return Err(ec::NOT_FOUND) };
        let RowData::Header(h) = &self.rows[at].data else { return Err(ec::NOT_FOUND) };
        let (level, id, leaf_count) = (h.level, h.id, h.count);
        if !cat.state.is_visible(level, id) {
            return Err(EC_NOT_VISIBLE);
        }
        if cat.state.is_expanded(level, id) {
            return Err(EC_NOT_COLLAPSED);
        }
        cat.state.set_expanded(level, id, true);
        let mut count = 0u32;
        if level + 1 < cat.spec.count {
            let kids: Vec<i64> = self.descendants(at, level).filter_map(|i| match &self.rows[i].data {
                RowData::Header(c) if c.level == level + 1 => Some(c.id),
                _ => None,
            }).collect();
            if let Some(cat) = self.categories.as_mut() {
                for k in kids {
                    cat.state.set_visible(level + 1, k, true);
                    count += 1;
                }
            }
        } else {
            count = leaf_count.max(0) as u32;
        }
        self.compute_shown();
        if let Some(p) = self.position_of(-category) {
            self.cursor = p + 1;
        }
        Ok(count)
    }

    /// RopCollapseRow.
    pub async fn collapse_row(&mut self, env: &Env, category: i64) -> Result<u32, u32> {
        self.refresh(env).await;
        let Some(cat) = self.categories.as_mut() else { return Err(EC_LEAF) };
        let Some(at) = self.rows.iter().position(|r| matches!(&r.data, RowData::Header(h) if h.id == category)) else { return Err(ec::NOT_FOUND) };
        let RowData::Header(h) = &self.rows[at].data else { return Err(ec::NOT_FOUND) };
        let (level, id, leaf_count) = (h.level, h.id, h.count);
        if !cat.state.is_visible(level, id) {
            return Err(EC_NOT_VISIBLE);
        }
        if !cat.state.is_expanded(level, id) {
            return Err(EC_NOT_EXPANDED);
        }
        cat.state.set_expanded(level, id, false);
        let deepest = cat.spec.count - 1;
        let mut count = 0u32;
        if level < deepest {
            let kids: Vec<(usize, i64, i32)> = self.descendants(at, level).filter_map(|i| match &self.rows[i].data {
                RowData::Header(c) => Some((c.level, c.id, c.count)),
                _ => None,
            }).collect();
            if let Some(cat) = self.categories.as_mut() {
                for (l, k, c) in kids {
                    if !cat.state.is_visible(l, k) {
                        continue;
                    }
                    cat.state.set_visible(l, k, false);
                    count += 1;
                    if cat.state.is_expanded(l, k) {
                        cat.state.set_expanded(l, k, false);
                        if l == deepest {
                            count += c.max(0) as u32;
                        }
                    }
                }
            }
        } else {
            count = leaf_count.max(0) as u32;
        }
        self.compute_shown();
        Ok(count)
    }

    fn sort_hash(&self) -> i32 {
        let mut h: u32 = 0x811C_9DC5;
        let mut eat = |b: &[u8]| {
            for x in b {
                h = (h ^ u32::from(*x)).wrapping_mul(0x0100_0193);
            }
        };
        for k in &self.sort {
            eat(&k.tag.0.to_le_bytes());
            eat(&[u8::from(k.descending)]);
        }
        if let Some(c) = &self.categories {
            eat(&(c.spec.count as u32).to_le_bytes());
            eat(&(c.spec.expanded as u32).to_le_bytes());
        }
        h as i32
    }

    /// RopGetCollapseState.
    pub async fn collapse_state(&mut self, env: &Env, row_id: i64, instance: u32) -> Result<Vec<u8>, u32> {
        self.refresh(env).await;
        let Some(cat) = self.categories.clone() else { return Err(ec::NOT_FOUND) };
        let mut at = None;
        if instance == 0 {
            for i in 0..self.rows.len() {
                if row_value(env, &mut self.rows[i], crate::ptags::INST_ID).await == Some(PropValue::I64(row_id)) {
                    at = Some(i);
                    break;
                }
            }
        }
        let key = at.map_or(BOOKMARK_PAST_END, |i| self.rows[i].key);
        let mut out = Vec::new();
        out.extend_from_slice(&COLLAPSE_STATE_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.sort_hash().to_le_bytes());
        cat.state.serialize(&mut out);
        out.extend_from_slice(&key.to_le_bytes());
        Ok(out)
    }

    /// RopSetCollapseState: restores the state and returns a bookmark on the row it was taken at.
    pub async fn set_collapse_state(&mut self, env: &Env, blob: &[u8]) -> Result<u32, u32> {
        self.refresh(env).await;
        let hash = self.sort_hash();
        let Some(cat) = self.categories.as_mut() else { return Err(EC_NOT_SUPPORTED) };
        let int = |at: usize| blob.get(at..at + 4).map(|b| i32::from_le_bytes(b.try_into().unwrap_or([0; 4])));
        if blob.len() < 12 || int(0) != Some(COLLAPSE_STATE_MAGIC) || int(4) != Some(hash) {
            return Err(EC_INVALID_COLLAPSE_STATE);
        }
        let mut state = cat.state.clone();
        let used = state.deserialize(&blob[8..])?;
        cat.state = state;
        let key = blob.get(8 + used..8 + used + 8).map(|b| i64::from_le_bytes(b.try_into().unwrap_or([0; 8])));
        self.compute_shown();
        self.cursor = key.and_then(|k| self.position_of(k)).unwrap_or(0);
        self.create_bookmark(env).await.ok_or(ec::OUT_OF_MEMORY)
    }

    pub async fn set_sort(&mut self, env: &Env, sort: Vec<SortKey>, categories: Option<CategorySpec>) {
        self.refresh(env).await;
        self.unsortable = matches!(self.source, Source::Contents { .. }) && sort.iter().any(|k| unsortable_message_column(k.tag));
        self.categories = categories.filter(|c| c.count > 0).map(|spec| Categories { state: CollapseState::new(spec.count, spec.expanded), spec });
        if self.categories.is_some() {
            self.restriction = None;
        }
        self.sort = sort;
        // A lazily loaded table that is still one under the new order (delivery time, either direction) keeps its ids: the
        // other direction is the same list backwards. Outlook sorts a table it has just opened, which read the ids already.
        if self.lazy && let Some(desc) = self.lazy_order(env) {
            if desc != self.lazy_desc {
                self.rows.reverse();
                self.lazy_desc = desc;
            }
            self.shown = None;
            self.cursor = 0;
            return;
        }
        self.reload(env).await;
        // MS-OXCTABL: a new sort order puts the cursor back at the start.
        self.cursor = 0;
    }

    pub async fn set_restriction(&mut self, env: &Env, r: Option<Restriction>) {
        self.refresh(env).await;
        // Lab: restricting a categorized view builds the categories again, with the initial expansion.
        if let Some(c) = self.categories.as_mut() {
            c.state = CollapseState::new(c.spec.count, c.spec.expanded);
        }
        self.restriction = r;
        self.reload(env).await;
        self.cursor = 0;
    }

    async fn reload(&mut self, env: &Env) {
        let anchor = self.cursor_key();
        self.load(env).await;
        self.apply(env).await;
        self.cursor = anchor.and_then(|k| self.position_of(k)).unwrap_or(0);
    }

    // ---- cursor ---------------------------------------------------------------------------------------------

    fn base_for(&self, origin: u8) -> Option<usize> {
        match origin {
            BOOKMARK_BEGINNING => Some(0),
            BOOKMARK_CURRENT => Some(self.cursor),
            BOOKMARK_END => Some(self.count()),
            _ => None,
        }
    }

    /// Moves relative to a predefined origin. Returns `(rows actually moved, fewer than asked)`.
    pub async fn seek(&mut self, env: &Env, origin: u8, offset: i32) -> Option<(i32, bool)> {
        self.refresh(env).await;
        let base = self.base_for(origin)?;
        Some(self.move_to(base, offset))
    }

    fn move_to(&mut self, base: usize, offset: i32) -> (i32, bool) {
        let len = self.count() as i64;
        let want = base as i64 + i64::from(offset);
        let got = want.clamp(0, len);
        let from = self.cursor as i64;
        self.cursor = got as usize;
        // "Rows moved" is measured from the origin that was asked for.
        let moved = (got - base as i64) as i32;
        let _ = from;
        (moved, got != want)
    }

    pub async fn position(&mut self, env: &Env) -> (u32, u32) {
        self.refresh(env).await;
        (self.cursor as u32, self.count() as u32)
    }

    pub async fn seek_fraction(&mut self, env: &Env, num: u32, den: u32) {
        self.refresh(env).await;
        let len = self.count() as u64;
        self.cursor = if den == 0 { 0 } else { ((u64::from(num) * len) / u64::from(den)).min(len) as usize };
    }

    pub async fn create_bookmark(&mut self, env: &Env) -> Option<u32> {
        self.refresh(env).await;
        if self.bookmarks.len() >= MAX_BOOKMARKS {
            return None;
        }
        // A bookmark remembers the row it points at (or -1 for "past the end").
        let key = self.cursor_key().unwrap_or(BOOKMARK_PAST_END);
        let id = self.next_bookmark;
        self.next_bookmark = self.next_bookmark.wrapping_add(1).max(1);
        self.bookmarks.insert(id, key);
        Some(id)
    }

    pub fn free_bookmark(&mut self, id: u32) {
        self.bookmarks.remove(&id);
    }

    /// Resolves a bookmark to a position: `(position, row still visible)`.
    fn bookmark_position(&self, id: u32) -> Option<(usize, bool)> {
        let key = *self.bookmarks.get(&id)?;
        if key == BOOKMARK_PAST_END {
            return Some((self.count(), true));
        }
        match self.position_of(key) {
            Some(p) => Some((p, true)),
            None => Some((self.cursor.min(self.count()), false)),
        }
    }

    /// RopSeekRowBookmark: `(row no longer visible, sought less, rows sought)`.
    pub async fn seek_bookmark(&mut self, env: &Env, id: u32, offset: i32) -> Option<(bool, bool, i32)> {
        self.refresh(env).await;
        let (pos, visible) = self.bookmark_position(id)?;
        let (moved, less) = self.move_to(pos, offset);
        Some((!visible, less, moved))
    }

    // ---- reading --------------------------------------------------------------------------------------------

    async fn cells(&mut self, env: &Env, idx: usize, columns: &[PropTag]) -> Vec<Cell> {
        let idx = self.ix(idx);
        let mut out = Vec::with_capacity(columns.len());
        for col in columns {
            let col = col.without_mvi();
            let v = row_value(env, &mut self.rows[idx], col).await;
            let message_view = matches!(self.source, Source::Contents { .. });
            out.push(match v {
                Some(v) if message_view => match pv::message_table_value(col, v) {
                    Ok(v) => Cell::Value(v),
                    Err(code) => Cell::Error(code),
                },
                Some(v) => Cell::Value(pv::truncate_table_value(v)),
                None => Cell::Error(ec::NOT_FOUND),
            });
        }
        out
    }

    /// RopQueryRows. Rows are returned whole; at least one row is returned when there is one and it fits.
    pub async fn query_rows(&mut self, env: &Env, count: usize, forward: bool, advance: bool, budget: usize) -> QueryResult {
        self.refresh(env).await;
        let cols = self.columns.clone();
        let (start, end) = if forward {
            (self.cursor.min(self.count()), (self.cursor.saturating_add(count)).min(self.count()))
        } else {
            (self.cursor.saturating_sub(count), self.cursor.min(self.count()))
        };
        let mut rows = Vec::new();
        let mut used = 0usize;
        let mut taken = 0usize;
        // A lazily loaded table reads the messages of the rows a step at a time, as far as the budget allows.
        let mut loaded_to = start;
        for i in start..end {
            if self.lazy && i >= loaded_to {
                loaded_to = (i + LAZY_QUERY_STEP).min(end);
                self.load_rows(env, i, loaded_to).await;
            }
            // A message that left the folder while the rows were being read is not a row any more.
            if self.lazy && matches!(self.rows[self.ix(i)].data, RowData::Pending) {
                taken += 1;
                continue;
            }
            let cells = self.cells(env, i, &cols).await;
            let mut w = Writer::new();
            write_row(&mut w, &cols, &cells, Style::Rop);
            let bytes = w.into_vec();
            if !rows.is_empty() && used + bytes.len() > budget {
                break;
            }
            used += bytes.len();
            rows.push(bytes);
            taken += 1;
        }
        self.drop_rows(start, loaded_to);
        if advance {
            self.cursor = if forward { start + taken } else { start };
        }
        // Where the cursor ended up decides the origin (MS-OXCTABL 3.2.5.5).
        let pos = if advance { self.cursor } else if forward { start + taken } else { start };
        let origin = if forward && pos >= self.count() {
            BOOKMARK_END
        } else if !forward && pos == 0 {
            BOOKMARK_BEGINNING
        } else {
            BOOKMARK_CURRENT
        };
        QueryResult { origin, rows }
    }

    /// RopFindRow. Searches from the cursor or a bookmark; on success moves the cursor to the row and returns its
    /// encoded data. `Err` carries the error code (`ecNotFound`, `ecInvalidBookmark`).
    pub async fn find_row(&mut self, env: &Env, r: &Restriction, backward: bool, origin: Origin) -> Result<(bool, Vec<u8>), u32> {
        self.refresh(env).await;
        let mut visible = true;
        let start = match origin {
            Origin::Predefined(o) => self.base_for(o).ok_or(EC_INVALID_BOOKMARK)?,
            Origin::Bookmark(id) => {
                let (p, v) = self.bookmark_position(id).ok_or(EC_INVALID_BOOKMARK)?;
                visible = v;
                p
            }
        };
        let mut tags = Vec::new();
        r.tags(&mut tags);
        let order: Vec<usize> = if backward { (0..start.min(self.count())).rev().collect() } else { (start..self.count()).collect() };
        // A lazily loaded table reads the messages a chunk at a time and lets go of those that do not match.
        let mut chunk: Option<(usize, usize)> = None;
        for (n, i) in order.into_iter().enumerate() {
            if self.lazy && n % LAZY_CHUNK == 0 {
                if let Some((a, b)) = chunk {
                    self.drop_rows(a, b);
                }
                let (a, b) = if backward { (i.saturating_sub(LAZY_CHUNK - 1), i + 1) } else { (i, (i + LAZY_CHUNK).min(self.count())) };
                self.load_rows(env, a, b).await;
                chunk = Some((a, b));
            }
            let mut vals = Vec::with_capacity(tags.len());
            let at = self.ix(i);
            if self.lazy && matches!(self.rows[at].data, RowData::Pending) {
                continue;
            }
            for t in &tags {
                if let Some(v) = row_value(env, &mut self.rows[at], *t).await {
                    vals.push((*t, v));
                }
            }
            if r.matches(&MapSource(&vals)) {
                self.cursor = i;
                let cols = self.columns.clone();
                let cells = self.cells(env, i, &cols).await;
                let mut w = Writer::new();
                write_row(&mut w, &cols, &cells, Style::Rop);
                if let Some((a, b)) = chunk {
                    self.drop_rows(a, b);
                }
                return Ok((!visible, w.into_vec()));
            }
        }
        if let Some((a, b)) = chunk {
            self.drop_rows(a, b);
        }
        Err(EC_NOT_FOUND)
    }
}

/// Properties the store keeps no sortable column for: the contents table cannot be ordered by them.
fn unsortable_message_column(t: PropTag) -> bool {
    t.id() == 0x0037
}

/// One category and what is below it.
struct Group {
    level: usize,
    value: Option<PropValue>,
    leaves: Vec<usize>,
    kids: Vec<Group>,
}

/// Groups sorted leaves by their category values, level by level.
fn build_groups(level: usize, idxs: &[usize], levels: usize, vals: &[Vec<Option<PropValue>>], overrides: &[Option<HeaderOverride>], ovals: &[Vec<Option<PropValue>>]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut start = 0;
    while start < idxs.len() {
        let mut end = start + 1;
        while end < idxs.len() && cmp_opt(vals[idxs[end]][level].as_ref(), vals[idxs[start]][level].as_ref()) == Ordering::Equal {
            end += 1;
        }
        let run = &idxs[start..end];
        let kids = if level + 1 < levels { build_groups(level + 1, run, levels, vals, overrides, ovals) } else { Vec::new() };
        groups.push(Group { level, value: vals[run[0]][level].clone(), leaves: run.to_vec(), kids });
        start = end;
    }
    if let Some(Some(o)) = overrides.get(level) {
        // The header sorts by the largest or smallest value of the override column below it.
        let agg = |g: &Group| -> Option<PropValue> {
            let mut best: Option<PropValue> = None;
            for &l in &g.leaves {
                let v = ovals[level].get(l).cloned().flatten();
                best = match (best, v) {
                    (None, v) => v,
                    (b, None) => b,
                    (Some(b), Some(v)) => {
                        let ord = compare_values(&v, &b).unwrap_or(Ordering::Equal);
                        Some(if (o.maximum && ord == Ordering::Greater) || (!o.maximum && ord == Ordering::Less) { v } else { b })
                    }
                };
            }
            best
        };
        let mut keyed: Vec<(Option<PropValue>, Group)> = groups.into_iter().map(|g| (agg(&g), g)).collect();
        keyed.sort_by(|a, b| {
            let ord = cmp_opt(a.0.as_ref(), b.0.as_ref());
            if o.ascending { ord } else { ord.reverse() }
        });
        groups = keyed.into_iter().map(|(_, g)| g).collect();
    }
    groups
}

/// The id of a category: stable for the same values, so collapse states survive reloads.
fn category_id(path: &[Option<PropValue>]) -> i64 {
    let text = format!("{path:?}").to_lowercase();
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for b in text.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    ((h >> 2) as i64).max(1)
}

/// Emits header rows and leaf rows in display order.
fn flatten(fid: i64, groups: &[Group], tags: &[PropTag], unread: &[bool], slots: &mut [Option<Row>], out: &mut Vec<Row>) {
    fn walk(fid: i64, g: &Group, tags: &[PropTag], path: &mut Vec<Option<PropValue>>, unread: &[bool], slots: &mut [Option<Row>], out: &mut Vec<Row>) {
        path.push(g.value.clone());
        let mut all: Vec<usize> = Vec::new();
        collect(g, &mut all);
        let id = category_id(path);
        let header = Header { fid, level: g.level, values: path.clone(), count: all.len() as i32, unread: all.iter().filter(|i| unread[**i]).count() as i32, id, tags: tags.to_vec(), expanded: true };
        out.push(Row { key: -id, depth: g.level as i32, data: RowData::Header(header), cache: Vec::new() });
        if g.kids.is_empty() {
            for &l in &g.leaves {
                if let Some(mut row) = slots[l].take() {
                    row.depth = tags.len() as i32;
                    out.push(row);
                }
            }
        } else {
            for k in &g.kids {
                walk(fid, k, tags, path, unread, slots, out);
            }
        }
        path.pop();
    }
    fn collect(g: &Group, into: &mut Vec<usize>) {
        into.extend(g.leaves.iter().copied());
    }
    let mut path = Vec::new();
    for g in groups {
        walk(fid, g, tags, &mut path, unread, slots, out);
    }
}

/// Where a FindRow search starts.
#[derive(Debug, Clone, Copy)]
pub enum Origin {
    Predefined(u8),
    Bookmark(u32),
}

fn cmp_opt(a: Option<&PropValue>, b: Option<&PropValue>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => compare_values(x, y).unwrap_or(Ordering::Equal),
    }
}

/// The columns of a category header row. Header rows carry the category values of their level and
/// above, the content and unread counts, the depth and the row type; every other column is not found.
fn header_value(h: &Header, tag: PropTag) -> Option<PropValue> {
    let v = match tag.id() {
        // PidTagRowType: 3 = expanded header, 4 = collapsed header.
        0x0FF5 => PropValue::I32(if h.expanded { 3 } else { 4 }),
        0x3005 => PropValue::I32(h.level as i32),
        0x3602 => PropValue::I32(h.count),
        0x3603 => PropValue::I32(h.unread),
        0x674E => PropValue::I32(0),
        0x674D => PropValue::I64(h.id),
        // The view's folder.
        0x6748 | 0x6749 => PropValue::I64(h.fid),
        _ => {
            let at = h.tags.iter().take(h.values.len()).position(|k| k.id() == tag.id() && k.ptype() & !pt::MVI == tag.ptype() & !pt::MVI)?;
            return h.values.get(at).cloned().flatten();
        }
    };
    (v.ptype() == tag.ptype() || tag.ptype() == pt::UNSPECIFIED).then_some(v)
}

async fn row_value(env: &Env, row: &mut Row, tag: PropTag) -> Option<PropValue> {
    // Columns only tables have.
    if let RowData::Header(h) = &row.data {
        return header_value(h, tag);
    }
    match tag.id() {
        0x0FF5 => return Some(PropValue::I32(1)),
        0x674E => return Some(PropValue::I32(0)),
        0x3005 if matches!(row.data, RowData::Folder(_)) => return pv::coerce(&PropValue::I32(row.depth - 1), tag, env.cpid),
        // Leaf rows of a categorized view sit below all their category headers and have no children.
        0x3005 if matches!(row.data, RowData::Item(_)) && row.depth > 0 => return Some(PropValue::I32(row.depth)),
        0x3602 | 0x3603 if matches!(row.data, RowData::Item(_)) && row.depth > 0 => return pv::coerce(&PropValue::I32(0), tag, env.cpid),
        _ => {}
    }
    match &mut row.data {
        RowData::Header(_) | RowData::Pending => None,
        RowData::Folder(f) => f.get(env, tag).await,
        // The instance id of a message row is its message id.
        RowData::Item(i) if tag.id() == 0x674D => i.get(env, PropTag::new(0x674A, pt::I8)).await,
        RowData::Item(i) => i.get(env, tag).await,
        RowData::Attach(n, a, extra) => view::attach_prop(*n, a, extra, tag, env.cpid),
        RowData::Perm(p) => perm_prop(p, tag),
        RowData::Rule(r) => rule_prop(r, tag),
    }
}

/// The columns reported by RopQueryColumnsAll and used before the first RopSetColumns.
fn default_columns(source: &Source) -> Vec<PropTag> {
    use crate::ptags as t;
    match source {
        Source::Hierarchy { .. } => vec![
            t::FOLDER_ID, t::PARENT_FOLDER_ID, t::ENTRY_ID, t::DISPLAY_NAME, t::CONTAINER_CLASS, t::CONTENT_COUNT, t::CONTENT_UNREAD_COUNT, t::SUBFOLDERS, t::DEPTH,
            t::ACCESS, t::ACCESS_LEVEL, t::LAST_MODIFICATION_TIME, t::CHANGE_KEY, t::ATTRIBUTE_HIDDEN,
        ],
        Source::Contents { .. } => vec![
            t::ENTRY_ID, t::MID, t::INSTANCE_KEY, t::SUBJECT, t::MESSAGE_CLASS, t::MESSAGE_FLAGS, t::MESSAGE_SIZE, t::MESSAGE_DELIVERY_TIME, t::SENDER_NAME, t::SENT_REPRESENTING_NAME,
            t::DISPLAY_TO, t::HAS_ATTACHMENTS, t::IMPORTANCE, t::SENSITIVITY, t::CREATION_TIME, t::LAST_MODIFICATION_TIME, t::CHANGE_KEY, t::CONVERSATION_TOPIC,
        ],
        Source::Attachments(_) => view::attach_all_tags(),
        Source::Permissions(_) => vec![PropTag::new(MEMBER_ID, pt::I8), PropTag::new(MEMBER_NAME, pt::UNICODE), PropTag::new(MEMBER_RIGHTS, pt::LONG), PropTag::new(0x0FFF, pt::BINARY)],
        Source::Rules(_) => rule_columns(),
        Source::Empty => Vec::new(),
    }
}

/// Is `t` a property type a table column may have?
pub fn valid_column_type(t: PropTag) -> bool {
    let base = t.ptype() & !(pt::MV | pt::MVI);
    matches!(
        base,
        pt::UNSPECIFIED | pt::I2 | pt::LONG | pt::R4 | pt::DOUBLE | pt::CURRENCY | pt::APPTIME | pt::ERROR | pt::BOOLEAN | pt::OBJECT | pt::I8 | pt::STRING8 | pt::UNICODE | pt::SYSTIME | pt::CLSID | pt::SVREID | pt::SRESTRICTION | pt::ACTIONS | pt::BINARY | pt::NULL
    )
}

/// The columns RopQueryColumnsAll reports for the rules table (MS-OXORULE 2.2.1.3).
fn rule_columns() -> Vec<PropTag> {
    use ex_rules::rule as r;
    vec![
        PropTag::new(r::RULE_ID, pt::I8),
        PropTag::new(r::RULE_SEQUENCE, pt::LONG),
        PropTag::new(r::RULE_STATE, pt::LONG),
        PropTag::new(r::RULE_USER_FLAGS, pt::LONG),
        PropTag::new(r::RULE_CONDITION, pt::SRESTRICTION),
        PropTag::new(r::RULE_ACTIONS, pt::ACTIONS),
        PropTag::new(r::RULE_PROVIDER, pt::UNICODE),
        PropTag::new(r::RULE_NAME, pt::UNICODE),
        PropTag::new(r::RULE_LEVEL, pt::LONG),
        PropTag::new(r::RULE_PROVIDER_DATA, pt::BINARY),
    ]
}

/// One property of a rules-table row (the store's `Rule` columns).
fn rule_prop(row: &ex_store::RuleRow, tag: PropTag) -> Option<PropValue> {
    use ex_rules::rule as r;
    let v = match tag.id() {
        r::RULE_ID => PropValue::I64(row.id),
        r::RULE_SEQUENCE => PropValue::I32(row.sequence),
        r::RULE_STATE => PropValue::I32(row.state),
        r::RULE_USER_FLAGS => PropValue::I32(row.user_flags),
        r::RULE_LEVEL => PropValue::I32(row.level),
        r::RULE_PROVIDER => PropValue::Unicode(row.provider.clone()),
        r::RULE_NAME => PropValue::Unicode(row.name.clone()),
        r::RULE_PROVIDER_DATA => PropValue::Binary(row.provider_data.clone()),
        r::RULE_CONDITION => PropValue::Restriction(row.condition.clone()?),
        r::RULE_ACTIONS => PropValue::Actions(row.actions.clone()?),
        _ => return None,
    };
    (v.ptype() == tag.ptype() || tag.ptype() == pt::UNSPECIFIED).then_some(v)
}

/// Reads the stored message sizes (`PidTagMessageSize`) of the item rows in one query.
async fn prime_sizes<'a>(env: &Env, views: impl Iterator<Item = &'a mut ItemView>) {
    let mut views: Vec<&mut ItemView> = views.collect();
    if views.is_empty() {
        return;
    }
    let ids: Vec<i64> = views.iter().map(|v| v.item.id).collect();
    let sizes = env.store().message_sizes(env.account(), &ids).await.unwrap_or_default();
    for v in &mut views {
        if let Some(&s) = sizes.get(&v.item.id) {
            v.set_msg_size(s);
        }
    }
}
