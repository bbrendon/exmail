//! The message list's Filter and Sort menus (new Outlook on the web; analysis/95-webmail.md §2.4.1).
//!
//! `GET /me/mailFolders/{id}/messages` and `.../conversations` take
//!
//! * `$filter`: clauses joined by `and`: `inferenceClassification eq 'focused'|'other'` (Focused Inbox) and one of
//!   `isRead eq false`, `flag/flagStatus eq 'flagged'`, `toOrCcMe eq true`, `hasAttachments eq true`,
//!   `mentionsMe eq true`, `hasCalendarInvite eq true`;
//! * `$orderby`: `receivedDateTime`, `from`, `toRecipients`, `categories`, `flag`, `size`, `importance`, `subject` or
//!   `itemClass`, with `asc` (default) or `desc`; without it the newest first;
//! * `keep`: ids (comma-separated) that stay in an `isRead eq false` list although they are read now: Outlook leaves a
//!   message that was read under the Unread filter where it is until the filter is applied again.
//!
//! The filters are `SearchUtil.GetViewQueryFilter`'s; the sort orders are those the client asks `FindItem` /
//! `FindConversation` for: the column, then the delivery time newest first (for Date: the delivery time alone). A
//! missing value sorts below every other one.
//!
//! The plain list (newest first, nothing filtered) is paged in SQL by the callers. Everything else reads a light row
//! per message of the folder ([`ex_store::ListRow`]), sorts those and loads only the messages of the page.

use crate::api::{error, store_error};
use crate::messages::{self, parse_index_addr};
use axum::{http::StatusCode, response::Response};
use chrono::{DateTime, Utc};
use ex_http::AppState;
use ex_store::{Account, Flags, Folder, FolderRole, ListFacts, ListQuery, ListRow, Store};
use futures_util::StreamExt;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Most ids of a `keep` parameter.
const MAX_KEEP: usize = 500;
/// Messages whose content is read at once, and per transaction.
const READ_AT_ONCE: usize = 8;
const FILL_BATCH: usize = 100;
/// Longest a request reads the messages the background task has not reached. What is still unread after that is listed
/// by what the index knows of it.
const FILL_TIME: Duration = Duration::from_secs(8);
/// Most pending messages of a folder looked at in one request.
const MAX_FILL: i64 = 200_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    All,
    Unread,
    Flagged,
    ToOrCcMe,
    HasFile,
    Mentioned,
    CalendarInvite,
}

impl Filter {
    /// The `$filter` clause.
    fn clause(self) -> Option<&'static str> {
        Some(match self {
            Filter::All => return None,
            Filter::Unread => "isRead eq false",
            Filter::Flagged => "flag/flagStatus eq 'flagged'",
            Filter::ToOrCcMe => "toOrCcMe eq true",
            Filter::HasFile => "hasAttachments eq true",
            Filter::Mentioned => "mentionsMe eq true",
            Filter::CalendarInvite => "hasCalendarInvite eq true",
        })
    }

    fn parse(clause: &str) -> Option<Filter> {
        [Filter::Unread, Filter::Flagged, Filter::ToOrCcMe, Filter::HasFile, Filter::Mentioned, Filter::CalendarInvite]
            .into_iter()
            .find(|f| f.clause().is_some_and(|c| c.eq_ignore_ascii_case(clause)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Column {
    Date,
    From,
    To,
    Category,
    Flag,
    Size,
    Importance,
    Subject,
    Type,
}

const COLUMNS: [(Column, &str); 9] = [
    (Column::Date, "receivedDateTime"),
    (Column::From, "from"),
    (Column::To, "toRecipients"),
    (Column::Category, "categories"),
    (Column::Flag, "flag"),
    (Column::Size, "size"),
    (Column::Importance, "importance"),
    (Column::Subject, "subject"),
    (Column::Type, "itemClass"),
];

impl Column {
    /// Conversations have these; Category, Subject and Type are columns of the message list only.
    pub(crate) fn of_conversations(self) -> bool {
        !matches!(self, Column::Category | Column::Subject | Column::Type)
    }
}

/// What a request asks of a folder's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    /// Focused (`Some(false)`) or Other (`Some(true)`).
    pub(crate) other: Option<bool>,
    pub(crate) filter: Filter,
    pub(crate) column: Column,
    pub(crate) desc: bool,
    keep: Vec<i64>,
}

fn bad(text: &str) -> Response {
    error(StatusCode::BAD_REQUEST, "BadRequest", text)
}

/// A query parameter, decoded; `$name` may also be sent without the `$`.
fn param(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| {
            let k = percent_encoding::percent_decode_str(k).decode_utf8_lossy();
            k == name || Some(k.as_ref()) == name.strip_prefix('$')
        })
        .map(|(_, v)| percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned())
}

impl View {
    pub(crate) fn parse(query: &str) -> Result<View, Response> {
        let mut v = View { other: None, filter: Filter::All, column: Column::Date, desc: true, keep: Vec::new() };
        if let Some(f) = param(query, "$filter") {
            const BAD: &str = "This $filter is not supported.";
            let words: Vec<&str> = f.split_whitespace().collect();
            for clause in words.split(|w| w.eq_ignore_ascii_case("and")) {
                let class = match clause {
                    [name, op, value] if name.eq_ignore_ascii_case("inferenceClassification") && op.eq_ignore_ascii_case("eq") => crate::focused::parse_class(value.trim_matches('\'')),
                    _ => None,
                };
                if let Some(c) = class {
                    if v.other.replace(c).is_some() {
                        return Err(bad(BAD));
                    }
                } else {
                    let found = Filter::parse(&clause.join(" ")).filter(|_| v.filter == Filter::All);
                    v.filter = found.ok_or_else(|| bad(BAD))?;
                }
            }
        }
        if let Some(o) = param(query, "$orderby") {
            let words: Vec<&str> = o.split_whitespace().collect();
            let (name, desc) = match words.as_slice() {
                [n] => (*n, false),
                [n, d] if d.eq_ignore_ascii_case("asc") => (*n, false),
                [n, d] if d.eq_ignore_ascii_case("desc") => (*n, true),
                _ => ("", false),
            };
            v.column = COLUMNS.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map(|(c, _)| *c).ok_or_else(|| bad("This $orderby is not supported."))?;
            v.desc = desc;
        }
        // Only an Unread list keeps what no longer matches.
        if v.filter == Filter::Unread
            && let Some(k) = param(query, "keep")
        {
            for id in k.split(',').filter(|s| !s.is_empty()) {
                let id = id.parse::<i64>().map_err(|_| bad("keep must be a list of message ids."))?;
                if v.keep.len() >= MAX_KEEP {
                    return Err(bad("keep names too many messages."));
                }
                v.keep.push(id);
            }
        }
        Ok(v)
    }

    /// Newest first with nothing filtered (Focused / Other aside): the list the callers page in SQL.
    pub(crate) fn is_plain(&self) -> bool {
        self.filter == Filter::All && self.column == Column::Date && self.desc
    }

    /// The parameters of this view, for a next link (`&$filter=...&$orderby=...&keep=...`; empty for the plain list).
    pub(crate) fn link(&self) -> String {
        let mut clauses = Vec::new();
        if let Some(o) = self.other {
            clauses.push(format!("inferenceClassification eq '{}'", crate::focused::class_name(o)));
        }
        clauses.extend(self.filter.clause().map(str::to_owned));
        let mut out = String::new();
        if !clauses.is_empty() {
            out += &format!("&$filter={}", clauses.join(" and ").replace(' ', "%20").replace('\'', "%27"));
        }
        if self.column != Column::Date || !self.desc {
            let name = COLUMNS.iter().find(|(c, _)| *c == self.column).map_or("", |(_, n)| n);
            out += &format!("&$orderby={name}%20{}", if self.desc { "desc" } else { "asc" });
        }
        if !self.keep.is_empty() {
            out += &format!("&keep={}", self.keep.iter().map(i64::to_string).collect::<Vec<_>>().join(","));
        }
        out
    }

    /// Pinned messages come first: only newest first, and not in the folders Outlook shows without a Pinned group.
    pub(crate) fn pinned_first(&self, folder: &Folder) -> bool {
        self.column == Column::Date
            && self.desc
            && !matches!(folder.role.0, Some(FolderRole::DeletedItems | FolderRole::Drafts | FolderRole::JunkEmail | FolderRole::Archive | FolderRole::Outbox))
    }

    /// The view needs values that only the messages' content has.
    fn needs_facts(&self) -> bool {
        matches!(self.filter, Filter::ToOrCcMe | Filter::HasFile | Filter::Mentioned) || matches!(self.column, Column::From | Column::To | Column::Importance)
    }
}

/// A sort value; a missing one is below every other.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    None,
    Num(i64),
    Text(String),
}

/// Exchange's views compare strings without regard to case.
fn text(s: &str) -> Key {
    let s = s.trim();
    if s.is_empty() { Key::None } else { Key::Text(s.to_lowercase()) }
}

fn name_of(a: &str) -> String {
    parse_index_addr(a).map(|a| if a.name.is_empty() { a.address } else { a.name }).unwrap_or_default()
}

/// Appointments and meeting messages (the client's `^ipm\.(appointment|schedule\.meeting(?!\.notification))`).
fn is_calendar_invite(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("ipm.appointment") || c.strip_prefix("ipm.schedule.meeting").is_some_and(|r| !r.starts_with(".notification"))
}

/// Who "me" is: the mailbox's addresses, lowercased.
struct Me {
    primary: String,
    all: Vec<String>,
}

fn matches(r: &ListRow, view: &View, me: &Me) -> bool {
    match view.filter {
        Filter::All => true,
        // Already limited by the query (with the kept ones).
        Filter::Unread | Filter::Flagged => true,
        Filter::ToOrCcMe => r.recipients.lines().any(|a| me.all.iter().any(|m| m == a)),
        Filter::HasFile => r.has_attachments,
        Filter::Mentioned => r.at_all || r.mentions.lines().any(|a| a == me.primary),
        Filter::CalendarInvite => is_calendar_invite(&r.item_class),
    }
}

fn key(r: &ListRow, column: Column) -> Key {
    match column {
        Column::Date => Key::None,
        Column::From if r.known => text(&r.from_name),
        Column::From => text(&name_of(&r.from_addr)),
        Column::To if r.known => text(&r.to_names),
        Column::To => text(&name_of(r.to_addrs.split(',').next().unwrap_or_default())),
        Column::Category => serde_json::from_str::<Vec<String>>(&r.keywords).unwrap_or_default().iter().find(|k| messages::is_category(k)).map_or(Key::None, |c| text(c)),
        Column::Flag => Key::Num(i64::from(Flags(r.flags).follow_up_status())),
        Column::Size => Key::Num(r.size),
        Column::Importance => Key::Num(r.importance),
        // PidTagNormalizedSubject: without its "RE: ".
        Column::Subject => text(&ex_store::conversation::topic(&r.subject)),
        Column::Type => text(&r.item_class),
    }
}

/// A line of the list to be ordered: a message or a conversation.
struct Line<T> {
    what: T,
    key: Key,
    at: DateTime<Utc>,
    pinned: bool,
}

fn order<T: Ord>(lines: &mut [Line<T>], view: &View, pinned_first: bool) {
    lines.sort_by(|a, b| {
        let newest = b.at.cmp(&a.at).then_with(|| b.what.cmp(&a.what));
        if view.column == Column::Date {
            let pin = if pinned_first { b.pinned.cmp(&a.pinned) } else { Ordering::Equal };
            return pin.then(if view.desc { newest } else { newest.reverse() });
        }
        let k = a.key.cmp(&b.key);
        (if view.desc { k.reverse() } else { k }).then(newest)
    });
}

/// The folder's messages the view lists (not ordered).
async fn rows(state: &AppState, account: &Account, folder: &Folder, view: &View) -> Result<Vec<ListRow>, Response> {
    if view.needs_facts() {
        fill(&state.store, account.id, folder.id).await.map_err(store_error)?;
    }
    let q = ListQuery {
        other: view.other,
        unread: view.filter == Filter::Unread,
        flagged: view.filter == Filter::Flagged,
        subject: view.column == Column::Subject,
        size: view.column == Column::Size,
    };
    let mut rows = state.store.list_rows(account.id, folder.id, q, &view.keep).await.map_err(store_error)?;
    let primary = account.primary_address.to_lowercase();
    let mut all = if view.filter == Filter::ToOrCcMe { state.store.addresses(account.id).await.map_err(store_error)? } else { Vec::new() };
    all.iter_mut().for_each(|a| *a = a.to_lowercase());
    all.push(primary.clone());
    let me = Me { primary, all };
    rows.retain(|r| matches(r, view, &me));
    Ok(rows)
}

/// A message of the ordered list.
pub(crate) struct MessageLine {
    pub(crate) id: i64,
    /// Set when the view sorts by size.
    pub(crate) size: Option<i64>,
}

/// The messages of the view, in its order.
pub(crate) async fn message_lines(state: &AppState, account: &Account, folder: &Folder, view: &View) -> Result<Vec<MessageLine>, Response> {
    let rows = rows(state, account, folder, view).await?;
    let mut lines: Vec<Line<i64>> =
        rows.iter().map(|r| Line { what: r.id, key: key(r, view.column), at: r.received_at, pinned: Flags(r.flags).contains(Flags::PINNED) }).collect();
    order(&mut lines, view, view.pinned_first(folder));
    Ok(lines
        .into_iter()
        .map(|l| MessageLine {
            id: l.what,
            size: match l.key {
                Key::Num(n) if view.column == Column::Size => Some(n),
                _ => None,
            },
        })
        .collect())
}

/// A conversation of the ordered list: its messages in the folder that match the filter. Exchange's filtered view holds
/// only those, so the conversation's counts, size, importance and flag are theirs.
pub(crate) struct ConversationLine {
    pub(crate) id: [u8; 16],
    pub(crate) messages: HashSet<i64>,
    /// Set when the view sorts by size / by importance.
    pub(crate) size: Option<i64>,
    pub(crate) importance: Option<&'static str>,
}

/// The conversations of the view, in its order.
pub(crate) async fn conversation_lines(state: &AppState, account: &Account, folder: &Folder, view: &View) -> Result<Vec<ConversationLine>, Response> {
    let rows = rows(state, account, folder, view).await?;
    let mut by_conv: HashMap<[u8; 16], Vec<&ListRow>> = HashMap::new();
    for r in rows.iter().filter(|r| crate::conversations::is_mail_class(&r.item_class)) {
        let conv = r.conv_id.as_deref().and_then(|b| <[u8; 16]>::try_from(b).ok()).unwrap_or_else(|| ex_store::conversation::id(&r.subject));
        by_conv.entry(conv).or_default().push(r);
    }
    let mut lines: Vec<Line<[u8; 16]>> = by_conv
        .iter()
        .filter_map(|(conv, members)| {
            let newest = members.iter().max_by_key(|r| (r.received_at, r.id))?;
            let values = members.iter().map(|r| key(r, view.column));
            let key = match view.column {
                // ConversationSize: the sum.
                Column::Size => Key::Num(members.iter().map(|r| r.size).sum()),
                // ConversationImportance, ConversationFlagStatus: the highest (`AggregatorMaxValue`).
                Column::Importance | Column::Flag => values.max()?,
                // ConversationUniqueSenders / ConversationUniqueRecipients: the newest message's comes first.
                c => key(newest, c),
            };
            Some(Line { what: *conv, key, at: newest.received_at, pinned: members.iter().any(|r| Flags(r.flags).contains(Flags::PINNED)) })
        })
        .collect();
    order(&mut lines, view, view.pinned_first(folder));
    Ok(lines
        .into_iter()
        .map(|l| {
            let n = if let Key::Num(n) = l.key { Some(n) } else { None };
            ConversationLine {
                id: l.what,
                messages: by_conv.get(&l.what).map(|m| m.iter().map(|r| r.id).collect()).unwrap_or_default(),
                size: n.filter(|_| view.column == Column::Size),
                importance: n.filter(|_| view.column == Column::Importance).map(messages::importance_name),
            }
        })
        .collect())
}

// ---------------------------------------------------------------------------------------------- the facts

/// Reads the facts of some messages (`(id, content hash)`) and stores them. Content that is gone or is no message gets
/// the values of an empty one, so it is not tried again; another read error leaves the message pending.
async fn read_batch(store: &Store, batch: &[(i64, String)], at_once: usize) -> ex_store::Result<()> {
    let found: Vec<Option<(i64, String, ListFacts)>> = futures_util::stream::iter(batch.iter().cloned())
        .map(|(id, hash)| async move {
            match messages::read_list_fields(store, &hash).await {
                Ok(f) => Some((id, hash, f.map(|f| f.facts()).unwrap_or_default())),
                Err(e) => {
                    tracing::debug!(item = id, error = %e, "message list values could not be read");
                    None
                }
            }
        })
        .buffer_unordered(at_once)
        .collect()
        .await;
    store.put_list_facts(&found.into_iter().flatten().collect::<Vec<_>>()).await
}

/// Reads what the background task has not read of a folder yet, the newest messages first, for at most [`FILL_TIME`].
async fn fill(store: &Store, account_id: i64, folder_id: i64) -> ex_store::Result<()> {
    let pending = store.list_pending(account_id, folder_id, MAX_FILL).await?;
    let start = Instant::now();
    for (n, batch) in pending.chunks(FILL_BATCH).enumerate() {
        if start.elapsed() > FILL_TIME {
            tracing::info!(folder = folder_id, left = pending.len() - n * FILL_BATCH, "message list values: the rest is read in the background");
            break;
        }
        read_batch(store, batch, READ_AT_ONCE).await?;
    }
    Ok(())
}

/// Reads the messages' sort and filter values in the background until the store is closed: what the mailboxes hold
/// now, then what arrives. (A message whose content changes later is read when a list needs it.)
pub fn spawn_list_index(store: &Store) {
    let store = store.clone();
    tokio::spawn(async move {
        let (mut after, mut done) = (0i64, 0usize);
        while !store.is_closed() {
            let start = Instant::now();
            let wait = match store.list_pending_after(after, FILL_BATCH as i64).await {
                Ok(batch) => match batch.last() {
                    None => {
                        if done > 0 {
                            tracing::info!(messages = done, "message list values are up to date");
                        }
                        done = 0;
                        Duration::from_secs(30)
                    }
                    Some((last, _)) => match read_batch(&store, &batch, 1).await {
                        Ok(()) => {
                            (after, done) = (*last, done + batch.len());
                            // A first run reads every message there is: leave the disk and the writer lock to the
                            // protocols three quarters of the time.
                            (start.elapsed() * 3).clamp(Duration::from_millis(20), Duration::from_secs(30))
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "message list values could not be stored; retrying");
                            Duration::from_secs(30)
                        }
                    },
                },
                Err(e) => {
                    tracing::warn!(error = %e, "message list values: reading failed; retrying");
                    Duration::from_secs(30)
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_parse_and_round_trip_through_their_link() {
        let v = View::parse("$top=5&$filter=inferenceClassification%20eq%20'other'%20and%20isRead%20eq%20false&$orderby=from%20desc&keep=3,9").unwrap();
        assert_eq!(v, View { other: Some(true), filter: Filter::Unread, column: Column::From, desc: true, keep: vec![3, 9] });
        assert_eq!(View::parse(&v.link()).unwrap(), v);
        for (c, name) in COLUMNS {
            for desc in [false, true] {
                let v = View::parse(&format!("$orderby={name}+{}", if desc { "desc" } else { "asc" })).unwrap();
                assert_eq!((v.column, v.desc), (c, desc));
                assert_eq!(View::parse(&v.link()).unwrap(), v);
            }
        }
        let plain = View::parse("$top=5").unwrap();
        assert!(plain.is_plain() && plain.link().is_empty());
        // Kept ids mean nothing without the Unread filter.
        assert!(View::parse("keep=1").unwrap().is_plain());
    }

    #[test]
    fn unknown_views_are_refused() {
        for q in [
            "$filter=subject eq 'x'",
            "$filter=",
            "$filter=isRead eq true",
            "$filter=isRead eq false and",
            "$filter=isRead eq false and hasAttachments eq true",
            "$filter=inferenceClassification eq 'focused' and inferenceClassification eq 'other'",
            "$filter=inferenceClassification eq 'x'",
            "$orderby=",
            "$orderby=body",
            "$orderby=from up",
            "$filter=isRead eq false&keep=x",
        ] {
            assert_eq!(View::parse(q).unwrap_err().status(), StatusCode::BAD_REQUEST, "{q}");
        }
        let many = (0..=MAX_KEEP).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        assert!(View::parse(&format!("$filter=isRead eq false&keep={many}")).is_err());
    }

    #[test]
    fn calendar_invites_are_meetings_without_their_notifications() {
        assert!(is_calendar_invite("IPM.Schedule.Meeting.Request"));
        assert!(is_calendar_invite("IPM.Appointment"));
        assert!(!is_calendar_invite("IPM.Schedule.Meeting.Notification.Forward"));
        assert!(!is_calendar_invite("IPM.Note"));
    }
}
