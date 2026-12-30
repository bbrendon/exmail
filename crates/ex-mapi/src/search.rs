//! Search folders (MS-OXCFOLD RopSetSearchCriteria / RopGetSearchCriteria).
//!
//! Exchange populates a search folder in a background task and a client polls the search state (or waits for the
//! search-complete notification). Here the search folder keeps only its criteria; the results are evaluated over the
//! scope whenever a table, a count or an open asks for them, so they are always current and a search is complete the
//! moment RopSetSearchCriteria returns (the Rebuild bit is never seen).

use crate::env::Env;
use crate::ids::StoreId;
use crate::objects::Obj;
use crate::props::{PropTag, PropValue, ec, pt};
use crate::restrict::{MapSource, Restriction};
use crate::rights::sd;
use crate::rop::{EC_NOT_FOUND, EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::ropids as id;
use crate::view::ItemView;
use crate::wire::{Reader, WireResult, Writer};
use ex_store::{SearchCriteria, search_state as st};
use std::collections::HashSet;

/// `ecNotSearchFolder`, `ecSearchFolder`, `ecSearchFolderScopeViolation`, `ecNestedSearchChainTooDeep`,
/// `ecSearchEvaluationInProgress`, `ecNotInitialized`.
pub const EC_NOT_SEARCH_FOLDER: u32 = 0x0000_0461;
pub const EC_SEARCH_FOLDER: u32 = 0x0000_0460;
pub const EC_SCOPE_VIOLATION: u32 = 0x0000_0490;
pub const EC_NESTED_TOO_DEEP: u32 = 0x0000_049D;
pub const EC_NOT_INITIALIZED: u32 = 0x8004_0605;

/// SetSearchCriteriaFlags.
const F_STOP: u32 = 0x01;
const F_RESTART: u32 = 0x02;
const F_RECURSIVE: u32 = 0x04;
const F_SHALLOW: u32 = 0x08;
const F_FOREGROUND: u32 = 0x10;
const F_BACKGROUND: u32 = 0x20;
const F_CONTENT_INDEXED: u32 = 0x1_0000;
const F_NON_CONTENT_INDEXED: u32 = 0x2_0000;
const F_STATIC: u32 = 0x4_0000;
const F_STATISTICS_ONLY: u32 = 0x100_0000;
/// All bits `EnumValidator.IsValidValue` accepts.
const F_VALID: u32 = F_STOP | F_RESTART | F_RECURSIVE | F_SHALLOW | F_FOREGROUND | F_BACKGROUND | 0x4000 | F_CONTENT_INDEXED | F_NON_CONTENT_INDEXED | F_STATIC | 0x80_0000 | F_STATISTICS_ONLY | 0x200_0000 | 0x400_0000 | 0x800_0000;

/// What Exchange stores for a search folder nobody set a restriction on: `RestrictionTrue`.
const RESTRICTION_TRUE: &[u8] = &[0x83];
/// Nested searches may be at most this deep (`SearchFolder.MaxNestedSearchDepth`).
const MAX_NESTED_DEPTH: u32 = 10;

fn validate_flags(f: u32) -> Result<(), u32> {
    if f & !F_VALID != 0 {
        return Err(ec::INVALID_PARAMETER);
    }
    let both = |a: u32, b: u32| f & a != 0 && f & b != 0;
    if both(F_STOP, F_RESTART) || both(F_RECURSIVE, F_SHALLOW) || both(F_FOREGROUND, F_BACKGROUND) || both(F_CONTENT_INDEXED, F_NON_CONTENT_INDEXED) {
        return Err(ec::INVALID_PARAMETER);
    }
    if f & F_STATISTICS_ONLY != 0 && f & (F_CONTENT_INDEXED | F_STATIC) != (F_CONTENT_INDEXED | F_STATIC) {
        return Err(ec::INVALID_PARAMETER);
    }
    Ok(())
}

fn new_state(flags: u32, existing: u32, changed: bool) -> u32 {
    let mut s = 0;
    if flags & F_RECURSIVE != 0 {
        s |= st::RECURSIVE;
    }
    if flags & F_FOREGROUND != 0 {
        s |= st::FOREGROUND;
    }
    if flags & F_NON_CONTENT_INDEXED != 0 {
        s |= st::TWIR_TOTALLY;
    }
    if flags & F_STATIC != 0 {
        s |= st::STATIC;
    }
    if flags & F_STATISTICS_ONLY != 0 {
        s |= st::STATISTICS_ONLY;
    }
    let rebuild = flags & F_RESTART != 0
        || changed
        || (s & st::RECURSIVE) != (existing & st::RECURSIVE)
        || (s & st::STATIC) != (existing & st::STATIC)
        || (s & st::STATISTICS_ONLY) != (existing & st::STATISTICS_ONLY)
        || (s & st::TWIR_TOTALLY != 0 && existing & st::TWIR_TOTALLY == 0)
        || existing & 0x1000_0000 != 0;
    if rebuild {
        s |= st::RUNNING | st::REBUILD;
    }
    s
}

/// The restriction of the criteria (`None`: everything matches).
fn restriction_of(c: &SearchCriteria) -> Option<Restriction> {
    let bytes = c.restriction.as_deref().filter(|b| *b != RESTRICTION_TRUE)?;
    Restriction::read(&mut Reader::new(bytes)).ok()
}

fn has_sub(r: &Restriction) -> bool {
    match r {
        Restriction::Sub { .. } => true,
        Restriction::And(v) | Restriction::Or(v) => v.iter().any(has_sub),
        Restriction::Not(i) | Restriction::Count { inner: i, .. } => has_sub(i),
        Restriction::Comment { inner } => inner.as_deref().is_some_and(has_sub),
        _ => false,
    }
}

/// The properties only the full-text index has. Outlook's "Find more on the server" and its searches without a local copy
/// ask for `SearchAllIndexedProps`.
const FULL_TEXT: [u16; 9] = [0x0EAB, 0x0EAC, 0x0EAD, 0x0EAF, 0x0EB1, 0x0EB2, 0x0EB3, 0x0EB4, 0x0EBE];

fn uses_full_text(r: &Restriction) -> bool {
    let mut tags = Vec::new();
    r.tags(&mut tags);
    tags.iter().any(|t| FULL_TEXT.contains(&t.id()))
}

/// The text of those properties for one message.
#[derive(Default)]
struct SearchText {
    all: String,
    subject: String,
    body: String,
    sender: String,
    /// All recipients, To, Cc, Bcc.
    recipients: [String; 4],
}

impl SearchText {
    async fn of(env: &Env, iv: &mut ItemView) -> SearchText {
        let mut t = SearchText { subject: iv.item.subject.clone(), ..Default::default() };
        if let Some(PropValue::Unicode(b)) = iv.get(env, PropTag::new(0x1000, pt::UNICODE)).await {
            t.body = b;
        }
        let add = |to: &mut String, name: &str, email: &str| {
            for s in [name, email] {
                to.push(' ');
                to.push_str(s);
            }
        };
        add(&mut t.sender, &iv.item.from_addr, "");
        let mut names = String::new();
        if let Some(doc) = iv.doc(env).await {
            for p in doc.from.iter().chain(&doc.sender) {
                add(&mut t.sender, &p.name, &p.email);
            }
            for (i, list) in [&doc.to, &doc.cc, &doc.bcc].into_iter().enumerate() {
                for p in list {
                    add(&mut t.recipients[i + 1], &p.name, &p.email);
                }
            }
            doc.attachments.iter().for_each(|a| add(&mut names, &a.name, ""));
        }
        t.recipients[0] = t.recipients[1..].join(" ");
        t.all = [t.subject.as_str(), &t.sender, &t.recipients[0], &t.body, &names, &iv.item.keywords.join(" ")].join(" ");
        t
    }

    fn get(&self, id: u16) -> Option<&str> {
        Some(match id {
            0x0EAB | 0x0EAF => &self.all,
            0x0EAC => &self.subject,
            0x0EAD => &self.body,
            0x0EB1..=0x0EB4 => &self.recipients[usize::from(id - 0x0EB1)],
            0x0EBE => &self.sender,
            _ => return None,
        })
    }
}

/// Collects the words every message the restriction accepts has in its text, for the text index, and the ones its categories
/// may hold instead (the index does not know those). `false`: it accepts no message.
fn required_words(r: &Restriction, terms: &mut Vec<ex_store::IndexTerm>, free: &mut Vec<String>) -> bool {
    match r {
        Restriction::And(v) => v.iter().all(|r| required_words(r, terms, free)),
        Restriction::Count { inner, .. } => required_words(inner, terms, free),
        Restriction::Content { fuzzy, tag, value } if FULL_TEXT.contains(&tag.id()) => {
            let Some(q) = ex_rules::restrict::full_text_query(value, *fuzzy).filter(|q| !q.words.is_empty()) else { return false };
            terms.extend(q.words.iter().filter_map(|w| ex_store::IndexTerm::new(w, q.prefix)));
            if matches!(tag.id(), 0x0EAB | 0x0EAF) {
                free.extend(q.words);
            }
            true
        }
        _ => true,
    }
}

/// A message's values with its recipient rows as the `PidTagMessageRecipients` sub-objects.
struct RowSource<'a> {
    vals: &'a [(PropTag, PropValue)],
    text: Option<&'a SearchText>,
    recips: &'a [Vec<(PropTag, PropValue)>],
}

struct Row(Vec<(PropTag, PropValue)>);

impl ex_rules::restrict::PropSource for Row {
    fn get(&self, tag: PropTag) -> Option<PropValue> {
        MapSource(&self.0).get(tag)
    }
}

impl ex_rules::restrict::PropSource for RowSource<'_> {
    fn get(&self, tag: PropTag) -> Option<PropValue> {
        MapSource(self.vals).get(tag)
    }
    fn full_text(&self, tag: PropTag) -> Option<&str> {
        self.text?.get(tag.id())
    }
    fn sub_objects(&self, object: u32) -> Vec<Box<dyn ex_rules::restrict::PropSource>> {
        if object != 0x0E12 {
            return Vec::new();
        }
        self.recips.iter().map(|r| Box::new(Row(r.clone())) as Box<dyn ex_rules::restrict::PropSource>).collect()
    }
}

/// The recipient rows a recipient restriction can compare: type, name and SMTP address.
async fn recipient_rows(env: &Env, iv: &mut ItemView) -> Vec<Vec<(PropTag, PropValue)>> {
    let Some(doc) = iv.doc(env).await else { return Vec::new() };
    crate::view::recipients_of(&doc)
        .iter()
        .map(|r| [0x3001u16, 0x3003, 0x39FE, 0x0C15].iter().filter_map(|id| {
            let tag = PropTag::new(*id, if matches!(*id, 0x0C15) { pt::LONG } else { pt::UNICODE });
            crate::view::recip_prop(r, tag, env.cpid).map(|v| (tag, v))
        }).collect())
        .collect()
}

fn has_content_restriction(r: &Restriction) -> bool {
    match r {
        Restriction::Content { .. } => true,
        Restriction::And(v) | Restriction::Or(v) => v.iter().any(has_content_restriction),
        Restriction::Not(i) | Restriction::Sub { inner: i, .. } | Restriction::Count { inner: i, .. } => has_content_restriction(i),
        Restriction::Comment { inner } => inner.as_deref().is_some_and(has_content_restriction),
        _ => false,
    }
}

/// The folders a search looks into: the scope, or for a recursive search the scope and everything below it.
/// Search folders and internal folders are not entered.
pub(crate) fn scope_folders(env: &Env, c: &SearchCriteria) -> Vec<i64> {
    let mut out: Vec<i64> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for &f in &c.scope {
        if env.folders.get(f).is_none() || !seen.insert(f) {
            continue;
        }
        out.push(f);
        if c.recursive() && !env.folders.get(f).is_some_and(|x| x.is_search()) {
            let mut stack = vec![f];
            while let Some(p) = stack.pop() {
                for k in env.folders.children(p) {
                    if k.is_search() || k.special.is_some() || out.len() > 100_000 || !seen.insert(k.id) {
                        continue;
                    }
                    out.push(k.id);
                    stack.push(k.id);
                }
            }
        }
    }
    out
}

/// The messages of a search folder: those of the scope the restriction accepts. Search population
/// (`SearchFolder.DoSearchPopulation`) evaluates the restriction over the messages (not the associated ones) of the
/// scope folders; a search folder in the scope contributes its own results.
pub(crate) async fn results(env: &Env, folder: i64) -> Vec<ItemView> {
    results_at(env, folder, 0).await
}

fn results_at<'a>(env: &'a Env, folder: i64, depth: u32) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<ItemView>> + Send + 'a>> {
    Box::pin(async move {
        let Some(c) = env.folders.search(folder) else { return Vec::new() };
        results_of(env, c, depth).await
    })
}

fn results_of<'a>(env: &'a Env, c: &'a SearchCriteria, depth: u32) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<ItemView>> + Send + 'a>> {
    Box::pin(async move {
        if depth >= MAX_NESTED_DEPTH {
            return Vec::new();
        }
        if let Some(frozen) = &c.frozen {
            // A static search lists the messages it found (those still there).
            let mut out = Vec::new();
            for id in frozen {
                if let Ok(it) = env.store().item(env.account(), *id).await {
                    let ov = env.store().item_overlay(env.account(), it.id).await.unwrap_or_default();
                    out.push(ItemView::new(it, crate::pv::from_blobs(&ov)));
                }
            }
            return out;
        }
        let restriction = restriction_of(c);
        let mut tags = Vec::new();
        if let Some(r) = &restriction {
            r.tags(&mut tags);
        }
        let mut out: Vec<ItemView> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        let scope = scope_folders(env, c);
        if let Some(r) = &restriction
            && uses_full_text(r)
            && !scope.iter().any(|f| env.folders.search(*f).is_some())
        {
            return full_text_results(env, r, &tags, &scope).await;
        }
        for src in scope {
            let mut candidates: Vec<ItemView> = Vec::new();
            if env.folders.search(src).is_some() {
                // Nested search: the scope folder's results; the restriction applies on top.
                candidates = results_at(env, src, depth + 1).await;
            } else if let Ok(items) = env.store().items_filtered(env.account(), src, Some(false)).await {
                let mut overlays = env.store().folder_item_overlays(env.account(), src).await.unwrap_or_default();
                let creators = if env.access.full { Default::default() } else { env.store().folder_item_creators(env.account(), src).await.unwrap_or_default() };
                for it in items {
                    // Only the messages the user may see (the contents table rule).
                    let creator = !env.access.full && creators.get(&it.id) == Some(&env.access.user);
                    if !env.message_allows(src, creator, sd::VIEW_ITEM, true) {
                        continue;
                    }
                    let ov = overlays.remove(&it.id).map(|b| crate::pv::from_blobs(&b)).unwrap_or_default();
                    candidates.push(ItemView::new(it, ov));
                }
            }
            for mut iv in candidates {
                if !seen.insert(iv.item.id) {
                    continue;
                }
                if let Some(r) = &restriction
                    && !accepts(env, r, &tags, &mut iv).await
                {
                    continue;
                }
                out.push(iv);
            }
        }
        out
    })
}

/// Whether the restriction accepts the message.
async fn accepts(env: &Env, r: &Restriction, tags: &[PropTag], iv: &mut ItemView) -> bool {
    let mut vals = Vec::with_capacity(tags.len());
    for t in tags {
        if let Some(v) = iv.get(env, *t).await {
            vals.push((*t, v));
        }
    }
    // A recipient sub-restriction (Outlook's "sent to ..." criteria) reads the message's recipient rows.
    let recips = if has_sub(r) { recipient_rows(env, iv).await } else { Vec::new() };
    let text = if uses_full_text(r) { Some(SearchText::of(env, iv).await) } else { None };
    r.matches(&RowSource { vals: &vals, text: text.as_ref(), recips: &recips })
}

/// The hits of a full-text search without a count of its own.
const MAX_FULL_TEXT_HITS: usize = 250;
/// Messages read at a time.
const FULL_TEXT_PAGE: usize = 200;

/// The number in the restriction's `Count`.
fn max_count(r: &Restriction) -> Option<usize> {
    match r {
        Restriction::Count { count, .. } => Some(usize::try_from(*count as i32).unwrap_or(0)),
        Restriction::And(v) | Restriction::Or(v) => v.iter().find_map(max_count),
        Restriction::Not(i) => max_count(i),
        _ => None,
    }
}

/// The messages of the scope a restriction on the full-text properties accepts, the last created ones if there are more than
/// the limit (seen on the lab). The text index names the messages worth reading, so that a word is found without reading every
/// message of a large mailbox.
// The count is the limit, else MaxHitsForFullTextIndexSearches.
async fn full_text_results(env: &Env, r: &Restriction, tags: &[PropTag], scope: &[i64]) -> Vec<ItemView> {
    let limit = max_count(r).filter(|n| *n > 0).unwrap_or(MAX_FULL_TEXT_HITS);
    let (mut terms, mut free) = (Vec::new(), Vec::new());
    if !required_words(r, &mut terms, &mut free) {
        return Vec::new();
    }
    let store = env.store();
    let mut ids: Vec<i64> = match (store.search_candidates(env.account(), scope, &terms).await, store.search_beside_index(env.account(), scope, &free).await) {
        (Ok(Some(hits)), Ok(beside)) => hits.into_iter().chain(beside).collect(),
        _ => store.received_order(env.account(), scope).await.unwrap_or_default().into_iter().map(|(_, id)| id).collect(),
    };
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.dedup();
    let mut creators: std::collections::HashMap<i64, std::collections::HashMap<i64, i64>> = Default::default();
    let mut out = Vec::new();
    'pages: for page in ids.chunks(FULL_TEXT_PAGE) {
        let mut items = store.items_by_ids(env.account(), page).await.unwrap_or_default();
        let mut overlays = store.item_overlays_by_ids(env.account(), page).await.unwrap_or_default();
        for id in page {
            let Some(it) = items.remove(id).filter(|it| !it.flags.contains(ex_store::Flags::ASSOCIATED)) else { continue };
            // Only the messages the user may see (the contents table rule).
            let mut creator = false;
            if !env.access.full {
                if let std::collections::hash_map::Entry::Vacant(e) = creators.entry(it.folder_id) {
                    e.insert(store.folder_item_creators(env.account(), it.folder_id).await.unwrap_or_default());
                }
                creator = creators.get(&it.folder_id).and_then(|c| c.get(id)) == Some(&env.access.user);
            }
            if !env.message_allows(it.folder_id, creator, sd::VIEW_ITEM, true) {
                continue;
            }
            let ov = overlays.remove(id).map(|b| crate::pv::from_blobs(&b)).unwrap_or_default();
            let mut iv = ItemView::new(it, ov);
            if accepts(env, r, tags, &mut iv).await {
                out.push(iv);
                if out.len() >= limit {
                    break 'pages;
                }
            }
        }
    }
    out.reverse();
    out
}

/// Does the restriction reference something the store refuses? Same rules as RopRestrict on a contents table
fn restriction_error(env: &Env, r: &Restriction) -> Option<u32> {
    if matches!(r, Restriction::Unsupported(_)) {
        return Some(crate::table::EC_NOT_SUPPORTED);
    }
    let mut tags = Vec::new();
    r.tags_with_column_use(&mut tags);
    for (tag, needs_column) in tags {
        if crate::named::is_named_id(tag.id()) && env.named.key_of(tag.id()).is_none() {
            return Some(crate::table::EC_NOT_SUPPORTED);
        }
        if let Some(code) = crate::schema::message_restriction_error_for(tag.0, needs_column) {
            return Some(code);
        }
    }
    None
}

/// Depth of the chain of searches below a scope folder that is itself a search folder.
fn nested_depth(env: &Env, scope_folder: i64, myself: i64, depth: u32) -> Result<u32, u32> {
    let Some(sf) = env.folders.search(scope_folder) else { return Ok(0) };
    if scope_folder == myself || depth > MAX_NESTED_DEPTH {
        return Err(EC_SCOPE_VIOLATION);
    }
    let mut n = 1;
    if sf.state != 0 && !sf.recursive() && sf.scope.len() == 1 {
        n += nested_depth(env, sf.scope[0], myself, depth + 1)?;
    }
    Ok(n)
}

/// Longest chain of dynamic searches whose (shallow) scope contains `folder`.
fn backlink_depth(env: &Env, folder: i64, depth: u32) -> u32 {
    if depth > MAX_NESTED_DEPTH {
        return depth;
    }
    let mut best = depth;
    for c in env.folders.searches() {
        if !c.is_static() && !c.recursive() && c.scope.contains(&folder) {
            best = best.max(backlink_depth(env, c.folder_id, depth + 1));
        }
    }
    best
}

impl EmsmdbSession {
    /// RopSetSearchCriteria.
    pub(crate) async fn rop_set_search_criteria(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let restriction = Restriction::read_sized_raw(r)?;
        let n = r.u16()? as usize;
        let ids = crate::rop_folder::read_ids(r, n)?;
        let flags = r.u32()?;
        let rop = id::SET_SEARCH_CRITERIA;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let code = self.set_search_criteria(env, folder, restriction, &ids, flags).await;
        match code {
            Ok(()) => ok(w, rop, idx),
            Err(code) => fail(w, rop, idx, code),
        }
        Ok(())
    }

    async fn set_search_criteria(&mut self, env: &Env, folder: i64, restriction: Option<(Vec<u8>, Restriction)>, ids: &[StoreId], flags: u32) -> Result<(), u32> {
        if let Some((_, r)) = &restriction
            && let Some(code) = restriction_error(env, r)
        {
            return Err(code);
        }
        if !env.folder_allows(folder, sd::WRITE_PROPERTY, true) {
            return Err(crate::rop::EC_ACCESS_DENIED);
        }
        let Some(cur) = env.folders.search(folder) else { return Err(EC_NOT_SEARCH_FOLDER) };
        validate_flags(flags)?;
        let mut crit = cur.clone();
        if flags & F_STOP != 0 {
            // Stopping a running search makes it static; anything else is a no-op.
            if crit.state & st::RUNNING != 0 {
                // The folder's stored results stay as they are and nothing tracks new mail for it any more, so
                // the search keeps what it found up to now; a later delivery does not appear in it.
                if crit.frozen.is_none() {
                    crit.frozen = Some(results_of(env, &crit, 0).await.iter().map(|i| i.item.id).collect());
                }
                crit.state = (crit.state | st::STATIC) & !(st::RUNNING | st::REBUILD);
                self.save_criteria(env, &crit).await?;
            }
            return Ok(());
        }
        // The scope: ascending without duplicates; folders that are not of this mailbox do not exist.
        let mut scope: Vec<i64> = Vec::with_capacity(ids.len());
        let mut foreign = false;
        for sid in ids {
            match env.folder_row(*sid).await {
                Some(f) => scope.push(f),
                None => foreign = true,
            }
        }
        scope.sort_unstable();
        scope.dedup();
        let scope_given = !ids.is_empty();
        // IsScopeChanged: nothing given and nothing stored is an error.
        let scope_changed = if scope_given {
            foreign || crit.scope.is_empty() || crit.scope != scope
        } else if crit.scope.is_empty() {
            return Err(EC_NOT_INITIALIZED);
        } else {
            false
        };
        let new_bytes = restriction.as_ref().map(|(b, _)| b.as_slice());
        let stored = crit.restriction.as_deref().unwrap_or(RESTRICTION_TRUE);
        let restriction_changed = new_bytes.is_some_and(|b| b != stored);
        let state = new_state(flags, crit.state, scope_changed || restriction_changed);
        if state & st::REBUILD == 0 {
            return Ok(());
        }
        let new_scope = if scope_given { scope.clone() } else { crit.scope.clone() };
        if foreign {
            return Err(EC_NOT_FOUND);
        }
        let mut depth = 0;
        for f in &new_scope {
            if env.folders.get(*f).is_none() {
                return Err(EC_NOT_FOUND);
            }
            if env.folders.search(*f).is_some() {
                if new_scope.len() > 1 || state & st::RECURSIVE != 0 {
                    return Err(EC_SCOPE_VIOLATION);
                }
                depth = depth.max(nested_depth(env, *f, folder, 0)?);
            }
        }
        if depth + backlink_depth(env, folder, 0) >= MAX_NESTED_DEPTH {
            return Err(EC_NESTED_TOO_DEEP);
        }
        if restriction_changed {
            crit.restriction = new_bytes.map(<[u8]>::to_vec);
        }
        crit.scope = new_scope;
        crit.set_flags = flags;
        // The search finishes at once: Exchange's population task ends with the Rebuild bit cleared (and Running too
        // for a static search) and the kind of evaluation recorded (full text index or the table scan).
        let has_content = restriction_of(&crit).as_ref().is_some_and(has_content_restriction);
        let kind = if has_content && flags & F_NON_CONTENT_INDEXED == 0 { st::CI_TOTALLY } else { st::TWIR_TOTALLY };
        let mut done = state & !(st::REBUILD | st::TWIR_TOTALLY | st::CI_TOTALLY) | kind;
        if done & st::STATIC != 0 {
            done &= !st::RUNNING;
        }
        crit.state = done;
        // A static search keeps what it found now; a dynamic one is evaluated when read.
        crit.frozen = None;
        if done & st::STATIC != 0 {
            crit.frozen = Some(results_of(env, &crit, 0).await.iter().map(|i| i.item.id).collect());
        }
        self.save_criteria(env, &crit).await?;
        // The population task raises a SearchComplete notification when it ends.
        self.notify.search_complete(folder);
        Ok(())
    }

    async fn save_criteria(&mut self, env: &Env, crit: &SearchCriteria) -> Result<(), u32> {
        match env.store().save_search_criteria(env.account(), crit).await {
            Ok(()) => {
                self.folders_dirty = true;
                Ok(())
            }
            Err(e) => {
                tracing::warn!(error = %e, "SetSearchCriteria failed");
                Err(ec::GENERAL_FAILURE)
            }
        }
    }

    /// RopGetSearchCriteria.
    pub(crate) fn rop_get_search_criteria(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let logon = r.u8()?;
        let idx = r.u8()?;
        let _unicode = r.u8()? != 0;
        let want_restriction = r.u8()? != 0;
        let want_folders = r.u8()? != 0;
        let rop = id::GET_SEARCH_CRITERIA;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !env.folder_allows(folder, sd::READ_PROPERTY, true) {
            fail(w, rop, idx, crate::rop::EC_ACCESS_DENIED);
            return Ok(());
        }
        let Some(c) = env.folders.search(folder) else {
            fail(w, rop, idx, EC_NOT_SEARCH_FOLDER);
            return Ok(());
        };
        // Asking for the restriction implies reading the folders; no scope yet is ecNotInitialized.
        if c.scope.is_empty() {
            fail(w, rop, idx, EC_NOT_INITIALIZED);
            return Ok(());
        }
        ok(w, rop, idx);
        if want_restriction {
            let b = c.restriction.as_deref().unwrap_or(RESTRICTION_TRUE);
            w.u16(b.len() as u16).bytes(b);
        } else {
            w.u16(0);
        }
        w.u8(logon);
        if want_folders {
            w.u16(c.scope.len() as u16);
            for f in &c.scope {
                crate::ids::fid_for_folder_row(*f).write(w);
            }
        } else {
            w.u16(0);
        }
        w.u32(c.state);
        Ok(())
    }
}

#[allow(unused_imports)]
use Obj as _;

/// The most messages [`folder_items`] returns.
pub const MAX_FOLDER_ITEMS: usize = 20_000;

/// The messages of a search folder, newest first, evaluated by the engine RopGetContentsTable uses (`results`): the stored
/// restriction over the scope (and its subfolders for a recursive search) with the same property source, so a search folder
/// shows the same messages to Outlook (MAPI), to OWA and to the /mail/ client. For protocol crates that run no MAPI session
/// `Ok(None)`: the folder is not a search folder of the account.
pub async fn folder_items(state: &ex_http::AppState, account: &ex_store::Account, folder: i64) -> Result<Option<Vec<ex_store::Item>>, ex_store::Error> {
    let identity = std::sync::Arc::new(crate::ids::MailboxIdentity::new(account.id, &account.primary_address, &account.display_name, &state.config.hostname));
    let named = crate::named::NamedMap::default();
    named.load(&state.store, account.id).await;
    let folders = std::sync::Arc::new(crate::env::Folders::load(&state.store, account.id).await?);
    if folders.search(folder).is_none() {
        return Ok(None);
    }
    let access = std::sync::Arc::new(crate::rights::Access::owner(account.id, account.display_name.clone(), identity.address_book_entry_id()));
    let env = Env { state: state.clone(), identity, named: std::sync::Arc::new(named), folders, cpid: 1252, access, public: false };
    let mut items: Vec<ex_store::Item> = results(&env, folder).await.into_iter().map(|v| v.item).collect();
    items.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id)));
    items.truncate(MAX_FOLDER_ITEMS);
    Ok(Some(items))
}

/// The property tag of the category list (`PidNameKeywords`) in a mailbox, registering the name when the mailbox has not used it
/// yet.
pub async fn keywords_tag(store: &ex_store::Store, account_id: i64) -> Option<crate::props::PropTag> {
    let def = crate::view::keywords_def();
    let map = crate::named::NamedMap::default();
    let id = map.ids_for(store, account_id, &[def.key()], true).await.first().copied().flatten()?;
    Some(crate::props::PropTag::new(id, def.ptype))
}
