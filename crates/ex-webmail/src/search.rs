//! Mail search: `GET /me/messages?$search="..."` (every listed folder) and
//! `GET /me/mailFolders/{id}/messages?$search="..."` (that folder), newest first, shaped like the message list.
//!
//! The matching is the store's search that EWS FindItem / OWA ExecuteSearch use ([`ex_ews::QueryTerms`]: every word
//! starts a word of the text, a quoted phrase is part of it; the text is subject, sender, recipients, body and
//! attachment names), narrowed first by the store's full-text candidate index (`Store::search_candidates`, filled at
//! start-up by `ex_eas::enable_search_index`). There is no index of our own.
//!
//! On top of it a small part of Outlook's KQL, each a filter that has to hold as well:
//! * `from:<text>`, `to:<text>`, `subject:<text>` (word-prefix match like the free text, on that field only; a quoted
//!   value is a phrase);
//! * `cc:<text>` (like `to:`, on the Cc recipients) and `category:<name>` (the item's categories, i.e. its keywords,
//!   compared whole and ignoring case; 365's Categories filter);
//! * `hasattachments:yes|true|no|false`;
//! * `isread:yes|no` (the Unread filter), `isflagged:yes|no`, `ismentioned:yes` (`X-Mentions` names the mailbox);
//! * `received:<date>` (that day), `received>=<date>`, `received><date>`, `received<=<date>`, `received<<date>`
//!   (dates `YYYY-MM-DD` or `M/D/YYYY`, days in the zone of `Prefer: outlook.timezone`, UTC without one).
//!
//! Bounds: at most [`MAX_RESULTS`] results (Outlook's `MaxResultsCountHint`, 250), at most [`MAX_FULL_READS`]
//! messages read whole and [`TIME_BUDGET`] per request. A search that runs out of budget answers what it found.

use crate::api::{self, Tree, error, ok_json, store_error};
use crate::messages::{self, ListFields};
use axum::{http::HeaderMap, http::StatusCode, response::Response};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use ex_ews::QueryTerms;
use ex_http::AppState;
use ex_store::{Account, Flags, Item};
use serde_json::json;
use std::collections::HashSet;
use std::time::Instant;

/// Most results of one search (OWA's `ExecuteSearch` `MaxResultsCountHint` default).
pub(crate) const MAX_RESULTS: usize = 250;
/// Longest query, in characters.
pub(crate) const MAX_QUERY_CHARS: usize = 255;
/// Most messages read whole (body text and attachment names) for the free text of one search.
const MAX_FULL_READS: usize = 2000;
/// Longest a search runs.
const TIME_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
/// Items read from the item index per page of a folder scan.
const SCAN_PAGE: i64 = 500;
/// Candidate sets from the full-text index up to this size are read by id; larger ones fall back to the scan.
const MAX_CANDIDATES_BY_ID: usize = 10_000;

/// A parsed query.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Kql {
    /// The free text (words and quoted phrases), as `QueryTerms` reads it.
    pub free: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    /// `category:` names: the message carries every one.
    pub categories: Vec<String>,
    pub subject: Vec<String>,
    pub has_attachments: Option<bool>,
    /// Read (`isread:yes`) or unread (`isread:no`).
    pub is_read: Option<bool>,
    /// Flagged for follow-up (`isflagged:yes`) or not.
    pub is_flagged: Option<bool>,
    /// The message mentions the mailbox (`ismentioned:yes`).
    pub mentioned: bool,
    /// Received on or after (UTC).
    pub after: Option<DateTime<Utc>>,
    /// Received before (UTC).
    pub before: Option<DateTime<Utc>>,
}

/// The tokens of a query: blank-separated, a quoted run (also after `key:`) kept together with its quotes.
fn tokens(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in q.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim().trim_matches('"');
    NaiveDate::parse_from_str(s, "%Y-%m-%d").or_else(|_| NaiveDate::parse_from_str(s, "%m/%d/%Y")).ok().filter(|d| (1601..=4500).contains(&chrono::Datelike::year(d)))
}

/// The instant a local midnight of `zone` is.
fn midnight(d: NaiveDate, zone: &ex_cal::Zone) -> DateTime<Utc> {
    let n = d.and_hms_opt(0, 0, 0).unwrap_or_default();
    let guess = n.and_utc();
    (n - Duration::seconds(i64::from(zone.offset_at(guess)))).and_utc()
}

impl Kql {
    /// `None`: nothing to search for (no text and no filter). Unknown `key:value` tokens stay free text (whose
    /// matcher reads only the value).
    pub(crate) fn parse(q: &str, zone: &ex_cal::Zone) -> Option<Kql> {
        let mut k = Kql::default();
        let mut free: Vec<String> = Vec::new();
        for t in tokens(q) {
            let lower = t.to_lowercase();
            let field = |key: &str| lower.strip_prefix(key).and_then(|_| t.get(key.len()..)).map(str::to_owned).filter(|v| !v.trim_matches('"').trim().is_empty());
            if let Some(v) = field("from:") {
                k.from.push(v);
            } else if let Some(v) = field("to:") {
                k.to.push(v);
            } else if let Some(v) = field("cc:") {
                k.cc.push(v);
            } else if let Some(v) = field("category:").or_else(|| field("categories:")) {
                k.categories.push(v.trim_matches('"').trim().to_lowercase());
            } else if let Some(v) = field("subject:") {
                k.subject.push(v);
            } else if let Some(v) = field("hasattachments:").or_else(|| field("hasattachment:")) {
                match v.trim_matches('"').to_ascii_lowercase().as_str() {
                    "yes" | "true" => k.has_attachments = Some(true),
                    "no" | "false" => k.has_attachments = Some(false),
                    _ => free.push(t),
                }
            } else if let Some(v) = field("isread:").or_else(|| field("isflagged:")).or_else(|| field("ismentioned:")) {
                let yes = match v.trim_matches('"').to_ascii_lowercase().as_str() {
                    "yes" | "true" => Some(true),
                    "no" | "false" => Some(false),
                    _ => None,
                };
                match (yes, lower.as_str()) {
                    (Some(y), l) if l.starts_with("isread:") => k.is_read = Some(y),
                    (Some(y), l) if l.starts_with("isflagged:") => k.is_flagged = Some(y),
                    (Some(y), _) => k.mentioned = y,
                    (None, _) => free.push(t),
                }
            } else if let Some(rest) = lower.strip_prefix("received") {
                let (op, value) = [">=", "<=", ":", "=", ">", "<"].iter().find_map(|op| rest.strip_prefix(op).map(|v| (*op, v))).unwrap_or(("", rest));
                match (op, parse_date(value)) {
                    ("", _) | (_, None) => free.push(t),
                    (op, Some(d)) => {
                        let start = midnight(d, zone);
                        let next = midnight(d.succ_opt().unwrap_or(d), zone);
                        let later = |a: Option<DateTime<Utc>>, b| Some(a.map_or(b, |a: DateTime<Utc>| a.max(b)));
                        let earlier = |a: Option<DateTime<Utc>>, b| Some(a.map_or(b, |a: DateTime<Utc>| a.min(b)));
                        match op {
                            ">=" => k.after = later(k.after, start),
                            ">" => k.after = later(k.after, next),
                            "<=" => k.before = earlier(k.before, next),
                            "<" => k.before = earlier(k.before, start),
                            _ => {
                                k.after = later(k.after, start);
                                k.before = earlier(k.before, next);
                            }
                        }
                    }
                }
            } else {
                free.push(t);
            }
        }
        k.free = free.join(" ");
        let any = QueryTerms::parse(&k.free).is_some()
            || !k.from.is_empty()
            || !k.to.is_empty()
            || !k.cc.is_empty()
            || !k.categories.is_empty()
            || !k.subject.is_empty()
            || k.has_attachments.is_some()
            || k.is_read.is_some()
            || k.is_flagged.is_some()
            || k.mentioned
            || k.after.is_some()
            || k.before.is_some();
        any.then_some(k)
    }

    /// All text the index can constrain on: the free text and the field values (every field is part of the text the
    /// index holds, with the same word rules).
    fn index_terms(&self) -> Vec<ex_store::IndexTerm> {
        let all: Vec<&str> = std::iter::once(self.free.as_str()).chain(self.from.iter().chain(&self.to).chain(&self.cc).chain(&self.subject).map(String::as_str)).collect();
        QueryTerms::parse(&all.join(" ")).map(|t| t.index_terms()).unwrap_or_default()
    }
}

/// Every value matches `hay` (lowercase).
fn all_match(values: &[String], hay: &str) -> bool {
    values.iter().all(|v| QueryTerms::parse(v).is_none_or(|t| t.matches(hay)))
}

struct Matcher {
    kql: Kql,
    /// The mailbox's address (lower case), for `ismentioned:`.
    me: String,
    free: Option<QueryTerms>,
    full_reads: usize,
    deadline: Instant,
    /// The budget ran out: the results are partial.
    exhausted: bool,
}

impl Matcher {
    fn out_of_budget(&mut self) -> bool {
        if Instant::now() > self.deadline || self.full_reads >= MAX_FULL_READS {
            self.exhausted = true;
        }
        self.exhausted
    }

    /// Whether the item is found.
    async fn matches(&mut self, state: &AppState, item: &Item) -> Result<bool, Response> {
        let k = &self.kql;
        if k.after.is_some_and(|a| item.received_at < a) || k.before.is_some_and(|b| item.received_at >= b) {
            return Ok(false);
        }
        if !all_match(&k.subject, &item.subject.to_lowercase()) {
            return Ok(false);
        }
        if k.is_read.is_some_and(|r| item.flags.contains(Flags::SEEN) != r) || k.is_flagged.is_some_and(|f| item.flags.contains(Flags::FLAGGED) != f) {
            return Ok(false);
        }
        if !k.categories.is_empty() {
            let have: Vec<String> = messages::categories(item).iter().map(|c| c.to_lowercase()).collect();
            if !k.categories.iter().all(|c| have.contains(c)) {
                return Ok(false);
            }
        }
        let mut fields: Option<std::sync::Arc<ListFields>> = None;
        let needs_fields = k.mentioned || k.has_attachments.is_some() || !k.from.is_empty() || !k.to.is_empty() || !k.cc.is_empty();
        if needs_fields {
            fields = messages::list_fields_of(state, item).await?;
        }
        if !k.from.is_empty() {
            let mut hay = item.from_addr.to_lowercase();
            if let Some(a) = fields.as_ref().and_then(|f| f.from.as_ref()) {
                hay.push(' ');
                hay.push_str(&format!("{} {}", a.name, a.address).to_lowercase());
            }
            if !all_match(&k.from, &hay) {
                return Ok(false);
            }
        }
        if !k.to.is_empty() {
            let mut hay = item.to_addrs.to_lowercase();
            for a in fields.as_ref().map(|f| f.to.as_slice()).unwrap_or_default() {
                hay.push(' ');
                hay.push_str(&format!("{} {}", a.name, a.address).to_lowercase());
            }
            if !all_match(&k.to, &hay) {
                return Ok(false);
            }
        }
        if !k.cc.is_empty() {
            let mut hay = String::new();
            for a in fields.as_ref().map(|f| f.cc.as_slice()).unwrap_or_default() {
                hay.push(' ');
                hay.push_str(&format!("{} {}", a.name, a.address).to_lowercase());
            }
            if !all_match(&k.cc, &hay) {
                return Ok(false);
            }
        }
        if k.mentioned && !fields.as_ref().is_some_and(|f| f.mentions_address(&self.me)) {
            return Ok(false);
        }
        if let Some(want) = k.has_attachments
            && fields.as_ref().is_some_and(|f| f.has_attachments) != want
        {
            return Ok(false);
        }
        // The text EWS and ActiveSync search: from the summary alone when the summary already has every word.
        let summary = format!("{} {} {}", item.subject, item.from_addr, item.to_addrs).to_lowercase();
        match &self.free {
            None => return Ok(true),
            Some(t) if t.matches(&summary) => return Ok(true),
            Some(_) => {}
        }
        if self.out_of_budget() {
            return Ok(false);
        }
        self.full_reads += 1;
        let raw = messages::mime_of(state, item).await?;
        let hay = ex_ews::search_index_text(&item.subject, &item.from_addr, &item.to_addrs, raw.as_deref());
        Ok(self.free.as_ref().is_some_and(|t| t.matches(&hay)))
    }
}

/// The `$search` value of a query string: percent-decoded, without the surrounding quotes Graph puts around it.
pub(crate) fn search_param(query: &str) -> Option<String> {
    query.split('&').find_map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        let k = percent_encoding::percent_decode_str(k).decode_utf8_lossy();
        (k == "$search").then(|| {
            let v = v.replace('+', " ");
            let v = percent_encoding::percent_decode_str(&v).decode_utf8_lossy().trim().to_owned();
            match v.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                Some(inner) => inner.to_owned(),
                None => v,
            }
        })
    })
}

/// The value of a plain query parameter (`scope=subfolders`: the folder and the folders below it, 365's "Subfolders").
fn scope_param(query: &str) -> Option<String> {
    query.split('&').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k == "scope").then(|| v.to_ascii_lowercase())
    })
}

/// Most folders of a subtree search and the deepest level followed.
const MAX_SUBTREE_FOLDERS: usize = 500;
const MAX_SUBTREE_DEPTH: usize = 32;

/// `root` and the listed folders below it, breadth first, bounded.
pub(crate) fn subtree_ids(tree: &Tree, root: i64) -> Vec<i64> {
    let mut out = vec![root];
    let mut level = vec![root];
    for _ in 0..MAX_SUBTREE_DEPTH {
        let mut next = Vec::new();
        for p in &level {
            for c in tree.children(*p) {
                if out.len() >= MAX_SUBTREE_FOLDERS {
                    return out;
                }
                if !out.contains(&c.id) {
                    out.push(c.id);
                    next.push(c.id);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    out
}

/// `GET /me/messages?$search=` (`folder` none) or `/me/mailFolders/{folder}/messages?$search=`.
pub async fn search(state: &AppState, account: &Account, folder: Option<&str>, query: &str, headers: &HeaderMap) -> Response {
    let Some(text) = search_param(query) else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "$search is required.");
    };
    if text.chars().count() > MAX_QUERY_CHARS {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "The search query is too long.");
    }
    let (top, skip) = tri!(api::paging_with(query, messages::DEFAULT_TOP, messages::MAX_TOP));
    let tree = tri!(api::tree(state, account).await);
    let scope: Vec<i64> = match folder {
        None => tree.listed.iter().map(|f| f.id).collect(),
        Some(id) => match tree.find(id).filter(|f| tree.listed.iter().any(|l| l.id == f.id)) {
            Some(f) if scope_param(query).as_deref() == Some("subfolders") => subtree_ids(&tree, f.id),
            Some(f) => vec![f.id],
            None => return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist."),
        },
    };
    let zone = crate::event::prefer_zone(headers).zone;
    let Some(kql) = Kql::parse(&text, &zone) else {
        return ok_json(json!({ "value": [] }));
    };
    let want = (skip + top + 1).min(MAX_RESULTS);
    let found = tri!(run(state, account, &tree, &scope, kql, want).await);
    let more = found.len() > skip + top && skip + top < MAX_RESULTS;
    let mut value = Vec::new();
    for item in found.iter().skip(skip).take(top) {
        value.push(tri!(messages::summary_of(state, item).await));
    }
    let mut body = json!({ "value": value });
    if more {
        let q = percent_encoding::utf8_percent_encode(&format!("\"{text}\""), percent_encoding::NON_ALPHANUMERIC).to_string();
        let base = match folder {
            None => "/mail/api/v1/me/messages".to_owned(),
            Some(_) => format!("/mail/api/v1/me/mailFolders/{}/messages", scope[0]),
        };
        let sub = if scope.len() > 1 || scope_param(query).as_deref() == Some("subfolders") { "&scope=subfolders" } else { "" };
        body["@odata.nextLink"] = json!(format!("{base}?$search={q}&$top={top}&$skip={}{sub}", skip + top));
    }
    ok_json(body)
}

/// Most attachments one file search lists.
const MAX_FILES: usize = 100;

/// `GET /me/attachments?$search=...`: the files of the mailbox (the "Files" tab of the search; attachments by name, not
/// OneDrive). The same query language as the mail search; the free text has to match the attachment's name (every word
/// starts a word of it), the fields narrow the messages. Newest message first, at most [`MAX_FILES`].
pub async fn search_files(state: &AppState, account: &Account, query: &str, headers: &HeaderMap) -> Response {
    let Some(text) = search_param(query) else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "$search is required.");
    };
    if text.chars().count() > MAX_QUERY_CHARS {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "The search query is too long.");
    }
    let tree = tri!(api::tree(state, account).await);
    let scope: Vec<i64> = tree.listed.iter().map(|f| f.id).collect();
    let zone = crate::event::prefer_zone(headers).zone;
    let Some(mut kql) = Kql::parse(&text, &zone) else {
        return ok_json(json!({ "value": [] }));
    };
    let names = QueryTerms::parse(&kql.free);
    kql.has_attachments = Some(true);
    let found = tri!(run(state, account, &tree, &scope, kql, MAX_RESULTS).await);
    let mut value = Vec::new();
    'items: for item in &found {
        let raw = tri!(messages::mime_of(state, item).await);
        let Some(msg) = raw.as_deref().and_then(|r| mail_parser::MessageParser::default().parse(r)) else { continue };
        for a in messages::attachment_parts(&msg).into_iter().filter(|a| a.listed) {
            let name = messages::attachment_name(&a.part);
            if names.as_ref().is_some_and(|t| !t.matches(&name.to_lowercase())) {
                continue;
            }
            value.push(json!({
                "id": a.id,
                "name": name,
                "contentType": messages::content_type_of(&a.part),
                "size": a.part.decoded_len(),
                "messageId": item.id.to_string(),
                "subject": item.subject,
                "from": item.from_addr,
                "receivedDateTime": item.received_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            }));
            if value.len() >= MAX_FILES {
                break 'items;
            }
        }
    }
    ok_json(json!({ "value": value }))
}

/// The first `want` matches of the scope, newest first.
async fn run(state: &AppState, account: &Account, _tree: &Tree, scope: &[i64], kql: Kql, want: usize) -> Result<Vec<Item>, Response> {
    let terms = kql.index_terms();
    let candidates = if terms.is_empty() { None } else { state.store.search_candidates(account.id, scope, &terms).await.map_err(store_error)? };
    let free = QueryTerms::parse(&kql.free);
    let mut m = Matcher { kql, me: account.primary_address.to_lowercase(), free, full_reads: 0, deadline: Instant::now() + TIME_BUDGET, exhausted: false };
    let mut found: Vec<Item> = Vec::new();
    match candidates {
        Some(c) if c.len() <= MAX_CANDIDATES_BY_ID => {
            let ids: Vec<i64> = c.into_iter().collect();
            let by_id = state.store.items_by_ids(account.id, &ids).await.map_err(store_error)?;
            let mut items: Vec<Item> = by_id.into_values().filter(|i| scope.contains(&i.folder_id) && !i.flags.contains(Flags::ASSOCIATED)).collect();
            items.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id)));
            for item in items {
                if found.len() >= want || m.out_of_budget() {
                    break;
                }
                if m.matches(state, &item).await? {
                    found.push(item);
                }
            }
        }
        c => {
            let only: Option<HashSet<i64>> = c;
            // Per folder newest first; each folder needs to give at most `want` (the merge keeps the newest).
            for &folder in scope {
                let mut offset = 0i64;
                let mut in_folder = 0usize;
                'pages: loop {
                    if m.out_of_budget() {
                        break;
                    }
                    let page = state.store.items_page_by_received(account.id, folder, true, true, offset, SCAN_PAGE).await.map_err(store_error)?;
                    let n = page.len() as i64;
                    for item in page {
                        if m.kql.after.is_some_and(|a| item.received_at < a) {
                            break 'pages;
                        }
                        if only.as_ref().is_some_and(|o| !o.contains(&item.id)) {
                            continue;
                        }
                        if m.matches(state, &item).await? {
                            found.push(item);
                            in_folder += 1;
                            if in_folder >= want {
                                break 'pages;
                            }
                        }
                        if m.exhausted {
                            break 'pages;
                        }
                    }
                    if n < SCAN_PAGE {
                        break;
                    }
                    offset += n;
                }
            }
            found.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id)));
            found.truncate(want);
        }
    }
    if m.exhausted {
        tracing::info!(account = account.id, found = found.len(), "web mail search stopped at its budget");
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(q: &str) -> Option<Kql> {
        Kql::parse(q, &ex_cal::Zone::utc())
    }

    #[test]
    fn kql_fields_and_free_text() {
        let k = p("budget from:carol subject:\"q3 plan\" to:bob hasattachments:yes").unwrap();
        assert_eq!(k.free, "budget");
        assert_eq!((k.from, k.to, k.subject), (vec!["carol".to_owned()], vec!["bob".to_owned()], vec!["\"q3 plan\"".to_owned()]));
        assert_eq!(k.has_attachments, Some(true));
        let k = p("From:Carol HasAttachments:no").unwrap();
        assert_eq!((k.from, k.has_attachments, k.free.as_str()), (vec!["Carol".to_owned()], Some(false), ""));
        // Unknown keys and empty values stay free text.
        assert_eq!(p("kind:email from:").unwrap().free, "kind:email from:");
        assert!(p("   ").is_none());
        assert!(p("\"\"").is_none());
    }

    #[test]
    fn kql_cc_and_category() {
        let k = p("cc:dave category:\"Red category\" categories:Blue").unwrap();
        assert_eq!(k.cc, vec!["dave".to_owned()]);
        assert_eq!(k.categories, vec!["red category".to_owned(), "blue".to_owned()]);
        assert_eq!(k.free, "");
        assert_eq!(scope_param("$search=x&scope=Subfolders").as_deref(), Some("subfolders"));
    }

    #[test]
    fn kql_received_ranges() {
        let d = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
        let k = p("received>=2026-12-01 received<2026-12-10").unwrap();
        assert_eq!((k.after, k.before), (Some(d("2026-12-01T00:00:00Z")), Some(d("2026-12-10T00:00:00Z"))));
        let k = p("received:12/13/2026").unwrap();
        assert_eq!((k.after, k.before), (Some(d("2026-12-13T00:00:00Z")), Some(d("2026-12-14T00:00:00Z"))));
        let k = p("received>2026-12-13 received<=2026-12-20").unwrap();
        assert_eq!((k.after, k.before), (Some(d("2026-12-14T00:00:00Z")), Some(d("2026-12-21T00:00:00Z"))));
        // In the user's zone: a day in New York starts at 05:00 UTC in winter.
        let k = Kql::parse("received:2026-12-13", &ex_cal::Zone::resolve("America/New_York").unwrap()).unwrap();
        assert_eq!(k.after, Some(d("2026-12-13T05:00:00Z")));
        // Not a date: free text.
        assert_eq!(p("received:soon").unwrap().free, "received:soon");
    }

    #[test]
    fn search_param_strips_quotes() {
        assert_eq!(search_param("$top=5&$search=%22from%3Acarol%20budget%22").as_deref(), Some("from:carol budget"));
        assert_eq!(search_param("%24search=hello+world").as_deref(), Some("hello world"));
        assert_eq!(search_param("$top=5"), None);
    }
}
