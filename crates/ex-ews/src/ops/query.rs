//! FindItem: restrictions, sorting, paging views and CalendarView.

use super::{close, message, open, require, typed_children};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    mime::{self, MimeDoc},
    props,
    render::{self, Shape, resolve_folder, visible_categories},
    xml::{NS_T, Node, Out},
};
use chrono::{DateTime, Utc};
use ex_store::{Flags, IndexTerm, Item, PropBlob};
use ex_rules::props::PropValue;
use serde_json::Value;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// The free text of a `QueryString`: words and quoted phrases, all of which
/// have to be found; a word matches the start of a word of the text ("tes" finds "Test", "est" does not), a phrase a part of it.
/// `kind:` qualifiers keep only their value, `AND` is the default operator (the way `ex-eas` Search reads its `FreeText`).
#[derive(Debug, Clone)]
pub struct QueryTerms(Vec<(String, bool)>);

impl QueryTerms {
    /// `None` when the text holds nothing to search for.
    pub fn parse(text: &str) -> Option<QueryTerms> {
        let mut terms: Vec<(String, bool)> = Vec::new();
        let mut cur = String::new();
        let mut quoted = false;
        let push = |cur: &mut String, phrase: bool, terms: &mut Vec<(String, bool)>| {
            let t = cur.trim().to_lowercase();
            cur.clear();
            if !t.is_empty() {
                terms.push((t, phrase));
            }
        };
        for c in text.chars() {
            match c {
                '"' => {
                    push(&mut cur, quoted, &mut terms);
                    quoted = !quoted;
                }
                c if c.is_whitespace() && !quoted => push(&mut cur, false, &mut terms),
                c => cur.push(c),
            }
        }
        push(&mut cur, quoted, &mut terms);
        let terms: Vec<(String, bool)> = terms
            .into_iter()
            .filter(|(t, p)| *p || t != "and")
            .flat_map(|(t, p)| {
                if p {
                    vec![(t, p)]
                } else {
                    let v = t.rsplit(':').next().unwrap_or(&t).to_owned();
                    v.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| (w.to_owned(), false)).collect()
                }
            })
            .collect();
        (!terms.is_empty()).then_some(QueryTerms(terms))
    }

    /// The words of the query, lowercase (`SearchTerms` of OWA's answer).
    pub fn words(&self) -> Vec<String> {
        self.0.iter().map(|(t, _)| t.clone()).collect()
    }

    /// Every word starts a word of `hay`, every phrase is a part of it; `hay` is lowercase.
    pub fn matches(&self, hay: &str) -> bool {
        self.0.iter().all(|(t, phrase)| {
            if *phrase { hay.contains(t.as_str()) } else { hay.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(t.as_str())) }
        })
    }

    /// Whether the item is found: the text searched is the summary (subject, sender, recipients) and, when the message was
    /// parsed, the addresses and display names, the body text and the attachment names.
    pub fn matches_item(&self, item: &Item, doc: Option<&MimeDoc>) -> bool {
        self.matches(&Self::haystack(&item.subject, &item.from_addr, &item.to_addrs, doc))
    }

    /// The lowercase text a query is matched against (see [`QueryTerms::matches_item`]).
    pub fn haystack(subject: &str, from: &str, to: &str, doc: Option<&MimeDoc>) -> String {
        let mut hay = format!("{subject} {from} {to}");
        if let Some(d) = doc {
            for p in d.from.iter().chain(&d.sender).chain(&d.to).chain(&d.cc) {
                hay.push(' ');
                hay.push_str(&p.name);
                hay.push(' ');
                hay.push_str(&p.email);
            }
            match (&d.text, &d.html) {
                (Some(t), _) => {
                    hay.push(' ');
                    hay.push_str(t);
                }
                (None, Some(h)) => {
                    hay.push(' ');
                    hay.push_str(&mime::html_to_text(h));
                }
                _ => {}
            }
            for a in &d.attachments {
                hay.push(' ');
                hay.push_str(&a.name);
            }
        }
        hay.to_lowercase()
    }

    /// The constraints the full-text index (`Store::search_candidates`) can apply for this query: only ones that never
    /// exclude an item `matches` accepts. Terms that cannot be expressed are left out (the matcher still checks them).
    ///
    /// * A word matches the start of a word of the text: a prefix term.
    /// * A phrase is a part of the text, which may begin and end inside words. Words of it that are delimited by
    ///   non-alphanumeric characters on both sides inside the phrase are whole words of the text, a word delimited only
    ///   before it starts a word of the text; the others (cut at the phrase start or alone) say nothing about words.
    pub fn index_terms(&self) -> Vec<IndexTerm> {
        index_terms_of(&self.0)
    }
}

/// The items of a folder a query has to look at, in UID order, and the ids the full-text index gave for it. Only those rows are read: a
/// search over a mailbox of 100,000 messages must not load them all to find a few. Without an answer of the index (`None`): all items.
pub(super) async fn items_for_query(ctx: &Ctx, folder_id: i64, query: &QueryTerms) -> R<(Vec<Item>, Option<HashSet<i64>>)> {
    let found = ctx.store().search_candidates(ctx.aid(), &[folder_id], &query.index_terms()).await.ok().flatten();
    let Some(ids) = &found else { return Ok((ctx.store().items(ctx.aid(), folder_id).await?, None)) };
    let wanted: Vec<i64> = ids.iter().copied().collect();
    let mut items: Vec<Item> = ctx.store().items_by_ids(ctx.aid(), &wanted).await?.into_values().collect();
    // As `Store::items` lists a folder; an item may have moved since the index was asked.
    items.retain(|i| i.folder_id == folder_id && !i.flags.contains(Flags::ASSOCIATED));
    items.sort_by_key(|i| i.uid);
    Ok((items, found))
}

/// [`QueryTerms::index_terms`] for the terms (lowercase text, is a phrase) of any query that is read like a
/// `QueryString`: ActiveSync's `FreeText` has the same word and phrase semantics.
pub fn index_terms_of(terms: &[(String, bool)]) -> Vec<IndexTerm> {
    {
        let mut out = Vec::new();
        for (t, phrase) in terms {
            if !*phrase {
                out.extend(IndexTerm::new(t, true));
                continue;
            }
            // The alphanumeric runs of the phrase with their byte offsets.
            let mut runs: Vec<(usize, usize)> = Vec::new();
            for (i, c) in t.char_indices() {
                if !c.is_alphanumeric() {
                    continue;
                }
                match runs.last_mut() {
                    Some(r) if r.1 == i => r.1 = i + c.len_utf8(),
                    _ => runs.push((i, i + c.len_utf8())),
                }
            }
            for (a, b) in runs {
                // A run at the start of the phrase may be the end of a longer word: no constraint.
                if a > 0 {
                    // Ending inside the phrase it is a whole word, at the end of the phrase the start of a word.
                    out.extend(IndexTerm::new(&t[a..b], b == t.len()));
                }
            }
        }
        // Distinct terms only: the index query takes at most `MAX_TERMS` of them.
        let mut seen = std::collections::HashSet::new();
        out.retain(|t| seen.insert(t.clone()));
        out
    }
}

/// Version of the text [`QueryTerms::haystack`] builds; raise it whenever that text changes (an index built with another
/// version is dropped and rebuilt).
pub const SEARCH_INDEX_VERSION: u32 = 1;

pub fn index_text(subject: &str, from: &str, to: &str, raw: Option<&[u8]>) -> String {
    let doc = raw.map(|r| mime::parse_doc(r, false));
    QueryTerms::haystack(subject, from, to, doc.as_ref())
}

/// Turns on the store's full-text candidate index for `QueryString` searches (FindItem). Call once at start-up: the
/// index is then kept current by the store and filled in the background; searches use it only as a filter in front
/// of [`QueryTerms::matches_item`], so their results are those of the scan.
pub async fn enable_search_index(store: &ex_store::Store) -> Result<(), ex_store::Error> {
    store.enable_text_index(SEARCH_INDEX_VERSION, index_text).await
}

/// `FindCountLimit`.
const FIND_LIMIT: usize = 1000;
/// Longest a FindItem looks at message bodies. For a QueryString this is Exchange's `GlobalSettingsSchema.SearchTimeout`
/// (`SearchTimeoutInMilliseconds`, default one minute): the wait for the search folder to be populated, after which
/// `FindItem.GetErrorServiceResultException` answers `ErrorTimeoutExpired` (resource `ErrorSearchTimeoutExpired`) unless the
/// client accepts partial results. For a Restriction that needs bodies Exchange has no such limit in EWS; there the
/// bound is exmail's own, protecting the server, and it also fails instead of answering with fewer items.
const SEARCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Messages parsed between two looks at the clock; the task also yields to the runtime then.
const PARSE_BATCH: usize = 64;
/// Occurrences of one series listed in a CalendarView.
const CALENDAR_VIEW_LIMIT: usize = 2000;

/// Items a CalendarView could not show, logged once per request (the view itself goes on without them).
#[derive(Default)]
struct ViewSkips {
    /// Calendar items without a usable start time.
    no_start: Vec<i64>,
    /// Series that cannot be expanded: (item, reason).
    bad_series: Vec<(i64, String)>,
}

impl ViewSkips {
    fn log(&self, account: i64, folder: i64) {
        // The store's calendar view restricts on the start and end times, so an item without them is simply not in it.
        // exmail says so, so a calendar that looks incomplete can be traced to the item.
        const SHOWN: usize = 5;
        if !self.no_start.is_empty() {
            let ids: Vec<_> = self.no_start.iter().take(SHOWN).collect();
            tracing::warn!(account, folder, count = self.no_start.len(), ?ids, "CalendarView: calendar items without a start time are not in the view");
        }
        for (id, why) in self.bad_series.iter().take(SHOWN) {
            tracing::warn!(account, folder, item = id, reason = %why, "CalendarView: the recurring item cannot be expanded and is not in the view");
        }
        if self.bad_series.len() > SHOWN {
            tracing::warn!(account, folder, count = self.bad_series.len(), "CalendarView: more recurring items that cannot be expanded");
        }
    }
}

/// The items one stored calendar item stands for in the window `[from, to)`: its occurrences when it recurs, itself when it
/// overlaps the window. `None` when it is not in the window. Cheap for the usual item: a single appointment outside the window is
/// rejected from its stored `start` and `end` alone, without reading the rest of its properties.
fn calendar_variants<'a>(it: &'a Item, from: DateTime<Utc>, to: DateTime<Utc>, skipped: &mut ViewSkips) -> Option<Vec<Cow<'a, Item>>> {
    let time = |k: &str| it.props.get(k).and_then(Value::as_str).and_then(props::parse_dt);
    let recurs = it.props.get("recurrence").is_some_and(|r| !r.is_null());
    if !recurs && let Some(start) = time("start") {
        let o = ex_cal::Occurrence { start, end: time("end").unwrap_or(start), original_start: start, all_day: false, exception: None };
        if !o.overlaps(from, to) {
            return None;
        }
    }
    let c = ex_pim::CalendarItem::from_props(&it.props);
    if c.start.is_none() {
        if it.item_class.starts_with("IPM.Appointment") {
            skipped.no_start.push(it.id);
        }
        return None;
    }
    if c.recurrence.is_some() {
        let series = match ex_cal::Series::from_item(&c) {
            Ok(s) => s,
            Err(e) => {
                skipped.bad_series.push((it.id, e.to_string()));
                return None;
            }
        };
        let occs = series.occurrences_limited(from, to, CALENDAR_VIEW_LIMIT);
        return Some(occs.iter().map(|o| Cow::Owned(props::occurrence_item(it, &c, o))).collect());
    }
    let occs = ex_cal::expand_limited(&c, from, to, 1);
    if occs.is_empty() { None } else { Some(vec![Cow::Borrowed(it)]) }
}

#[derive(Debug, Clone, PartialEq)]
pub enum V {
    S(String),
    B(bool),
    I(i64),
    F(f64),
    D(DateTime<Utc>),
    L(Vec<String>),
    N,
}

/// One matched row: the source item index, the item (an occurrence for a CalendarView), the values of the
/// request's sort keys, and for a grouped query the group key with the value of the aggregate property.
type QueryRow<'a> = (usize, Cow<'a, Item>, Vec<V>, Option<(V, Option<V>)>);

pub struct Row<'a> {
    pub item: &'a Item,
    pub doc: Option<&'a MimeDoc>,
    /// Values of the extended properties the restriction or sort order names, by `ExtUri::canonical`.
    pub ext: Option<&'a HashMap<String, V>>,
    /// The `PidTagSentRepresentingEmailAddress` of the senders that are mailboxes of this organization, by lower-case
    /// SMTP address: the sender's EX address (legacy DN), which is the value `message:From` sorts by. `None` when the
    /// request does not sort by the sender.
    pub ex_senders: Option<&'a HashMap<String, String>>,
    /// The stored message size (`PidTagMessageSize`, `ex_store::msgsize`) of the item.
    pub size: i64,
}

fn field_key(n: &Node) -> Option<String> {
    match n.name.as_str() {
        "FieldURI" => n.attr("FieldURI").map(str::to_ascii_lowercase),
        "IndexedFieldURI" => n.attr("FieldURI").map(str::to_ascii_lowercase),
        "ExtendedFieldURI" => crate::extprops::ExtUri::parse(n).ok().map(|u| u.canonical()),
        _ => None,
    }
}

fn needs_doc(key: &str) -> bool {
    matches!(
        key,
        "item:body" | "item:hasattachments" | "item:importance" | "item:displayto" | "item:displaycc" | "message:torecipients"
            | "message:ccrecipients" | "message:bccrecipients" | "message:isreadreceiptrequested"
    )
}

fn tree_reads_size(n: &Node) -> bool {
    field_key(n).is_some_and(|k| k == "item:size" || k == "ext:0x0e08") || n.children.iter().any(tree_reads_size)
}

fn tree_needs_doc(n: &Node) -> bool {
    field_key(n).is_some_and(|k| needs_doc(&k)) || n.children.iter().any(tree_needs_doc)
}

fn people_str(l: &[mime::Person]) -> String {
    l.iter().map(|p| format!("{} <{}>", p.name, p.email)).collect::<Vec<_>>().join("; ")
}

/// The first address of a stored `From`/`To` summary (`Item::from_addr`, comma or semicolon separated).
fn first_address(s: &str) -> &str {
    s.split([',', ';']).next().unwrap_or(s).trim()
}

/// The value `message:From` / `message:Sender` sorts by (see the `get` arm): the sender's stored address, with the
/// legacy DN of a sender that is a mailbox of this organization.
fn sender_key(row: &Row<'_>, from: bool) -> String {
    let addr = row
        .doc
        .and_then(|d| if from { d.from.as_ref() } else { d.sender.as_ref() })
        .map(|p| p.email.clone())
        .unwrap_or_else(|| first_address(&row.item.from_addr).to_owned());
    row.ex_senders.and_then(|m| m.get(&addr.to_ascii_lowercase())).cloned().unwrap_or(addr)
}

pub fn get(key: &str, row: &Row<'_>) -> V {
    let it = row.item;
    // A property the restriction / sort order named as an ExtendedFieldURI (see `ext_of_item`).
    if key.starts_with("ext:")
        && let Some(v) = row.ext.and_then(|m| m.get(key))
    {
        return v.clone();
    }
    match key {
        "item:subject" | "message:conversationtopic" => V::S(it.subject.clone()),
        "item:itemclass" => V::S(it.item_class.clone()),
        "item:datetimereceived" => V::D(it.received_at),
        "item:datetimesent" => V::D(it.sent_at.unwrap_or(it.received_at)),
        "item:datetimecreated" => V::D(it.received_at),
        "item:size" => V::I(row.size),
        "item:categories" => V::L(visible_categories(it).into_iter().map(str::to_owned).collect()),
        "message:isread" => V::B(it.flags.contains(Flags::SEEN)),
        "item:isdraft" => V::B(it.flags.contains(Flags::DRAFT)),
        "message:internetmessageid" => it.message_id.clone().map_or(V::N, V::S),
        // A sender of
        // this organization keeps its EX address (legacy DN) in those properties; EWS renders the SMTP address
        // (`FromProperty.GetParticipantSmtpAddressPropertyDefinition`), which is why the rendered values look
        // unrelated to the order.
        "message:from" => V::S(sender_key(row, true)),
        "message:sender" => V::S(sender_key(row, false)),
        "item:hasattachments" => row.doc.map_or(V::N, |d| V::B(!d.attachments.is_empty())),
        // Lab: Importance compares as the ordinal of PidTagImportance (Low 0 < Normal 1 < High 2).
        "item:importance" => match row.doc {
            Some(d) => V::I(importance_rank(d.importance.as_deref().unwrap_or("Normal"))),
            // Appointments and tasks keep it in their props.
            None => V::I(importance_rank(props::view(it).get("Importance").and_then(Value::as_str).unwrap_or("Normal"))),
        },
        "message:torecipients" => V::S(match row.doc {
            Some(d) => people_str(&d.to),
            None => it.to_addrs.clone(),
        }),
        "item:displayto" => V::S(match row.doc {
            Some(d) => render::display_names(&d.to),
            None => it.to_addrs.clone(),
        }),
        "item:displaycc" => row.doc.map_or(V::N, |d| V::S(render::display_names(&d.cc))),
        "message:ccrecipients" => row.doc.map_or(V::N, |d| V::S(people_str(&d.cc))),
        "message:bccrecipients" => row.doc.map_or(V::N, |d| V::S(people_str(&d.bcc))),
        "message:isreadreceiptrequested" => row.doc.map_or(V::N, |d| V::B(d.read_receipt_to.is_some())),
        "item:body" => match row.doc {
            Some(d) => V::S(d.text.clone().or_else(|| d.html.clone()).unwrap_or_default()),
            None => props::view(it).get("Body").and_then(Value::as_str).map_or(V::N, |b| V::S(b.to_owned())),
        },
        "ext:0x0e07" => {
            let mut f = 0;
            if it.flags.contains(Flags::SEEN) {
                f |= 1;
            }
            if it.flags.contains(Flags::DRAFT) {
                f |= 8;
            }
            V::I(f)
        }
        "ext:0x1090" => V::I(it.flags.follow_up_status().into()),
        "ext:0x0e08" => V::I(row.size),
        k if k.starts_with("ext:") => V::N,
        k => {
            // calendar:* and contacts:* come from props by element name.
            let name = k.split_once(':').map_or(k, |x| x.1);
            let Some((pn, kind)) = props::CAL.iter().chain(props::CONTACT).chain(props::TASK).find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(n, k)| (*n, *k)) else {
                return V::N;
            };
            match props::view(it).get(pn).cloned().unwrap_or(Value::Null) {
                Value::String(s) => match props::parse_dt(&s) {
                    Some(d) if kind == props::K::Dt => V::D(d),
                    _ => V::S(s),
                },
                Value::Bool(b) => V::B(b),
                Value::Number(n) => V::I(n.as_i64().unwrap_or(0)),
                _ => V::N,
            }
        }
    }
}

/// `Importance` text as `PidTagImportance`.
fn importance_rank(s: &str) -> i64 {
    match s.trim().to_ascii_lowercase().as_str() {
        "low" => 0,
        "high" => 2,
        _ => 1,
    }
}

/// Every `ExtendedFieldURI` below `n` (a restriction expression or sort order), parsed and validated as Exchange's
/// `PropertyPath.Parse` does.
fn collect_ext_uris(n: &Node, out: &mut Vec<crate::extprops::ExtUri>) -> R<()> {
    if n.name == "ExtendedFieldURI" {
        let u = crate::extprops::ExtUri::parse(n)?;
        u.validate()?;
        out.push(u);
        return Ok(());
    }
    for c in &n.children {
        collect_ext_uris(c, out)?;
    }
    Ok(())
}

/// The value of one item's extended property: the store's own fields for the built-in tags, else the property overlay
/// (`ExtendedPropertyProperty.ToServiceObjectForPropertyBag`). `id` is the mailbox's id of a named property.
fn ext_of_item(item: &Item, size: i64, uri: &crate::extprops::ExtUri, id: Option<u16>, blobs: &[PropBlob]) -> V {
    let mut flags = 0;
    if item.flags.contains(Flags::SEEN) {
        flags |= 1;
    }
    if item.flags.contains(Flags::DRAFT) {
        flags |= 8;
    }
    let v = match uri.tag_id() {
        // PidTagSubject, PidTagMessageClass, PidTagMessageSizeExtended, PidTagMessageFlags, PidTagFlagStatus.
        Some(0x0037) => Some(PropValue::Unicode(item.subject.clone())),
        Some(0x001A) => Some(PropValue::Unicode(item.item_class.clone())),
        Some(0x0E08) => Some(PropValue::I64(size)),
        Some(0x0E07) => Some(PropValue::I32(flags)),
        Some(0x1090) => Some(PropValue::I32(item.flags.follow_up_status())),
        // A tag path with one of these tags, or a named property: the overlay holds the stored value.
        _ => id.and_then(|id| crate::extprops::value_in(blobs, id, uri.mapi_type)),
    };
    v.as_ref().map_or(V::N, pv_to_v)
}

/// A stored property value as a restriction / sort value.
fn pv_to_v(v: &PropValue) -> V {
    use PropValue as P;
    match v {
        P::I16(x) => V::I(i64::from(*x)),
        P::I32(x) => V::I(i64::from(*x)),
        P::I64(x) | P::Currency(x) => V::I(*x),
        P::F32(x) => V::F(f64::from(*x)),
        P::F64(x) | P::AppTime(x) => V::F(*x),
        P::Bool(b) => V::B(*b),
        P::Unicode(s) => V::S(s.clone()),
        P::Str8(b) => V::S(String::from_utf8_lossy(b).into_owned()),
        P::SysTime(t) => crate::extprops::time_of(*t).map_or(V::N, V::D),
        P::Guid(g) => V::S(g.to_string()),
        P::MvUnicode(l) => V::L(l.clone()),
        _ => V::N,
    }
}

fn coerce(like: &V, s: &str) -> V {
    match like {
        V::B(_) => V::B(crate::xml::parse_bool(s).unwrap_or(false)),
        V::I(_) => match s.trim() {
            t @ ("Low" | "Normal" | "High") => V::I(importance_rank(t)),
            t => t.parse().map(V::I).unwrap_or(V::N),
        },
        V::F(_) => s.trim().parse().map(V::F).unwrap_or(V::N),
        V::D(_) => props::parse_dt(s).map(V::D).unwrap_or(V::N),
        _ => V::S(s.to_owned()),
    }
}

fn compare(a: &V, b: &V) -> Option<Ordering> {
    match (a, b) {
        (V::S(x), V::S(y)) => Some(x.to_lowercase().cmp(&y.to_lowercase())),
        (V::B(x), V::B(y)) => Some(x.cmp(y)),
        (V::I(x), V::I(y)) => Some(x.cmp(y)),
        (V::F(x), V::F(y)) => x.partial_cmp(y),
        (V::D(x), V::D(y)) => Some(x.cmp(y)),
        (V::L(l), V::S(y)) => l.iter().any(|x| x.eq_ignore_ascii_case(y)).then_some(Ordering::Equal).or(Some(Ordering::Less)),
        _ => None,
    }
}

fn operand(n: &Node) -> Option<&Node> {
    n.children.iter().find(|c| c.ns == NS_T && field_key(c).is_some())
}

fn constant(n: &Node) -> Option<String> {
    // `Contains` carries `t:Constant` directly; comparisons wrap it in `t:FieldURIOrConstant`.
    let holder = n.t("FieldURIOrConstant").unwrap_or(n);
    holder.t("Constant").and_then(|k| k.attr("Value")).map(str::to_owned)
}

/// Evaluates a restriction expression against one item.
pub fn eval(expr: &Node, row: &Row<'_>) -> R<bool> {
    let bad = || EwsError::new("ErrorInvalidRestriction");
    Ok(match expr.name.as_str() {
        "And" => {
            let mut r = true;
            for c in typed_children(Some(expr)) {
                r &= eval(c, row)?;
            }
            r
        }
        "Or" => {
            let mut r = false;
            for c in typed_children(Some(expr)) {
                r |= eval(c, row)?;
            }
            r
        }
        "Not" => !eval(typed_children(Some(expr)).first().ok_or_else(bad)?, row)?,
        "Exists" => {
            let f = operand(expr).and_then(field_key).ok_or_else(bad)?;
            !matches!(get(&f, row), V::N)
        }
        "IsEqualTo" | "IsNotEqualTo" | "IsGreaterThan" | "IsGreaterThanOrEqualTo" | "IsLessThan" | "IsLessThanOrEqualTo" => {
            let f = operand(expr).and_then(field_key).ok_or_else(bad)?;
            let lhs = get(&f, row);
            let rhs_raw = match expr.t("FieldURIOrConstant") {
                Some(c) if c.t("Constant").is_some() => constant(expr).ok_or_else(bad)?,
                Some(c) => {
                    // field-to-field comparison
                    let g = c.children.first().and_then(field_key).ok_or_else(bad)?;
                    match get(&g, row) {
                        V::S(s) => s,
                        V::B(b) => b.to_string(),
                        V::I(i) => i.to_string(),
                        V::F(f) => f.to_string(),
                        V::D(d) => props::fmt_dt(d),
                        _ => String::new(),
                    }
                }
                None => return Err(bad()),
            };
            // A constant that is not a valid value of the property's type is ErrorInvalidValueForProperty.
            if matches!(lhs, V::B(_)) && crate::xml::parse_bool(&rhs_raw).is_none() {
                let mut e = EwsError::new("ErrorInvalidValueForProperty");
                e.message = "The specified value is invalid for property.".into();
                let mut o = Out::new();
                // Lab: the property is named the way the request spelled it.
                o.empty("t:FieldURI", &[("FieldURI", operand(expr).and_then(|n| n.attr("FieldURI")).unwrap_or(f.as_str()))]);
                e.message_xml = Some(o.finish());
                return Err(e);
            }
            let rhs = coerce(&lhs, &rhs_raw);
            let ord = compare(&lhs, &rhs);
            match (expr.name.as_str(), ord) {
                ("IsEqualTo", o) => o == Some(Ordering::Equal),
                ("IsNotEqualTo", o) => o != Some(Ordering::Equal),
                ("IsGreaterThan", Some(o)) => o == Ordering::Greater,
                ("IsGreaterThanOrEqualTo", Some(o)) => o != Ordering::Less,
                ("IsLessThan", Some(o)) => o == Ordering::Less,
                ("IsLessThanOrEqualTo", Some(o)) => o != Ordering::Greater,
                _ => false,
            }
        }
        "Contains" => {
            let f = operand(expr).and_then(field_key).ok_or_else(bad)?;
            let needle = constant(expr).ok_or_else(bad)?;
            // `ContainmentComparison` (Types.xsd): only `Exact` is case sensitive.
            let exact_case = expr.attr("ContainmentComparison") == Some("Exact");
            let norm = |s: &str| if exact_case { s.to_owned() } else { s.to_lowercase() };
            let needle = norm(&needle);
            let test = |hay: &str| {
                let h = norm(hay);
                match expr.attr("ContainmentMode").unwrap_or("Substring") {
                    "FullString" => h == needle,
                    "Prefixed" => h.starts_with(&needle),
                    "PrefixOnWords" => h.split_whitespace().any(|w| w.starts_with(&needle)),
                    "ExactPhrase" | "Substring" => h.contains(&needle),
                    _ => h.contains(&needle),
                }
            };
            match get(&f, row) {
                V::S(s) => test(&s),
                V::L(l) => l.iter().any(|x| test(x)),
                _ => false,
            }
        }
        "Excludes" => true,
        other => return Err(EwsError::msg("ErrorInvalidRestriction", format!("Unsupported restriction element {other}."))),
    })
}

fn sort_value(key: &str, row: &Row<'_>) -> V {
    get(key, row)
}

/// `ViewFilter` of FindItem (`SearchUtil.GetViewQueryFilter`): `TaskActive` is "no CompleteDate and no FlagCompleteTime",
/// `TaskCompleted` the opposite (or `FlagStatus` Complete), `TaskOverdue` a due date before today on an active item. exmail keeps
/// no flag-complete time or complete flag status, so only the task's `CompleteDate` counts. `Flagged` is `FlagStatus` Flagged,
/// `Unread` the unread bit.
fn view_keeps(view: &str, row: &Row<'_>) -> bool {
    let done = !matches!(get("task:completedate", row), V::N) || row.item.flags.contains(Flags::FLAG_COMPLETE);
    match view {
        "TaskActive" => !done,
        "TaskCompleted" => done,
        "TaskOverdue" => !done && matches!(get("task:duedate", row), V::D(d) if d.date_naive() < Utc::now().date_naive()),
        "Flagged" => row.item.flags.contains(Flags::FLAGGED),
        "Unread" => !row.item.flags.contains(Flags::SEEN),
        _ => true,
    }
}

/// Lab: the paging checks answer in the response message, not as a fault.
fn find_item_error(e: EwsError) -> R<String> {
    let mut o = Out::new();
    open(&mut o, "FindItem");
    message(&mut o, "FindItemResponseMessage", Err(e));
    close(&mut o, "FindItem");
    Ok(o.finish())
}

// ------------------------------------------------------------ grouping

/// `<m:GroupBy>` of FindItem.
struct GroupSpec {
    /// `item:...` / `calendar:...` / `ext:...` key of the property items are grouped by.
    key: String,
    /// `GroupBy@Order="Descending"`: the order of the groups.
    desc: bool,
    /// The `AggregateOn` property and whether the aggregate is `Maximum` (else `Minimum`).
    aggregate: Option<(String, bool)>,
}

impl GroupSpec {
    /// `FindItem.PreExecuteCommand`: `Request.Grouping`. A path that does not name a property fails with
    /// `ErrorUnsupportedPathForSortGroup` (`GroupByType.GroupByPropertyDefinition`).
    fn parse(req: &Node) -> R<Option<GroupSpec>> {
        let Some(g) = req.m("GroupBy") else { return Ok(None) };
        crate::uricaps::check_sort_path(g)?;
        let key = g.children.iter().find_map(field_key).ok_or_else(unsupported_group_path)?;
        if let Some(a) = g.t("AggregateOn") {
            crate::uricaps::check_sort_path(a)?;
        }
        let aggregate = g.t("AggregateOn").and_then(|a| {
            let key = a.children.iter().find_map(field_key)?;
            Some((key, a.attr("Aggregate") != Some("Minimum")))
        });
        Ok(Some(GroupSpec { key, desc: g.attr("Order") == Some("Descending"), aggregate }))
    }

    /// The properties whose values are read from the parsed message.
    fn needs_doc(&self) -> bool {
        needs_doc(&self.key) || self.aggregate.as_ref().is_some_and(|(k, _)| needs_doc(k))
    }
}

fn unsupported_group_path() -> EwsError {
    EwsError::msg("ErrorUnsupportedPathForSortGroup", "The property can not be used for sorting or grouping results.")
}

/// The value a group is identified by.
fn group_key_string(v: &V) -> String {
    let mut s = match v {
        V::S(s) => s.clone(),
        V::B(b) => b.to_string(),
        V::I(i) => i.to_string(),
        V::F(f) => f.to_string(),
        V::D(d) => props::fmt_dt(*d),
        V::L(l) => l.join(","),
        V::N => String::new(),
    };
    if s.chars().count() > 255 {
        s = s.chars().take(255).collect();
    }
    s
}

/// Group order comparison; a group whose aggregate property is missing sorts before the others.
fn compare_groups(a: &V, b: &V) -> Ordering {
    match (a, b) {
        (V::N, V::N) => Ordering::Equal,
        (V::N, _) => Ordering::Less,
        (_, V::N) => Ordering::Greater,
        _ => compare(a, b).unwrap_or(Ordering::Equal),
    }
}

// ------------------------------------------------------------ bookmarked paging

/// For one find key the position of the bookmark the last
/// IndexedPageView Beginning query of that key exported, so a repeat of the same query at the position the server
/// handed out seeks that bookmark instead of the row offset (`IndexedPageView.PositionBookmark`). A table that
/// cannot seek to the imported bookmark answers `MapiCannotSeekRowBookmark`.
fn paging_cache() -> &'static Mutex<HashMap<String, usize>> {
    static CACHE: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str) -> Option<usize> {
    paging_cache().lock().ok()?.get(key).copied()
}

fn cache_set(key: String, offset: usize) {
    if let Ok(mut cache) = paging_cache().lock() {
        if cache.len() >= 10_000 {
            cache.clear();
        }
        cache.insert(key, offset);
    }
}

/// `FindItem.BuildCachedPagingKey`: the caller, the mailbox, the query filter, the sort order and the folder.
fn cached_paging_key(ctx: &Ctx, folder: i64, view_filter: &str, restriction: Option<&Node>, query: Option<&str>, sorts: &[(String, bool)]) -> String {
    fn fingerprint(n: &Node, out: &mut String) {
        out.push('<');
        out.push_str(&n.name);
        for (k, v) in &n.attrs {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
        }
        out.push('>');
        for c in &n.children {
            fingerprint(c, out);
        }
    }
    let mut filter = String::new();
    if let Some(r) = restriction {
        fingerprint(r, &mut filter);
    }
    let sort: String = sorts.iter().map(|(k, d)| format!("{k}-{d}")).collect();
    format!("{}|{}|{view_filter}|{filter}|{}|{folder}", ctx.acct.primary_address, query.unwrap_or(""), sort)
}

pub async fn find_item(ctx: &Ctx, req: &Node) -> R<String> {
    let view_filter = req.attr("ViewFilter").unwrap_or("All");
    let shape = Shape::parse(req.m("ItemShape"), true)?;
    let parents = typed_children(Some(require(req.m("ParentFolderIds"), "ParentFolderIds")?));
    let restriction = req.m("Restriction").and_then(|r| r.children.first());
    let query = req.m("QueryString").and_then(|q| QueryTerms::parse(q.trimmed()));
    let query_text = req.m("QueryString").map(|q| q.trimmed()).unwrap_or("");
    let sorts: Vec<(String, bool)> = req
        .m("SortOrder")
        .map(|s| {
            s.all(NS_T, "FieldOrder")
                .filter_map(|f| {
                    let key = f.children.iter().find_map(field_key)?;
                    Some((key, f.attr("Order") == Some("Descending")))
                })
                .collect()
        })
        .unwrap_or_default();
    let cal = req.m("CalendarView");
    let cal_range = match cal {
        Some(c) => {
            let s = c.attr("StartDate").and_then(props::parse_dt);
            let e = c.attr("EndDate").and_then(props::parse_dt);
            match (s, e) {
                (Some(s), Some(e)) if s <= e => Some((s, e)),
                // Lab: a reversed window is a response-message error, not a fault.
                (Some(_), Some(_)) => {
                    let mut o = Out::new();
                    open(&mut o, "FindItem");
                    message(&mut o, "FindItemResponseMessage", Err(EwsError::msg("ErrorCalendarEndDateIsEarlierThanStartDate", "EndDate is earlier than StartDate")));
                    close(&mut o, "FindItem");
                    return Ok(o.finish());
                }
                _ => return Err(EwsError::msg("ErrorInvalidRequest", "The CalendarView StartDate or EndDate is invalid.")),
            }
        }
        None => None,
    };
    let indexed = req.m("IndexedPageItemView");
    let fractional = req.m("FractionalPageItemView");
    for v in [indexed, fractional, cal].into_iter().flatten() {
        if let Some(m) = v.attr("MaxEntriesReturned").and_then(|s| s.trim().parse::<i64>().ok())
            && m <= 0
        {
            return find_item_error(EwsError::msg("ErrorInvalidPagingMaxRows", "MaxEntriesReturned must be greater than zero."));
        }
    }
    if let Some(v) = indexed
        && v.attr("Offset").and_then(|s| s.trim().parse::<i64>().ok()).is_some_and(|o| o < 0)
    {
        return find_item_error(EwsError::msg("ErrorInvalidIndexedPagingParameters", "The specified indexed paging values are invalid."));
    }
    // Lab: a sort on PidTagSubject (PropertyTag 0x0037) is refused by the store ("Cannot sort a table"); other tags sort.
    if req.m("SortOrder").is_some_and(|s| {
        s.all(NS_T, "FieldOrder").any(|f| {
            f.t("ExtendedFieldURI").and_then(|u| u.attr("PropertyTag")).is_some_and(|t| u32::from_str_radix(t.trim_start_matches("0x").trim_start_matches("0X"), 16) == Ok(0x0037))
        })
    }) {
        return find_item_error(EwsError::msg("ErrorRestrictionTooComplex", "The restriction or sort order is too complex for this operation., Cannot sort a table."));
    }
    if !matches!(req.attr("Traversal"), None | Some("Shallow" | "SoftDeleted" | "Associated")) {
        return Err(EwsError::new("ErrorInvalidRequest"));
    }
    let associated = req.attr("Traversal") == Some("Associated");
    // The filter converters and `BaseGroupByType` check every path of the restriction, sort order and grouping
    // (`ErrorUnsupportedPathForQuery`, `ErrorInvalidPropertyForExists`, `ErrorUnsupportedPathForSortGroup`); the lab
    // answers them in the response message.
    if let Some(r) = restriction
        && let Err(e) = crate::uricaps::check_restriction(r, false)
    {
        return find_item_error(e);
    }
    if let Some(so) = req.m("SortOrder") {
        for f in so.all(NS_T, "FieldOrder") {
            if let Err(e) = crate::uricaps::check_sort_path(f) {
                return find_item_error(e);
            }
        }
    }
    let group = match GroupSpec::parse(req) {
        Ok(g) => g,
        Err(e) => return find_item_error(e),
    };
    if let Some(_g) = &group
        && associated
    {
        return find_item_error(EwsError::msg("ErrorInvalidOperation", "GroupBy is not supported on associated items."));
    }
    if group.is_some() && query.is_some() {
        return find_item_error(EwsError::msg("ErrorInvalidOperation", "Cannot use grouping with query search."));
    }
    let max_attr = |n: Option<&Node>| n.and_then(|v| v.attr("MaxEntriesReturned")).and_then(|s| s.parse::<usize>().ok());
    let want_doc = restriction.is_some_and(tree_needs_doc)
        || sorts.iter().any(|(k, _)| needs_doc(k))
        || group.as_ref().is_some_and(GroupSpec::needs_doc)
        || query.is_some();
    let indexed_beginning = indexed.is_some_and(|v| v.attr("BasePoint") != Some("End"));
    let cache_offset = indexed.and_then(|v| v.attr("Offset")).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    let paging_enabled = group.is_none() && indexed_beginning && parents.len() == 1;

    let mut o = Out::new();
    open(&mut o, "FindItem");
    for p in parents {
        let r: R<String> = async {
            let (ctx, folder) = resolve_folder(ctx, p, access::need::READ).await?;
            let paging_key = paging_enabled.then(|| cached_paging_key(&ctx, folder.id, view_filter, restriction, Some(query_text), &sorts));
            let use_bookmark = paging_key.as_ref().and_then(|k| cache_get(k)) == Some(cache_offset);
            // Lab: the SoftDeleted traversal (the dumpster contents table) answers ErrorInternalServerError: with a
            // bookmark for the key it cannot seek it ("Can't synchronize to custom bookmark."), without one the row
            // fetch itself fails ("Cannot query rows in a table.").
            if req.attr("Traversal") == Some("SoftDeleted") {
                let text = if use_bookmark {
                    "An internal server error occurred. The operation failed., Can't synchronize to custom bookmark."
                } else {
                    "An internal server error occurred. The operation failed., Cannot query rows in a table."
                };
                return Err(EwsError::msg("ErrorInternalServerError", text));
            }
            // The plain listing (no restriction, query or view filter; newest first or by delivery time) reads one page of the
            // folder in index order and counts the rest, instead of loading every item of the folder.
            let fast_order = match sorts.as_slice() {
                [] => Some((true, true)),
                [(k, d)] if k == "item:datetimereceived" => Some((*d, *d)),
                _ => None,
            }
            .filter(|_| {
                restriction.is_none()
                    && query.is_none()
                    && group.is_none()
                    && cal_range.is_none()
                    && !associated
                    && view_filter == "All"
                    && fractional.is_none()
                    && !folder.is_search()
                    && indexed.is_none_or(|v| v.attr("BasePoint") != Some("End"))
            });
            let mut fast_total: Option<usize> = None;
            // The items of the folder whose text can match the query, from the full-text index (`None`: scan them all).
            let mut candidates = None;
            let items = if associated {
                Vec::new()
            } else if render::is_todo_search(&folder) {
                render::todo_search_items(&ctx).await?
            } else if folder.is_search() {
                // A search folder lists the messages its criteria select (`SearchFolder` population); the MAPI engine
                // that answers RopGetContentsTable evaluates them (`ex_mapi::search::folder_items`).
                ex_mapi::search::folder_items(&ctx.state, &ctx.acct, folder.id).await?.unwrap_or_default()
            } else if let Some((desc, id_desc)) = fast_order {
                let offset = indexed.and_then(|v| v.attr("Offset")).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                let count = max_attr(indexed).unwrap_or(FIND_LIMIT).min(FIND_LIMIT);
                let total = ctx.store().count_listed(ctx.aid(), folder.id).await?.max(0) as usize;
                fast_total = Some(total);
                let (offset, count) = (i64::try_from(offset.min(total)).unwrap_or(i64::MAX), i64::try_from(count).unwrap_or(i64::MAX));
                ctx.store().items_page_by_received(ctx.aid(), folder.id, desc, id_desc, offset, count).await?
            } else if let Some((s, e)) = cal_range {
                // Only the items that can intersect the window (store migration 0021); `calendar_variants` stays the exact test.
                ctx.store().calendar_window(ctx.aid(), folder.id, s, e).await?
            } else if let Some(q) = query.as_ref().filter(|_| restriction.is_none()) {
                let (items, c) = items_for_query(&ctx, folder.id, q).await?;
                candidates = c;
                items
            } else {
                ctx.store().items(ctx.aid(), folder.id).await?
            };
            if cal_range.is_some() && !folder.folder_class.starts_with("IPF.Appointment") {
                return Err(EwsError::msg("ErrorCalendarFolderIsInvalidForCalendarView", "Cannot request CalendarView for the folder."));
            }
            // Extended properties the restriction / sort order names. Exchange resolves each path to a property definition
            // (`ExtendedPropertyUri.ToPropertyDefinition`), then reads the property of every row it tests.
            let mut ext_uris = Vec::new();
            if let Some(r) = restriction {
                collect_ext_uris(r, &mut ext_uris)?;
            }
            if let Some(so) = req.m("SortOrder") {
                collect_ext_uris(so, &mut ext_uris)?;
            }
            let ext_plan: Vec<(String, crate::extprops::ExtUri, Option<u16>)> = {
                let mut plan = Vec::new();
                for u in &ext_uris {
                    let key = u.canonical();
                    if plan.iter().any(|(k, _, _)| *k == key) {
                        continue;
                    }
                    let id = match u.tag_id() {
                        Some(t) => Some(t),
                        None => match u.named_key() {
                            Some(k) => ctx.store().named_property_ids(ctx.aid(), &[k], false).await.ok().and_then(|v| v.into_iter().next().flatten()),
                            None => None,
                        },
                    };
                    plan.push((key, u.clone(), id));
                }
                plan
            };
            let overlays: HashMap<i64, Vec<PropBlob>> = if ext_plan.is_empty() {
                HashMap::new()
            } else {
                let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
                ctx.store().item_overlays_by_ids(ctx.aid(), &ids).await.unwrap_or_default()
            };
            // The stored message size (`PidTagMessageSize`) of the items, when the restriction, sort or grouping reads it.
            let wants_size = restriction.is_some_and(tree_reads_size)
                || sorts.iter().any(|(k, _)| k == "item:size" || k == "ext:0x0e08")
                || group.as_ref().is_some_and(|g| g.key == "item:size" || g.key == "ext:0x0e08" || g.aggregate.as_ref().is_some_and(|(k, _)| k == "item:size" || k == "ext:0x0e08"))
                || ext_plan.iter().any(|(_, u, _)| u.tag_id() == Some(0x0E08));
            let sizes: HashMap<i64, i64> = if wants_size {
                let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
                ctx.store().message_sizes(ctx.aid(), &ids).await?
            } else {
                HashMap::new()
            };
            // A query with a restriction reads every item (the restriction is checked on each), but parses the candidates only.
            // Calendar views and the to-do search list items that are not the stored ones.
            if let Some(q) = &query
                && restriction.is_some()
                && cal_range.is_none()
                && !associated
                && !render::is_todo_search(&folder)
            {
                candidates = ctx.store().search_candidates(ctx.aid(), &[folder.id], &q.index_terms()).await.ok().flatten();
            }
            // Only the query is left to look at the body of items outside the candidates: skip parsing them.
            let docs_for_rows = restriction.is_some_and(tree_needs_doc)
                || sorts.iter().any(|(k, _)| needs_doc(k))
                || group.as_ref().is_some_and(GroupSpec::needs_doc);
            // The sort keys are read from the parsed document while it is at hand (see below), so a search over a huge folder
            // holds one parsed message at a time, not every message that matched.
            let keys: Vec<(String, bool)> = if !sorts.is_empty() {
                sorts.clone()
            } else if cal_range.is_some() {
                vec![("calendar:start".into(), false)]
            } else {
                // Lab: without a SortOrder FindItem lists the newest first (DateTimeReceived descending).
                vec![("item:datetimereceived".into(), true)]
            };
            // A From/Sender sort uses the stored participant address; for a sender of this organization that is its
            // EX address (see `sender_key`). Resolve the distinct senders once, not per row.
            let ex_senders: Option<HashMap<String, String>> =
                if sorts.iter().any(|(k, _)| k == "message:from" || k == "message:sender") {
                    let mut m = HashMap::new();
                    for it in &items {
                        let addr = first_address(&it.from_addr);
                        let key = addr.to_ascii_lowercase();
                        if key.is_empty() || m.contains_key(&key) {
                            continue;
                        }
                        if let Ok(Some(a)) = ctx.store().account_by_address(addr).await {
                            m.insert(key, ex_core::ids::legacy_dn(&a.primary_address));
                        }
                    }
                    Some(m)
                } else {
                    None
                };
            let started = std::time::Instant::now();
            let mut parsed = 0usize;
            let mut rows: Vec<QueryRow<'_>> = Vec::new();
            let mut skipped = ViewSkips::default();
            for (i, it) in items.iter().enumerate() {
                // The MIME document for restrictions, sorts and queries that need bodies / attachments. A query narrowed
                // by the index parses its candidates only. No size limit: Exchange has none, only `SEARCH_TIMEOUT`.
                let mut doc: Option<MimeDoc> = None;
                if want_doc && it.blob.is_some() && (docs_for_rows || candidates.as_ref().is_none_or(|c| c.contains(&it.id))) {
                    if let Ok(raw) = ctx.store().item_content(it).await {
                        let mut d = mime::parse_doc(&raw, false);
                        // The directory's display names of local recipients (what DisplayTo shows).
                        if sorts.iter().any(|(k, _)| k == "item:displayto" || k == "item:displaycc") {
                            Box::pin(render::resolve_local_names(&ctx, &mut d)).await;
                        }
                        doc = Some(d);
                    }
                    parsed += 1;
                    if parsed.is_multiple_of(PARSE_BATCH) {
                        if started.elapsed() > SEARCH_TIMEOUT {
                            return Err(EwsError::msg(
                                "ErrorTimeoutExpired",
                                "The search operation could not be completed within the allotted time limit. Please try to narrow down your scope to reduce the result set.",
                            ));
                        }
                        tokio::task::yield_now().await;
                    }
                }
                // The extended property values of this item (the same for every occurrence of a series).
                let ext_vals: Option<HashMap<String, V>> = if ext_plan.is_empty() {
                    None
                } else {
                    let blobs: &[PropBlob] = overlays.get(&it.id).map_or(&[], Vec::as_slice);
                    Some(ext_plan.iter().map(|(k, u, id)| (k.clone(), ext_of_item(it, sizes.get(&it.id).copied().unwrap_or(it.size), u, *id, blobs))).collect())
                };
                let variants: Vec<Cow<'_, Item>> = match cal_range {
                    Some((s, e)) => match calendar_variants(it, s, e, &mut skipped) {
                        Some(v) => v,
                        None => continue,
                    },
                    None => vec![Cow::Borrowed(it)],
                };
                for v in variants {
                    let row = Row { item: &v, doc: doc.as_ref(), ext: ext_vals.as_ref(), ex_senders: ex_senders.as_ref(), size: sizes.get(&v.id).copied().unwrap_or(v.size) };
                    if let Some(r) = restriction
                        && !eval(r, &row)?
                    {
                        continue;
                    }
                    if !view_keeps(view_filter, &row) {
                        continue;
                    }
                    if let Some(q) = &query
                        && (candidates.as_ref().is_some_and(|c| !c.contains(&v.id)) || !q.matches_item(&v, doc.as_ref()))
                    {
                        continue;
                    }
                    let sort_vals = keys.iter().map(|(k, _)| sort_value(k, &row)).collect();
                    // The group key and the aggregate over the group are read from the same row.
                    let group_vals = group.as_ref().map(|g| {
                        let key = get(&g.key, &row);
                        let aggregate = g.aggregate.as_ref().map(|(k, _)| get(k, &row));
                        (key, aggregate)
                    });
                    rows.push((i, v, sort_vals, group_vals));
                }
            }
            skipped.log(ctx.aid(), folder.id);
            // Sorting. The view is an index over the sort columns plus the message's unique key (creation order); a
            // view whose columns all run descending reads that index backwards, so rows with equal keys come newest first
            // there and oldest first in an ascending or mixed order (lab, OWA MailListItem sorted by From/Size/Importance/...).
            let ties_reversed = if sorts.is_empty() { cal_range.is_none() } else { sorts.iter().all(|(_, d)| *d) };
            rows.sort_by(|a, b| {
                for (n, (_, desc)) in keys.iter().enumerate() {
                    let ord = compare(&a.2[n], &b.2[n]).unwrap_or(Ordering::Equal);
                    let ord = if *desc { ord.reverse() } else { ord };
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                let by_id = a.1.id.cmp(&b.1.id);
                let by_id = if ties_reversed { by_id.reverse() } else { by_id };
                by_id.then_with(|| props::occurrence_start(&a.1).cmp(&props::occurrence_start(&b.1)))
            });
            // The groups are ordered by the aggregate of the AggregateOn
            // property over each group. The request's SortOrder orders the items inside a group: that order is
            // applied above and kept by this stable sort.
            if let Some(g) = &group {
                let aggregate_of = |r: &QueryRow<'_>| -> V {
                    match &r.3 {
                        Some((_, Some(a))) => a.clone(),
                        Some((key, None)) => key.clone(),
                        None => V::N,
                    }
                };
                rows.sort_by(|a, b| {
                    let ord = compare_groups(&aggregate_of(a), &aggregate_of(b));
                    if g.desc { ord.reverse() } else { ord }
                });
            }
            // A fast listing holds the requested page only; the count was read separately.
            let total = fast_total.unwrap_or(rows.len());
            let mut x = Out::new();
            if group.is_some() {
                // The MAPI row count of a grouped view
                // includes one header row per group, so IndexedPagingOffset (the row the query stopped at) runs
                // ahead of the item count, while TotalItemsInView is EstimatedItemCount (the matched items).
                let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
                for (ri, r) in rows.iter().enumerate() {
                    let key = r.3.as_ref().map(|(k, _)| group_key_string(k)).unwrap_or_default();
                    match groups.last_mut() {
                        Some((k, items)) if *k == key => items.push(ri),
                        _ => groups.push((key, vec![ri])),
                    }
                }
                let mut flat: Vec<(usize, Option<usize>)> = Vec::new();
                for (gi, (_, items)) in groups.iter().enumerate() {
                    flat.push((gi, None));
                    flat.extend(items.iter().map(|ri| (gi, Some(*ri))));
                }
                let offset = indexed.and_then(|v| v.attr("Offset")).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                let max = max_attr(indexed).unwrap_or(FIND_LIMIT).min(FIND_LIMIT);
                let start_raw = offset.min(flat.len());
                let mut page: Vec<(usize, Vec<usize>)> = Vec::new();
                let mut cur: Option<(usize, Vec<usize>)> = None;
                let mut left = max;
                let mut consumed = start_raw;
                for (at, (gi, item)) in flat.iter().enumerate().skip(start_raw) {
                    if left == 0 {
                        break;
                    }
                    match item {
                        None => {
                            if let Some(c) = cur.take() {
                                page.push(c);
                            }
                            cur = Some((*gi, Vec::new()));
                        }
                        Some(ri) => {
                            cur.get_or_insert_with(|| (*gi, Vec::new())).1.push(*ri);
                            left -= 1;
                        }
                    }
                    consumed = at + 1;
                }
                if let Some(c) = cur {
                    page.push(c);
                }
                let mut attrs: Vec<(&str, String)> = Vec::new();
                if indexed.is_some() {
                    attrs.push(("IndexedPagingOffset", consumed.to_string()));
                }
                attrs.push(("TotalItemsInView", total.to_string()));
                attrs.push(("IncludesLastItemInRange", (consumed >= flat.len()).to_string()));
                let attr_refs: Vec<(&str, &str)> = attrs.iter().map(|(k, v)| (*k, v.as_str())).collect();
                x.start("m:RootFolder", &attr_refs);
                x.start("t:Groups", &[]);
                for (index, (_, items)) in page.iter().enumerate() {
                    x.start("t:GroupedItems", &[]);
                    x.el("t:GroupIndex", &index.to_string());
                    x.start("t:Items", &[]);
                    for ri in items {
                        let (_, it, _, _) = &rows[*ri];
                        render::write_item(&ctx, &mut x, it, &shape).await?;
                    }
                    x.end("t:Items");
                    x.end("t:GroupedItems");
                }
                x.end("t:Groups");
                x.end("m:RootFolder");
                return Ok(x.finish());
            }
            // Paging.
            let (start, count, attrs): (usize, usize, Vec<(&str, String)>);
            // Lab: BasePoint End counts the offset from the last item; the page keeps the view's order.
            let mut from_end = false;
            if let Some(v) = indexed {
                let offset = v.attr("Offset").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                from_end = v.attr("BasePoint") == Some("End");
                start = offset.min(total);
                count = max_attr(Some(v)).unwrap_or(FIND_LIMIT).min(FIND_LIMIT);
                let shown = count.min(total - start);
                // Lab: an offset past the end is echoed (`IndexedPagingOffset` = `TotalItemsInView` = the offset) and
                // IncludesLastItemInRange is `offset + MaxEntriesReturned > total`, not `>=`.
                let beyond = offset > total;
                attrs = vec![
                    ("IndexedPagingOffset", (if beyond { offset } else { start + shown }).to_string()),
                    ("TotalItemsInView", (if beyond { offset } else { total }).to_string()),
                    ("IncludesLastItemInRange", (offset + count > total).to_string()),
                ];
            } else if let Some(v) = fractional {
                let num = v.attr("Numerator").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                let den = v.attr("Denominator").and_then(|s| s.parse::<usize>().ok()).filter(|d| *d > 0);
                let den = den.ok_or_else(|| EwsError::new("ErrorInvalidFractionalPagingParameters"))?;
                start = (total * num / den).min(total);
                count = max_attr(Some(v)).unwrap_or(FIND_LIMIT).min(FIND_LIMIT);
                let shown = count.min(total - start);
                attrs = vec![
                    ("NumeratorOffset", (if total == 0 { 0 } else { (start + shown) * den / total.max(1) }).to_string()),
                    ("AbsoluteDenominator", den.to_string()),
                    ("IncludesLastItemInRange", (start + shown >= total).to_string()),
                    ("TotalItemsInView", total.to_string()),
                ];
            } else {
                start = 0;
                count = max_attr(cal).unwrap_or(FIND_LIMIT).min(FIND_LIMIT);
                let shown = count.min(total);
                attrs = vec![("TotalItemsInView", total.to_string()), ("IncludesLastItemInRange", (shown >= total).to_string())];
            }
            let attr_refs: Vec<(&str, &str)> = attrs.iter().map(|(k, v)| (*k, v.as_str())).collect();
            x.start("m:RootFolder", &attr_refs);
            x.start("t:Items", &[]);
            let (skip, take) = if from_end { (total.saturating_sub(start).saturating_sub(count), count.min(total.saturating_sub(start))) } else { (start, count) };
            let skip = if fast_total.is_some() { 0 } else { skip };
            for (_, it, _, _) in rows.iter().skip(skip).take(take) {
                render::write_item(&ctx, &mut x, it, &shape).await?;
            }
            x.end("t:Items");
            x.end("m:RootFolder");
            if let Some(k) = &paging_key
                && let Some(off) = attrs.iter().find(|(name, _)| *name == "IndexedPagingOffset").and_then(|(_, v)| v.parse::<usize>().ok())
            {
                cache_set(k.clone(), off);
            }
            Ok(x.finish())
        }
        .await;
        message(&mut o, "FindItemResponseMessage", r);
    }
    close(&mut o, "FindItem");
    Ok(o.finish())
}
