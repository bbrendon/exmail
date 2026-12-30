//! The query language of `ExecuteSearch`: Exchange reads Outlook's query text as KQL and turns it into a filter over the
//! item's properties.
// The grammar itself is in a library without source; how it combines words,
// operators and repeated keywords was measured on the lab (each rule below says so).
//!
//! What does not parse is never an error: like the original with `SuppressError`, the text is then searched for as words.
//! The operators `ONEAR`, `WORDS` and `XRANK` and the keywords of properties exmail does not index (retention,
//! compliance, SharePoint) are not implemented; they are read as words.

use crate::mime::{self, MimeDoc};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use ex_store::{Flags, IndexTerm, Item};

/// Longest query looked at, in characters; the rest is cut off.
const MAX_CHARS: usize = 4096;
/// Most restrictions in one query, and the deepest nesting of parentheses.
const MAX_LEAVES: usize = 128;
const MAX_DEPTH: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    All,
    From,
    To,
    Cc,
    Bcc,
    Recipients,
    Participants,
    Subject,
    Body,
    Attachment,
    Category,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    /// The words follow each other in the text; the last one may be the start of a word.
    Text(Field, Vec<String>),
    /// Both word runs, in either order, with at most so many words between them.
    Near(Vec<String>, Vec<String>, usize),
    HasAttachment(bool),
    IsRead(bool),
    IsFlagged(bool),
    Importance(u8),
    /// The item class starts with one of these (lowercase).
    Class(Vec<&'static str>),
    /// Half-open: from the first instant up to, not including, the second.
    Received(Option<DateTime<Utc>>, Option<DateTime<Utc>>),
    Sent(Option<DateTime<Utc>>, Option<DateTime<Utc>>),
    /// Inclusive bounds in bytes.
    Size(i64, i64),
}

/// From the first instant up to, not including, the second.
type Period = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub root: Expr,
    /// `SearchTerms` of the answer: the words a client highlights.
    pub terms: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Text(Field),
    HasAttachment,
    IsRead,
    IsFlagged,
    Importance,
    Kind,
    Received,
    Sent,
    Size,
}

fn keyword(name: &str) -> Option<Key> {
    Some(match name.to_ascii_lowercase().as_str() {
        "all" => Key::Text(Field::All),
        "from" => Key::Text(Field::From),
        "to" => Key::Text(Field::To),
        "cc" => Key::Text(Field::Cc),
        "bcc" => Key::Text(Field::Bcc),
        "recipients" => Key::Text(Field::Recipients),
        "participants" => Key::Text(Field::Participants),
        "subject" => Key::Text(Field::Subject),
        "body" => Key::Text(Field::Body),
        "attachment" | "attachmentnames" => Key::Text(Field::Attachment),
        "category" => Key::Text(Field::Category),
        "hasattachment" | "hasattachments" => Key::HasAttachment,
        "isread" => Key::IsRead,
        "isflagged" => Key::IsFlagged,
        "importance" => Key::Importance,
        "kind" => Key::Kind,
        "received" => Key::Received,
        "sent" => Key::Sent,
        "size" => Key::Size,
        _ => return None,
    })
}

fn kind_classes(name: &str) -> Option<Vec<&'static str>> {
    Some(match name.to_lowercase().as_str() {
        "email" => vec!["ipm.note"],
        "meetings" => vec!["ipm.schedule", "ipm.appointment"],
        "tasks" => vec!["ipm.task"],
        "notes" => vec!["ipm.stickynote"],
        "docs" => vec!["ipm.document"],
        "journals" => vec!["ipm.activity"],
        "contacts" => vec!["ipm.contact"],
        "im" => vec!["ipm.note.microsoft.conversation", "ipm.note.microsoft.missed", "ipm.skypeteams.message"],
        "voicemail" => vec!["ipm.note.microsoft.voicemail", "ipm.note.custom.cisco.unity.voice", "ipm.seltek.voicemessage", "ipm.note.voice.unity", "ipm.octel.voice.ca"],
        "faxes" => vec!["ipm.note.microsoft.fax"],
        "posts" => vec!["ipm.post"],
        "rssfeeds" => vec!["ipm.post.rss"],
        "files" => vec!["ipm.file"],
        "meetingemail" => vec!["ipm.schedule"],
        "externaldata" => vec!["ipm.externaldata"],
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Open,
    Close,
    And,
    Or,
    Not,
    Word(String),
    /// `NEAR` or `NEAR(n)`.
    Near(usize),
    /// A known keyword with its operator and the text as written; the value follows as `Word` or `Open`.
    Prop(Key, Op, String),
}

/// The operator at the start of `s` and its length. Lab: `received:>=2026-12-28` is no comparison, `received>=...` is.
fn operator(s: &str) -> Option<(Op, usize)> {
    [(">=", Op::Ge), ("<=", Op::Le), ("<>", Op::Ne), (":", Op::Eq), ("=", Op::Eq), (">", Op::Gt), ("<", Op::Lt)]
        .into_iter()
        .find(|(t, _)| s.starts_with(t))
        .map(|(t, o)| (o, t.len()))
}

fn tokens(text: &str) -> Vec<Tok> {
    let text: String = text
        .chars()
        .take(MAX_CHARS)
        .map(|c| match c {
            '“' | '”' | '„' | '‟' | '〝' | '〞' | '〟' | '＂' => '"',
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .collect();
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(c) = rest.chars().next() {
        match c {
            ' ' => rest = &rest[1..],
            '(' => {
                out.push(Tok::Open);
                rest = &rest[1..];
            }
            ')' => {
                out.push(Tok::Close);
                rest = &rest[1..];
            }
            '"' => {
                // Lab: a quote that is not closed runs to the end.
                let end = rest[1..].find('"').map_or(rest.len(), |i| i + 1);
                out.push(Tok::Word(rest[1..end].to_owned()));
                rest = rest.get(end + 1..).unwrap_or("");
            }
            _ => {
                let mut negate = false;
                if (c == '-' || c == '+') && rest[1..].chars().next().is_some_and(|n| n != ' ' && n != ')') {
                    negate = c == '-';
                    rest = &rest[1..];
                }
                if negate {
                    out.push(Tok::Not);
                }
                let name = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
                if let (Some(key), Some((op, len))) = (keyword(&rest[..name]), operator(&rest[name..])) {
                    let after = rest[name + len..].trim_start_matches(' ');
                    out.push(Tok::Prop(key, op, rest[..name].to_owned()));
                    rest = after;
                    // A bare value runs to the next blank or parenthesis.
                    if !after.is_empty() && !after.starts_with(['(', ')', '"']) {
                        let end = after.find([' ', ')']).unwrap_or(after.len());
                        out.push(Tok::Word(after[..end].to_owned()));
                        rest = &after[end..];
                    }
                    continue;
                }
                if rest.starts_with(['(', ')', '"', ' ']) || rest.is_empty() {
                    continue;
                }
                let end = rest.find([' ', '(', ')', '"']).unwrap_or(rest.len());
                // Lab: `two NEAR(3) five`. Without a number the distance is 8 (KQL's default).
                if &rest[..end] == "NEAR" {
                    let count = rest[end..].strip_prefix('(').and_then(|r| r.split_once(')')).and_then(|(n, r)| Some((n.trim().parse::<u16>().ok()?, r)));
                    let (n, after) = count.unwrap_or((8, &rest[end..]));
                    out.push(Tok::Near(usize::from(n)));
                    rest = after;
                    continue;
                }
                out.push(match &rest[..end] {
                    // Lab: the operators are upper case only; `and` is a word to find.
                    "AND" => Tok::And,
                    "OR" => Tok::Or,
                    "NOT" => Tok::Not,
                    w => Tok::Word(w.to_owned()),
                });
                rest = &rest[end..];
            }
        }
    }
    out
}

/// The alphanumeric runs of `s`, lowercase.
fn words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

struct Parser<'a> {
    toks: Vec<Tok>,
    at: usize,
    depth: usize,
    leaves: usize,
    /// Inside `NOT`: the words are not `SearchTerms` (lab).
    negated: usize,
    terms: Vec<String>,
    zone: &'a ex_cal::Zone,
    now: DateTime<Utc>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn term(&mut self, t: String) {
        if self.negated == 0 && !t.is_empty() && !self.terms.contains(&t) {
            self.terms.push(t);
        }
    }

    /// `a OR b`, each side a run of restrictions; `key` is the keyword the values belong to (`subject:(a OR b)`).
    fn any(&mut self, key: Option<(Key, Op)>) -> Option<Expr> {
        let mut out = Vec::new();
        loop {
            out.extend(self.all(key));
            if self.peek() == Some(&Tok::Or) {
                self.at += 1;
            } else if self.peek() == Some(&Tok::Close) && self.depth == 0 {
                self.at += 1; // One closing parenthesis too many.
            } else if self.peek().is_none() || self.peek() == Some(&Tok::Close) || self.leaves >= MAX_LEAVES {
                break;
            }
        }
        join(out, Expr::Or)
    }

    /// Restrictions next to each other or joined by `AND`: all have to hold, but values of the same keyword written next to
    /// each other are alternatives (lab: `subject:alpha subject:beta` finds both, `from:a from:b` too).
    fn all(&mut self, scope: Option<(Key, Op)>) -> Option<Expr> {
        let mut groups: Vec<(Option<Key>, Vec<Expr>)> = Vec::new();
        let mut explicit = false;
        while self.leaves < MAX_LEAVES {
            match self.peek() {
                None | Some(Tok::Or | Tok::Close) => break,
                Some(Tok::And) => {
                    explicit = true;
                    self.at += 1;
                    continue;
                }
                _ => {}
            }
            let Some((key, mut e)) = self.one(scope) else { continue };
            while let Some(Tok::Near(n)) = self.peek().cloned() {
                self.at += 1;
                if matches!(self.peek(), None | Some(Tok::And | Tok::Or | Tok::Close)) {
                    break;
                }
                let Some((_, right)) = self.one(scope) else { break };
                e = match (e, right) {
                    (Expr::Text(Field::All, a), Expr::Text(Field::All, b)) => Expr::Near(a, b, n),
                    (a, b) => Expr::And(vec![a, b]),
                };
            }
            // An alternative of a keyword seen before, unless `AND` was written.
            let same = key.filter(|_| !explicit).and_then(|k| groups.iter_mut().find(|(g, _)| *g == Some(k)));
            match same {
                Some((_, v)) => v.push(e),
                None => groups.push((key, vec![e])),
            }
            explicit = false;
        }
        join(groups.into_iter().filter_map(|(_, v)| join(v, Expr::Or)).collect(), Expr::And)
    }

    /// One restriction, and its keyword when it has one. Always moves on by at least one token.
    fn one(&mut self, scope: Option<(Key, Op)>) -> Option<(Option<Key>, Expr)> {
        let tok = self.peek()?.clone();
        self.at += 1;
        match tok {
            Tok::Not => {
                if self.depth >= MAX_DEPTH || matches!(self.peek(), None | Some(Tok::And | Tok::Or | Tok::Close)) {
                    return None;
                }
                self.depth += 1;
                self.negated += 1;
                let e = self.one(scope);
                self.negated -= 1;
                self.depth -= 1;
                e.map(|(_, e)| (None, Expr::Not(Box::new(e))))
            }
            Tok::Open => self.group(scope).map(|e| (None, e)),
            Tok::Word(t) => {
                self.leaves += 1;
                let e = match scope {
                    Some((k, op)) => self.value(k, op, &t),
                    None => self.text(Field::All, &t),
                };
                e.map(|e| (None, e))
            }
            Tok::Prop(key, op, name) => match self.peek().cloned() {
                Some(Tok::Word(v)) if !v.is_empty() => {
                    self.at += 1;
                    self.leaves += 1;
                    self.value(key, op, &v).map(|e| (Some(key), e))
                }
                Some(Tok::Open) => {
                    self.at += 1;
                    self.group(Some((key, op))).map(|e| (Some(key), e))
                }
                // Lab: `subject:` without a value is the word "subject".
                _ => {
                    self.leaves += 1;
                    self.text(Field::All, &name).map(|e| (None, e))
                }
            },
            Tok::Near(_) | Tok::And | Tok::Or | Tok::Close => None,
        }
    }

    /// What is inside a parenthesis that was just opened. Lab: one that is not closed ends with the query.
    fn group(&mut self, scope: Option<(Key, Op)>) -> Option<Expr> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let e = self.any(scope);
        self.depth -= 1;
        if self.peek() == Some(&Tok::Close) {
            self.at += 1;
        }
        e
    }

    fn text(&mut self, field: Field, value: &str) -> Option<Expr> {
        let w = words(value);
        if w.is_empty() {
            return None;
        }
        // Lab: a file name is no search term; `ipm.task` and an address are one term each, a phrase gives its words.
        if field != Field::Attachment {
            value.to_lowercase().split([' ', ':']).for_each(|t| self.term(t.trim_matches(|c: char| !c.is_alphanumeric()).to_owned()));
        }
        Some(Expr::Text(field, w))
    }

    /// `keyword<op>value`.
    fn value(&mut self, key: Key, op: Op, v: &str) -> Option<Expr> {
        if op == Op::Ne {
            return self.value(key, Op::Eq, v).map(|e| Expr::Not(Box::new(e)));
        }
        let yes = || match v.trim().to_lowercase().as_str() {
            "yes" | "true" | "1" => Some(true),
            "no" | "false" | "0" => Some(false),
            _ => None,
        };
        let e = match key {
            Key::Text(f) => return self.text(f, v),
            Key::HasAttachment => yes().map(Expr::HasAttachment),
            Key::IsRead => yes().map(Expr::IsRead),
            Key::IsFlagged => yes().map(Expr::IsFlagged),
            Key::Importance => match v.trim().to_lowercase().as_str() {
                "low" | "0" => Some(Expr::Importance(0)),
                "normal" | "1" => Some(Expr::Importance(1)),
                "high" | "2" => Some(Expr::Importance(2)),
                _ => None,
            },
            Key::Kind => kind_classes(v.trim()).map(Expr::Class),
            Key::Size => size_range(op, v).map(|(a, b)| Expr::Size(a, b)),
            Key::Received => self.time_range(op, v).map(|(a, b)| Expr::Received(a, b)),
            Key::Sent => self.time_range(op, v).map(|(a, b)| Expr::Sent(a, b)),
        };
        if e.is_some() {
            return e;
        }
        // Lab: a date or size that cannot be read makes the keyword and its value words to find (`received:"last week"`).
        let name = match key {
            Key::Received => "received",
            Key::Sent => "sent",
            Key::Size => "size",
            // The value alone.
            _ => return self.text(Field::All, v),
        };
        let all = [name, v].iter().filter_map(|t| self.text(Field::All, t)).collect();
        join(all, Expr::And)
    }

    /// The instant a local time of the mailbox is.
    fn utc(&self, n: NaiveDateTime) -> DateTime<Utc> {
        let guess = n.and_utc();
        let first = n.checked_sub_signed(Duration::seconds(i64::from(self.zone.offset_at(guess)))).unwrap_or(n).and_utc();
        // The offset at the result decides: the guess is hours away from it, which matters on the day the clock changes.
        n.checked_sub_signed(Duration::seconds(i64::from(self.zone.offset_at(first)))).unwrap_or(n).and_utc()
    }

    fn time_range(&self, op: Op, v: &str) -> Option<Period> {
        let v = v.trim();
        if op == Op::Eq
            && let Some((a, b)) = v.split_once("..")
        {
            return Some((Some(self.span(a)?.0), Some(self.span(b)?.1)));
        }
        let (start, end) = self.span(v)?;
        Some(match op {
            Op::Gt => (Some(end), None),
            Op::Ge => (Some(start), None),
            Op::Lt => (None, Some(start)),
            Op::Le => (None, Some(end)),
            Op::Eq | Op::Ne => (Some(start), Some(end)),
        })
    }

    /// The first instant of what a date value names and the first one after it.
    fn span(&self, v: &str) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let v = v.trim();
        let today = self.zone.to_local(self.now).date();
        let days = |a: NaiveDate, b: NaiveDate| Some((self.utc(a.and_hms_opt(0, 0, 0)?), self.utc(b.and_hms_opt(0, 0, 0)?)));
        let week = today - Duration::days(i64::from(today.weekday().num_days_from_sunday()));
        let month = today.with_day(1)?;
        let before = |d: NaiveDate, months: u32| d.checked_sub_months(chrono::Months::new(months));
        let after = |d: NaiveDate, months: u32| d.checked_add_months(chrono::Months::new(months));
        let year = NaiveDate::from_ymd_opt(today.year(), 1, 1)?;
        match v.to_lowercase().as_str() {
            "today" => return days(today, today.succ_opt()?),
            "yesterday" => return days(today.pred_opt()?, today),
            "this week" => return days(week, week + Duration::days(7)),
            "this month" => return days(month, after(month, 1)?),
            "last month" => return days(before(month, 1)?, month),
            "this year" => return days(year, after(year, 12)?),
            "last year" => return days(before(year, 12)?, year),
            _ => {}
        }
        let sane = |d: &NaiveDate| (1601..=4500).contains(&d.year());
        for f in ["%Y-%m-%d", "%m/%d/%Y", "%Y/%m/%d"] {
            if let Some(d) = NaiveDate::parse_from_str(v, f).ok().filter(sane) {
                return days(d, d.succ_opt()?);
            }
        }
        if let Ok(t) = DateTime::parse_from_rfc3339(v)
            && sane(&t.date_naive())
        {
            return Some((t.to_utc(), t.to_utc() + Duration::seconds(1)));
        }
        for f in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%m/%d/%Y %I:%M:%S %p", "%m/%d/%Y %I:%M %p", "%m/%d/%Y %H:%M:%S"] {
            if let Some(t) = NaiveDateTime::parse_from_str(v, f).ok().filter(|t| sane(&t.date())) {
                let t = self.utc(t);
                return Some((t, t + Duration::seconds(1)));
            }
        }
        None
    }
}

fn size_range(op: Op, v: &str) -> Option<(i64, i64)> {
    let n = |s: &str| s.trim().parse::<i64>().ok();
    if op == Op::Eq
        && let Some((a, b)) = v.split_once("..")
    {
        return Some((n(a)?, n(b)?));
    }
    let n = n(v)?;
    Some(match op {
        Op::Gt => (n.checked_add(1)?, i64::MAX),
        Op::Ge => (n, i64::MAX),
        Op::Lt => (i64::MIN, n.checked_sub(1)?),
        Op::Le => (i64::MIN, n),
        Op::Eq | Op::Ne => (n, n),
    })
}

fn join(mut v: Vec<Expr>, wrap: fn(Vec<Expr>) -> Expr) -> Option<Expr> {
    if v.len() > 1 { Some(wrap(v)) } else { v.pop() }
}

/// `None`: the text holds nothing to search for.
pub fn parse(text: &str, zone: &ex_cal::Zone, now: DateTime<Utc>) -> Option<Query> {
    let mut p = Parser { toks: tokens(text), at: 0, depth: 0, leaves: 0, negated: 0, terms: Vec::new(), zone, now };
    let root = p.any(None)?;
    Some(Query { root, terms: p.terms })
}

/// The words of `hay` (lowercase) contain `want` in a row, the last one as the start of a word.
fn has_words(hay: &str, want: &[String]) -> bool {
    let Some((last, init)) = want.split_last() else { return true };
    let have: Vec<&str> = hay.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    have.windows(want.len()).any(|w| w[init.len()].starts_with(last.as_str()) && w.iter().zip(init).all(|(a, b)| *a == b.as_str()))
}

/// The words of `hay` contain `a` and `b` with at most `n` words between them.
fn near(hay: &str, a: &[String], b: &[String], n: usize) -> bool {
    let have: Vec<&str> = hay.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let starts = |want: &[String]| -> Vec<usize> {
        let Some((last, init)) = want.split_last() else { return Vec::new() };
        let hit = |w: &[&str]| w[init.len()].starts_with(last.as_str()) && w.iter().zip(init).all(|(x, y)| *x == y.as_str());
        have.windows(want.len()).enumerate().filter(|(_, w)| hit(w)).map(|(i, _)| i).collect()
    };
    let (pa, pb) = (starts(a), starts(b));
    // Both lists are in order: for each start of `a` only the nearest starts of `b` on either side matter.
    pa.iter().any(|&i| {
        let at = pb.partition_point(|&j| j < i + a.len());
        let after = pb.get(at).is_some_and(|&j| j - (i + a.len()) <= n);
        let end = pb.partition_point(|&j| j + b.len() <= i);
        after || end > 0 && i - (pb[end - 1] + b.len()) <= n
    })
}

fn people<'a>(it: impl Iterator<Item = &'a mime::Person>) -> String {
    let mut s = String::new();
    for p in it {
        // The bar keeps a phrase from running from one person into the next.
        s.push_str(&format!("{} {} \u{1} ", p.name, p.email));
    }
    s.to_lowercase()
}

/// What a query is checked against.
pub struct Subject<'a> {
    pub item: &'a Item,
    pub doc: Option<&'a MimeDoc>,
    /// The stored size.
    pub size: i64,
}

impl Expr {
    /// Whether the message has to be read, or the item row is enough.
    pub fn needs_doc(&self) -> bool {
        match self {
            Expr::And(v) | Expr::Or(v) => v.iter().any(Expr::needs_doc),
            Expr::Not(e) => e.needs_doc(),
            Expr::Text(f, _) => !matches!(f, Field::Subject | Field::Category),
            Expr::HasAttachment(_) | Expr::Importance(_) | Expr::Near(..) => true,
            _ => false,
        }
    }

    /// Checks the row alone: `Some` when that decides, `None` when the message has to be read.
    pub fn quick(&self, s: &Subject<'_>) -> Option<bool> {
        match self {
            Expr::And(v) => {
                let r: Vec<Option<bool>> = v.iter().map(|e| e.quick(s)).collect();
                if r.contains(&Some(false)) { Some(false) } else { r.iter().all(Option::is_some).then_some(true) }
            }
            Expr::Or(v) => {
                let r: Vec<Option<bool>> = v.iter().map(|e| e.quick(s)).collect();
                if r.contains(&Some(true)) { Some(true) } else { r.iter().all(Option::is_some).then_some(false) }
            }
            Expr::Not(e) => e.quick(s).map(|r| !r),
            // What the row says is part of the whole text.
            Expr::Text(Field::All, _) => self.matches(&Subject { doc: None, ..*s }).then_some(true),
            e if e.needs_doc() => None,
            e => Some(e.matches(s)),
        }
    }

    pub fn matches(&self, s: &Subject<'_>) -> bool {
        let within = |t: DateTime<Utc>, a: &Option<DateTime<Utc>>, b: &Option<DateTime<Utc>>| a.is_none_or(|a| t >= a) && b.is_none_or(|b| t < b);
        match self {
            Expr::And(v) => v.iter().all(|e| e.matches(s)),
            Expr::Or(v) => v.iter().any(|e| e.matches(s)),
            Expr::Not(e) => !e.matches(s),
            // Lab: a task counts as read.
            Expr::IsRead(b) => (s.item.flags.contains(Flags::SEEN) || s.item.blob.is_none()) == *b,
            Expr::IsFlagged(b) => s.item.flags.contains(Flags::FLAGGED) == *b,
            Expr::HasAttachment(b) => s.doc.is_some_and(MimeDoc::has_visible_attachments) == *b,
            Expr::Importance(n) => {
                *n == match s.doc.and_then(|d| d.importance.as_deref()) {
                    Some("Low") => 0,
                    Some("High") => 2,
                    _ => 1,
                }
            }
            Expr::Class(v) => {
                let c = s.item.item_class.to_ascii_lowercase();
                v.iter().any(|k| c.starts_with(k))
            }
            Expr::Received(a, b) => within(s.item.received_at, a, b),
            // Lab: a task has a sent time too (`DateTimeSent` of the answer).
            Expr::Sent(a, b) => within(s.item.sent_at.unwrap_or(s.item.received_at), a, b),
            Expr::Size(a, b) => (*a..=*b).contains(&s.size),
            Expr::Text(f, w) => text_matches(*f, w, s),
            Expr::Near(a, b, n) => near(&crate::QueryTerms::haystack(&s.item.subject, &s.item.from_addr, &s.item.to_addrs, s.doc), a, b, *n),
        }
    }

    /// The words looked for in all of an item's text, which its categories are part of (the index does not hold those).
    pub fn free_words(&self) -> Vec<String> {
        match self {
            Expr::And(v) | Expr::Or(v) => v.iter().flat_map(Expr::free_words).collect(),
            Expr::Text(Field::All, w) => w.clone(),
            _ => Vec::new(),
        }
    }

    /// Index constraints of which at least one set holds for every item the query finds; empty when there is no such
    /// constraint and every item has to be looked at. The index holds the text of [`crate::QueryTerms::haystack`].
    pub fn index_sets(&self) -> Vec<Vec<IndexTerm>> {
        match self {
            Expr::Text(Field::All | Field::From | Field::To | Field::Cc | Field::Subject | Field::Body | Field::Attachment, w) => {
                let t: Vec<IndexTerm> = w.iter().enumerate().filter_map(|(i, w)| IndexTerm::new(w, i + 1 == w_len(self))).collect();
                if t.is_empty() { Vec::new() } else { vec![t] }
            }
            Expr::Near(a, b, _) => {
                let t: Vec<IndexTerm> = [a, b].into_iter().flat_map(|w| w.iter().enumerate().filter_map(|(i, t)| IndexTerm::new(t, i + 1 == w.len()))).collect();
                if t.is_empty() { Vec::new() } else { vec![t] }
            }
            Expr::And(v) => {
                let mut all: Vec<Vec<Vec<IndexTerm>>> = v.iter().map(Expr::index_sets).filter(|s| !s.is_empty()).collect();
                let single: Vec<IndexTerm> = all.iter().filter(|s| s.len() == 1).flat_map(|s| s[0].clone()).collect();
                if !single.is_empty() {
                    return vec![single];
                }
                all.sort_by_key(Vec::len);
                all.into_iter().next().unwrap_or_default()
            }
            Expr::Or(v) => {
                let all: Vec<Vec<Vec<IndexTerm>>> = v.iter().map(Expr::index_sets).collect();
                if all.iter().any(Vec::is_empty) { Vec::new() } else { all.into_iter().flatten().collect() }
            }
            _ => Vec::new(),
        }
    }
}

fn w_len(e: &Expr) -> usize {
    if let Expr::Text(_, w) = e { w.len() } else { 0 }
}

fn text_matches(field: Field, want: &[String], s: &Subject<'_>) -> bool {
    let i = s.item;
    let row = |t: &str| has_words(&t.to_lowercase(), want);
    let Some(d) = s.doc else {
        return match field {
            Field::All => has_words(&crate::QueryTerms::haystack(&i.subject, &i.from_addr, &i.to_addrs, None), want) || categories(i, want),
            Field::From => row(&i.from_addr),
            Field::To | Field::Recipients => row(&i.to_addrs),
            Field::Participants => row(&i.from_addr) || row(&i.to_addrs),
            Field::Subject => row(&i.subject),
            Field::Category => categories(i, want),
            Field::Cc | Field::Bcc | Field::Body | Field::Attachment => false,
        };
    };
    let from = || has_words(&people(d.from.iter().chain(&d.sender)), want);
    let rcpt = || has_words(&people(d.to.iter().chain(&d.cc).chain(&d.bcc)), want);
    match field {
        Field::All => has_words(&crate::QueryTerms::haystack(&i.subject, &i.from_addr, &i.to_addrs, Some(d)), want) || categories(i, want),
        Field::From => from(),
        Field::To => has_words(&people(d.to.iter()), want),
        Field::Cc => has_words(&people(d.cc.iter()), want),
        Field::Bcc => has_words(&people(d.bcc.iter()), want),
        Field::Recipients => rcpt(),
        Field::Participants => from() || rcpt(),
        Field::Body => match (&d.text, &d.html) {
            (Some(t), _) => row(t),
            (None, Some(h)) => row(&mime::html_to_text(h)),
            _ => false,
        },
        Field::Attachment => d.attachments.iter().any(|a| row(&a.name)),
        Field::Subject => row(&i.subject),
        Field::Category => categories(i, want),
    }
}

fn categories(i: &Item, want: &[String]) -> bool {
    crate::render::visible_categories(i).iter().any(|c| has_words(&c.to_lowercase(), want))
}
