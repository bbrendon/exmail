//! Search folders: Graph's `mailSearchFolder` resource under `/me/mailFolders/searchfolders/childFolders`, and the messages of a
//! search folder through `/me/mailFolders/{id}/messages`.
//!
//! A search folder here is the folder Exchange has: a child of Finder (`searchfolders`) whose criteria (restriction, scope,
//! recursive or shallow) the store keeps (`ex_store::search`, Exchange `SearchFolder`). Outlook (RopSetSearchCriteria), OWA and
//! EWS see the same folder, and its contents are what the MAPI engine evaluates (`ex_mapi::search::folder_items`), so nothing
//! here is a second search-folder model.
//!
//! Graph shape: `displayName`, `includeNestedFolders` (the criteria are recursive), `sourceFolderIds` (the scope),
//! `filterQuery`, `isSupported`. `filterQuery` is not free text: it is the bounded set of conditions the Microsoft 365 new
//! Outlook offers for a search folder (its 14 types: unread, flagged, important, sent directly to me, from / from and to specific people,
//! sent to public groups, categorized, with attachments, large, old, specific words, pinned; Exchange sources: `PidTagMessageToMe`,
//! recipient sub-restriction, `PidTagMessageDeliveryTime`, `PidTagRenewTime` = `Util.PinnedItemValue`): AND of groups, a group being one condition or `(a or b)`. A folder whose restriction is not one of
//! those shapes (made by Outlook) is listed with `isSupported: false`; it can be renamed and deleted but its criteria are not
//! edited here.
//!
//! 365: new Outlook Settings > Mail > Search folders (`SearchFoldersOption`, locale keys `tyFole` "Add search folder",
//! `kALH2c` "Name your search folder", `rUkryd` limit, `$nC3te` at most 10 categories).

use crate::api::{self, Tree, error, ok_json, store_error};
use crate::messages::{json_body, mutation_error};
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_rules::props::{PropTag, PropValue, pt};
use ex_rules::restrict::{RELOP_EQ, RELOP_GE, RELOP_LT, Restriction as R};
use ex_store::{Account, Flags, Folder, SearchCriteria};
use serde_json::{Value, json};

const MAX_NAME_CHARS: usize = 256;
/// Most search folders of a mailbox (365 has a limit too: locale key `rUkryd`).
pub(crate) const MAX_FOLDERS: usize = 100;
const MAX_QUERY_CHARS: usize = 4000;
const MAX_SOURCES: usize = 100;
const MAX_GROUPS: usize = 20;
const MAX_TERMS: usize = 20;
/// 365: "You can't add more than 10 categories to a search folder." (`$nC3te`).
const MAX_CATEGORIES: usize = 10;
const MAX_VALUE_CHARS: usize = 256;
/// Most people (From / From and to / public groups) and most keywords of one search folder (the same bound 365's categories have).
const MAX_PEOPLE: usize = 10;
const MAX_WORDS: usize = 10;
/// "Older than" dates the server accepts: 1970-01-01 .. 2100-01-01 (seconds since the epoch).
const MIN_DATE: i64 = 0;
const MAX_DATE: i64 = 4_102_444_800;
/// Largest `size` condition (2 GiB).
const MAX_SIZE: u32 = i32::MAX as u32;

const MESSAGE_FLAGS: PropTag = PropTag::new(0x0E07, pt::LONG);
const FLAG_STATUS: PropTag = PropTag::new(0x1090, pt::LONG);
const IMPORTANCE: PropTag = PropTag::new(0x0017, pt::LONG);
const MESSAGE_SIZE: PropTag = PropTag::new(0x0E08, pt::LONG);
const SENDER_SMTP: PropTag = PropTag::new(0x5D01, pt::UNICODE);
const MESSAGE_TO_ME: PropTag = PropTag::new(0x0057, pt::BOOLEAN);
const SUBJECT: PropTag = PropTag::new(0x0037, pt::UNICODE);
const BODY: PropTag = PropTag::new(0x1000, pt::UNICODE);
const DELIVERY_TIME: PropTag = PropTag::new(0x0E06, pt::SYSTIME);
/// `PidTagRenewTime`: a pinned message has `Util.PinnedItemValue` (`ex_store::pin`).
const RENEW_TIME: PropTag = PropTag::new(0x0F01, pt::SYSTIME);
/// `PidTagSmtpAddress` of a recipient row.
const RECIPIENT_SMTP: PropTag = PropTag::new(0x39FE, pt::UNICODE);
/// The sub-restriction names the property tag `PidTagMessageRecipients` (MS-OXCDATA 2.12.9).
const RECIPIENTS: u32 = 0x0E12_000D;
/// `FL_SUBSTRING | FL_IGNORECASE`.
const SUBSTRING_IGNORECASE: u32 = (1 << 16) | 1;
const MSGFLAG_READ: u32 = 0x01;
const MSGFLAG_HASATTACH: u32 = 0x10;
const FOLLOWUP_FLAGGED: i32 = 2;
const IMPORTANCE_HIGH: i32 = 2;
/// `FL_FULLSTRING | FL_IGNORECASE` (MS-OXCDATA 2.12.3): a category is the whole name, ignoring case.
const FULLSTRING_IGNORECASE: u32 = 1 << 16;

// ---------------------------------------------------------------------------------------------- conditions

/// One condition of a search folder.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Cond {
    Unread,
    Flagged,
    Important,
    Attachments,
    /// Larger than or as large as this many bytes.
    Large(u32),
    From(String),
    Category(String),
    /// Mail whose To line holds the user (`PidTagMessageToMe`; Outlook's "sent directly to me").
    ToMe,
    /// Sent by this address or to it (a recipient with it).
    FromTo(String),
    /// Sent to this group address (a recipient with it).
    Group(String),
    /// Delivered before this time (Unix seconds).
    Older(i64),
    /// The subject or the body contains this text (ignoring case).
    Words(String),
    /// Pinned (`PidTagRenewTime` is the pinned value).
    Pinned,
}

/// AND of groups; a group is an OR of conditions.
pub(crate) type Query = Vec<Vec<Cond>>;

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

impl Cond {
    fn text(&self) -> String {
        match self {
            Cond::Unread => "isRead eq false".into(),
            Cond::Flagged => "flag/flagStatus eq 'flagged'".into(),
            Cond::Important => "importance eq 'high'".into(),
            Cond::Attachments => "hasAttachments eq true".into(),
            Cond::Large(n) => format!("size ge {n}"),
            Cond::From(a) => format!("from/emailAddress/address eq {}", quote(a)),
            Cond::Category(c) => format!("categories/any(c:c eq {})", quote(c)),
            Cond::ToMe => "isToMe eq true".into(),
            Cond::FromTo(a) => format!("participants/any(p:p/emailAddress/address eq {})", quote(a)),
            Cond::Group(a) => format!("recipients/any(r:r/emailAddress/address eq {})", quote(a)),
            Cond::Older(t) => format!("receivedDateTime lt {}", iso(*t)),
            Cond::Words(w) => format!("subjectOrBody contains {}", quote(w)),
            Cond::Pinned => "isPinned eq true".into(),
        }
    }
}

fn iso(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0).map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

/// The `filterQuery` text of a query.
pub(crate) fn render(q: &Query) -> String {
    q.iter()
        .map(|g| match g.as_slice() {
            [one] => one.text(),
            many => format!("({})", many.iter().map(Cond::text).collect::<Vec<_>>().join(" or ")),
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

struct Cur<'a> {
    s: &'a str,
    at: usize,
}

impl Cur<'_> {
    fn rest(&self) -> &str {
        &self.s[self.at..]
    }
    fn ws(&mut self) {
        self.at += self.rest().len() - self.rest().trim_start().len();
    }
    fn done(&mut self) -> bool {
        self.ws();
        self.rest().is_empty()
    }
    /// Consumes `lit` (ASCII case-insensitive).
    fn lit(&mut self, lit: &str) -> bool {
        match self.rest().get(..lit.len()) {
            Some(h) if h.eq_ignore_ascii_case(lit) => {
                self.at += lit.len();
                true
            }
            _ => false,
        }
    }
    /// A keyword between conditions: `and` / `or` followed by white space or `(`.
    fn word(&mut self, w: &str) -> bool {
        self.ws();
        let save = self.at;
        if self.lit(w) && self.rest().starts_with(|c: char| c.is_whitespace() || c == '(') {
            self.ws();
            return true;
        }
        self.at = save;
        false
    }
    /// `'text'` with `''` for a quote.
    fn quoted(&mut self) -> Option<String> {
        if !self.lit("'") {
            return None;
        }
        let mut out = String::new();
        let mut chars = self.rest().char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '\'' {
                if chars.peek().is_some_and(|(_, n)| *n == '\'') {
                    chars.next();
                    out.push('\'');
                    continue;
                }
                self.at += i + 1;
                return Some(out);
            }
            out.push(c);
            if out.chars().count() > MAX_VALUE_CHARS {
                return None;
            }
        }
        None
    }
    fn number(&mut self) -> Option<u32> {
        let digits: String = self.rest().chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() || digits.len() > 10 {
            return None;
        }
        self.at += digits.len();
        digits.parse().ok().filter(|n| *n <= MAX_SIZE)
    }

    fn cond(&mut self) -> Option<Cond> {
        self.ws();
        if self.lit("isRead eq false") {
            Some(Cond::Unread)
        } else if self.lit("flag/flagStatus eq ") {
            (self.quoted()?.eq_ignore_ascii_case("flagged")).then_some(Cond::Flagged)
        } else if self.lit("importance eq ") {
            (self.quoted()?.eq_ignore_ascii_case("high")).then_some(Cond::Important)
        } else if self.lit("hasAttachments eq true") {
            Some(Cond::Attachments)
        } else if self.lit("size ge ") {
            self.number().map(Cond::Large)
        } else if self.lit("from/emailAddress/address eq ") {
            let a = self.quoted()?;
            valid_address(&a).then_some(Cond::From(a))
        } else if self.lit("isToMe eq true") {
            Some(Cond::ToMe)
        } else if self.lit("participants/any(p:p/emailAddress/address eq ") {
            let a = self.quoted()?;
            (self.lit(")") && valid_address(&a)).then_some(Cond::FromTo(a))
        } else if self.lit("recipients/any(r:r/emailAddress/address eq ") {
            let a = self.quoted()?;
            (self.lit(")") && valid_address(&a)).then_some(Cond::Group(a))
        } else if self.lit("receivedDateTime lt ") {
            let end = self.rest().find(|c: char| c.is_whitespace() || c == ')').unwrap_or(self.rest().len());
            let t = chrono::DateTime::parse_from_rfc3339(&self.rest()[..end]).ok()?.timestamp();
            self.at += end;
            (MIN_DATE..=MAX_DATE).contains(&t).then_some(Cond::Older(t))
        } else if self.lit("subjectOrBody contains ") {
            let w = self.quoted()?;
            valid_word(&w).then_some(Cond::Words(w))
        } else if self.lit("isPinned eq true") {
            Some(Cond::Pinned)
        } else if self.lit("categories/any(c:c eq ") {
            let c = self.quoted()?;
            (self.lit(")") && valid_category(&c)).then_some(Cond::Category(c))
        } else {
            None
        }
    }
}

fn valid_address(a: &str) -> bool {
    !a.is_empty() && a.chars().count() <= MAX_VALUE_CHARS && !a.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn valid_word(w: &str) -> bool {
    !w.trim().is_empty() && w.chars().count() <= MAX_VALUE_CHARS && !w.chars().any(char::is_control)
}

fn valid_category(c: &str) -> bool {
    !c.is_empty() && c.chars().count() <= MAX_VALUE_CHARS && !c.starts_with(['$', '\\']) && !c.contains(',') && !c.chars().any(char::is_control)
}

/// Parses a `filterQuery`: a bounded grammar, anything else is refused.
pub(crate) fn parse(text: &str) -> Result<Query, &'static str> {
    const BAD: &str = "filterQuery is not a supported search folder filter.";
    if text.chars().count() > MAX_QUERY_CHARS {
        return Err("filterQuery is too long.");
    }
    let mut cur = Cur { s: text, at: 0 };
    let mut groups: Query = Vec::new();
    loop {
        cur.ws();
        let group = if cur.lit("(") {
            let mut g = vec![cur.cond().ok_or(BAD)?];
            while cur.word("or") {
                g.push(cur.cond().ok_or(BAD)?);
            }
            cur.ws();
            if !cur.lit(")") {
                return Err(BAD);
            }
            g
        } else {
            vec![cur.cond().ok_or(BAD)?]
        };
        if group.len() > MAX_TERMS {
            return Err("A group of filterQuery has too many conditions.");
        }
        groups.push(group);
        if groups.len() > MAX_GROUPS {
            return Err("filterQuery has too many conditions.");
        }
        if cur.done() {
            break;
        }
        if !cur.word("and") {
            return Err(BAD);
        }
    }
    let categories = groups.iter().flatten().filter(|c| matches!(c, Cond::Category(_))).count();
    if categories > MAX_CATEGORIES {
        return Err("You can't add more than 10 categories to a search folder.");
    }
    let people = groups.iter().flatten().filter(|c| matches!(c, Cond::From(_) | Cond::FromTo(_) | Cond::Group(_))).count();
    if people > MAX_PEOPLE {
        return Err("You can't add more than 10 people to a search folder.");
    }
    let words = groups.iter().flatten().filter(|c| matches!(c, Cond::Words(_))).count();
    if words > MAX_WORDS {
        return Err("You can't add more than 10 keywords to a search folder.");
    }
    Ok(groups)
}

// ---------------------------------------------------------------------------------------------- restriction

fn sender(a: &str) -> R {
    R::Property { op: RELOP_EQ, tag: SENDER_SMTP, value: PropValue::Unicode(a.to_owned()) }
}

fn recipient(a: &str) -> R {
    R::Sub { object: RECIPIENTS, inner: Box::new(R::Property { op: RELOP_EQ, tag: RECIPIENT_SMTP, value: PropValue::Unicode(a.to_owned()) }) }
}

fn filetime(secs: i64) -> u64 {
    (secs * 10_000_000 + 116_444_736_000_000_000) as u64
}

fn leaf(c: &Cond, keywords: Option<PropTag>) -> R {
    match c {
        // Outlook's "Unread mail" template: PidTagMessageFlags & MSGFLAG_READ == 0.
        Cond::Unread => R::Bitmask { nez: false, tag: MESSAGE_FLAGS, mask: MSGFLAG_READ },
        Cond::Flagged => R::Property { op: RELOP_EQ, tag: FLAG_STATUS, value: PropValue::I32(FOLLOWUP_FLAGGED) },
        Cond::Important => R::Property { op: RELOP_EQ, tag: IMPORTANCE, value: PropValue::I32(IMPORTANCE_HIGH) },
        Cond::Attachments => R::Bitmask { nez: true, tag: MESSAGE_FLAGS, mask: MSGFLAG_HASATTACH },
        Cond::Large(n) => R::Property { op: RELOP_GE, tag: MESSAGE_SIZE, value: PropValue::I32(*n as i32) },
        Cond::From(a) => R::Property { op: RELOP_EQ, tag: SENDER_SMTP, value: PropValue::Unicode(a.clone()) },
        Cond::ToMe => R::Property { op: RELOP_EQ, tag: MESSAGE_TO_ME, value: PropValue::Bool(true) },
        // Sender or one of the recipients (the recipient table's PidTagSmtpAddress).
        Cond::FromTo(a) => R::Or(vec![sender(a), recipient(a)]),
        Cond::Group(a) => recipient(a),
        Cond::Older(t) => R::Property { op: RELOP_LT, tag: DELIVERY_TIME, value: PropValue::SysTime(filetime(*t)) },
        Cond::Words(w) => R::Or(vec![
            R::Content { fuzzy: SUBSTRING_IGNORECASE, tag: SUBJECT, value: PropValue::Unicode(w.clone()) },
            R::Content { fuzzy: SUBSTRING_IGNORECASE, tag: BODY, value: PropValue::Unicode(w.clone()) },
        ]),
        Cond::Pinned => R::Property { op: RELOP_GE, tag: RENEW_TIME, value: PropValue::SysTime(ex_store::pin::pinned_filetime()) },
        Cond::Category(c) => R::Content { fuzzy: FULLSTRING_IGNORECASE, tag: keywords.unwrap_or(PropTag::new(0, pt::UNICODE | pt::MV)), value: PropValue::Unicode(c.clone()) },
    }
}

/// The restriction of a query: `And(Or(leaf..)..)`, always with the `Or` so [`decode`] is exact.
fn restriction(q: &Query, keywords: Option<PropTag>) -> Vec<u8> {
    let r = R::And(q.iter().map(|g| R::Or(g.iter().map(|c| leaf(c, keywords)).collect())).collect());
    let mut w = ex_rules::wire::Writer::new();
    r.write(&mut w);
    let mut bytes = w.into_vec();
    // A content restriction on a multi-valued property carries the MV flag on its outer tag and one element's value
    // (MS-OXCDATA RES_CONTENT; what Outlook sends for a category search). `Restriction::write` types the tag by the
    // element, so the flag is set here.
    if let Some(kw) = keywords {
        let mut at = Vec::from([0x03u8]);
        at.extend(FULLSTRING_IGNORECASE.to_le_bytes());
        at.extend(kw.with_type(pt::UNICODE).0.to_le_bytes());
        let scalar = at.clone();
        let mv = PropTag::new(kw.id(), pt::UNICODE | pt::MV).0.to_le_bytes();
        let mut i = 0;
        while i + scalar.len() <= bytes.len() {
            if bytes[i..i + scalar.len()] == scalar[..] {
                bytes[i + 5..i + 9].copy_from_slice(&mv);
                i += scalar.len();
            } else {
                i += 1;
            }
        }
    }
    bytes
}

fn decode_leaf(r: &R) -> Option<Cond> {
    let int = |v: &PropValue| match v {
        PropValue::I32(n) => Some(*n),
        _ => None,
    };
    Some(match r {
        R::Bitmask { nez: false, tag, mask: MSGFLAG_READ } if *tag == MESSAGE_FLAGS => Cond::Unread,
        R::Bitmask { nez: true, tag, mask: MSGFLAG_HASATTACH } if *tag == MESSAGE_FLAGS => Cond::Attachments,
        R::Property { op: RELOP_EQ, tag, value } if *tag == FLAG_STATUS && int(value) == Some(FOLLOWUP_FLAGGED) => Cond::Flagged,
        R::Property { op: RELOP_EQ, tag, value } if *tag == IMPORTANCE && int(value) == Some(IMPORTANCE_HIGH) => Cond::Important,
        R::Property { op: RELOP_GE, tag, value } if *tag == MESSAGE_SIZE => Cond::Large(u32::try_from(int(value)?).ok()?),
        R::Property { op: RELOP_EQ, tag, value: PropValue::Unicode(a) } if *tag == SENDER_SMTP && valid_address(a) => Cond::From(a.clone()),
        R::Property { op: RELOP_EQ, tag, value: PropValue::Bool(true) } if *tag == MESSAGE_TO_ME => Cond::ToMe,
        R::Property { op: RELOP_LT, tag, value: PropValue::SysTime(t) } if *tag == DELIVERY_TIME => {
            let secs = (*t as i64).checked_sub(116_444_736_000_000_000)? / 10_000_000;
            (MIN_DATE..=MAX_DATE).contains(&secs).then_some(Cond::Older(secs))?
        }
        R::Property { op: RELOP_GE, tag, value: PropValue::SysTime(t) } if *tag == RENEW_TIME && *t == ex_store::pin::pinned_filetime() => Cond::Pinned,
        R::Sub { object: RECIPIENTS, inner } => match inner.as_ref() {
            R::Property { op: RELOP_EQ, tag, value: PropValue::Unicode(a) } if *tag == RECIPIENT_SMTP && valid_address(a) => Cond::Group(a.clone()),
            _ => return None,
        },
        R::Or(two) if two.len() == 2 => match (&two[0], decode_leaf(&two[1])) {
            (R::Property { op: RELOP_EQ, tag, value: PropValue::Unicode(a) }, Some(Cond::Group(g))) if *tag == SENDER_SMTP && *a == g => Cond::FromTo(g),
            (R::Content { fuzzy: SUBSTRING_IGNORECASE, tag: t1, value: PropValue::Unicode(w) }, _) if *t1 == SUBJECT => match &two[1] {
                R::Content { fuzzy: SUBSTRING_IGNORECASE, tag: t2, value: PropValue::Unicode(w2) } if *t2 == BODY && w == w2 && valid_word(w) => Cond::Words(w.clone()),
                _ => return None,
            },
            _ => return None,
        },
        R::Content { fuzzy: FULLSTRING_IGNORECASE, tag, value: PropValue::Unicode(c) } if tag.id() >= 0x8000 && tag.ptype() == pt::UNICODE | pt::MV && valid_category(c) => Cond::Category(c.clone()),
        _ => return None,
    })
}

/// The query a stored restriction is, or `None` when it is not one [`restriction`] writes (a folder Outlook made).
pub(crate) fn decode(bytes: Option<&[u8]>) -> Option<Query> {
    let r = R::read(&mut ex_rules::wire::Reader::new(bytes?)).ok()?;
    let R::And(groups) = r else { return None };
    let q: Option<Query> = groups
        .iter()
        .map(|g| match g {
            R::Or(terms) if !terms.is_empty() => terms.iter().map(decode_leaf).collect(),
            _ => None,
        })
        .collect();
    q.filter(|q| !q.is_empty())
}

// ---------------------------------------------------------------------------------------------- folders

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The search folder does not exist.")
}

fn bad(m: &str) -> Response {
    error(StatusCode::BAD_REQUEST, "ErrorInvalidPropertyValue", m)
}

fn finder_error() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorFolderNotFound", "The mailbox has no search folder root.")
}

/// A search folder of the account by id.
async fn find(state: &AppState, account: &Account, id: &str) -> Result<Option<(Folder, SearchCriteria)>, Response> {
    let Ok(n) = id.parse::<i64>() else { return Ok(None) };
    let Ok(folder) = state.store.folder(account.id, n).await else { return Ok(None) };
    if folder.deleted || !folder.is_search() {
        return Ok(None);
    }
    Ok(state.store.search_criteria(account.id, n).await.map_err(store_error)?.map(|c| (folder, c)))
}

/// Exchange's Finder folder, the parent of the search folders of the user.
async fn finder(state: &AppState, account: &Account) -> Result<Folder, Response> {
    state.store.special_folder(account.id, "finder").await.map_err(|_| finder_error())
}

async fn folder_value(state: &AppState, account: &Account, f: &Folder, c: &SearchCriteria) -> Result<Value, Response> {
    let query = decode(c.restriction.as_deref());
    let items = ex_mapi::search::folder_items(state, account, f.id).await.map_err(store_error)?.unwrap_or_default();
    // The top of the information store is `msgfolderroot` (Graph's name), the way the client chooses "all folders".
    let root = state.store.folder_by_role(account.id, ex_store::FolderRole::MsgFolderRoot).await.ok().map(|r| r.id);
    let unread = items.iter().filter(|i| !i.flags.contains(Flags::SEEN)).count();
    Ok(json!({
        "@odata.type": "#microsoft.graph.mailSearchFolder",
        "id": f.id.to_string(),
        "displayName": f.display_name,
        "parentFolderId": f.parent_id.map(|p| p.to_string()),
        "childFolderCount": 0,
        "unreadItemCount": unread,
        "totalItemCount": items.len(),
        "sizeInBytes": 0,
        "isHidden": false,
        "wellKnownName": null,
        "isSupported": query.is_some() && c.frozen.is_none(),
        "includeNestedFolders": c.recursive(),
        "sourceFolderIds": c.scope.iter().map(|i| if Some(*i) == root { "msgfolderroot".to_owned() } else { i.to_string() }).collect::<Vec<_>>(),
        "filterQuery": query.as_ref().map(render),
    }))
}

fn name_of(o: &serde_json::Map<String, Value>) -> Result<String, Response> {
    let Some(name) = o.get("displayName").and_then(Value::as_str) else { return Err(bad("displayName is required.")) };
    let name = name.trim();
    if name.is_empty() {
        // 365: "Please enter a search folder name" (`lRseod`).
        return Err(bad("Please enter a search folder name"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(bad("Folder names cannot have more than 256 characters."));
    }
    if name.chars().any(char::is_control) {
        return Err(bad("Folder name is not valid."));
    }
    Ok(name.to_owned())
}

/// `sourceFolderIds`: folder ids or well-known names of folders the client lists (or the top of the information store), no
/// duplicates, at most [`MAX_SOURCES`], not empty. The folders of another mailbox do not resolve.
fn sources(tree: &Tree, v: &Value) -> Result<Vec<i64>, Response> {
    let Some(a) = v.as_array().filter(|a| !a.is_empty() && a.len() <= MAX_SOURCES) else {
        return Err(bad("sourceFolderIds must list between 1 and 100 folders."));
    };
    let mut out: Vec<i64> = Vec::new();
    for s in a {
        let Some(f) = s.as_str().filter(|s| s.len() <= 64).and_then(|s| tree.find(s)) else { return Err(bad("A source folder does not exist.")) };
        if !out.contains(&f.id) {
            out.push(f.id);
        }
    }
    Ok(out)
}

fn query_of(o: &serde_json::Map<String, Value>) -> Result<Query, Response> {
    let Some(text) = o.get("filterQuery").and_then(Value::as_str) else { return Err(bad("filterQuery is required.")) };
    parse(text).map_err(bad)
}

fn nested_of(o: &serde_json::Map<String, Value>) -> Result<Option<bool>, Response> {
    match o.get("includeNestedFolders") {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad("includeNestedFolders must be true or false.")),
    }
}

/// The criteria that go with a query, scope and depth: the `SetSearchCriteria` flags `ApplyContinuousSearch` uses
/// and the search state of that call.
async fn criteria(state: &AppState, account: &Account, folder_id: i64, q: &Query, scope: Vec<i64>, nested: bool) -> Result<SearchCriteria, Response> {
    let kw = if q.iter().flatten().any(|c| matches!(c, Cond::Category(_))) { ex_mapi::search::keywords_tag(&state.store, account.id).await } else { None };
    Ok(SearchCriteria {
        folder_id,
        restriction: Some(restriction(q, kw)),
        scope,
        state: if nested { ex_store::search_state::RECURSIVE } else { 0 },
        set_flags: if nested { 0x4 | 0x2_0000 | 0x2 } else { 0x8 | 0x2_0000 | 0x2 },
        frozen: None,
    })
}

async fn name_taken(state: &AppState, account: &Account, parent: i64, name: &str, except: Option<i64>) -> Result<bool, Response> {
    let all = state.store.folders_all(account.id).await.map_err(store_error)?;
    Ok(all.iter().any(|f| f.parent_id == Some(parent) && Some(f.id) != except && !f.deleted && f.display_name.eq_ignore_ascii_case(name)))
}

fn exists() -> Response {
    // 365: "A search folder with that name already exists" (`bPnFke`).
    error(StatusCode::CONFLICT, "ErrorFolderExists", "A search folder with that name already exists")
}

/// `GET /me/mailFolders/searchfolders/childFolders`: the search folders of the mailbox, by name.
pub async fn list(state: &AppState, account: &Account) -> Response {
    let finder = tri!(finder(state, account).await);
    let all = tri!(state.store.folders_all(account.id).await.map_err(store_error));
    let mut folders: Vec<Folder> = all.into_iter().filter(|f| f.is_search() && !f.deleted && f.parent_id == Some(finder.id) && !is_default(f)).collect();
    folders.sort_by_key(|f| f.display_name.to_lowercase());
    let mut value = Vec::new();
    for f in &folders {
        let Some(c) = tri!(state.store.search_criteria(account.id, f.id).await.map_err(store_error)) else { continue };
        value.push(tri!(folder_value(state, account, f, &c).await));
    }
    ok_json(json!({ "value": value }))
}

/// Does the mailbox have search folders of the user? Then Graph's `searchfolders` folder is listed below the top of the information
/// store: its entry (the Finder folder), else `None`.
pub(crate) async fn root_entry(state: &AppState, account: &Account, parent: Option<i64>) -> Option<Value> {
    let finder = state.store.special_folder(account.id, "finder").await.ok()?;
    let all = state.store.folders_all(account.id).await.ok()?;
    let n = all.iter().filter(|f| f.is_search() && !f.deleted && f.parent_id == Some(finder.id) && !is_default(f)).count();
    (n > 0).then(|| {
        json!({
            "id": finder.id.to_string(),
            "displayName": "Search Folders",
            "parentFolderId": parent.map(|p| p.to_string()),
            "childFolderCount": n,
            "unreadItemCount": 0,
            "unreadOtherItemCount": 0,
            "totalItemCount": 0,
            "sizeInBytes": 0,
            "isHidden": false,
            "wellKnownName": "searchfolders",
        })
    })
}

/// The id of the search folder root (Finder) as a path segment: `searchfolders`, or its number.
pub(crate) async fn is_root(state: &AppState, account: &Account, id: &str) -> bool {
    if id.eq_ignore_ascii_case("searchfolders") {
        return true;
    }
    let Ok(n) = id.parse::<i64>() else { return false };
    state.store.special_folder(account.id, "finder").await.is_ok_and(|f| f.id == n)
}

/// The search folders Exchange makes itself (`DefaultFoldersCatalog`: To-Do search, Reminders, Fax, Voice Mail, ...) are not the
/// user's: not listed here.
fn is_default(f: &Folder) -> bool {
    const NAMES: [&str; 8] = ["To-Do Search", "Reminders", "Fax", "Voice Mail", "AllItems", "Unified Inbox", "AllTaggedItems", "Document Centric Conversations"];
    NAMES.iter().any(|n| f.display_name.eq_ignore_ascii_case(n)) || f.display_name.starts_with("MS-OLK") || f.display_name.starts_with("{")
}

/// `GET /me/mailFolders/searchfolders/childFolders/{id}` (also `GET /me/mailFolders/{id}` of a search folder).
pub async fn get(state: &AppState, account: &Account, id: &str) -> Response {
    let Some((f, c)) = tri!(find(state, account, id).await) else { return not_found() };
    ok_json(tri!(folder_value(state, account, &f, &c).await))
}

/// Is `id` a search folder of the account (so a folder GET or message list is about it)?
pub async fn is_search_folder(state: &AppState, account: &Account, id: &str) -> bool {
    matches!(find(state, account, id).await, Ok(Some(_)))
}

/// `POST /me/mailFolders/searchfolders/childFolders` with a `mailSearchFolder`: 201 with the folder.
pub async fn create(state: &AppState, account: &Account, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let name = tri!(name_of(&o));
    let q = tri!(query_of(&o));
    let tree = tri!(api::tree(state, account).await);
    let scope = tri!(sources(&tree, o.get("sourceFolderIds").unwrap_or(&Value::Null)));
    let nested = tri!(nested_of(&o)).unwrap_or(false);
    let finder = tri!(finder(state, account).await);
    let all = tri!(state.store.folders_all(account.id).await.map_err(store_error));
    if all.iter().filter(|f| f.is_search() && !f.deleted && f.parent_id == Some(finder.id) && !is_default(f)).count() >= MAX_FOLDERS {
        // 365: `rUkryd`.
        return error(StatusCode::CONFLICT, "ErrorTooManySearchFolders", "You have reached the maximum number of search folders allowed. Please delete a search folder to add another.");
    }
    if tri!(name_taken(state, account, finder.id, &name, None).await) {
        return exists();
    }
    let f = match state.store.create_search_folder(account.id, finder.id, &name).await {
        Ok(f) => f,
        Err(ex_store::Error::Conflict(_)) => return exists(),
        Err(e) => return mutation_error(e),
    };
    let c = tri!(criteria(state, account, f.id, &q, scope, nested).await);
    if let Err(e) = state.store.save_search_criteria(account.id, &c).await {
        let _ = state.store.delete_folder(account.id, f.id).await;
        return mutation_error(e);
    }
    let mut r = ok_json(tri!(folder_value(state, account, &f, &c).await));
    *r.status_mut() = StatusCode::CREATED;
    r
}

/// `PATCH /me/mailFolders/searchfolders/childFolders/{id}`: rename and/or new criteria (any of `displayName`, `filterQuery`,
/// `sourceFolderIds`, `includeNestedFolders`).
pub async fn update(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let Some((f, c)) = tri!(find(state, account, id).await) else { return not_found() };
    let edits = ["filterQuery", "sourceFolderIds", "includeNestedFolders"].iter().any(|k| o.contains_key(*k));
    let old = decode(c.restriction.as_deref());
    if edits && (old.is_none() || c.frozen.is_some()) {
        // Graph: a folder with `isSupported: false` is not editable through the API (365: `rRHug`).
        return error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "Search folder editing not available");
    }
    if o.contains_key("displayName") {
        let name = tri!(name_of(&o));
        if name != f.display_name {
            if tri!(name_taken(state, account, f.parent_id.unwrap_or_default(), &name, Some(f.id)).await) {
                return exists();
            }
            if let Err(e) = state.store.update_folder(account.id, f.id, Some(&name), None).await {
                return mutation_error(e);
            }
        }
    }
    let mut c = c;
    if edits {
        let q = if o.contains_key("filterQuery") { tri!(query_of(&o)) } else { old.unwrap_or_default() };
        let tree = tri!(api::tree(state, account).await);
        let scope = match o.get("sourceFolderIds") {
            Some(v) => tri!(sources(&tree, v)),
            None => c.scope.clone(),
        };
        let nested = tri!(nested_of(&o)).unwrap_or(c.recursive());
        c = tri!(criteria(state, account, f.id, &q, scope, nested).await);
        if let Err(e) = state.store.save_search_criteria(account.id, &c).await {
            return mutation_error(e);
        }
    }
    let f = tri!(state.store.folder(account.id, f.id).await.map_err(store_error));
    ok_json(tri!(folder_value(state, account, &f, &c).await))
}

/// `DELETE /me/mailFolders/searchfolders/childFolders/{id}`: the folder goes, its messages stay where they are (365: "The items
/// contained in this folder will not be deleted.", `E1oZfd`); 204.
pub async fn delete(state: &AppState, account: &Account, id: &str) -> Response {
    let Some((f, _)) = tri!(find(state, account, id).await) else { return not_found() };
    if let Err(e) = state.store.delete_folder(account.id, f.id).await {
        return mutation_error(e);
    }
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------------------------- messages

/// `GET /me/mailFolders/{id}/messages` of a search folder: the messages the criteria select, evaluated now, newest first by
/// default. `$top` / `$skip` as for other folders; `$orderby` and `$filter` as the message list takes (date, subject, sender or
/// flag; unread or flagged) except what needs a column the search does not read. `None`: not a search folder.
pub async fn messages(state: &AppState, account: &Account, id: &str, query: &str) -> Option<Response> {
    let found = match find(state, account, id).await {
        Ok(Some(f)) => f,
        Ok(None) => return None,
        Err(r) => return Some(r),
    };
    Some(messages_of(state, account, found.0, query).await)
}

async fn messages_of(state: &AppState, account: &Account, f: Folder, query: &str) -> Response {
    use crate::view::{Column, Filter, View};
    let (top, skip) = tri!(api::paging_with(query, crate::messages::DEFAULT_TOP, crate::messages::MAX_TOP));
    let view = tri!(View::parse(query));
    let mut items = tri!(ex_mapi::search::folder_items(state, account, f.id).await.map_err(store_error)).unwrap_or_default();
    match view.filter {
        Filter::Unread => items.retain(|i| !i.flags.contains(Flags::SEEN)),
        Filter::Flagged => items.retain(|i| i.flags.follow_up_status() == ex_store::followup::FLAGGED),
        _ => {}
    }
    let name = |a: &str| crate::messages::parse_index_addr(a).map(|a| if a.name.is_empty() { a.address } else { a.name }).unwrap_or_default().to_lowercase();
    match view.column {
        Column::Subject => items.sort_by_cached_key(|i| ex_store::conversation::topic(&i.subject).to_lowercase()),
        Column::From => items.sort_by_cached_key(|i| name(&i.from_addr)),
        Column::Flag => items.sort_by_key(|i| i.flags.follow_up_status()),
        // Already newest first.
        _ => {}
    }
    if view.column == Column::Date {
        if !view.desc {
            items.reverse();
        }
    } else if view.desc {
        items.reverse();
    }
    let more = items.len() > skip + top;
    let mut value = Vec::new();
    for item in items.iter().skip(skip).take(top) {
        value.push(tri!(crate::messages::summary_of(state, item).await));
    }
    let mut body = json!({ "value": value });
    if more {
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/mailFolders/{}/messages?$top={top}&$skip={}{}", f.id, skip + top, view.link()));
    }
    ok_json(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_round_trip_and_the_grammar_is_bounded() {
        let text = "isRead eq false and (flag/flagStatus eq 'flagged' or importance eq 'high') and size ge 100000 and from/emailAddress/address eq 'o''x@e.com' and categories/any(c:c eq 'Red')";
        let q = parse(text).unwrap();
        assert_eq!(render(&q), text);
        let kw = Some(PropTag::new(0x8001, pt::UNICODE | pt::MV));
        assert_eq!(decode(Some(&restriction(&q, kw))), Some(q));
        for bad in ["", "subject eq 'x'", "isRead eq false and", "isRead eq false or isRead eq false", "(isRead eq false", "size ge 99999999999", "from/emailAddress/address eq 'a b'", "isRead eq false; drop", "flag/flagStatus eq 'complete'"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let many = vec!["isRead eq false"; MAX_GROUPS + 1].join(" and ");
        assert!(parse(&many).is_err());
        let cats = (0..=MAX_CATEGORIES).map(|i| format!("categories/any(c:c eq 'c{i}')")).collect::<Vec<_>>().join(" and ");
        assert_eq!(parse(&cats).unwrap_err(), "You can't add more than 10 categories to a search folder.");
    }
}
