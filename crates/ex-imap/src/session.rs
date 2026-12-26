//! One IMAP connection: state machine, command handlers and mailbox synchronisation.

use crate::conn::{Conn, MAX_APPEND, MAX_LINE};
use crate::mailbox::{self, Entry, Tree};
use crate::pim_item;
use crate::mime::{self, bodystructure, envelope, imap_string, parse_message};
use crate::parse::{
    FetchAttr, Key, ParseError, Parser, SectionKind, SeqSet, format_uid_set, parse_date, parse_fetch_attrs, parse_search,
};
use crate::utf7;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use ex_auth::{AuthError, Credentials};
use ex_http::AppState;
use ex_store::{Account, Flags, Item};
use ex_directory::popimap::{LoginType, Protocol, ServerSettings, Slot};
use std::collections::{HashMap, HashSet};
use std::io;
use std::time::Duration;

/// Per-account config key holding the subscribed mailbox names (JSON array).
const SUBSCRIPTIONS_KEY: &str = "imap.subscriptions";
const MAX_FAILED_LOGINS: u32 = 4;
/// The third invalid command, parse error or exception ends the session.
const MAX_INVALID_COMMANDS: u32 = 3;
/// A session that has not authenticated after this many commands is dropped.
const MAX_PREAUTH_COMMANDS: u32 = 9;
/// A session that has received this many NO or BAD answers is dropped.
const MAX_FAILED_COMMANDS: u32 = 10;
const BYE_INVALID: &str = "\r\n* BYE Connection closed. 14";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    No,
    Bad,
    /// The tagged reply has already been written.
    Sent,
}

#[derive(Debug)]
pub struct Reply {
    status: Status,
    text: String,
    /// The answer counts as an invalid command (invalid state, parse error, exception); the third one ends the session.
    invalid: bool,
}

impl Reply {
    fn ok(t: impl Into<String>) -> Self {
        Self { status: Status::Ok, text: t.into(), invalid: false }
    }
    fn no(t: impl Into<String>) -> Self {
        Self { status: Status::No, text: t.into(), invalid: false }
    }
    fn bad(t: impl Into<String>) -> Self {
        Self { status: Status::Bad, text: t.into(), invalid: false }
    }
    /// A BAD that counts toward the invalid command limit.
    fn invalid(t: impl Into<String>) -> Self {
        Self { status: Status::Bad, text: t.into(), invalid: true }
    }
    fn invalid_state() -> Self {
        Self::invalid("Command received in Invalid state.")
    }
}

enum E {
    Io(io::Error),
    Reply(Reply),
    /// Close the connection (a BYE has been queued).
    Close,
}

impl From<io::Error> for E {
    fn from(e: io::Error) -> Self {
        E::Io(e)
    }
}

impl From<ParseError> for E {
    fn from(e: ParseError) -> Self {
        tracing::debug!(error = e.0, "imap argument error");
        let text = if e.is_argument_count() {
            "Command Argument Error. 12"
        } else if matches!(e.0, "bad sequence number" | "unknown search key") {
            // A message set that does not parse (SEARCH reads an unknown key as a message set).
            "The specified message set is invalid."
        } else {
            "Command Argument Error. 11"
        };
        E::Reply(Reply::invalid(text))
    }
}

impl From<ex_store::Error> for E {
    fn from(e: ex_store::Error) -> Self {
        match e {
            ex_store::Error::NotFound => E::Reply(Reply::no("The requested item no longer exists.")),
            ex_store::Error::Conflict(_) => E::Reply(Reply::no("Mailbox already exists.")),
            ex_store::Error::Invalid(m) => E::Reply(Reply::no(m)),
            other => {
                tracing::error!(error = %other, "imap store error");
                E::Reply(Reply { status: Status::No, text: "Server Unavailable. 15".into(), invalid: true })
            }
        }
    }
}

type R<T = Reply> = Result<T, E>;

fn no<T>(t: impl Into<String>) -> R<T> {
    Err(E::Reply(Reply::no(t)))
}

/// A message of the selected mailbox as the session keeps it: what the numbering, the flags, `INTERNALDATE`,
/// `RFC822.SIZE` and the searches by flag, date, size and UID need. The rest of the item (subject, addresses, MIME
/// content) is read from the store when a command asks for it, for the messages it names.
#[derive(Debug, Clone)]
struct Msg {
    id: i64,
    uid: i64,
    flags: Flags,
    keywords: Vec<String>,
    received_at: DateTime<Utc>,
    /// The stored size; an item without MIME's rendered size is computed when a command asks (`Msg::size`).
    size: i64,
    /// What the rendered message of an item without MIME needs, when the SELECT listed it from the covering
    /// index (`None`: an item with stored MIME, whose `size` is its own).
    other: Option<OtherParts>,
    /// The item carries `ImapInternalDate` (see `imap_date`).
    internal_date: bool,
}

#[derive(Debug, Clone)]
struct OtherParts {
    item_class: String,
    subject: String,
    from_addr: String,
    sent_at: Option<DateTime<Utc>>,
}

impl Msg {
    /// The message of an item; an item without stored MIME gets the size of the message made of it.
    fn of_item(account: Option<&Account>, mut item: Item) -> Msg {
        size_unstored(account, &mut item);
        Msg {
            id: item.id,
            uid: item.uid,
            flags: item.flags,
            keywords: item.keywords.clone(),
            received_at: item.received_at,
            size: item.size,
            other: None,
            internal_date: item.has_imap_internal_date(),
        }
    }

    /// `RFC822.SIZE` and `SEARCH SIZE`: the stored size, or the size of the message Exchange renders from the
    /// listing's fields for an item without MIME (computed when asked, not for every row of a SELECT).
    fn size(&self, account: Option<&Account>) -> i64 {
        let Some(o) = &self.other else { return self.size };
        let (user, address) = account.map_or_else(Default::default, |a| {
            (a.primary_address.split('@').next().unwrap_or_default().to_owned(), a.primary_address.clone())
        });
        pim_item::non_renderable_size(&o.item_class, self.uid, &o.subject, &o.from_addr, o.sent_at, self.received_at, &user, &address)
    }
}

impl From<ex_store::ImapRow> for Msg {
    fn from(r: ex_store::ImapRow) -> Msg {
        Msg { id: r.id, uid: r.uid, flags: r.flags, keywords: r.keywords, received_at: r.received_at, size: r.size, other: None, internal_date: r.internal_date }
    }
}

impl Msg {
    /// An item without stored MIME (see `Store::imap_other_index`): its size is that of the message Exchange
    /// builds for it, which the covering listing's fields are enough to compute when a command asks for it.
    fn of_other(r: ex_store::ImapOtherRow) -> Msg {
        Msg {
            id: r.id,
            uid: r.uid,
            flags: r.flags,
            keywords: r.keywords,
            received_at: r.received_at,
            size: 0,
            other: Some(OtherParts { item_class: r.item_class, subject: r.subject, from_addr: r.from_addr, sent_at: r.sent_at }),
            internal_date: r.internal_date,
        }
    }
}

pub struct Selected {
    folder_id: i64,
    read_only: bool,
    uid_next: u32,
    /// Messages in sequence-number order (sorted by UID).
    items: Vec<Msg>,
    modseq: i64,
    recent: HashSet<u32>,
}

impl Selected {
    fn max_uid(&self) -> u32 {
        self.items.last().map_or(0, |i| i.uid as u32)
    }

    fn find_uid(&self, uid: u32) -> Result<usize, usize> {
        self.items.binary_search_by(|i| (i.uid as u32).cmp(&uid))
    }

    /// Whether every message sequence number in `set` exists. Exchange answers FETCH/STORE/COPY with
    /// `NO The specified message set is invalid.` otherwise, including `1:*` in an empty mailbox (live capture).
    fn msn_set_valid(&self, set: &SeqSet) -> bool {
        let n = self.items.len() as u32;
        set.0.iter().all(|&(a, b)| {
            [a, b].iter().all(|x| match x {
                crate::parse::Bound::Num(v) => (1..=n).contains(v),
                crate::parse::Bound::Star => n > 0,
            })
        })
    }

    /// Indices (ascending) selected by a sequence or UID set.
    fn targets(&self, set: &SeqSet, by_uid: bool) -> Vec<usize> {
        let max = if by_uid { self.max_uid() } else { self.items.len() as u32 };
        let mut ranges: Vec<(u32, u32)> = set
            .0
            .iter()
            .map(|&(a, b)| {
                let v = |x| match x {
                    crate::parse::Bound::Num(n) => n,
                    crate::parse::Bound::Star => max,
                };
                let (a, b) = (v(a), v(b));
                (a.min(b), a.max(b))
            })
            .collect();
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for (lo, hi) in ranges {
            match merged.last_mut() {
                Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        let mut out = Vec::new();
        for (lo, hi) in merged {
            if by_uid {
                let s = self.items.partition_point(|i| (i.uid as u32) < lo);
                let e = self.items.partition_point(|i| (i.uid as u32) <= hi);
                out.extend(s..e);
            } else {
                let s = (lo as usize).saturating_sub(1);
                let e = (hi as usize).min(self.items.len());
                if s < e {
                    out.extend(s..e);
                }
            }
        }
        out
    }
}

pub struct Session {
    stop: Option<tokio::sync::watch::Receiver<bool>>,
    pub conn: Conn,
    pub state: AppState,
    pub plain_port: bool,
    /// The settings of the service when the connection started (Get-ImapSettings).
    cfg: ServerSettings,
    /// This connection's share of the connection limits.
    slot: Slot,
    account: Option<Account>,
    /// Resolves the mailbox a delegate asks to open and what they may do there.
    dir: ex_directory::Directory,
    sel: Option<Selected>,
    failed_logins: u32,
    /// The client (the real one behind a reverse proxy), for logs.
    peer: std::net::SocketAddr,
    invalid_commands: u32,
    pre_auth_commands: u32,
    failed_commands: u32,
    close_after: bool,
}

fn render_unstored(account: Option<&Account>, item: &Item) -> Vec<u8> {
    let (user, address) = account.map_or_else(Default::default, |a| {
        (a.primary_address.split('@').next().unwrap_or_default().to_owned(), a.primary_address.clone())
    });
    pim_item::render(item, &user, &address)
}

fn size_unstored(account: Option<&Account>, item: &mut Item) {
    if item.blob.is_none() {
        item.size = render_unstored(account, item).len() as i64;
    }
}

fn flag_names(flags: Flags, keywords: &[String], recent: bool) -> Vec<String> {
    // There is
    // no $Forwarded and no other keyword.
    let mut v = Vec::new();
    for (f, n) in [
        (Flags::SEEN, "\\Seen"),
        (Flags::ANSWERED, "\\Answered"),
        (Flags::FLAGGED, "\\Flagged"),
        (Flags::DELETED, "\\Deleted"),
        (Flags::DRAFT, "\\Draft"),
    ] {
        if flags.contains(f) {
            v.push(n.to_owned());
        }
    }
    if keywords.iter().any(|k| k.eq_ignore_ascii_case("$MDNSent")) {
        v.push("$MDNSent".to_owned());
    }
    if recent {
        v.push("\\Recent".into());
    }
    v
}

fn valid_keyword(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 64
        && !k.starts_with('\\')
        && k.bytes().all(|c| c > 0x20 && c < 0x7f && !matches!(c, b'(' | b')' | b'{' | b'%' | b'*' | b'"' | b'\\' | b']'))
}

/// Applies parsed flag names to a flag set. Returns `Err` for unusable names.
/// Returns whether a keyword was refused: Exchange (live capture) supports no keywords besides `$MDNSent`.
fn apply_flags(names: &[String], add: bool, flags: &mut Flags, keywords: &mut Vec<String>) -> Result<bool, &'static str> {
    let mut refused = false;
    for n in names {
        let sys = match n.to_ascii_lowercase().as_str() {
            "\\seen" => Some(Flags::SEEN),
            "\\answered" => Some(Flags::ANSWERED),
            "\\flagged" => Some(Flags::FLAGGED),
            "\\deleted" => Some(Flags::DELETED),
            "\\draft" => Some(Flags::DRAFT),
            "\\recent" => continue,
            _ => None,
        };
        if let Some(f) = sys {
            *flags = if add { flags.with(f) } else { flags.without(f) };
        } else if n.starts_with('\\') || !valid_keyword(n) {
            // Live capture: `STORE 1 +FLAGS (\Bogus)` is `BAD Command Argument Error. 11`.
            return Err("Command Argument Error. 11");
        } else if !n.eq_ignore_ascii_case("$MDNSent") {
            refused = true;
        } else if add {
            if !keywords.iter().any(|k| k.eq_ignore_ascii_case(n)) {
                if keywords.len() >= 32 {
                    return Err("Too many keywords.");
                }
                keywords.push(n.clone());
            }
        } else {
            keywords.retain(|k| !k.eq_ignore_ascii_case(n));
        }
    }
    Ok(refused)
}

// The date is in the time
// zone of the mailbox session (the user's, else the server's: ResponseFactory.CurrentExTimeZone); the lab shows
// `04-Dec-2026 20:27:22 -0800` for a message received at 04:27 UTC.
fn imap_date(m: &Msg) -> String {
    // Imap4RequestFetch.GetInternalDate: ImapInternalDate when the item has it (an item appended over IMAP; the lab shows
    // it with +0000), else ReceivedTime in the session's zone.
    let d = &m.received_at;
    if m.internal_date {
        d.format("%d-%b-%Y %H:%M:%S %z").to_string()
    } else {
        d.with_timezone(&chrono::Local).format("%d-%b-%Y %H:%M:%S %z").to_string()
    }
}

/// `dd-Mon-yyyy HH:MM:SS +zzzz`
/// What an APPEND flag argument holds.
#[derive(Default)]
struct ParsedFlags {
    flags: Flags,
    keywords: Vec<String>,
    recent: bool,
    /// Words that are not flags: Exchange accepts them but stores nothing.
    keywords_seen: bool,
}

/// The flag argument of APPEND: optional parentheses, space separated flags; any other word without
/// atom specials is a keyword that is accepted and dropped.
fn parse_flag_string(arg: &str) -> Option<ParsedFlags> {
    let mut out = ParsedFlags::default();
    let mut s = arg;
    if s.len() >= 2 && s.starts_with('(') && s.ends_with(')') {
        s = &s[1..s.len() - 1];
    }
    if s.is_empty() {
        return Some(out);
    }
    for w in s.split(' ') {
        match w.to_ascii_lowercase().as_str() {
            "\\recent" => out.recent = true,
            "\\seen" => out.flags = out.flags.with(Flags::SEEN),
            "\\deleted" => out.flags = out.flags.with(Flags::DELETED),
            "\\answered" => out.flags = out.flags.with(Flags::ANSWERED),
            "\\draft" => out.flags = out.flags.with(Flags::DRAFT),
            "\\flagged" => out.flags = out.flags.with(Flags::FLAGGED),
            "$mdnsent" => out.keywords.push("$MDNSent".to_owned()),
            "\\wildcard" => {}
            w if !w.is_empty() && !w.contains(['(', ')', '{', '%', '*', '"', '\\', ']']) => out.keywords_seen = true,
            _ => return None,
        }
    }
    Some(out)
}

/// The date argument of APPEND, `d-MMM-yyyy HH:mm:ss +zzzz` and nothing else (25 or 26 characters).
fn parse_append_date(arg: &str) -> Option<DateTime<Utc>> {
    if arg.len() != 25 && arg.len() != 26 {
        return None;
    }
    parse_datetime(arg)
}

fn parse_datetime(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    let (date, rest) = s.split_once(' ')?;
    let (time, zone) = rest.split_once(' ')?;
    let d = parse_date(date)?;
    let mut t = time.split(':');
    let (h, m, sec): (u32, u32, u32) = (t.next()?.parse().ok()?, t.next()?.parse().ok()?, t.next()?.parse().ok()?);
    let naive = d.and_hms_opt(h, m, sec)?;
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = zone.get(1..5)?;
    let (zh, zm): (i64, i64) = (digits.get(..2)?.parse().ok()?, digits.get(2..)?.parse().ok()?);
    let offset = sign * (zh * 3600 + zm * 60);
    Utc.from_utc_datetime(&naive).checked_sub_signed(chrono::Duration::seconds(offset))
}

fn mailbox_string(name: &str) -> Vec<u8> {
    let enc = utf7::encode(name);
    let atom = !enc.is_empty()
        && enc.bytes().all(|c| c > 0x20 && c < 0x7f && !matches!(c, b'(' | b')' | b'{' | b'%' | b'*' | b'"' | b'\\' | b']'));
    if atom { enc.into_bytes() } else { imap_string(enc.as_bytes()) }
}

/// Whether `UID <sub>` names a sub-command (otherwise the request is the invalid one, valid in every state).
fn rest_has_uid_sub(rest: &[u8]) -> bool {
    let sub = rest.split(|&b| b == b' ').filter(|w| !w.is_empty()).nth(1).unwrap_or_default().to_ascii_uppercase();
    matches!(sub.as_slice(), b"SEARCH" | b"FETCH" | b"STORE" | b"COPY" | b"MOVE" | b"EXPUNGE")
}

/// Normalises a decoded mailbox path: one leading and one trailing `/` are dropped, a remaining one at either end,
/// a component of more than 250 characters, 32 or more components or a control character make it invalid.
fn normalize_path(decoded: &str) -> Option<String> {
    let mut p = decoded;
    if p.chars().count() > 1 && p.ends_with('/') {
        p = &p[..p.len() - 1];
    }
    if let Some(rest) = p.strip_prefix('/') {
        p = rest;
    }
    if p.starts_with('/') || p.ends_with('/') && !p.is_empty() {
        return None;
    }
    if p.matches('/').count() >= 32 || p.split('/').any(|c| c.chars().count() > 250) || p.chars().any(char::is_control) {
        return None;
    }
    Some(p.to_owned())
}

fn decode_mailbox(raw: &str) -> R<String> {
    utf7::decode(raw).ok_or_else(|| E::Reply(Reply::invalid("Command Argument Error. 11")))
}

/// Case-insensitive substring test.
fn contains_ci(hay: &str, needle: &str) -> bool {
    needle.is_empty() || hay.to_lowercase().contains(&needle.to_lowercase())
}

struct Loaded {
    data: Vec<u8>,
    root: mime::Part,
    full_lower: String,
    body_lower: String,
}

fn needs_content(k: &Key) -> bool {
    match k {
        Key::Bcc(_) | Key::Cc(_) | Key::From(_) | Key::To(_) | Key::Body(_) | Key::Text(_) | Key::Header(..) => true,
        Key::Not(k) => needs_content(k),
        Key::Or(a, b) => needs_content(a) || needs_content(b),
        Key::And(v) => v.iter().any(needs_content),
        _ => false,
    }
}

fn needs_text(k: &Key) -> bool {
    match k {
        Key::Body(_) | Key::Text(_) => true,
        Key::Not(k) => needs_text(k),
        Key::Or(a, b) => needs_text(a) || needs_text(b),
        Key::And(v) => v.iter().any(needs_text),
        _ => false,
    }
}

/// Whether the search compares message sizes (which an item without MIME only gets by rendering its message).
fn needs_size(k: &Key) -> bool {
    match k {
        Key::Larger(_) | Key::Smaller(_) => true,
        Key::Not(k) => needs_size(k),
        Key::Or(a, b) => needs_size(a) || needs_size(b),
        Key::And(v) => v.iter().any(needs_size),
        _ => false,
    }
}

/// Messages a SEARCH reads from the store at a time.
const SEARCH_BLOCK: usize = 256;

/// Exchange keeps at most 250 hits of a content search.
///
/// A content search is populated by the store's search folder, which keeps `MaxHitsForFullTextIndexSearches` (250)
/// hits when the restriction has no Count restriction and caps a Count restriction to it; BODY also carries
/// `CountFilter(250u, TextFilter(ItemSchema.TextBody, ...))` (`RefreshSearchFolderItems` is on). The full-text
/// index hands back its hits newest document first (BigFunnel sorts by DocumentId descending). Live (260 and 300
/// messages, `analysis/live/imap-text-search-2026-12-13.md`): BODY and TO answer the newest 250 by sequence
/// number, ALL/FROM/SUBJECT/HEADER/LARGER every hit, and the cap applies to the whole query (`BODY x SUBJECT y`
/// keeps all of its hits). TEXT (TextBody OR TransportMessageHeaders, the latter not in the full-text index) also
/// answers 250, but the lab's slice is not the newest 250 (see the report); exmail keeps the newest.
const MAX_CONTENT_SEARCH_HITS: usize = 250;

/// Whether this search runs through Exchange's content lookup, which keeps at most 250 hits.
/// BODY/TEXT (TextFilter on TextBody) and the recipient SubFilters (TO, CC, BCC) are capped; FROM, HEADER, flags,
/// dates and sizes are not.
fn content_capped(k: &Key) -> bool {
    match k {
        Key::Body(_) | Key::Text(_) | Key::To(_) | Key::Cc(_) | Key::Bcc(_) => true,
        Key::Not(k) => content_capped(k),
        Key::Or(a, b) => content_capped(a) || content_capped(b),
        Key::And(v) => v.iter().any(content_capped),
        _ => false,
    }
}

/// Whether the key looks at more of a message than the session keeps (subject, addresses, sent time).
fn needs_item(k: &Key) -> bool {
    match k {
        Key::From(_) | Key::To(_) | Key::Subject(_) | Key::SentBefore(_) | Key::SentOn(_) | Key::SentSince(_) => true,
        Key::Not(k) => needs_item(k),
        Key::Or(a, b) => needs_item(a) || needs_item(b),
        Key::And(v) => v.iter().any(needs_item),
        _ => false,
    }
}

struct Ctx<'a> {
    m: &'a Msg,
    /// `m.size()` when the search compares sizes (`needs_size`), else 0.
    size: i64,
    /// The item, when the search reads it (`needs_item`, content); `None` for a message that left the mailbox since.
    item: Option<&'a Item>,
    seq: u32,
    max_seq: u32,
    max_uid: u32,
    recent: bool,
    msg: Option<&'a Loaded>,
}

fn header_has(c: &Ctx, name: &str, needle: &str) -> bool {
    c.msg.is_some_and(|m| {
        m.root.headers.iter().any(|h| h.name.eq_ignore_ascii_case(name) && contains_ci(&h.value, needle))
    })
}

fn day(d: &DateTime<Utc>) -> NaiveDate {
    d.date_naive()
}

fn eval(k: &Key, c: &Ctx) -> bool {
    let f = c.m.flags;
    let kw = |n: &str| c.m.keywords.iter().any(|k| k.eq_ignore_ascii_case(n));
    let sent = c.item.and_then(|i| i.sent_at).unwrap_or(c.m.received_at);
    let (subject, from, to) = c.item.map_or(("", "", ""), |i| (i.subject.as_str(), i.from_addr.as_str(), i.to_addrs.as_str()));
    match k {
        Key::All => true,
        Key::Answered => f.contains(Flags::ANSWERED),
        Key::Deleted => f.contains(Flags::DELETED),
        Key::Draft => f.contains(Flags::DRAFT),
        Key::Flagged => f.contains(Flags::FLAGGED),
        Key::Seen => f.contains(Flags::SEEN),
        Key::Unanswered => !f.contains(Flags::ANSWERED),
        Key::Undeleted => !f.contains(Flags::DELETED),
        Key::Undraft => !f.contains(Flags::DRAFT),
        Key::Unflagged => !f.contains(Flags::FLAGGED),
        Key::Unseen => !f.contains(Flags::SEEN),
        Key::Recent => c.recent,
        Key::New => c.recent && !f.contains(Flags::SEEN),
        Key::Old => !c.recent,
        Key::Keyword(n) => kw(n) && !f.contains(Flags::DELETED),
        Key::Unkeyword(n) => !kw(n) && !f.contains(Flags::DELETED),
        Key::Bcc(s) => header_has(c, "bcc", s),
        Key::Cc(s) => header_has(c, "cc", s),
        Key::From(s) => contains_ci(from, s) || header_has(c, "from", s),
        Key::To(s) => contains_ci(to, s) || header_has(c, "to", s),
        Key::Subject(s) => contains_ci(subject, s),
        Key::Body(s) => c.msg.is_some_and(|m| contains_ci(&m.body_lower, &s.to_lowercase())),
        Key::Text(s) => {
            let s = s.to_lowercase();
            c.msg.is_some_and(|m| m.full_lower.contains(&s) || m.body_lower.contains(&s))
        }
        Key::Header(n, v) => {
            if v.is_empty() {
                c.msg.is_some_and(|m| m.root.headers.iter().any(|h| h.name.eq_ignore_ascii_case(n)))
            } else {
                header_has(c, n, v)
            }
        }
        Key::Before(d) => day(&c.m.received_at) < *d,
        Key::On(d) => day(&c.m.received_at) == *d,
        Key::Since(d) => day(&c.m.received_at) >= *d,
        Key::SentBefore(d) => day(&sent) < *d,
        Key::SentOn(d) => day(&sent) == *d,
        Key::SentSince(d) => day(&sent) >= *d,
        Key::Larger(n) => c.size as u64 > *n,
        Key::Smaller(n) => (c.size as u64) < *n,
        Key::Not(k) => !eval(k, c),
        Key::Or(a, b) => eval(a, c) || eval(b, c),
        Key::Uid(s) => s.contains(c.m.uid as u32, c.max_uid),
        Key::Seq(s) => s.contains(c.seq, c.max_seq),
        Key::And(v) => v.iter().all(|k| eval(k, c)),
    }
}

/// Whether the command line is ASCII; literal contents may be any bytes.
fn command_is_ascii(rest: &[u8]) -> bool {
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == 0 {
            // A literal marker: 0, u32 length, data.
            let Some(h) = rest.get(i + 1..i + 5) else { return true };
            i += 5 + u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        } else if rest[i] >= 0x80 {
            return false;
        } else {
            i += 1;
        }
    }
    true
}

impl Session {
    pub fn new(conn: Conn, state: AppState, plain_port: bool, cfg: ServerSettings, slot: Slot, peer: std::net::SocketAddr, dir: ex_directory::Directory) -> Self {
        Self {
            stop: None,
            conn,
            state,
            peer,
            plain_port,
            cfg,
            slot,
            account: None,
            dir,
            sel: None,
            failed_logins: 0,
            invalid_commands: 0,
            pre_auth_commands: 0,
            failed_commands: 0,
            close_after: false,
        }
    }

    pub fn with_stop(mut self, stop: tokio::sync::watch::Receiver<bool>) -> Self {
        self.stop = Some(stop);
        self
    }

    /// Resolves when the server stops (never without a stop signal).
    async fn stop_requested(stop: &mut Option<tokio::sync::watch::Receiver<bool>>) {
        match stop {
            Some(rx) => crate::stopped(rx).await,
            None => std::future::pending().await,
        }
    }

    /// The message of an item: the stored MIME, or what Exchange's content conversion makes of an item without any
    /// (appointment, contact, task, note).
    async fn item_message(&self, item: &Item) -> Result<Vec<u8>, ex_store::Error> {
        if item.blob.is_some() {
            return self.state.store.item_content(item).await;
        }
        Ok(self.render_unstored(item))
    }

    fn render_unstored(&self, item: &Item) -> Vec<u8> {
        render_unstored(self.account.as_ref(), item)
    }

    fn acct(&self) -> R<i64> {
        self.account.as_ref().map(|a| a.id).ok_or_else(|| E::Reply(Reply::invalid_state()))
    }

    fn selected(&self) -> R<&Selected> {
        if self.account.is_none() || self.sel.is_none() {
            return Err(E::Reply(Reply::invalid_state()));
        }
        Ok(self.sel.as_ref().expect("checked"))
    }

    /// STARTTLS can be offered only on the plain port, before TLS, when a certificate exists.
    fn starttls_available(&self) -> bool {
        self.plain_port && !self.conn.tls && self.state.tls.is_some()
    }

    fn capability(&self) -> String {
        let starttls = self.starttls_available();
        let auth = match (self.cfg.login_type, self.conn.tls, starttls) {
            (LoginType::PlainTextLogin, _, true) => "AUTH=PLAIN STARTTLS",
            (LoginType::PlainTextLogin, _, false) | (_, true, _) => "AUTH=PLAIN",
            (_, false, true) => "LOGINDISABLED STARTTLS",
            (_, false, false) => "LOGINDISABLED",
        };
        // Once logged in the client talks to the mailbox role, whose answer carries CLIENTNETWORKPRESENCELOCATION
        // (live capture); XPROXY3 comes with NTLM/GSSAPI, which are off by default.
        let backend = if self.account.is_some() { " CLIENTNETWORKPRESENCELOCATION" } else { "" };
        format!("IMAP4 IMAP4rev1 {auth} SASL-IR UIDPLUS MOVE ID UNSELECT{backend} CHILDREN IDLE NAMESPACE LITERAL+")
    }

    pub async fn run(mut self) -> io::Result<()> {
        let r = self.run_session().await;
        // The session's mailbox logon is released when the connection ends (`MapiLogon.OnRelease` ->
        // `UpdateLastLogoffTime`).
        if let Some(a) = self.account.as_ref() {
            let _ = self.state.store.record_logoff(a.id).await;
        }
        r
    }

    async fn run_session(&mut self) -> io::Result<()> {
        // The configured `Banner` (Get-ImapSettings), or the server name and the
        // time when it is empty.
        let greeting = if self.cfg.banner.is_empty() {
            format!("* OK {} Microsoft IMAP4 MAIL Service, ready at {}", self.state.config.hostname, chrono::Utc::now().format("%a, %-d %b %Y %H:%M:%S %z"))
        } else {
            format!("* OK {}", self.cfg.banner)
        };
        if self.plain_port && self.state.tls.is_none() {
            // Exchange without a certificate: close with BYE 14 (TLS is mandatory under SecureLogin).
            self.conn.line("* BYE Connection is closed. 14");
            return self.conn.flush().await;
        }
        self.conn.line(&greeting);
        self.conn.flush().await?;

        loop {
            let authed = self.account.is_some();
            let limit = Duration::from_secs(if authed { self.cfg.authenticated_timeout } else { self.cfg.preauth_timeout });
            let mut stop = self.stop.clone();
            let raw = match tokio::time::timeout(limit, async {
                tokio::select! {
                    biased;
                    () = Self::stop_requested(&mut stop) => None,
                    r = self.conn.read_command(authed) => Some(r),
                }
            }).await {
                Ok(None) => {
                    // The service stops: the command in progress has been answered; BYE, then close.
                    self.conn.line("* BYE Connection is closed. 12");
                    return self.conn.flush().await;
                }
                Err(_) => {
                    self.conn.line("* BYE Connection is closed. 13");
                    return self.conn.flush().await;
                }
                Ok(Some(Err(e))) => {
                    if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "line too long" {
                        let tag = self.conn.too_long_tag();
                        self.conn.put(format!("{tag} BAD Command Error. 10\r\n* BYE Connection closed.").as_bytes());
                        let _ = self.conn.flush().await;
                    }
                    return Ok(());
                }
                Ok(Some(Ok(r))) => r,
            };
            let tag_ok = !raw.tag.is_empty() && raw.tag.bytes().all(|c| c > 0x20 && c < 0x7f);
            let mut reply = if !command_is_ascii(&raw.rest) {
                Reply::invalid("Command Error. 11")
            } else if !tag_ok {
                Reply::invalid("Command Error. 12")
            } else if raw.literal_too_big {
                self.oversize_literal_reply(&raw.rest)
            } else {
                match self.dispatch(&raw.tag, &raw.rest).await {
                    Ok(v) => v,
                    Err(E::Io(e)) => return Err(e),
                    Err(E::Close) => return self.conn.flush().await,
                    Err(E::Reply(r)) => r,
                }
            };
            if reply.status == Status::Sent {
                // STARTTLS: the tagged answer is out already, and the command still counts before authentication.
                self.pre_auth_commands += 1;
                if self.pre_auth_commands >= MAX_PREAUTH_COMMANDS {
                    return Ok(());
                }
                continue;
            }
            let mut disconnect = raw.desync || self.close_after;
            if reply.invalid {
                self.invalid_commands += 1;
                if self.invalid_commands >= MAX_INVALID_COMMANDS {
                    reply.text.push_str(BYE_INVALID);
                    disconnect = true;
                }
            }
            let word = match reply.status {
                Status::Ok => "OK",
                Status::No => "NO",
                Status::Bad => "BAD",
                Status::Sent => unreachable!("handled above"),
            };
            let shown_tag = if tag_ok { raw.tag.as_str() } else { "*" };
            self.conn.line(&format!("{shown_tag} {word} {}", reply.text));
            if self.account.is_none() {
                self.pre_auth_commands += 1;
                disconnect |= self.pre_auth_commands >= MAX_PREAUTH_COMMANDS;
            }
            if reply.status != Status::Ok {
                self.failed_commands += 1;
                disconnect |= self.failed_commands >= MAX_FAILED_COMMANDS;
            }
            self.conn.flush().await?;
            if disconnect {
                return Ok(());
            }
        }
    }

    /// Whether the command is not allowed in the session's state (not authenticated, authenticated, selected).
    fn wrong_state(&self, cmd: &str, rest: &[u8]) -> bool {
        let authed = self.account.is_some();
        let selected = self.sel.is_some();
        match cmd {
            "STARTTLS" | "LOGIN" | "AUTHENTICATE" if authed => true,
            "CAPABILITY" | "NOOP" | "LOGOUT" | "STARTTLS" | "LOGIN" | "AUTHENTICATE" | "ID" => false,
            _ if !authed => true,
            "UID" if !selected && !rest_has_uid_sub(rest) => false,
            "CHECK" | "CLOSE" | "UNSELECT" | "EXPUNGE" | "SEARCH" | "FETCH" | "STORE" | "COPY" | "MOVE" | "UID" => !selected,
            _ => false,
        }
    }

    /// The literal announced by the command is too big: the answer depends on the command being valid in this state.
    fn oversize_literal_reply(&self, rest: &[u8]) -> Reply {
        let verb = rest.split(|&c| c == b' ').next().unwrap_or_default().to_ascii_uppercase();
        let verb = String::from_utf8_lossy(&verb).into_owned();
        if self.wrong_state(&verb, rest) {
            return Reply::invalid_state();
        }
        if verb == "APPEND" {
            Reply::no("Maximum size of appendable message has been exceeded")
        } else {
            Reply::invalid("Command Argument Error. 11")
        }
    }

    /// Runs a command. Only some commands validate their arguments while parsing (which counts as an invalid
    /// command); for the others a bad argument is answered by the command itself with a plain BAD.
    async fn dispatch(&mut self, tag: &str, rest: &[u8]) -> R {
        let verb = rest.split(|&b| b == b' ').next().unwrap_or_default().to_ascii_uppercase();
        let sub = rest.split(|&b| b == b' ').filter(|w| !w.is_empty()).nth(1).unwrap_or_default().to_ascii_uppercase();
        let validated_while_parsing = matches!(verb.as_slice(), b"LOGIN" | b"AUTHENTICATE" | b"SEARCH")
            || (verb == b"UID" && sub == b"SEARCH");
        let mut r = self.dispatch_command(tag, rest).await;
        if !validated_while_parsing
            && let Err(E::Reply(reply)) = &mut r
            && reply.invalid
            && matches!(reply.text.as_str(), "Command Argument Error. 11" | "The specified message set is invalid.")
        {
            reply.invalid = false;
        }
        r
    }

    async fn dispatch_command(&mut self, tag: &str, rest: &[u8]) -> R {
        let mut p = Parser::new(rest);
        let Ok(cmd) = p.atom() else { return Ok(Reply::invalid("Command Error. 12")) };
        p.skip_sp();
        let cmd = cmd.to_ascii_uppercase();
        const KNOWN: [&str; 33] = [
            "CAPABILITY", "NOOP", "LOGOUT", "STARTTLS", "AUTHENTICATE", "LOGIN", "SELECT", "EXAMINE", "CREATE", "DELETE",
            "RENAME", "SUBSCRIBE", "UNSUBSCRIBE", "LIST", "LSUB", "STATUS", "APPEND", "CHECK", "CLOSE", "EXPUNGE",
            "SEARCH", "FETCH", "STORE", "COPY", "MOVE", "UID", "IDLE", "NAMESPACE", "ID", "UNSELECT", "", "", "",
        ];
        if !KNOWN.contains(&cmd.as_str()) || cmd.is_empty() {
            return Ok(Reply::invalid("Command Error. 12"));
        }
        if self.wrong_state(&cmd, rest) {
            return Ok(Reply::invalid_state());
        }
        // Responses about other clients' changes: never EXPUNGE during FETCH/STORE/SEARCH.
        let reply = match cmd.as_str() {
            "CAPABILITY" => {
                p.end()?;
                self.conn.line(&format!("* CAPABILITY {}", self.capability()));
                Reply::ok("CAPABILITY completed.")
            }
            "NOOP" => {
                p.end()?;
                self.sync(true).await?;
                Reply::ok("NOOP completed.")
            }
            "LOGOUT" => {
                p.end()?;
                self.conn.line("* BYE Microsoft Exchange Server IMAP4 server signing off.");
                self.close_after = true;
                Reply::ok("LOGOUT completed.")
            }
            "ID" => {
                // Live capture: the reply carries the server's implementation name and no trailing period.
                self.conn.line("* ID (\"name\" \"Microsoft.Exchange.Imap4.Imap4Server\" \"version\" \"15.2\")");
                Reply::ok("ID completed")
            }
            "STARTTLS" => {
                p.end()?;
                if !self.starttls_available() {
                    return Ok(Reply::invalid_state());
                }
                self.conn.line(&format!("{tag} OK Begin TLS negotiation now."));
                self.conn.flush().await?;
                let acceptor = self.state.tls.clone().expect("checked");
                self.conn.start_tls(&acceptor).await?;
                Reply { status: Status::Sent, text: String::new(), invalid: false }
            }
            "LOGIN" => self.cmd_login(&mut p).await?,
            "AUTHENTICATE" => self.cmd_authenticate(&mut p).await?,
            "SELECT" | "EXAMINE" => self.cmd_select(&mut p, cmd == "EXAMINE").await?,
            "CREATE" => self.cmd_create(&mut p).await?,
            "DELETE" => self.cmd_delete(&mut p).await?,
            "RENAME" => self.cmd_rename(&mut p).await?,
            "SUBSCRIBE" | "UNSUBSCRIBE" => {
                // Subscriptions are names kept per account (`imap.subscriptions`), independent of whether
                // the mailbox exists (RFC 3501 6.3.6 / 6.3.7); SUBSCRIBE only accepts existing mailboxes.
                let name = decode_mailbox(&p.mailbox_name()?)?;
                p.end()?;
                if name.is_empty() {
                    return Ok(Reply::bad("Command Argument Error. 11"));
                }
                let tree = self.tree().await?;
                let entry = tree.find(&name);
                // Applied to the list as stored now: other connections of the client subscribe at the same time.
                self.state.store.update_config(self.acct()?, SUBSCRIPTIONS_KEY, |stored| {
                let mut subs: Vec<String> = stored.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
                if cmd == "SUBSCRIBE" {
                    // Live capture: SUBSCRIBE of a name that does not exist is accepted.
                    let canonical = entry.map_or(name.clone(), |e| e.path.clone());
                    if !subs.iter().any(|s| s.eq_ignore_ascii_case(&canonical)) {
                        subs.push(canonical);
                    }
                } else {
                    let canonical = entry.map_or(name.as_str(), |e| e.path.as_str()).to_owned();
                    subs.retain(|s| !s.eq_ignore_ascii_case(&canonical) && !s.eq_ignore_ascii_case(&name));
                }
                Ok(Some(Some(serde_json::json!(subs))))
                })
                .await?;
                Reply::ok(format!("{cmd} completed."))
            }
            "LIST" | "LSUB" => self.cmd_list(&mut p, &cmd).await?,
            "NAMESPACE" => {
                p.end()?;
                self.conn.line("* NAMESPACE ((\"\" \"/\")) NIL NIL");
                Reply::ok("NAMESPACE completed.")
            }
            "STATUS" => self.cmd_status(&mut p).await?,
            "APPEND" => self.cmd_append(&mut p).await?,
            "IDLE" => {
                p.end()?;
                self.cmd_idle().await?
            }
            "CHECK" => {
                p.end()?;
                self.sync(true).await?;
                Reply::ok("CHECK completed.")
            }
            "CLOSE" => {
                p.end()?;
                if !self.selected()?.read_only {
                    self.do_expunge(None, true).await?;
                }
                self.sel = None;
                Reply::ok("CLOSE completed.")
            }
            "UNSELECT" => {
                p.end()?;
                self.sel = None;
                Reply::ok("UNSELECT completed.")
            }
            "EXPUNGE" => {
                p.end()?;
                self.require_rw()?;
                self.do_expunge(None, false).await?;
                Reply::ok("EXPUNGE completed.")
            }
            "SEARCH" => self.cmd_search(&mut p, false).await?,
            "FETCH" => self.cmd_fetch(&mut p, false).await?,
            "STORE" => self.cmd_store(&mut p, false).await?,
            "COPY" => self.cmd_copy(&mut p, false, false).await?,
            "MOVE" => self.cmd_copy(&mut p, false, true).await?,
            "UID" => {
                let Ok(sub) = p.atom().map(|a| a.to_ascii_uppercase()) else { return Ok(Reply::invalid("Command Error. 12")) };
                if !matches!(sub.as_str(), "SEARCH" | "FETCH" | "STORE" | "COPY" | "MOVE" | "EXPUNGE") {
                    return Ok(Reply::invalid("Command Error. 12"));
                }
                p.sp()?;
                match sub.as_str() {
                    "SEARCH" => self.cmd_search(&mut p, true).await?,
                    "FETCH" => self.cmd_fetch(&mut p, true).await?,
                    "STORE" => self.cmd_store(&mut p, true).await?,
                    "COPY" => self.cmd_copy(&mut p, true, false).await?,
                    "MOVE" => self.cmd_copy(&mut p, true, true).await?,
                    "EXPUNGE" => {
                        let set = p.seq_set()?;
                        p.end()?;
                        self.require_rw()?;
                        self.do_expunge(Some(&set), false).await?;
                        Reply::ok("EXPUNGE completed.")
                    }
                    _ => Reply::invalid("Command Error. 12"),
                }
            }
            _ => Reply::invalid("Command Error. 12"),
        };
        // Changes made by other clients are reported with every command except those that must not
        // include EXPUNGE (FETCH, STORE, SEARCH handled their own non-expunging sync) and ones that
        // leave the selected state.
        let skip_final_sync = matches!(
            cmd.as_str(),
            "FETCH" | "STORE" | "SEARCH" | "UID" | "CLOSE" | "UNSELECT" | "LOGOUT" | "SELECT" | "EXAMINE" | "NOOP" | "CHECK" | "IDLE"
                | "EXPUNGE" | "MOVE" | "LOGIN" | "AUTHENTICATE"
        );
        if !skip_final_sync && self.sel.is_some() && reply.status == Status::Ok {
            self.sync(true).await?;
        }
        Ok(reply)
    }

    /// `NO` for a sequence number beyond EXISTS, `BAD` for message number 0 (live capture).
    fn bad_msn_set(&self, set: &SeqSet) -> Reply {
        let zero = set.0.iter().any(|&(a, b)| matches!(a, crate::parse::Bound::Num(0)) || matches!(b, crate::parse::Bound::Num(0)));
        let text = "The specified message set is invalid.";
        if zero { Reply::bad(text) } else { Reply::no(text) }
    }

    fn require_rw(&self) -> R<()> {
        if self.selected()?.read_only {
            return no("Command received in Invalid state.");
        }
        Ok(())
    }

    // ------------------------------------------------------------------------------ authentication

    async fn cmd_login(&mut self, p: &mut Parser<'_>) -> R {
        let user = p.astring()?;
        p.sp()?;
        let pass = p.astring()?;
        p.end()?;
        if !self.conn.tls && self.cfg.login_type.level() >= LoginType::PlainTextAuthentication.level() {
            // Live capture: Exchange answers BAD (state error), not NO [PRIVACYREQUIRED].
            return Ok(Reply::invalid_state());
        }
        self.login_named(user, pass, None, "LOGIN").await
    }

    /// Logs in with a user name in any of the POP3/IMAP4 forms (`user`, `user@domain`, `domain\user`,
    /// `user@domain/mailbox`, `domain/user/mailbox`); `authzid` is the SASL authorization identity, if any.
    async fn login_named(&mut self, name: String, password: String, authzid: Option<String>, what: &str) -> R {
        let Some(login) = ex_auth::parse_pop_imap_login(&name) else {
            return self.login_failed(&format!("{what} failed."));
        };
        let creds = Credentials { username: login.user, password };
        self.finish_login(creds, login.mailbox.or(authzid), what).await
    }

    async fn cmd_authenticate(&mut self, p: &mut Parser<'_>) -> R {
        let mech = p.atom()?;
        if !self.conn.tls && self.cfg.login_type != LoginType::PlainTextLogin {
            return Ok(Reply::invalid_state());
        }
        // NTLM, GSSAPI and Kerberos are off unless
        // EnableGSSAPIAndNTLMAuth is set (PopImapFlags default 0), which makes them unknown mechanisms.
        let xoauth2 = mech.eq_ignore_ascii_case("XOAUTH2");
        if !xoauth2 && !mech.eq_ignore_ascii_case("PLAIN") {
            return Ok(Reply::bad("Command Argument Error. 11"));
        }
        p.skip_sp();
        let ir = if p.at_end() { None } else { Some(p.atom().or_else(|_| p.astring())?) };
        p.end()?;
        let line = match ir {
            Some(v) if v == "=" => String::new(),
            Some(v) => v,
            None => {
                self.conn.line("+ ");
                self.conn.flush().await?;
                let l = tokio::time::timeout(Duration::from_secs(self.cfg.preauth_timeout), self.conn.read_line(MAX_LINE))
                    .await
                    .map_err(|_| E::Io(io::ErrorKind::TimedOut.into()))??;
                let l = String::from_utf8_lossy(&l).into_owned();
                if l.trim() == "*" {
                    return self.login_failed("The AUTH protocol exchange was canceled by the client.");
                }
                l
            }
        };
        if xoauth2 {
            // There is no OAuth token issuer, so no bearer token is ever valid.
            return self.login_failed("AUTHENTICATE failed.");
        }
        match Credentials::from_sasl_plain_delegate(&line) {
            Ok((c, mailbox)) => self.login_named(c.username, c.password, mailbox, "AUTHENTICATE").await,
            Err(_) => self.login_failed("AUTHENTICATE failed."),
        }
    }

    /// A failed LOGIN or AUTHENTICATE; the fourth one ends the session.
    fn login_failed(&mut self, text: &str) -> R {
        self.failed_logins += 1;
        let mut text = text.to_owned();
        if self.failed_logins >= MAX_FAILED_LOGINS {
            text.push_str(BYE_INVALID);
            self.close_after = true;
        }
        Ok(Reply::no(text))
    }

    async fn finish_login(&mut self, creds: Credentials, mailbox: Option<String>, what: &str) -> R {
        let failed = format!("{what} failed.");
        let result = match ex_auth::authenticate_as(&self.state.store, &creds, self.state.default_domain().as_deref(), ex_auth::Via::new(ex_auth::AppProtocol::Imap, Some(self.peer.ip()))).await {
            Ok(user) => match &mailbox {
                Some(m) => ex_auth::open_delegate(&self.dir, &self.state.store, &user, m, self.state.default_domain().as_deref())
                    .await
                    .map(|target| (user, target)),
                None => Ok((user.clone(), user)),
            },
            Err(e) => Err(e),
        };
        if let Ok((user, _)) = &result
            && !ex_directory::popimap::protocol_enabled(&self.state.store, user.id, Protocol::Imap).await?
        {
            tracing::info!(peer = %self.peer, user = %creds.username, "imap user is not enabled for protocol access");
            return self.login_failed(&failed);
        }
        let blocked = match &result {
            Ok((user, _)) => match ex_auth::oauth::legacy_auth_blocked(&self.state.store, user.id, "Imap").await {
                Ok(b) => b,
                Err(e) => {
                    // The policy cannot be read: the logon fails.
                    tracing::warn!(error = %e, "imap authentication policy unreadable");
                    true
                }
            },
            Err(_) => false,
        };
        match result {
            Ok(_) if blocked => {
                tracing::info!(peer = %self.peer, user = %creds.username, "imap legacy authentication blocked by policy");
                self.login_failed(&failed)
            }
            Ok((user, acct)) => {
                // The connection limit counts the user who logged in, not the mailbox they opened.
                if !self.slot.add_user(user.id, usize::try_from(self.cfg.max_connections_per_user).unwrap_or(usize::MAX)) {
                    return self.login_failed(&failed);
                }
                self.slot.authenticated();
                tracing::info!(peer = %self.peer, user = %user.primary_address, mailbox = %acct.primary_address, "imap login");
                // The logon runs the store's quota check, which may leave the quota message in the Inbox.
                let _ = self.state.store.send_quota_report(acct.id).await;
                // The session is a mailbox logon of ClientType Imap: `MapiLogon.UpdateLastLogonTime`; the logoff time
                // is written when the session ends.
                let _ = self.state.store.record_logon(acct.id).await;
                self.account = Some(acct);
                // Live capture: a successful logon starts the count of invalid commands again (three more end the session).
                self.invalid_commands = 0;
                Ok(Reply::ok(format!("{what} completed.")))
            }
            Err(AuthError::Store(e)) => Err(e.into()),
            // Directory unreachable: an exception in the original (Imap4ResponseFactory.ProcessException), not a failed guess.
            Err(AuthError::Unavailable) => Ok(Reply { status: Status::No, text: "Server Unavailable. 15".into(), invalid: true }),
            Err(e) => {
                tracing::info!(peer = %self.peer, user = %creds.username, error = %e, "imap authentication failed");
                self.login_failed(&failed)
            }
        }
    }

    // ------------------------------------------------------------------------------ folders

    async fn tree(&self) -> R<Tree> {
        let folders: Vec<_> = self.state.store.folders_all(self.acct()?).await?.into_iter().filter(|f| !f.hidden).collect();
        Ok(Tree::build(&folders))
    }

    /// The subscribed mailbox names (none until a client subscribes).
    async fn subscriptions(&self, _tree: &Tree) -> R<Vec<String>> {
        let stored = self.state.store.get_config(self.acct()?, SUBSCRIPTIONS_KEY).await?;
        // Live capture: LSUB on a fresh Exchange mailbox returns nothing until clients SUBSCRIBE.
        Ok(stored.and_then(|v| serde_json::from_value::<Vec<String>>(v).ok()).unwrap_or_default())
    }

    /// The highest UID that earlier read-write sessions have already seen (ImapLastSeenArticleId).
    async fn last_seen(&self, folder_id: i64) -> R<i64> {
        Ok(self.last_seen_stored(folder_id).await?.unwrap_or(0))
    }

    /// ImapLastSeenArticleId as the folder holds it; `None` while no read-write SELECT or CREATE has written it.
    async fn last_seen_stored(&self, folder_id: i64) -> R<Option<i64>> {
        let v = self.state.store.get_config(self.acct()?, &format!("imap.lastseen.{folder_id}")).await?;
        Ok(v.and_then(|v| v.as_i64()))
    }

    async fn set_last_seen(&self, folder_id: i64, uid: i64) -> R<()> {
        let v = serde_json::json!(uid);
        self.state.store.set_config(self.acct()?, &format!("imap.lastseen.{folder_id}"), Some(&v)).await?;
        Ok(())
    }

    async fn cmd_select(&mut self, p: &mut Parser<'_>, examine: bool) -> R {
        let name = decode_mailbox(&p.mailbox_name()?)?;
        p.end()?;
        if name.is_empty() {
            return Err(E::Reply(Reply::invalid("Command Argument Error. 11")));
        }
        self.sel = None;
        let acct = self.acct()?;
        let tree = self.tree().await?;
        let Some(entry) = tree.find(&name) else { return no(format!("{name} doesn't exist.")) };
        let store = &self.state.store;
        let folder = store.folder(acct, entry.id).await?;
        // Read the modseq first: a change racing with the item query is then replayed by the next sync.
        let modseq = store.modseq(acct).await?;
        // The messages with MIME come from the covering index, and so do the appointments, contacts and tasks
        // without MIME (the fields their rendered message and size need); notes carry their body, so they come whole.
        let mut items: Vec<Msg> = store.imap_index(acct, entry.id).await?.into_iter().map(Msg::from).collect();
        let mut others: Vec<Msg> = store.imap_other_index(acct, entry.id).await?.into_iter().map(Msg::of_other).collect();
        others.extend(store.imap_other_notes(acct, entry.id).await?.into_iter().filter(pim_item::listed).map(|i| Msg::of_item(self.account.as_ref(), i)));
        if !others.is_empty() {
            items.extend(others);
            items.sort_by_key(|m| m.uid);
        }
        let exists = items.len();
        let unseen = items.iter().position(|i| !i.flags.contains(Flags::SEEN)).map(|i| i + 1);
        let uid_validity = folder.uid_validity as u32;
        let uid_next = folder.uid_next as u32;
        // Live capture: FLAGS and PERMANENTFLAGS are `\Seen \Answered \Flagged \Deleted \Draft $MDNSent`, without `\*`,
        // whatever the messages carry.
        let flags = String::from("\\Seen \\Answered \\Flagged \\Deleted \\Draft $MDNSent");
        let perm = if examine { "()".to_owned() } else { format!("({flags})") };
        // Recent: messages that arrived since the last read-write SELECT of this folder. A read-write SELECT then
        // moves the mark to the end.
        let seen = self.last_seen(entry.id).await?;
        let recent: HashSet<u32> = items.iter().filter(|i| i.uid > seen).map(|i| i.uid as u32).collect();
        if !examine {
            self.set_last_seen(entry.id, i64::from(uid_next) - 1).await?;
        }
        self.conn.line(&format!("* {exists} EXISTS"));
        self.conn.line(&format!("* {} RECENT", recent.len()));
        self.conn.line(&format!("* FLAGS ({flags})"));
        self.conn.line(&format!("* OK [PERMANENTFLAGS {perm}] Permanent flags"));
        if let Some(u) = unseen {
            self.conn.line(&format!("* OK [UNSEEN {u}] Is the first unseen message"));
        }
        self.conn.line(&format!("* OK [UIDVALIDITY {uid_validity}] UIDVALIDITY value"));
        self.conn.line(&format!("* OK [UIDNEXT {uid_next}] The next unique identifier value"));
        let last_uid = items.last().map_or(0, |i| i.uid as u32);
        self.sel = Some(Selected {
            folder_id: entry.id,
            read_only: examine,
            uid_next: uid_next.max(last_uid + 1),
            items,
            modseq,
            recent,
        });
        Ok(Reply::ok(format!("[{}] {} completed.", if examine { "READ-ONLY" } else { "READ-WRITE" }, if examine { "EXAMINE" } else { "SELECT" })))
    }

    /// The nearest existing folder for a normalised path: the folder itself, or its closest existing ancestor
    /// (`None` is the root).
    /// The second value is the byte length of the prefix of `path` that the folder matched: `Tree::find` compares
    /// case-insensitively (Unicode lowercase), so the folder's own path can have another byte length.
    fn nearest<'t>(tree: &'t Tree, path: &str) -> Option<(&'t mailbox::Entry, usize)> {
        let mut p = path;
        loop {
            if let Some(e) = tree.find(p) {
                return Some((e, p.trim_end_matches(mailbox::DELIM).len()));
            }
            p = &p[..p.rfind(mailbox::DELIM)?];
        }
    }

    async fn cmd_create(&mut self, p: &mut Parser<'_>) -> R {
        let name = decode_mailbox(&p.mailbox_name()?)?;
        p.end()?;
        let bad = || Ok(Reply::bad("Command Argument Error. 11"));
        let Some(norm) = normalize_path(&name) else { return bad() };
        if norm.eq_ignore_ascii_case("INBOX") {
            return no("Mailbox already exists.");
        }
        let tree = self.tree().await?;
        let nearest = Self::nearest(&tree, &norm);
        let (mut parent, rest) = match nearest {
            Some((e, _)) if e.path.eq_ignore_ascii_case(&norm) => return no("Mailbox already exists."),
            Some((e, n)) if n < norm.len() => (e.id, norm[n + 1..].to_owned()),
            Some(_) => return no("Mailbox already exists."),
            // The root is not selectable: creating it is an invalid argument.
            None if norm.is_empty() => return bad(),
            None => (tree.top, norm.clone()),
        };
        // The folders are created from the top down; an empty component is refused where it occurs.
        for part in rest.split(mailbox::DELIM) {
            if part.is_empty() {
                return bad();
            }
            match self.state.store.create_folder(self.acct()?, parent, part, "IPF.Note").await {
                Ok(f) => {
                    self.set_last_seen(f.id, 0).await?;
                    parent = f.id
                }
                Err(ex_store::Error::Invalid(_)) => return bad(),
                Err(ex_store::Error::Conflict(_)) => return no("Folder name is reserved."),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Reply::ok("CREATE completed."))
    }

    async fn cmd_delete(&mut self, p: &mut Parser<'_>) -> R {
        let raw = p.mailbox_name()?;
        let name = decode_mailbox(&raw)?;
        p.end()?;
        let bad = || Ok(Reply::bad("Command Argument Error. 11"));
        let Some(norm) = normalize_path(&name) else { return bad() };
        // The root (the empty path) exists but is not selectable.
        if norm.is_empty() {
            return bad();
        }
        let tree = self.tree().await?;
        let Some(e) = tree.find(&norm) else { return no("The requested item could not be found.") };
        if e.has_children {
            return no("The mailbox has inferiors.");
        }
        if e.role == Some(ex_store::FolderRole::Inbox) {
            let shown = if raw.is_empty() || raw.contains(' ') { format!("\"{raw}\"") } else { raw };
            return no(format!("The special name {shown} cannot be used in this context."));
        }
        let id = e.id;
        // The default folders cannot be deleted: the store refuses and the original reports a failed delete.
        match self.state.store.delete_folder(self.acct()?, id).await {
            Ok(()) => {}
            Err(ex_store::Error::Invalid(_)) => return no("DELETE failed."),
            Err(e) => return Err(e.into()),
        }
        if self.sel.as_ref().is_some_and(|s| s.folder_id == id) {
            self.sel = None;
        }
        Ok(Reply::ok("DELETE completed."))
    }

    async fn cmd_rename(&mut self, p: &mut Parser<'_>) -> R {
        let from = decode_mailbox(&p.mailbox_name()?)?;
        p.sp()?;
        let to = decode_mailbox(&p.mailbox_name()?)?;
        p.end()?;
        let bad = || Ok(Reply::bad("Command Argument Error. 11"));
        let Some(src_path) = normalize_path(&from) else { return bad() };
        let Some(dst_path) = normalize_path(&to) else { return bad() };
        let (dst_parent_path, leaf) = match dst_path.rfind(mailbox::DELIM) {
            Some(i) => (&dst_path[..i], &dst_path[i + 1..]),
            None => ("", dst_path.as_str()),
        };
        let tree = self.tree().await?;
        // The root (the empty path) is a folder that exists and is not selectable.
        if dst_path.is_empty() || tree.find(&dst_path).is_some() {
            return if dst_path.is_empty() { bad() } else { no("Target folder already exists.") };
        }
        let Some(src) = tree.find(&src_path) else {
            return if src_path.is_empty() { bad() } else { no("Source folder is not found.") };
        };
        let parent = if dst_parent_path.is_empty() { Some(tree.top) } else { tree.find(dst_parent_path).map(|e| e.id) };
        let Some(new_parent) = parent else { return bad() };
        // The new parent may not be below the folder being renamed (it may be the folder itself).
        let below = dst_parent_path.len() > src.path.len()
            && dst_parent_path.to_lowercase().starts_with(&format!("{}{}", src.path.to_lowercase(), mailbox::DELIM));
        if below {
            return bad();
        }
        let acct = self.acct()?;
        let src_id = src.id;
        let is_inbox = src.role == Some(ex_store::FolderRole::Inbox);
        let has_role = src.role.is_some();
        if is_inbox {
            // The inbox cannot move: its messages go to a new folder below the top.
            let folder = match self.state.store.create_folder(acct, tree.top, leaf, "IPF.Note").await {
                Ok(f) => f,
                Err(ex_store::Error::Invalid(_)) => return bad(),
                Err(ex_store::Error::Conflict(_)) => return no("Folder name is reserved."),
                Err(e) => return Err(e.into()),
            };
            for it in self.state.store.items(acct, src_id).await? {
                self.state.store.move_item(acct, it.id, folder.id).await?;
            }
            // The new folder is made without ImapLastSeenArticleId, so it is not marked as having new messages.
            let moved = self.state.store.folder(acct, folder.id).await?;
            self.set_last_seen(folder.id, moved.uid_next - 1).await?;
            return Ok(Reply::ok("RENAME completed."));
        }
        if has_role {
            // The store refuses to rename a well-known folder (a validation failure in the original).
            return bad();
        }
        // The new parent is the folder itself: only the name changes, the folder stays where it is.
        let same_parent = dst_parent_path.eq_ignore_ascii_case(&src.path)
            || src.path.rsplit_once(mailbox::DELIM).map_or("", |(p, _)| p).eq_ignore_ascii_case(dst_parent_path);
        let move_to = if same_parent { None } else { Some(new_parent) };
        match self.state.store.update_folder(acct, src_id, Some(leaf), move_to).await {
            Ok(_) => {}
            Err(ex_store::Error::Invalid(_)) => return bad(),
            Err(e) => return Err(e.into()),
        }
        Ok(Reply::ok("RENAME completed."))
    }

    async fn cmd_list(&mut self, p: &mut Parser<'_>, cmd: &str) -> R {
        // Exactly two arguments; extensions such as `(SPECIAL-USE)` or `RETURN (...)` are extra arguments.
        if p.count_args() != 2 {
            return Err(ParseError("unexpected trailing data").into());
        }
        let reference = decode_mailbox(&p.mailbox_name()?)?;
        p.sp()?;
        let pattern = decode_mailbox(&p.list_mailbox()?)?;
        p.end()?;
        if pattern.matches(['*', '%']).count() > 10 {
            return Ok(Reply::bad("Command Argument Error. 11"));
        }
        if pattern.is_empty() {
            let flags = if cmd == "LSUB" { "\\Noselect" } else { "\\Noselect \\HasChildren" };
            self.conn.line(&format!("* {cmd} ({flags}) \"/\" \"\""));
            return Ok(Reply::ok(format!("{cmd} completed.")));
        }
        // The reference is a literal prefix of the pattern.
        let full = format!("{reference}{pattern}");
        let tree = self.tree().await?;
        let marked = self.marked_folders(&tree).await?;
        if cmd == "LSUB" {
            let deep = pattern.contains(['*', '/']);
            self.lsub(&tree, &full, deep, &marked).await?;
        } else {
            for e in tree.entries.iter().filter(|e| mailbox::wildcard_match(&full, &e.path)) {
                let flags = Self::list_flags(e, &marked);
                self.list_line(cmd, &flags, &e.path);
            }
        }
        Ok(Reply::ok(format!("{cmd} completed.")))
    }

    /// Folders that report `\Marked`: the inbox, and folders with messages that arrived since the last
    /// read-write SELECT (NextArticleId greater than ImapLastSeenArticleId + 1).
    async fn marked_folders(&self, tree: &Tree) -> R<HashSet<i64>> {
        let mut out = HashSet::new();
        for e in &tree.entries {
            // A folder without ImapLastSeenArticleId is not marked
            // (live capture: Calendar with items, never selected over IMAP).
            let marked = match self.last_seen_stored(e.id).await? {
                Some(seen) => e.uid_next > 1 && e.uid_next > seen + 1,
                None => false,
            };
            if e.role == Some(ex_store::FolderRole::Inbox) || marked {
                out.insert(e.id);
            }
        }
        Ok(out)
    }

    /// LSUB: the stored subscription names that match the pattern, in stored order, then the top-level parent of
    /// subscribed names below it when the pattern could match that parent, flagged `\Noselect`.
    async fn lsub(&mut self, tree: &Tree, full: &str, deep: bool, marked: &HashSet<i64>) -> Result<(), E> {
        let subs = self.subscriptions(tree).await?;
        let mut matched: Vec<String> = Vec::new();
        let mut parents: Vec<String> = Vec::new();
        for s in &subs {
            if mailbox::wildcard_match(full, s) {
                matched.push(s.clone());
                parents.retain(|p| p != s);
            } else if !deep
                && let Some((top, _)) = s.split_once(mailbox::DELIM)
                && mailbox::wildcard_match(full, top)
                && !matched.iter().any(|m| m == top)
                && !parents.iter().any(|p| p == top)
            {
                parents.push(top.to_owned());
            }
        }
        for (names, noselect) in [(&matched, false), (&parents, true)] {
            for name in names {
                let mut flags = tree.find(name).map_or_else(|| "\\HasNoChildren".to_owned(), |e| Self::list_flags(e, marked));
                if noselect {
                    flags.push_str(" \\Noselect");
                }
                self.list_line("LSUB", &flags, name);
            }
        }
        Ok(())
    }

    fn list_flags(e: &Entry, marked: &HashSet<i64>) -> String {
        let mut attrs = Vec::new();
        if marked.contains(&e.id) {
            attrs.push("\\Marked");
        }
        attrs.push(if e.has_children { "\\HasChildren" } else { "\\HasNoChildren" });
        if let Some(s) = e.special_use() {
            attrs.push(s);
        }
        attrs.join(" ")
    }

    fn list_line(&mut self, cmd: &str, flags: &str, path: &str) {
        self.conn.put(format!("* {cmd} ({flags}) \"/\" ").as_bytes());
        if path.contains(['"', '\\']) {
            let enc = utf7::encode(path);
            self.conn.put(format!("{{{}}}\r\n", enc.len()).as_bytes());
            self.conn.put(enc.as_bytes());
        } else {
            self.conn.put(&mailbox_string(path));
        }
        self.conn.put(b"\r\n");
    }

    async fn cmd_status(&mut self, p: &mut Parser<'_>) -> R {
        let name = decode_mailbox(&p.mailbox_name()?)?;
        p.sp()?;
        let items = p.status_items()?;
        p.end()?;
        let acct = self.acct()?;
        let tree = self.tree().await?;
        let Some(e) = tree.find(&name) else { return no(format!("{name} doesn't exist.")) };
        let folder = self.state.store.folder(acct, e.id).await?;
        // The counts come from the database; RECENT counts the UIDs above the last seen one unless the folder is selected.
        let seen = match self.sel.as_ref().filter(|s| s.folder_id == e.id) {
            Some(_) => 0,
            None if items.iter().any(|i| i.eq_ignore_ascii_case("RECENT")) => self.last_seen(e.id).await?,
            None => 0,
        };
        let counts = self.state.store.imap_counts(acct, e.id, seen).await?;
        let mut out = Vec::new();
        for it in &items {
            let v = match it.to_ascii_uppercase().as_str() {
                "MESSAGES" => counts.messages as u64,
                "RECENT" => match self.sel.as_ref().filter(|s| s.folder_id == e.id) {
                    Some(s) => s.recent.len() as u64,
                    None => counts.recent as u64,
                },
                "UIDNEXT" => (folder.uid_next as u64).max(if counts.messages > 0 { counts.max_uid as u64 + 1 } else { 0 }),
                "UIDVALIDITY" => folder.uid_validity as u32 as u64,
                "UNSEEN" => counts.unseen as u64,
                _ => return Err(E::Reply(Reply::bad("Command Argument Error. 11"))),
            };
            // Exchange echoes the item names as the client typed them.
            out.push(format!("{it} {v}"));
        }
        self.conn.put(b"* STATUS ");
        self.conn.put(&mailbox_string(&e.path));
        // Exchange leaves a space after the closing parenthesis (live capture).
        self.conn.put(format!(" ({}) \r\n", out.join(" ")).as_bytes());
        Ok(Reply::ok("STATUS completed."))
    }

    // ------------------------------------------------------------------------------ APPEND / COPY / MOVE

    async fn cmd_append(&mut self, p: &mut Parser<'_>) -> R {
        let name = decode_mailbox(&p.mailbox_name()?)?;
        p.skip_sp();
        // At most two optional arguments (flags and/or date) come before the literal.
        let mut opts: Vec<String> = Vec::new();
        while !p.at_end() && p.peek() != Some(0) && p.peek() != Some(b'{') {
            if opts.len() == 2 {
                return Err(ParseError("unexpected trailing data").into());
            }
            opts.push(if p.peek() == Some(b'(') { p.paren_group()? } else { p.astring()? });
            p.skip_sp();
        }
        if p.peek() != Some(0) {
            return Err(ParseError("expected literal").into());
        }
        let data = p.string_bytes()?;
        p.end()?;
        if data.is_empty() {
            return Err(ParseError("expected literal").into());
        }
        if name.is_empty() {
            return Ok(Reply::bad("Command Argument Error. 11"));
        }
        let acct = self.acct()?;
        let tree = self.tree().await?;
        let Some(e) = tree.find(&name) else { return no("[TRYCREATE] Folder is not found.") };
        // One optional argument is flags or a date, two are flags then date.
        let (parsed, when) = match opts.as_slice() {
            [] => (Some(ParsedFlags::default()), None),
            [one] => {
                let (f, d) = (parse_flag_string(one), parse_append_date(one));
                if f.is_none() && d.is_none() {
                    return Ok(Reply::bad("Command Argument Error. 11"));
                }
                (f.or_else(|| Some(ParsedFlags::default())), d)
            }
            [flags, date] => match (parse_flag_string(flags), parse_append_date(date)) {
                (Some(f), Some(d)) => (Some(f), Some(d)),
                _ => return Ok(Reply::bad("Command Argument Error. 11")),
            },
            _ => unreachable!("at most two optional arguments"),
        };
        let parsed = parsed.unwrap_or_default();
        if parsed.recent {
            return Ok(Reply::bad("Command Argument Error. 11"));
        }
        if data.len() > MAX_APPEND {
            return no("Maximum size of appendable message has been exceeded");
        }
        if let Err(ex_store::Error::QuotaExceeded(_)) = self.state.store.check_storage_shutoff(acct).await {
            return Ok(Reply::bad("Command Argument Error. 11"));
        }
        let item = self.state.store.append_imap_message(acct, e.id, &data, parsed.flags, &parsed.keywords, when.unwrap_or_else(chrono::Utc::now)).await?;
        let validity = self.state.store.folder(acct, e.id).await?.uid_validity as u32;
        if parsed.keywords_seen {
            self.conn.line("* NO Keywords are not supported!");
        }
        self.sync(true).await?;
        Ok(Reply::ok(format!("[APPENDUID {validity} {}] APPEND completed.", item.uid)))
    }

    async fn cmd_copy(&mut self, p: &mut Parser<'_>, by_uid: bool, mv: bool) -> R {
        let set = p.seq_set()?;
        p.sp()?;
        let name = decode_mailbox(&p.mailbox_name()?)?;
        p.end()?;
        if mv {
            self.require_rw()?;
        }
        self.sync(false).await?;
        let acct = self.acct()?;
        let tree = self.tree().await?;
        let Some(dest) = tree.find(&name) else { return no("[TRYCREATE] The destination mailbox could not be found.") };
        let dest_id = dest.id;
        let word = if mv { "MOVE" } else { "COPY" };
        if !by_uid && !self.selected()?.msn_set_valid(&set) {
            return Ok(self.bad_msn_set(&set));
        }
        let (targets, same) = {
            let sel = self.selected()?;
            (sel.targets(&set, by_uid), sel.folder_id == dest_id)
        };
        if targets.is_empty() {
            // Live capture: nothing to copy still answers with an empty COPYUID.
            let validity = self.state.store.folder(acct, dest_id).await?.uid_validity as u32;
            if mv {
                self.conn.line(&format!("* OK [COPYUID {validity}  ]"));
            }
            return Ok(Reply::ok(if mv { "MOVE completed.".to_owned() } else { format!("[COPYUID {validity}  ] COPY completed.") }));
        }
        if same && mv {
            // Live capture: moving into the folder the messages are in changes nothing and answers with
            // identical source and destination UIDs.
            let uids: Vec<u32> = targets.iter().map(|&i| self.selected().map_or(0, |s| s.items[i].uid as u32)).collect();
            let validity = self.state.store.folder(acct, dest_id).await?.uid_validity as u32;
            let set = format_uid_set(&uids);
            self.conn.line(&format!("* OK [COPYUID {validity} {set} {set}]"));
            return Ok(Reply::ok("MOVE completed."));
        }
        let mut src_uids = Vec::new();
        let mut dst_uids = Vec::new();
        let mut moved_idx = Vec::new();
        let mut failure: Option<E> = None;
        for &idx in &targets {
            let item = self.selected()?.items[idx].clone();
            let res = if mv {
                self.state.store.move_item(acct, item.id, dest_id).await
            } else {
                self.state.store.copy_item(acct, item.id, dest_id).await
            };
            match res {
                Ok(new) => {
                    src_uids.push(item.uid as u32);
                    dst_uids.push(new.uid as u32);
                    moved_idx.push(idx);
                }
                Err(ex_store::Error::NotFound) => continue,
                Err(e) => {
                    failure = Some(e.into());
                    break;
                }
            }
        }
        let validity = if src_uids.is_empty() { 0 } else { self.state.store.folder(acct, dest_id).await?.uid_validity as u32 };
        let code = (!src_uids.is_empty())
            .then(|| format!("COPYUID {validity} {} {}", format_uid_set(&src_uids), format_uid_set(&dst_uids)));
        if mv {
            if let Some(c) = &code {
                self.conn.line(&format!("* OK [{c}]"));
            }
            if !moved_idx.is_empty() {
                self.expunge_indices(&moved_idx);
                let n = self.selected()?.items.len();
                self.conn.line(&format!("* {n} EXISTS"));
            }
            self.sync(true).await?;
        }
        if let Some(f) = failure {
            return Err(f);
        }
        Ok(Reply::ok(match (&code, mv) {
            (Some(c), false) => format!("[{c}] COPY completed."),
            _ => format!("{word} completed."),
        }))
    }

    // ------------------------------------------------------------------------------ synchronisation

    /// Removes the (ascending) indices from the selected list, emitting `EXPUNGE` responses highest first, each
    /// with the number the message had before any of them went (so every number stays valid).
    fn expunge_indices(&mut self, idxs: &[usize]) {
        let Some(sel) = self.sel.as_mut() else { return };
        for &i in idxs.iter().rev() {
            if i < sel.items.len() {
                let it = sel.items.remove(i);
                sel.recent.remove(&(it.uid as u32));
                self.conn.line(&format!("* {} EXPUNGE", i + 1));
            }
        }
    }

    /// Reports changes made since the last sync. With `allow_expunge == false` removals are held back
    /// (RFC 3501: no EXPUNGE during FETCH/STORE/SEARCH) and the sync point is not advanced past them.
    async fn sync(&mut self, allow_expunge: bool) -> R<()> {
        // Before authentication there is nothing to synchronise (NOOP is allowed in every state).
        let Some(acct) = self.account.as_ref().map(|a| a.id) else { return Ok(()) };
        let Some(sel) = self.sel.as_ref() else { return Ok(()) };
        let (folder_id, since) = (sel.folder_id, sel.modseq);
        let ch = match self.state.store.changes(acct, folder_id, since).await {
            Ok(c) => c,
            Err(ex_store::Error::NotFound) => {
                self.conn.line("* BYE Selected mailbox was deleted.");
                return Err(E::Close);
            }
            Err(e) => return Err(e.into()),
        };
        let sel = self.sel.as_mut().expect("selected");
        let mut held_back = false;
        let recent_before = sel.recent.len();
        let mut gone_idx: Vec<usize> = Vec::new();
        if !ch.removed.is_empty() {
            if allow_expunge {
                let gone: HashSet<u32> = ch.removed.iter().map(|t| t.uid as u32).collect();
                gone_idx = sel.items.iter().enumerate().filter(|(_, i)| gone.contains(&(i.uid as u32))).map(|(n, _)| n).collect();
                for &n in &gone_idx {
                    let uid = sel.items[n].uid as u32;
                    sel.recent.remove(&uid);
                }
            } else {
                held_back = true;
            }
        }
        // Items are replaced or inserted after the removals are reported (positions are those before them).
        let mut added = 0usize;
        let mut changed_uids: Vec<u32> = Vec::new();
        let mut pending_items: Vec<Msg> = Vec::new();
        let mime_ids: Vec<i64> = ch.changed.iter().filter(|i| i.blob.is_some()).map(|i| i.id).collect();
        let stored_sizes = self.state.store.message_sizes(acct, &mime_ids).await.unwrap_or_default();
        for mut item in ch.changed {
            if !pim_item::listed(&item) {
                continue;
            }
            if let Some(size) = stored_sizes.get(&item.id) {
                item.size = *size;
            }
            let item = Msg::of_item(self.account.as_ref(), item);
            let uid = item.uid as u32;
            match sel.find_uid(uid) {
                Ok(idx) => {
                    let cur = &sel.items[idx];
                    if cur.flags != item.flags || cur.keywords != item.keywords {
                        changed_uids.push(uid);
                    }
                    pending_items.push(item);
                }
                Err(_) => {
                    sel.uid_next = sel.uid_next.max(uid + 1);
                    sel.recent.insert(uid);
                    pending_items.push(item);
                    added += 1;
                }
            }
        }
        let recent_after = sel.recent.len();
        if recent_after != recent_before {
            self.conn.line(&format!("* {recent_after} RECENT"));
        }
        self.expunge_indices(&gone_idx);
        let sel = self.sel.as_mut().expect("selected");
        for item in pending_items {
            let uid = item.uid as u32;
            match sel.find_uid(uid) {
                Ok(idx) => sel.items[idx] = item,
                Err(pos) => sel.items.insert(pos, item),
            }
        }
        if added > 0 || !gone_idx.is_empty() {
            self.conn.line(&format!("* {} EXISTS", sel.items.len()));
        }
        for uid in changed_uids {
            if let Ok(idx) = sel.find_uid(uid) {
                let it = &sel.items[idx];
                let names = flag_names(it.flags, &it.keywords, sel.recent.contains(&uid));
                self.conn.line(&format!("* {} FETCH (UID {uid} FLAGS ({}))", idx + 1, names.join(" ")));
            }
        }
        if !held_back {
            sel.modseq = ch.modseq;
        }
        let read_only = sel.read_only;
        // Telling the client about new messages moves the mark like a SELECT does.
        if added > 0 && !read_only {
            let f = self.state.store.folder(acct, folder_id).await?;
            self.set_last_seen(folder_id, f.uid_next - 1).await?;
        }
        Ok(())
    }

    async fn do_expunge(&mut self, only: Option<&SeqSet>, silent: bool) -> R<()> {
        self.sync(false).await?;
        let acct = self.acct()?;
        let sel = self.selected()?;
        let max = sel.max_uid();
        let idxs: Vec<usize> = sel
            .items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.flags.contains(Flags::DELETED) && only.is_none_or(|s| s.contains(i.uid as u32, max)))
            .map(|(n, _)| n)
            .collect();
        let ids: Vec<i64> = idxs.iter().map(|&n| sel.items[n].id).collect();
        let mut done = Vec::new();
        for (n, id) in idxs.iter().zip(ids) {
            match self.state.store.delete_item(acct, id).await {
                Ok(()) | Err(ex_store::Error::NotFound) => done.push(*n),
                Err(e) => return Err(e.into()),
            }
        }
        if silent {
            if let Some(sel) = self.sel.as_mut() {
                let gone: HashSet<usize> = done.into_iter().collect();
                let mut i = 0;
                sel.items.retain(|_| {
                    let keep = !gone.contains(&i);
                    i += 1;
                    keep
                });
            }
        } else {
            self.expunge_indices(&done);
            if !done.is_empty() {
                let (folder_id, read_only) = (self.selected()?.folder_id, self.selected()?.read_only);
                if !read_only {
                    let f = self.state.store.folder(acct, folder_id).await?;
                    self.set_last_seen(folder_id, f.uid_next - 1).await?;
                }
            }
            // Live capture: EXPUNGE and UID EXPUNGE always end with the message count.
            let n = self.selected()?.items.len();
            self.conn.line(&format!("* {n} EXISTS"));
        }
        self.sync(true).await?;
        Ok(())
    }

    async fn cmd_idle(&mut self) -> R {
        self.conn.line("+ IDLE accepted, awaiting DONE command.");
        self.conn.flush().await?;
        let mut rx = self.state.store.subscribe();
        let acct = self.acct()?;
        let folder = self.sel.as_ref().map(|s| s.folder_id);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(self.cfg.authenticated_timeout);
        let mut stop = self.stop.clone();
        loop {
            tokio::select! {
                () = Self::stop_requested(&mut stop) => {
                    self.conn.line("* BYE Connection is closed. 12");
                    return Err(E::Close);
                }
                line = self.conn.read_line(MAX_LINE) => {
                    let line = line?;
                    if line.trim_ascii().eq_ignore_ascii_case(b"DONE") {
                        break;
                    }
                    // While idling every other line is a command in the wrong state; the session stays idle.
                    let tag = String::from_utf8_lossy(&line).split(' ').next().unwrap_or_default().to_owned();
                    self.invalid_commands += 1;
                    self.failed_commands += 1;
                    if self.invalid_commands >= MAX_INVALID_COMMANDS {
                        self.conn.line(&format!("{tag} BAD Command received in Invalid state.{BYE_INVALID}"));
                        self.conn.flush().await?;
                        return Err(E::Close);
                    }
                    self.conn.line(&format!("{tag} BAD Command received in Invalid state."));
                    self.conn.flush().await?;
                    if self.failed_commands >= MAX_FAILED_COMMANDS {
                        return Err(E::Close);
                    }
                }
                ev = rx.recv() => {
                    let relevant = match ev {
                        Ok(e) => e.account_id == acct && (e.folder_id.is_none() || e.folder_id == folder),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => false,
                    };
                    if relevant && folder.is_some() {
                        self.sync(true).await?;
                        self.conn.flush().await?;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    self.conn.line("* BYE Connection is closed. 11");
                    return Err(E::Close);
                }
            }
        }
        self.sync(true).await?;
        Ok(Reply::ok("IDLE completed."))
    }

    // ------------------------------------------------------------------------------ SEARCH

    async fn cmd_search(&mut self, p: &mut Parser<'_>, by_uid: bool) -> R {
        let key = match parse_search(p) {
            Ok(k) => k,
            Err(ParseError("BADCHARSET")) => return no("[BADCHARSET (US-ASCII)] The specified charset is not supported."),
            Err(e) => return Err(e.into()),
        };
        self.sync(false).await?;
        let (want_content, want_text) = (needs_content(&key), needs_text(&key));
        // The items themselves (subject, addresses, sent time, MIME) are read, a block at a time, only for a search that
        // looks at them.
        let want_item = want_content || needs_item(&key);
        let want_size = needs_size(&key);
        let acct = self.acct()?;
        let sel = self.selected()?;
        let (max_seq, max_uid) = (sel.items.len() as u32, sel.max_uid());
        let mut hits = Vec::new();
        let mut block: HashMap<i64, Item> = HashMap::new();
        for (idx, m) in sel.items.iter().enumerate() {
            if want_item && idx % SEARCH_BLOCK == 0 {
                let ids: Vec<i64> = sel.items[idx..(idx + SEARCH_BLOCK).min(sel.items.len())].iter().map(|m| m.id).collect();
                block = self.state.store.items_by_ids(acct, &ids).await?;
            }
            let item = block.get(&m.id);
            let loaded = if want_content {
                match match item {
                    Some(item) => self.item_message(item).await,
                    None => Err(ex_store::Error::NotFound),
                } {
                    Ok(data) => {
                        let root = parse_message(&data);
                        let full_lower = if want_text { String::from_utf8_lossy(&data).to_lowercase() } else { String::new() };
                        let body_lower = if want_text { mime::body_text(&data, &root).to_lowercase() } else { String::new() };
                        Some(Loaded { data, root, full_lower, body_lower })
                    }
                    Err(_) => None,
                }
            } else {
                None
            };
            let _ = loaded.as_ref().map(|l| l.data.len());
            let ctx = Ctx {
                m,
                size: if want_size { m.size(self.account.as_ref()) } else { 0 },
                item,
                seq: idx as u32 + 1,
                max_seq,
                max_uid,
                recent: sel.recent.contains(&(m.uid as u32)),
                msg: loaded.as_ref(),
            };
            if eval(&key, &ctx) {
                hits.push(if by_uid { m.uid as u32 } else { idx as u32 + 1 });
            }
        }
        // Exchange's content search keeps the newest hits (lab: the last 250 in sequence order).
        if content_capped(&key) && hits.len() > MAX_CONTENT_SEARCH_HITS {
            hits.drain(..hits.len() - MAX_CONTENT_SEARCH_HITS);
        }
        let list: String = hits.iter().map(|n| format!(" {n}")).collect();
        self.conn.line(&format!("* SEARCH{list}"));
        Ok(Reply::ok("SEARCH completed."))
    }

    // ------------------------------------------------------------------------------ STORE

    async fn cmd_store(&mut self, p: &mut Parser<'_>, by_uid: bool) -> R {
        let set = p.seq_set()?;
        p.sp()?;
        let what = p.atom()?.to_ascii_uppercase();
        p.sp()?;
        let names = p.flag_list()?;
        p.end()?;
        let (mode, silent) = match what.as_str() {
            "FLAGS" => (0, false),
            "FLAGS.SILENT" => (0, true),
            "+FLAGS" => (1, false),
            "+FLAGS.SILENT" => (1, true),
            "-FLAGS" => (2, false),
            "-FLAGS.SILENT" => (2, true),
            _ => return Err(ParseError("bad store item").into()),
        };
        self.require_rw()?;
        self.sync(false).await?;
        let acct = self.acct()?;
        let invalid = !by_uid && !self.selected()?.msn_set_valid(&set);
        let targets = self.selected()?.targets(&set, by_uid);
        if names.iter().any(|n| n.eq_ignore_ascii_case("\\Recent")) {
            return Ok(Reply::bad("Command Argument Error. 11"));
        }
        // Validate once so that a bad flag fails the whole command before anything changes.
        let refused = apply_flags(&names, true, &mut Flags::default(), &mut Vec::new()).map_err(|m| E::Reply(Reply::bad(m)))?;
        if refused {
            self.conn.line("* NO Keywords are not supported!");
        }
        for idx in targets {
            let item = self.selected()?.items[idx].clone();
            let (mut flags, mut kws) = (item.flags, item.keywords.clone());
            if mode == 0 {
                flags = Flags(item.flags.0 & Flags::HIDDEN_STATE.0);
                kws.clear();
            }
            apply_flags(&names, mode != 2, &mut flags, &mut kws).map_err(|m| E::Reply(Reply::bad(m)))?;
            let updated = if flags != item.flags || kws != item.keywords {
                match self.state.store.set_flags(acct, item.id, flags, Some(&kws)).await {
                    Ok(u) => Msg { flags: u.flags, keywords: u.keywords, ..item },
                    Err(ex_store::Error::NotFound) => continue,
                    Err(e) => return Err(e.into()),
                }
            } else {
                item
            };
            let sel = self.sel.as_mut().expect("selected");
            let uid = updated.uid as u32;
            let names = flag_names(updated.flags, &updated.keywords, sel.recent.contains(&uid));
            sel.items[idx] = updated;
            if !silent {
                // Live capture: the STORE response carries no UID, even for UID STORE.
                self.conn.line(&format!("* {} FETCH (FLAGS ({}))", idx + 1, names.join(" ")));
            }
        }
        // The messages that exist were stored; a set that reaches past the end is then refused.
        if invalid {
            return Ok(self.bad_msn_set(&set));
        }
        Ok(Reply::ok("STORE completed."))
    }

    // ------------------------------------------------------------------------------ FETCH

    async fn cmd_fetch(&mut self, p: &mut Parser<'_>, by_uid: bool) -> R {
        let set = p.seq_set()?;
        p.sp()?;
        let attrs = parse_fetch_attrs(p)?;
        self.sync(false).await?;
        // The messages that exist are answered first; a set that reaches past the end is then refused.
        let invalid = !by_uid && !self.selected()?.msn_set_valid(&set);
        let targets = self.selected()?.targets(&set, by_uid);
        for idx in targets {
            self.fetch_one(idx, &attrs, by_uid).await?;
            self.conn.flush_if_big().await?;
        }
        if invalid {
            return Ok(self.bad_msn_set(&set));
        }
        Ok(Reply::ok("FETCH completed."))
    }

    async fn fetch_one(&mut self, idx: usize, attrs: &[FetchAttr], by_uid: bool) -> R<()> {
        let acct = self.acct()?;
        let sel = self.selected()?;
        let mut item = sel.items[idx].clone();
        let read_only = sel.read_only;
        let needs_content = attrs.iter().any(|a| !matches!(a, FetchAttr::Flags | FetchAttr::Uid | FetchAttr::InternalDate | FetchAttr::Size));
        // The item itself (its MIME) is read for a FETCH that asks for more than the session keeps.
        let stored = if needs_content {
            match self.state.store.item(acct, item.id).await {
                Ok(i) => Some(i),
                Err(ex_store::Error::NotFound) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        } else {
            None
        };
        let data = if let Some(stored) = &stored {
            match self.item_message(stored).await {
                Ok(d) => Some(d),
                Err(ex_store::Error::NotFound) => return Ok(()),
                Err(ex_store::Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        } else {
            None
        };
        let root = data.as_deref().map(parse_message);
        let sets_seen = attrs.iter().any(|a| {
            matches!(a, FetchAttr::Rfc822 | FetchAttr::Rfc822Text | FetchAttr::Section { peek: false, .. })
        });
        let mut seen_changed = false;
        if sets_seen && !read_only && !item.flags.contains(Flags::SEEN) {
            match self.state.store.set_flags(acct, item.id, item.flags.with(Flags::SEEN), None).await {
                Ok(u) => {
                    item = Msg { flags: u.flags, keywords: u.keywords, ..item };
                    self.sel.as_mut().expect("selected").items[idx] = item.clone();
                    seen_changed = true;
                }
                Err(ex_store::Error::NotFound) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
        let sel = self.sel.as_ref().expect("selected");
        let recent = sel.recent.contains(&(item.uid as u32));
        let mut out: Vec<u8> = format!("* {} FETCH (", idx + 1).into_bytes();
        let mut first = true;
        let mut sep = |out: &mut Vec<u8>| {
            if !first {
                out.push(b' ');
            }
            first = false;
        };
        let literal = |label: String, bytes: &[u8]| -> Vec<u8> {
            let mut v = format!("{label} {{{}}}\r\n", bytes.len()).into_bytes();
            v.extend_from_slice(bytes);
            v
        };
        let raw = data.as_deref().unwrap_or(&[]);
        for a in attrs {
            sep(&mut out);
            match a {
                FetchAttr::Flags => out.extend(
                    format!("FLAGS ({})", flag_names(item.flags, &item.keywords, recent).join(" ")).into_bytes(),
                ),
                FetchAttr::Uid => out.extend(format!("UID {}", item.uid).into_bytes()),
                FetchAttr::InternalDate => {
                    out.extend(format!("INTERNALDATE \"{}\"", imap_date(&item)).into_bytes())
                }
                FetchAttr::Size => out.extend(format!("RFC822.SIZE {}", item.size(self.account.as_ref())).into_bytes()),
                FetchAttr::Envelope => {
                    out.extend_from_slice(b"ENVELOPE ");
                    out.extend(envelope(root.as_ref().expect("content loaded")));
                }
                FetchAttr::Body => {
                    out.extend_from_slice(b"BODY ");
                    if stored.as_ref().is_some_and(pim_item::is_non_renderable) {
                        out.extend(pim_item::non_renderable_bodystructure(raw, false));
                        continue;
                    }
                    out.extend(bodystructure(raw, root.as_ref().expect("content loaded"), false));
                }
                FetchAttr::BodyStructure => {
                    out.extend_from_slice(b"BODYSTRUCTURE ");
                    if stored.as_ref().is_some_and(pim_item::is_non_renderable) {
                        out.extend(pim_item::non_renderable_bodystructure(raw, true));
                        continue;
                    }
                    out.extend(bodystructure(raw, root.as_ref().expect("content loaded"), true));
                }
                FetchAttr::Rfc822 => out.extend(literal("RFC822".into(), raw)),
                FetchAttr::Rfc822Header | FetchAttr::Rfc822Text => {
                    let r = root.as_ref().expect("content loaded");
                    let (name, kind) = if matches!(a, FetchAttr::Rfc822Header) {
                        ("RFC822.HEADER", SectionKind::Header)
                    } else {
                        ("RFC822.TEXT", SectionKind::Text)
                    };
                    let b = mime::section_bytes(raw, r, &crate::parse::Section { path: vec![], kind }).unwrap_or_default();
                    out.extend(literal(name.into(), &b));
                }
                FetchAttr::Section { section, partial, .. } => {
                    let r = root.as_ref().expect("content loaded");
                    let full = mime::section_bytes(raw, r, section).unwrap_or_default();
                    let (bytes, origin): (&[u8], Option<u64>) = match partial {
                        Some((off, len)) => {
                            let start = (*off).min(full.len() as u64) as usize;
                            let end = off.saturating_add(*len).min(full.len() as u64) as usize;
                            (&full[start..end.max(start)], Some(*off))
                        }
                        None => (&full, None),
                    };
                    let mut label = String::from("BODY[");
                    label.push_str(&section.path.iter().map(u32::to_string).collect::<Vec<_>>().join("."));
                    let kind = match &section.kind {
                        SectionKind::Whole => String::new(),
                        SectionKind::Header => "HEADER".into(),
                        SectionKind::Text => "TEXT".into(),
                        SectionKind::Mime => "MIME".into(),
                        SectionKind::HeaderFields(n) => format!("HEADER.FIELDS ({})", n.join(" ")),
                        SectionKind::HeaderFieldsNot(n) => format!("HEADER.FIELDS.NOT ({})", n.join(" ")),
                    };
                    if !section.path.is_empty() && !kind.is_empty() {
                        label.push('.');
                    }
                    label.push_str(&kind);
                    label.push(']');
                    if let Some(o) = origin {
                        label.push_str(&format!("<{o}>"));
                    }
                    let total = full.len() as u64;
                    let offset = origin.unwrap_or(0);
                    let (sent, len_limit) = (bytes.len() as u64, partial.map(|p| p.1));
                    let _ = len_limit;
                    if total > 0 && total == offset {
                        out.extend(format!("{label} {{0}}\r\n").into_bytes());
                    } else if total > 0 && sent == 0 {
                        out.extend(format!("{label} \"\"").into_bytes());
                    } else if sent == 0 {
                        out.extend(format!("{label} NIL").into_bytes());
                    } else {
                        out.extend(literal(label, bytes));
                    }
                }
            }
        }
        if seen_changed && !attrs.contains(&FetchAttr::Flags) {
            sep(&mut out);
            out.extend(format!("FLAGS ({})", flag_names(item.flags, &item.keywords, recent).join(" ")).into_bytes());
        }
        // Live capture: UID FETCH appends the UID after the requested items when it was not asked for.
        if by_uid && !attrs.contains(&FetchAttr::Uid) {
            sep(&mut out);
            out.extend(format!("UID {}", item.uid).into_bytes());
        }
        out.extend_from_slice(b")\r\n");
        self.conn.put(&out);
        Ok(())
    }
}

#[cfg(test)]
mod slice_tests {
    use super::*;

    #[test]
    fn nearest_reports_the_matched_prefix_not_the_folders_byte_length() {
        // Unicode lowercase equality: "\u{130}" (2 bytes) lowercases to "i" + U+0307 (3 bytes), so a client path can
        // match a folder whose own path has another byte length.
        let entry = |id, path: &str| mailbox::Entry { id, path: path.to_owned(), role: None, has_children: false, uid_next: 1 };
        let tree = Tree { entries: vec![entry(7, "\u{130}")], top: 1 };
        let path = "i\u{307}/sub\u{e9}";
        let (e, n) = Session::nearest(&tree, path).expect("ancestor found");
        assert_eq!((e.id, n), (7, "i\u{307}".len()));
        assert_eq!(&path[n + 1..], "sub\u{e9}");
    }
}
