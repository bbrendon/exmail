//! Search with `Store` = `Mailbox`: server-side search over the mail folders (and the other PIM classes).
//!
//! The scan is shared with `Find` (see [`crate::find`]). The store has no full-text index, so free text is
//! matched against the item summary and the parsed MIME the way EWS FindItem with a QueryString does it.

use crate::{
    Class, Ctx, Fail, Reply, Res, email::{self, Options}, folders, pim,
};
use ex_store::{Flags, Folder, Item};
use ex_wbxml::{
    Element,
    tags::{airsync as a, airsyncbase as ab, email as em, search as se},
};
use mail_parser::MessageParser;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

pub const MAX_RESULTS: usize = 100;
/// Version of the text [`index_text`] builds; raise it whenever [`haystack_of`] changes for messages (the index is rebuilt).
const EAS_INDEX_VERSION: u32 = 2;

/// What the full-text index holds for a message: the text EWS searches (FindItem, FindConversation) and the text
/// ActiveSync searches ([`haystack_of`] of the message), so the one index is a superset of both matchers. Their
/// extractions differ (ActiveSync reads up to four text parts), hence the union.
fn index_text(subject: &str, from: &str, to: &str, raw: Option<&[u8]>) -> String {
    let mut text = ex_ews::search_index_text(subject, from, to, raw);
    if raw.is_some() {
        text.push(' ');
        text.push_str(&haystack_of(subject, from, to, raw, &serde_json::Value::Null).all);
    }
    text
}

/// Turns on the store's full-text candidate index for every search that uses it (EWS FindItem and FindConversation,
/// ActiveSync Search and Find). Call once at start-up instead of `ex_ews::enable_search_index`. The index only narrows
/// what the matchers of the protocols look at; their results are those of a scan.
pub async fn enable_search_index(store: &ex_store::Store) -> Result<(), ex_store::Error> {
    store.enable_text_index(ex_ews::SEARCH_INDEX_VERSION * 1000 + EAS_INDEX_VERSION, index_text).await
}

const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

/// A status in the `Search/Response/Store/Status` position, raised by the parsing stages the way
/// `AirSyncPermanentException` subclasses are in the original.
#[derive(Debug, Clone, Copy)]
pub struct Status(pub i64);

impl Status {
    /// SearchProtocolErrorException (Sync_ProtocolVersionMismatch).
    pub const PROTOCOL: Status = Status(2);
    /// SearchFilterTooComplexException (Sync_ObjectNotFound).
    pub const TOO_COMPLEX: Status = Status(8);
    /// SearchNeedToFolderSyncException (Sync_NotificationsNotProvisioned).
    pub const NEED_FOLDER_SYNC: Status = Status(11);
}

/// One node of the parsed `Query`.
#[derive(Debug)]
enum Filter {
    /// `GreaterThan` (true) / `LessThan` (false) on the received time.
    Received(bool, chrono::DateTime<chrono::Utc>),
    /// `Contains` of `From`: substring of the sender address (loose, case-insensitive).
    From(String),
    Not(Box<Filter>),
    Or(Vec<Filter>),
    Conversation([u8; 16]),
    /// `FreeText`
    Text(FreeText),
}

/// The indexed property a term is restricted to by an AQS `name:` qualifier (unqualified terms search everything).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    All,
    Subject,
    Body,
    From,
    To,
    Cc,
    Bcc,
    Recipients,
    Participants,
    Attachment,
    AttachmentNames,
}

/// One term of a free text query, all of which have to match (the query is an AND).
#[derive(Debug, Clone)]
enum Term {
    /// A word (matches the start of a word of the field) or a quoted phrase (a run of words of the field).
    Text { field: Field, text: String, phrase: bool },
    /// `kind:`: any of the item-class prefixes matches (`QueryFilterBuilder.BuildKindFilter`).
    Kind(&'static [&'static str]),
}

/// A free text query as Exchange's AQS parser reads it (`SearchFilterGenerator.Execute`): `name:value` restricts a
/// term to one property, quoted strings are exact phrases, everything else searches all indexed properties.
#[derive(Debug, Clone)]
pub struct FreeText {
    terms: Vec<Term>,
}

/// One whitespace-delimited token of the query, with its `name:` qualifier when it has a known AQS property.
struct Token {
    name: Option<String>,
    value: String,
    quoted: bool,
}

impl FreeText {
    /// `None` when the text holds nothing to search for.
    pub fn parse(text: &str) -> Option<FreeText> {
        if text.trim().is_empty() {
            return None;
        }
        let terms = match parse_terms(text) {
            Ok(terms) if terms.is_empty() => return None,
            Ok(terms) => terms,
            // SuppressError: the whole query is one exact phrase over all indexed properties.
            Err(()) => vec![Term::Text { field: Field::All, text: text.trim().to_lowercase(), phrase: true }],
        };
        Some(FreeText { terms })
    }

    /// The constraints the full-text index can apply for this query (the words and phrases are read like EWS's
    /// `QueryString`, see `ex_ews::index_terms_of`). `kind:` is an item-class restriction, not text, so it is left out.
    pub fn index_terms(&self) -> Vec<ex_store::IndexTerm> {
        let terms: Vec<(String, bool)> = self
            .terms
            .iter()
            .filter_map(|t| match t {
                Term::Text { text, phrase, .. } => Some((text.clone(), *phrase)),
                Term::Kind(_) => None,
            })
            .collect();
        ex_ews::index_terms_of(&terms)
    }

    /// Every term matches its field; the haystack is lowercase.
    // The word breaker splits "easclient-38382" and "john@example.com" at the punctuation, and
    // every part has to be found; "tes" finds "Test" but "est" finds nothing (MatchOptions.PrefixOnWords).
    pub fn matches(&self, hay: &Haystack) -> bool {
        self.terms.iter().all(|t| t.matches(hay))
    }
}

impl Term {
    fn matches(&self, hay: &Haystack) -> bool {
        match self {
            Term::Kind(classes) => classes.iter().any(|p| class_matches(&hay.item_class, p)),
            Term::Text { field, text, phrase } => {
                let test = |s: &str| if *phrase { phrase_in(s, text) } else { word_prefix(s, text) };
                match field {
                    Field::All => test(&hay.all),
                    Field::Subject => test(&hay.subject),
                    Field::Body => test(&hay.body),
                    Field::From => test(&hay.from),
                    Field::To => test(&hay.to),
                    Field::Cc => test(&hay.cc),
                    Field::Bcc => test(&hay.bcc),
                    Field::Attachment | Field::AttachmentNames => test(&hay.attachment),
                    Field::Recipients => test(&hay.to) || test(&hay.cc) || test(&hay.bcc),
                    Field::Participants => test(&hay.from) || test(&hay.to) || test(&hay.cc) || test(&hay.bcc),
                }
            }
        }
    }
}

/// The alphanumeric runs of a lowercase text.
fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}

fn split_words(s: &str) -> Vec<String> {
    words(&s.to_lowercase()).map(str::to_owned).collect()
}

/// The term is the start of a word of `hay` (`MatchOptions.PrefixOnWords`).
fn word_prefix(hay: &str, term: &str) -> bool {
    words(hay).any(|w| w.starts_with(term))
}

/// The words of `phrase` are a consecutive run of the words of `hay` (`MatchOptions.ExactPhrase`).
fn phrase_in(hay: &str, phrase: &str) -> bool {
    let p: Vec<&str> = words(phrase).collect();
    if p.is_empty() {
        return false;
    }
    let h: Vec<&str> = words(hay).collect();
    h.len() >= p.len() && h.windows(p.len()).any(|w| w == p.as_slice())
}

/// `TextFilter(ItemSchema.ItemClass, class, MatchOptions.PrefixOnWords)` (`QueryFilterBuilder.BuildKindFilter`).
fn class_matches(item_class: &str, class: &str) -> bool {
    words(class).all(|p| words(item_class).any(|w| w.starts_with(p)))
}

/// The property keywords of the AQS syntax that can appear as `name:`.
fn is_property(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "from"
            | "to"
            | "cc"
            | "bcc"
            | "recipients"
            | "participants"
            | "subject"
            | "body"
            | "attachment"
            | "attachmentnames"
            | "kind"
            | "all"
            | "*"
            | "sent"
            | "received"
            | "size"
            | "importance"
            | "isread"
            | "isflagged"
            | "hasattachment"
            | "hasattachments"
            | "category"
            | "expires"
            | "policytag"
    )
}

/// `kind:` values and the item classes they select.
fn kind_classes(kind: &str) -> Option<&'static [&'static str]> {
    Some(match kind {
        "email" => &["ipm.note"],
        "calendar" => &["ipm.schedule", "ipm.appointment"],
        "task" => &["ipm.task"],
        "note" => &["ipm.stickynote"],
        "document" => &["ipm.document"],
        "journal" => &["ipm.activity"],
        "contact" => &["ipm.contact"],
        "instantmessage" => &[
            "ipm.note.microsoft.conversation",
            "ipm.note.microsoft.missed",
            "ipm.note.microsoft.conversation.voice",
            "ipm.note.microsoft.missed.voice",
            "ipm.skypeteams.message",
        ],
        "voicemail" => &[
            "ipm.note.microsoft.voicemail",
            "ipm.note.custom.cisco.unity.voice",
            "ipm.seltek.voicemessage",
            "ipm.note.voice.unity",
            "ipm.octel.voice.ca",
        ],
        "fax" => &["ipm.note.microsoft.fax"],
        "rssfeed" => &["ipm.post.rss"],
        _ => return None,
    })
}

/// Splits the query into tokens, reading `name:value`, `name:"a phrase"` and quoted strings.
// The AQS lexer (Microsoft.StructuredQuery); an unbalanced parenthesis or a missing value is a parse error
// that SuppressError turns into the whole-query phrase.
fn tokenize(text: &str) -> Result<Vec<Token>, ()> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_whitespace() {
            i += 1;
            continue;
        }
        if c[i] == '(' || c[i] == ')' {
            return Err(());
        }
        let mut j = i;
        while j < c.len() && !c[j].is_whitespace() && !matches!(c[j], ':' | '"' | '(' | ')') {
            j += 1;
        }
        // `name:value` is a property when the name is a word (a letter first). An unknown name makes the whole
        // query unbuildable, as AqsParser's keyword map does (SuppressError -> whole-query phrase).
        let plausible_name = j > i && c[i].is_alphabetic() && c[i..j].iter().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_'));
        if plausible_name && j < c.len() && c[j] == ':' {
            if !is_property(&c[i..j].iter().collect::<String>()) {
                return Err(());
            }
            let name = c[i..j].iter().collect::<String>().to_ascii_lowercase();
            i = j + 1;
            if i >= c.len() || c[i].is_whitespace() || matches!(c[i], '(' | ')') {
                return Err(());
            }
            if c[i] == '"' {
                let (value, next) = quoted(&c, i);
                out.push(Token { name: Some(name), value, quoted: true });
                i = next;
            } else {
                let start = i;
                while i < c.len() && !c[i].is_whitespace() && !matches!(c[i], '"' | '(' | ')') {
                    i += 1;
                }
                out.push(Token { name: Some(name), value: c[start..i].iter().collect(), quoted: false });
            }
            continue;
        }
        if c[i] == '"' {
            let (value, next) = quoted(&c, i);
            out.push(Token { name: None, value, quoted: true });
            i = next;
            continue;
        }
        let start = i;
        while i < c.len() && !c[i].is_whitespace() && !matches!(c[i], '"' | '(' | ')') {
            i += 1;
        }
        out.push(Token { name: None, value: c[start..i].iter().collect(), quoted: false });
    }
    Ok(out)
}

/// A quoted string starting at `open`; unterminated takes the rest (AQS's recovery).
fn quoted(c: &[char], open: usize) -> (String, usize) {
    let mut s = String::new();
    let mut i = open + 1;
    while i < c.len() {
        if c[i] == '"' {
            return (s, i + 1);
        }
        s.push(c[i]);
        i += 1;
    }
    (s, i)
}

/// `Ok` are the terms (ANDed); `Err` is an AQS query that cannot be built (`SuppressError` fallback).
fn parse_terms(text: &str) -> Result<Vec<Term>, ()> {
    let mut terms = Vec::new();
    for tok in tokenize(text)? {
        let Some(name) = tok.name else {
            if tok.quoted {
                if words(&tok.value).next().is_some() {
                    terms.push(Term::Text { field: Field::All, text: tok.value.to_lowercase(), phrase: true });
                }
            } else {
                match tok.value.to_ascii_lowercase().as_str() {
                    // The default operator between terms; `or`/`not` are operators this matcher does not build.
                    "and" => {}
                    "or" | "not" => return Err(()),
                    _ => terms.extend(split_words(&tok.value).into_iter().map(|w| Term::Text { field: Field::All, text: w, phrase: false })),
                }
            }
            continue;
        };
        let field = match name.as_str() {
            "kind" => {
                let classes = kind_classes(&tok.value.to_ascii_lowercase()).ok_or(())?;
                terms.push(Term::Kind(classes));
                continue;
            }
            "from" => Field::From,
            "to" => Field::To,
            "cc" => Field::Cc,
            "bcc" => Field::Bcc,
            "recipients" => Field::Recipients,
            "participants" => Field::Participants,
            "subject" => Field::Subject,
            "body" => Field::Body,
            "attachment" => Field::Attachment,
            "attachmentnames" => Field::AttachmentNames,
            "all" | "*" => Field::All,
            // A valid AQS property whose filter this server cannot evaluate: the parser's SuppressError path.
            _ => return Err(()),
        };
        if tok.quoted {
            if words(&tok.value).next().is_none() {
                return Err(());
            }
            terms.push(Term::Text { field, text: tok.value.to_lowercase(), phrase: true });
        } else {
            let ws = split_words(&tok.value);
            if ws.is_empty() {
                return Err(());
            }
            terms.extend(ws.into_iter().map(|w| Term::Text { field, text: w, phrase: false }));
        }
    }
    Ok(terms)
}

/// The text a free text query is matched against, per indexed property. `all` is the union of every field: it is
/// what the full-text index holds, so it is a superset of each field.
#[derive(Debug, Clone, Default)]
pub(crate) struct Haystack {
    all: String,
    subject: String,
    body: String,
    from: String,
    to: String,
    cc: String,
    bcc: String,
    attachment: String,
    item_class: String,
}

/// [`haystack`] of the parts of an item (also what the full-text index is built from; `item_class` is not text).
fn haystack_of(subject: &str, from: &str, to: &str, raw: Option<&[u8]>, props: &serde_json::Value) -> Haystack {
    let mut h = Haystack { subject: subject.to_lowercase(), from: from.to_lowercase(), to: to.to_lowercase(), ..Default::default() };
    let mut other = String::new();
    match raw {
        Some(raw) => {
            if let Some(msg) = MessageParser::new().parse(raw) {
                add_mailboxes(&mut h.to, msg.to());
                add_mailboxes(&mut h.cc, msg.cc());
                add_mailboxes(&mut h.from, msg.from());
                add_mailboxes(&mut h.bcc, msg.bcc());
                for i in 0..msg.text_bodies().count().min(4) {
                    if let Some(t) = msg.body_text(i) {
                        h.body.push(' ');
                        h.body.push_str(&t.to_lowercase());
                    }
                }
                for p in msg.attachments() {
                    if let Some(n) = p.attachment_name() {
                        h.attachment.push(' ');
                        h.attachment.push_str(&n.to_lowercase());
                    }
                }
            }
        }
        None => {
            collect_strings(props, &mut other);
            // The body of a non-MIME item (appointment, contact, task, note) is its body/notes property.
            if let Some(v) = props.as_object().and_then(|m| {
                m.iter().find(|(k, _)| ["body", "textbody", "notes", "content"].iter().any(|n| k.eq_ignore_ascii_case(n))).map(|(_, v)| v)
            }) && let Some(s) = v.as_str()
            {
                h.body.push(' ');
                h.body.push_str(&s.to_lowercase());
            }
        }
    }
    h.all = format!("{} {} {} {} {} {} {} {}", h.subject, h.from, h.to, h.cc, h.bcc, h.body, h.attachment, other).to_lowercase();
    h
}

fn add_mailboxes(dest: &mut String, list: Option<mail_parser::AddressList>) {
    if let Some(list) = list {
        for m in list.mailboxes() {
            dest.push(' ');
            dest.push_str(&m.name().unwrap_or("").to_lowercase());
            dest.push(' ');
            dest.push_str(&m.address().unwrap_or("").to_lowercase());
        }
    }
}

/// Text a free text query is matched against: the item summary, for mail the parsed MIME, for the other
/// classes every string of the item's properties.
pub(crate) fn haystack(item: &Item, raw: Option<&[u8]>) -> Haystack {
    let mut h = haystack_of(&item.subject, &item.from_addr, &item.to_addrs, raw, &item.props);
    h.item_class = item.item_class.to_lowercase();
    h
}

fn collect_strings(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::String(t) => {
            out.push(' ');
            out.push_str(t);
        }
        serde_json::Value::Array(l) => l.iter().for_each(|x| collect_strings(x, out)),
        serde_json::Value::Object(m) => m.values().for_each(|x| collect_strings(x, out)),
        _ => {}
    }
}

/// The ActiveSync class an item is served as, `None` for classes without a schema.
pub fn item_class(class: &str) -> Option<Class> {
    let c = class.to_ascii_lowercase();
    let is = |p: &str| c == p || c.starts_with(&format!("{p}."));
    if c.is_empty()
        || ["ipm.note", "ipm.infopathform", "ipm.schedule.meeting", "ipm.notification.meeting", "ipm.post", "ipm.octel.voice", "ipm.voicenotes", "ipm.sharing"].iter().any(|p| is(p))
        || c.starts_with("report.")
        || c == "ipm"
    {
        Some(Class::Email)
    } else if is("ipm.appointment") {
        Some(Class::Calendar)
    } else if is("ipm.contact") || is("ipm.distlist") {
        Some(Class::Contacts)
    } else if is("ipm.task") {
        Some(Class::Tasks)
    } else if is("ipm.stickynote") {
        Some(Class::Notes)
    } else {
        None
    }
}

/// Item class names `FreeText` is restricted to by the requested `Class` elements.
fn parse_class_names(classes: Vec<String>, version: u16) -> Result<Vec<Class>, Status> {
    let mut out = Vec::new();
    let list: Vec<String> = if classes.is_empty() {
        let mut l: Vec<String> = ["Email", "Calendar", "Contacts", "Tasks"].map(String::from).into();
        if version >= 140 {
            l.push("Notes".into());
            l.push("SMS".into());
        }
        l
    } else {
        classes
    };
    for c in list {
        match c.as_str() {
            "Email" => out.push(Class::Email),
            "Calendar" => out.push(Class::Calendar),
            "Contacts" => out.push(Class::Contacts),
            "Tasks" => out.push(Class::Tasks),
            "Notes" | "SMS" if version < 140 => return Err(Status::PROTOCOL),
            // SMS items are served through the Email schema's item classes only when present; this server holds none.
            "Notes" => out.push(Class::Notes),
            "SMS" => {}
            _ => return Err(Status::PROTOCOL),
        }
    }
    Ok(out)
}

fn same_ns(el: &Element, tag: ex_wbxml::Tag) -> bool {
    el.tag.page == tag.page
}

/// The text of an element that holds exactly one text node (`ChildNodes.Count == 1 && NodeType == Text`).
fn single_text(el: &Element) -> Option<&str> {
    if el.children.is_empty() { el.as_str() } else { None }
}

fn parse_conversation(el: &Element) -> Result<Filter, Status> {
    // Missing data is a protocol error, an id that is not a conversation id
    // is Sync_ClientServerConversion.
    let bytes: Option<Vec<u8>> = match el.bytes() {
        Some(b) if !b.is_empty() => Some(b.to_vec()),
        _ => el.as_str().filter(|s| !s.is_empty()).and_then(|s| {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()
        }),
    };
    let Some(bytes) = bytes else { return Err(Status::PROTOCOL) };
    let id: [u8; 16] = bytes.try_into().map_err(|_| Status(6))?;
    Ok(Filter::Conversation(id))
}

fn parse_contains(n: &Element) -> Result<Option<Filter>, Status> {
    if n.children.len() != 2 {
        return Err(Status::PROTOCOL);
    }
    let (field, value) = (&n.children[0], &n.children[1]);
    if value.tag != se::VALUE {
        return Err(Status::PROTOCOL);
    }
    let text = value.as_str().unwrap_or("");
    match field.tag.name() {
        Some("From") => Ok(Some(Filter::From(text.to_lowercase()))),
        // `CategoryId` must be an odd number and then adds no restriction.
        Some("CategoryId") => match Some(text).filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())).and_then(|t| t.parse::<i32>().ok()) {
            Some(v) if v % 2 == 1 => Ok(None),
            _ => Err(Status::PROTOCOL),
        },
        _ => Err(Status::PROTOCOL),
    }
}

fn parse_lt_gt(n: &Element) -> Result<Filter, Status> {
    if n.children.len() != 2 {
        return Err(Status::PROTOCOL);
    }
    if n.children[0].tag != em::DATE_RECEIVED {
        return Err(Status::TOO_COMPLEX);
    }
    let v = &n.children[1];
    if v.tag != se::VALUE || v.children.len() > 1 {
        return Err(Status::PROTOCOL);
    }
    let dt = crate::parse_date(v.as_str().unwrap_or("")).ok_or(Status::PROTOCOL)?;
    Ok(Filter::Received(n.tag == se::GREATER_THAN, dt))
}

/// `Ok(None)`: a node that adds no restriction. `Err(None)` is never produced.
fn parse_node(n: &Element, conversation_seen: &mut bool) -> Result<Option<Filter>, Status> {
    if !same_ns(n, se::SEARCH) {
        return Err(Status::PROTOCOL);
    }
    let t = n.tag;
    if t == se::FREE_TEXT {
        return Ok(Some(match FreeText::parse(n.as_str().unwrap_or("")) {
            Some(f) => Filter::Text(f),
            // No usable text: the whole query becomes a null filter (empty result).
            None => return Ok(Some(Filter::Or(Vec::new()))),
        }));
    }
    if t == se::LESS_THAN || t == se::GREATER_THAN {
        return parse_lt_gt(n).map(Some);
    }
    if t == se::CONVERSATION_ID {
        if std::mem::replace(conversation_seen, true) {
            return Err(Status::TOO_COMPLEX);
        }
        return parse_conversation(n).map(Some);
    }
    if t == se::CONTAINS {
        return parse_contains(n);
    }
    if t == se::DOES_NOT_CONTAIN {
        return Ok(parse_contains(n)?.map(|f| Filter::Not(Box::new(f))));
    }
    if t == se::OR {
        let mut v = Vec::new();
        for c in &n.children {
            if let Some(f) = parse_node(c, conversation_seen)? {
                v.push(f);
            }
        }
        return Ok(Some(Filter::Or(v)));
    }
    // Includes `EqualTo`, which Exchange SE does not accept in mailbox queries (BadNode ... InSearch).
    Err(Status::PROTOCOL)
}

/// The parsed `Query` of a mailbox search or find.
pub struct Query {
    classes: Vec<Class>,
    pub collections: Vec<String>,
    filters: Vec<Filter>,
    conversation: bool,
}

impl Query {
    fn parse(q: &Element, version: u16) -> Result<Query, Status> {
        if q.children.len() != 1 || q.children[0].tag != se::AND {
            return Err(Status::TOO_COMPLEX);
        }
        let mut classes = Vec::new();
        let mut collections = Vec::new();
        let mut rest = Vec::new();
        for c in &q.children[0].children {
            if c.tag == a::COLLECTION_ID {
                collections.push(single_text(c).ok_or(Status::PROTOCOL)?.to_owned());
            } else if c.tag == a::CLASS {
                classes.push(single_text(c).ok_or(Status::PROTOCOL)?.to_owned());
            } else {
                rest.push(c);
            }
        }
        if rest.is_empty() {
            return Err(Status::PROTOCOL);
        }
        let classes = parse_class_names(classes, version)?;
        let mut filters = Vec::new();
        let mut seen = false;
        for n in rest {
            if let Some(f) = parse_node(n, &mut seen)? {
                filters.push(f);
            }
            // A top-level FreeText that builds no filter ends the parse with a
            // null query (nothing is searched, the nodes after it are not looked at).
            if n.tag == se::FREE_TEXT && matches!(filters.last(), Some(Filter::Or(v)) if v.is_empty()) {
                break;
            }
        }
        Ok(Query { classes, collections, filters, conversation: seen })
    }
}

fn eval(f: &Filter, item: &Item, hay: &Haystack) -> bool {
    match f {
        Filter::Received(gt, dt) => {
            if *gt {
                item.received_at > *dt
            } else {
                item.received_at < *dt
            }
        }
        Filter::From(s) => item.from_addr.to_lowercase().contains(s.as_str()),
        Filter::Not(inner) => !eval(inner, item, hay),
        Filter::Or(v) => v.iter().any(|x| eval(x, item, hay)),
        Filter::Conversation(id) => email::conversation_id(item) == *id,
        Filter::Text(t) => t.matches(hay),
    }
}

/// Folders the search covers: the named collections (with their subfolders for `DeepTraversal`), or the
/// whole mailbox for `0`/no collection with `DeepTraversal`, or just the root (which holds no items).
pub async fn scope_folders(ctx: &Ctx, collections: &[String], deep: bool) -> Result<Vec<Folder>, Result<Status, Fail>> {
    let all: Vec<Folder> = folders::hierarchy_folders(ctx).await.map_err(Err)?;
    let visible: Vec<&Folder> = all.iter().filter(|f| !f.hidden && !f.deleted && !f.is_search()).collect();
    let mut roots: Vec<Option<i64>> = Vec::new(); // None = the mailbox root
    if collections.is_empty() {
        roots.push(None);
    }
    for c in collections {
        if c == "0" {
            roots.push(None);
            continue;
        }
        // A collection id that is no mailbox folder id is unknown to the device (live: "abc" answers 11).
        match folders::resolve(ctx, c).await.map_err(Err)? {
            Some(f) => roots.push(Some(f.id)),
            None => return Err(Ok(Status::NEED_FOLDER_SYNC)),
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for r in roots {
        match r {
            None => {
                if deep {
                    for f in &visible {
                        if seen.insert(f.id) && folders::is_visible(f) {
                            out.push((*f).clone());
                        }
                    }
                }
            }
            Some(id) => {
                let mut queue = vec![id];
                while let Some(cur) = queue.pop() {
                    if let Some(f) = visible.iter().find(|f| f.id == cur)
                        && seen.insert(f.id)
                    {
                        out.push((*f).clone());
                    }
                    if deep {
                        queue.extend(visible.iter().filter(|f| f.parent_id == Some(cur)).map(|f| f.id));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// A matching item with the folder it lives in.
pub struct Hit {
    pub item: Item,
    pub folder: Folder,
    pub class: Class,
}

/// Whether the full-text index rules the item out: it holds the text of messages with MIME content (and only those), so
/// an item that is not among the candidates cannot match the free text. Every other item is left to the matcher.
pub(crate) fn skipped_by_index(class: Class, item: &Item, candidates: Option<&HashSet<i64>>) -> bool {
    class == Class::Email && item.blob.is_some() && candidates.is_some_and(|c| !c.contains(&item.id))
}

/// Scans `folders` for items of `classes` that satisfy every filter, newest first (the search folder's
/// default sort is creation time, descending), at most `limit` of them.
async fn scan(ctx: &Ctx, folders: &[Folder], classes: &[Class], filters: &[Filter], limit: usize, started: Instant) -> Result<Vec<Hit>, Fail> {
    let mut hits: Vec<Hit> = Vec::new();
    let needs_text = {
        fn has_text(f: &Filter) -> bool {
            match f {
                Filter::Text(_) => true,
                Filter::Not(i) => has_text(i),
                Filter::Or(v) => v.iter().any(has_text),
                _ => false,
            }
        }
        filters.iter().any(has_text)
    };
    // Every filter has to hold, so the free text of the top level (not one inside Not / Or) narrows the search.
    let terms: Vec<ex_store::IndexTerm> = filters.iter().filter_map(|f| if let Filter::Text(t) = f { Some(t.index_terms()) } else { None }).flatten().collect();
    for folder in folders {
        let items = ctx.store().items(ctx.aid(), folder.id).await?;
        // The messages of the folder whose text can match, from the full-text index (`None`: look at them all). Asked after
        // the items were read: a message that changed since is pending in the index and so a candidate.
        let candidates = if terms.is_empty() { None } else { ctx.store().search_candidates(ctx.aid(), &[folder.id], &terms).await.ok().flatten() };
        for item in items {
            if started.elapsed() > SEARCH_TIMEOUT {
                return Err(Fail::new(axum::http::StatusCode::SERVICE_UNAVAILABLE, 10));
            }
            if item.flags.contains(Flags::DELETED) {
                continue;
            }
            let Some(class) = item_class(&item.item_class).filter(|c| classes.contains(c)) else { continue };
            if skipped_by_index(class, &item, candidates.as_ref()) {
                continue;
            }
            let mut raw: Option<Vec<u8>> = None;
            if needs_text && class == Class::Email && item.blob.is_some() {
                raw = ctx.store().item_content(&item).await.ok();
            }
            let hay = if needs_text { haystack(&item, raw.as_deref().filter(|_| class == Class::Email)) } else { Haystack::default() };
            let ok = filters.iter().all(|f| eval(f, &item, &hay));
            if ok {
                hits.push(Hit { item, folder: folder.clone(), class });
            }
        }
    }
    hits.sort_by(|a, b| b.item.received_at.cmp(&a.item.received_at).then(b.item.id.cmp(&a.item.id)));
    hits.truncate(limit);
    Ok(hits)
}

/// Runs a query (see [`Query`]) over the scope folders. Shared by Search and Find.
pub async fn run(ctx: &Ctx, folders: &[Folder], classes: &[Class], filters_text: Option<&str>, limit: usize) -> Result<Vec<Hit>, Fail> {
    let filters: Vec<Filter> = match filters_text.and_then(FreeText::parse) {
        Some(t) => vec![Filter::Text(t)],
        None => Vec::new(),
    };
    scan(ctx, folders, classes, &filters, limit, Instant::now()).await
}

fn store_status(n: i64) -> Res {
    Ok(Reply::Xml(
        Element::new(se::SEARCH)
            .with(Element::text(se::STATUS, 1))
            .with(Element::new(se::RESPONSE).with(Element::new(se::STORE).with(Element::text(se::STATUS, n)))),
    ))
}

struct SearchOptions {
    range: Option<(usize, usize)>,
    deep: bool,
    body_part: bool,
    opts: Options,
}

fn parse_options(el: Option<&Element>) -> Result<SearchOptions, Result<Status, Fail>> {
    let mut o = SearchOptions { range: None, deep: false, body_part: false, opts: Options::default() };
    let Some(el) = el else { return Ok(o) };
    for c in &el.children {
        if same_ns(c, se::SEARCH) {
            if c.tag == se::RANGE {
                // A start past the end is SearchProtocolError (2).
                let (lo, hi) = crate::util::dotnet_range(c.as_str().unwrap_or("")).map_err(|e| match e {
                    crate::util::RangeError::Overflow => Err(Fail::SERVER_ERROR),
                    crate::util::RangeError::Schema => Ok(Status::PROTOCOL),
                })?;
                if lo > hi {
                    return Err(Ok(Status::PROTOCOL));
                }
                // Bounded here so the paging arithmetic cannot overflow.
                let (lo, hi) = (lo.max(0), hi.max(0));
                o.range = Some((lo as usize, hi as usize));
            } else if c.tag == se::DEEP_TRAVERSAL {
                o.deep = true;
            } else if c.tag != se::REBUILD_RESULTS {
                // Rebuilding is a no-op here: every search is evaluated afresh.
                return Err(Ok(Status::PROTOCOL));
            }
        }
    }
    o.body_part = el.find(ab::BODY_PART_PREFERENCE).is_some();
    o.opts = Options::parse(el);
    Ok(o)
}

/// `Search` with the Mailbox store. `store` is the request's `Store` element.
pub async fn mailbox(ctx: &Ctx, store: &Element) -> Res {
    match mailbox_inner(ctx, store).await {
        Ok(r) => Ok(r),
        Err(Err(f)) => Err(f),
        Err(Ok(s)) => store_status(s.0),
    }
}

async fn mailbox_inner(ctx: &Ctx, store: &Element) -> Result<Reply, Result<Status, Fail>> {
    let fail = |s: Status| -> Result<Reply, Result<Status, Fail>> { Err(Ok(s)) };
    // The constructor rejects protocol versions before 12.0 (SearchProtocolError10).
    if ctx.version < 120 {
        return fail(Status::PROTOCOL);
    }
    let so = parse_options(store.find(se::OPTIONS))?;
    let Some(qn) = store.find(se::QUERY) else { return fail(Status::PROTOCOL) };
    let q = Query::parse(qn, ctx.version).map_err(Ok)?;
    // Without a folder tree (no FolderSync yet) there is no FolderIdMapping -> FolderSyncFirst.
    if ctx.dev.device().await.map_err(|e| Err(e.into()))?.hier_key == 0 {
        return fail(Status::NEED_FOLDER_SYNC);
    }
    let folders = scope_folders(ctx, &q.collections, so.deep).await?;
    if so.body_part && !q.conversation {
        return fail(Status::TOO_COMPLEX);
    }
    let started = Instant::now();
    let hits = scan(ctx, &folders, &q.classes, &q.filters, MAX_RESULTS, started).await.map_err(Err)?;

    let (min, max) = so.range.unwrap_or((0, MAX_RESULTS));
    let page: Vec<&Hit> = hits.iter().skip(min).take(max.saturating_sub(min).saturating_add(1)).collect();
    let total = hits.len();
    let mut st = Element::new(se::STORE).with(Element::text(se::STATUS, 1));
    let mut status = 1;
    let mut shorts: HashMap<i64, String> = HashMap::new();
    for h in &page {
        let short = match shorts.get(&h.folder.id) {
            Some(s) => s.clone(),
            None => {
                // A folder the device never learned of -> SearchNeedToFolderSyncException.
                let Some(s) = ctx.dev.short_for_folder(h.folder.id).await.map_err(|e| Err(e.into()))? else {
                    return fail(Status::NEED_FOLDER_SYNC);
                };
                shorts.insert(h.folder.id, s.clone());
                s
            }
        };
        let n = ctx.dev.ensure_n(&short, h.item.id, ctx.version).await.map_err(|e| Err(e.into()))?;
        let data = match h.class {
            Class::Email => {
                let raw = ctx.store().item_content(&h.item).await.unwrap_or_default();
                let names = email::directory_names(ctx, &raw).await;
                email::app_data_with_verb(&h.item, &raw, &so.opts, &short, n, ctx.version, true, email::last_verb_of(ctx, &h.item).await, email::flag_of(ctx, &h.item).await, &names, Some(ctx.account.primary_address.as_str()))
            }
            other => {
                let modified = if other == Class::Notes { pim::modified_time(ctx.store(), ctx.aid(), &h.item).await } else { h.item.received_at };
                pim::to_app_data_with(other, &h.item, so.opts.prefs.iter().any(|p| p.typ == 2), Some(&so.opts), ctx.version, Some((&ctx.account.display_name, &ctx.account.primary_address)), modified)
            }
        };
        st.push(
            Element::new(se::RESULT)
                .with(Element::text(a::CLASS, h.class.name()))
                .with(Element::text(se::LONG_ID, long_id(&short, n)))
                .with(Element::text(a::COLLECTION_ID, &short))
                .with(Element::new(se::PROPERTIES).with_all(data.children)),
        );
    }
    if page.is_empty() {
        st.push(Element::new(se::RESULT));
        if min >= MAX_RESULTS {
            status = 12;
        }
    } else if so.range.is_some() {
        st.push(Element::text(se::RANGE, format!("{min}-{}", min + page.len() - 1)));
        if min + page.len() == MAX_RESULTS {
            status = 12;
        }
        st.push(Element::text(se::TOTAL, total));
    }
    if status != 1 {
        st.children[0] = Element::text(se::STATUS, status);
    }
    Ok(Reply::Xml(Element::new(se::SEARCH).with(Element::text(se::STATUS, 1)).with(Element::new(se::RESPONSE).with(st))))
}

/// The `LongId` of a search result: the URL-encoded `<collection>:<item>` pair, accepted again by
/// ItemOperations Fetch (see [`parse_long_id`]).
pub fn long_id(short: &str, n: i64) -> String {
    format!("{short}%3a{n}")
}

/// Splits a `LongId` into collection id and item number.
pub fn parse_long_id(s: &str) -> Option<(String, i64)> {
    let dec = s.replace("%3a", ":").replace("%3A", ":");
    let (c, n) = dec.split_once(':')?;
    Some((c.to_owned(), n.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hay() -> Haystack {
        Haystack {
            all: "subject easclient-38382 attach from john@example.com quarterly budget".into(),
            subject: "subject easclient-38382 attach".into(),
            body: "from john@example.com quarterly budget".into(),
            from: "john@example.com".into(),
            to: "alice@example.com".into(),
            attachment: "a.pdf".into(),
            item_class: "ipm.note".into(),
            ..Default::default()
        }
    }

    #[test]
    fn free_text_breaks_words_at_punctuation() {
        let h = hay();
        for q in ["easclient-38382", "john@example.com", "easclient 38382", "kind:email"] {
            assert!(FreeText::parse(q).unwrap().matches(&h), "{q}");
        }
        assert!(!FreeText::parse("easclient-99999").unwrap().matches(&h));
        assert!(!FreeText::parse("kind:contact").unwrap().matches(&h));
        assert!(FreeText::parse("\"easclient-38382 attach\"").unwrap().matches(&h));
        assert!(!FreeText::parse("\"eeting bud\"").unwrap().matches(&h));
        assert!(FreeText::parse("--").is_none());
    }

    #[test]
    fn free_text_qualifiers_restrict_the_field() {
        let h = hay();
        // subject:, body:, from: and to: search only their property.
        for q in ["subject:easclient", "from:john", "to:alice", "body:quarterly", "attachment:a.pdf", "attachmentnames:a"] {
            assert!(FreeText::parse(q).unwrap().matches(&h), "{q}");
        }
        for q in ["subject:john", "from:quarterly", "to:john", "body:easclient"] {
            assert!(!FreeText::parse(q).unwrap().matches(&h), "{q}");
        }
        // An unquoted value is split at punctuation; a quoted one is a phrase of that property.
        assert!(FreeText::parse("from:john@example.com").unwrap().matches(&h));
        assert!(FreeText::parse("subject:\"easclient-38382 attach\"").unwrap().matches(&h));
        assert!(!FreeText::parse("subject:\"easclient budget\"").unwrap().matches(&h));
        // The unquoted word after a qualified value is a separate, all-property term.
        assert!(!FreeText::parse("subject:easclient budget").unwrap().matches(&hay_with("subject other")));
        // Participants is sender plus recipients.
        assert!(FreeText::parse("participants:alice").unwrap().matches(&h));
        assert!(FreeText::parse("recipients:alice").unwrap().matches(&h));
    }

    fn hay_with(subject: &str) -> Haystack {
        Haystack { all: subject.into(), subject: subject.into(), item_class: "ipm.note".into(), ..Default::default() }
    }

    #[test]
    fn free_text_falls_back_to_the_whole_query_as_a_phrase() {
        let h = hay();
        // An unknown property or kind cannot be built; SuppressError searches the whole string as one phrase.
        for q in ["bogus:value", "kind:bogus"] {
            let ft = FreeText::parse(q).unwrap();
            assert_eq!(ft.terms.len(), 1, "{q}");
            assert!(!ft.matches(&h), "{q}");
        }
        // The fallback still finds the literal phrase when it is part of the text.
        let h2 = Haystack { all: "find me kind:bogus here".into(), item_class: "ipm.note".into(), ..Default::default() };
        assert!(FreeText::parse("kind:bogus").unwrap().matches(&h2));
    }

    #[test]
    fn range_parsing_is_bounded() {
        use ex_wbxml::tags::search as se;
        let opts = |v: &str| Element::new(se::OPTIONS).with(Element::text(se::RANGE, v));
        assert_eq!(parse_options(Some(&opts("3-9"))).unwrap().range, Some((3, 9)));
        // min > max and text that is no `digits-digits` are protocol errors (2); digits that overflow int.Parse are
        // an unhandled exception (HTTP 500).
        for bad in ["5-1", "-1-5", "abc", "5", "5-", "", "3-9-4"] {
            assert!(matches!(parse_options(Some(&opts(bad))), Err(Ok(Status(2)))), "{bad}");
        }
        for bad in ["0-2147483648", "0-18446744073709551615", "18446744073709551615-2"] {
            assert!(matches!(parse_options(Some(&opts(bad))), Err(Err(_))), "{bad}");
        }
        // No overflow in the page arithmetic even at the largest accepted bound.
        let (min, max) = (0usize, i32::MAX as usize);
        assert_eq!(max.saturating_sub(min).saturating_add(1), i32::MAX as usize + 1);
    }
}
