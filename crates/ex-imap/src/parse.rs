//! Command argument parsing. Commands arrive as one byte string in which every literal has been replaced
//! by `\0` + 4-byte big-endian length + the literal bytes (see `Conn::read_command`).

use chrono::NaiveDate;

#[derive(Debug)]
pub struct ParseError(pub &'static str);

impl ParseError {
    /// Whether the argument count was wrong (a missing or an extra argument) rather than an argument being invalid.
    /// Exchange answers the first `Command Argument Error. 12` and the second `Command Argument Error. 11`.
    pub fn is_argument_count(&self) -> bool {
        matches!(self.0, "missing argument" | "expected space" | "unexpected trailing data" | "missing search key" | "no fetch attributes" | "expected literal")
    }
}

pub type PResult<T> = Result<T, ParseError>;

const MAX_STRING: usize = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 24;

pub struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
}

fn is_atom_char(c: u8) -> bool {
    c > 0x20 && c < 0x7f && !matches!(c, b'(' | b')' | b'{' | b'%' | b'*' | b'"' | b'\\' | b']')
}

impl<'a> Parser<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    pub fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.b.len()
    }

    pub fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    pub fn expect(&mut self, c: u8) -> PResult<()> {
        if self.eat(c) { Ok(()) } else { Err(ParseError("unexpected character")) }
    }

    pub fn skip_sp(&mut self) {
        while self.peek() == Some(b' ') {
            self.pos += 1;
        }
    }

    /// One mandatory space (more are tolerated).
    pub fn sp(&mut self) -> PResult<()> {
        if self.peek() != Some(b' ') {
            return Err(ParseError("expected space"));
        }
        self.skip_sp();
        Ok(())
    }

    pub fn end(&mut self) -> PResult<()> {
        self.skip_sp();
        if self.at_end() { Ok(()) } else { Err(ParseError("unexpected trailing data")) }
    }

    /// The error for an argument that cannot be read here: a missing one at the end of the line, else an invalid one.
    fn missing(&self, invalid: &'static str) -> ParseError {
        ParseError(if self.at_end() { "missing argument" } else { invalid })
    }

    /// Bare atom (command names, keywords).
    pub fn atom(&mut self) -> PResult<String> {
        let start = self.pos;
        while self.peek().is_some_and(is_atom_char) {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(self.missing("expected atom"));
        }
        Ok(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned())
    }

    pub fn number(&mut self) -> PResult<u64> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if start == self.pos || self.pos - start > 18 {
            return Err(self.missing("expected number"));
        }
        std::str::from_utf8(&self.b[start..self.pos]).unwrap_or("0").parse().map_err(|_| ParseError("bad number"))
    }

    /// Quoted string or literal, as bytes.
    pub fn string_bytes(&mut self) -> PResult<Vec<u8>> {
        match self.peek() {
            Some(b'"') => {
                self.pos += 1;
                let mut out = Vec::new();
                loop {
                    let c = self.peek().ok_or(ParseError("unterminated quoted string"))?;
                    self.pos += 1;
                    match c {
                        b'"' => return Ok(out),
                        b'\\' => {
                            let n = self.peek().ok_or(ParseError("bad escape"))?;
                            if n != b'"' && n != b'\\' {
                                return Err(ParseError("bad escape"));
                            }
                            self.pos += 1;
                            out.push(n);
                        }
                        0 | b'\r' | b'\n' => return Err(ParseError("bad character in quoted string")),
                        _ => out.push(c),
                    }
                    if out.len() > MAX_STRING {
                        return Err(ParseError("string too long"));
                    }
                }
            }
            Some(0) => {
                let hdr = self.b.get(self.pos + 1..self.pos + 5).ok_or(ParseError("bad literal"))?;
                let n = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
                let start = self.pos + 5;
                let data = self.b.get(start..start + n).ok_or(ParseError("bad literal"))?;
                self.pos = start + n;
                Ok(data.to_vec())
            }
            _ => Err(self.missing("expected string")),
        }
    }

    pub fn string(&mut self) -> PResult<String> {
        Ok(String::from_utf8_lossy(&self.string_bytes()?).into_owned())
    }

    /// astring: atom (which may contain `]`), quoted string or literal.
    pub fn astring(&mut self) -> PResult<String> {
        match self.peek() {
            Some(b'"') | Some(0) => self.string(),
            Some(c) if c > 0x20 && c < 0x7f && !matches!(c, b'(' | b')' | b'{' | b'%' | b'*' | b'\\') => {
                let start = self.pos;
                while self.peek().is_some_and(|c| is_atom_char(c) || c == b']') {
                    self.pos += 1;
                }
                Ok(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned())
            }
            _ => Err(self.missing("expected string")),
        }
    }

    /// A mailbox name argument: a quoted string, a literal, or an unquoted token of any non-space characters.
    pub fn mailbox_name(&mut self) -> PResult<String> {
        match self.peek() {
            Some(b'"') | Some(0) => self.string(),
            Some(c) if c > 0x20 && c < 0x7f && !matches!(c, b'(' | b'{') => {
                let start = self.pos;
                while self.peek().is_some_and(|c| c > 0x20 && c < 0x7f && c != b'"') {
                    self.pos += 1;
                }
                Ok(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned())
            }
            _ => Err(self.missing("expected mailbox")),
        }
    }

    /// Mailbox / list-mailbox: like astring but `%` and `*` are allowed.
    pub fn list_mailbox(&mut self) -> PResult<String> {
        self.mailbox_name()
    }

    /// A flag or keyword token such as `\Seen` or `$Forwarded`.
    fn flag(&mut self) -> PResult<String> {
        let start = self.pos;
        if self.peek() == Some(b'\\') {
            self.pos += 1;
        }
        while self
            .peek()
            .is_some_and(|c| c > 0x20 && c < 0x7f && !matches!(c, b'(' | b')' | b'{' | b'%' | b'*' | b'"' | b'\\' | b']'))
        {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(ParseError("expected flag"));
        }
        Ok(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned())
    }

    /// `(flag flag ...)`, or a bare space-separated flag list.
    pub fn flag_list(&mut self) -> PResult<Vec<String>> {
        let paren = self.eat(b'(');
        let mut out = Vec::new();
        loop {
            self.skip_sp();
            if paren && self.eat(b')') {
                break;
            }
            if self.at_end() {
                if paren {
                    return Err(ParseError("unterminated flag list"));
                }
                break;
            }
            out.push(self.flag()?);
            if out.len() > 64 {
                return Err(ParseError("too many flags"));
            }
        }
        Ok(out)
    }

    pub fn astring_list(&mut self) -> PResult<Vec<String>> {
        self.expect(b'(')?;
        let mut out = Vec::new();
        loop {
            self.skip_sp();
            if self.eat(b')') {
                return Ok(out);
            }
            out.push(self.astring()?);
            if out.len() > 1024 {
                return Err(ParseError("list too long"));
            }
        }
    }

    /// STATUS data items: a parenthesised list, or (as Exchange accepts) bare names up to the end of the line.
    pub fn status_items(&mut self) -> PResult<Vec<String>> {
        const BAD: ParseError = ParseError("invalid status list");
        let mut out = Vec::new();
        if self.peek() == Some(b'(') {
            self.expect(b'(')?;
            loop {
                self.skip_sp();
                if self.eat(b')') {
                    break;
                }
                if self.at_end() {
                    return Err(BAD);
                }
                out.push(self.astring()?);
            }
        } else {
            while !self.at_end() {
                out.push(self.astring()?);
                self.skip_sp();
            }
        }
        if out.is_empty() || out.len() > 1024 {
            return Err(BAD);
        }
        Ok(out)
    }

    /// How many space separated arguments the rest of the line holds: quoted strings, parenthesised groups and
    /// literals count as one each. Does not consume anything.
    pub fn count_args(&self) -> usize {
        let b = &self.b[self.pos..];
        let (mut i, mut n) = (0, 0);
        while i < b.len() {
            while i < b.len() && b[i] == b' ' {
                i += 1;
            }
            if i >= b.len() {
                break;
            }
            n += 1;
            match b[i] {
                b'"' => {
                    i += 1;
                    while i < b.len() && b[i] != b'"' {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                    i += 1;
                }
                b'(' => {
                    let mut depth = 0;
                    while i < b.len() {
                        match b[i] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                0 => i += 5 + u32::from_be_bytes([b[i + 1], b[i + 2], b[i + 3], b[i + 4]]) as usize,
                _ => {
                    while i < b.len() && b[i] != b' ' {
                        i += 1;
                    }
                }
            }
        }
        n
    }

    /// A parenthesised argument as written, including the parentheses (no nesting).
    pub fn paren_group(&mut self) -> PResult<String> {
        let start = self.pos;
        self.expect(b'(')?;
        while let Some(c) = self.peek() {
            self.pos += 1;
            if c == b')' {
                return Ok(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned());
            }
        }
        Err(ParseError("unterminated list"))
    }

    pub fn seq_set(&mut self) -> PResult<SeqSet> {
        let mut ranges = Vec::new();
        loop {
            let a = self.seq_bound()?;
            let b = if self.eat(b':') {
                self.seq_bound()?
            } else if matches!(a, Bound::Star) {
                return Err(ParseError("bad sequence number"));
            } else {
                a
            };
            ranges.push((a, b));
            if ranges.len() > 4096 {
                return Err(ParseError("sequence set too long"));
            }
            if !self.eat(b',') {
                break;
            }
        }
        Ok(SeqSet(ranges))
    }

    fn seq_bound(&mut self) -> PResult<Bound> {
        if self.eat(b'*') {
            return Ok(Bound::Star);
        }
        let n = match self.number() {
            Ok(n) => n,
            Err(e) if e.is_argument_count() => return Err(e),
            Err(_) => return Err(ParseError("bad sequence number")),
        };
        if n == 0 || n > u32::MAX as u64 {
            return Err(ParseError("bad sequence number"));
        }
        Ok(Bound::Num(n as u32))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    Num(u32),
    Star,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqSet(pub Vec<(Bound, Bound)>);

impl SeqSet {
    /// Whether `n` is in the set, `max` being the value of `*`.
    pub fn contains(&self, n: u32, max: u32) -> bool {
        let v = |b: Bound| match b {
            Bound::Num(n) => n,
            Bound::Star => max,
        };
        self.0.iter().any(|&(a, b)| {
            let (a, b) = (v(a), v(b));
            n >= a.min(b) && n <= a.max(b)
        })
    }
}

/// Formats sorted UIDs as a compact set (`1:3,7`).
pub fn format_uid_set(uids: &[u32]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < uids.len() {
        let mut j = i;
        while j + 1 < uids.len() && uids[j + 1] == uids[j] + 1 {
            j += 1;
        }
        if !out.is_empty() {
            out.push(',');
        }
        if j > i {
            out.push_str(&format!("{}:{}", uids[i], uids[j]));
        } else {
            out.push_str(&uids[i].to_string());
        }
        i = j + 1;
    }
    out
}

// ---------------------------------------------------------------------------------------------- SEARCH

#[derive(Debug, Clone)]
pub enum Key {
    All,
    Answered,
    Deleted,
    Draft,
    Flagged,
    New,
    Old,
    Recent,
    Seen,
    Unanswered,
    Undeleted,
    Undraft,
    Unflagged,
    Unseen,
    Keyword(String),
    Unkeyword(String),
    Bcc(String),
    Cc(String),
    From(String),
    To(String),
    Subject(String),
    Body(String),
    Text(String),
    Header(String, String),
    Before(NaiveDate),
    On(NaiveDate),
    Since(NaiveDate),
    SentBefore(NaiveDate),
    SentOn(NaiveDate),
    SentSince(NaiveDate),
    Larger(u64),
    Smaller(u64),
    Not(Box<Key>),
    Or(Box<Key>, Box<Key>),
    Uid(SeqSet),
    Seq(SeqSet),
    And(Vec<Key>),
}

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    let mut it = s.trim().split('-');
    let d: u32 = it.next()?.parse().ok()?;
    let m = it.next()?;
    let y: i32 = it.next()?.parse().ok()?;
    let mon = MONTHS.iter().position(|x| x.eq_ignore_ascii_case(m))? as u32 + 1;
    NaiveDate::from_ymd_opt(y, mon, d)
}

pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Parses the arguments of SEARCH including an optional leading `CHARSET x`; the keys are ANDed.
/// The error text `BADCHARSET` signals an unsupported charset.
pub fn parse_search(p: &mut Parser) -> Result<Key, ParseError> {
    p.skip_sp();
    let save = p.pos;
    match p.atom() {
        Ok(a) if a.eq_ignore_ascii_case("CHARSET") => {
            p.sp()?;
            let cs = p.astring()?;
            if !cs.eq_ignore_ascii_case("US-ASCII") && !cs.eq_ignore_ascii_case("UTF-8") {
                return Err(ParseError("BADCHARSET"));
            }
            p.skip_sp();
        }
        _ => p.pos = save,
    }
    let mut keys = Vec::new();
    while !p.at_end() {
        keys.push(parse_key(p, 0)?);
        p.skip_sp();
    }
    if keys.is_empty() {
        return Err(ParseError("missing search key"));
    }
    Ok(Key::And(keys))
}

fn date_arg(p: &mut Parser) -> PResult<NaiveDate> {
    p.sp()?;
    let s = p.astring()?;
    parse_date(&s).ok_or(ParseError("bad date"))
}

fn parse_key(p: &mut Parser, depth: usize) -> PResult<Key> {
    if depth > MAX_DEPTH {
        return Err(ParseError("search too deeply nested"));
    }
    p.skip_sp();
    if p.eat(b'(') {
        let mut keys = Vec::new();
        loop {
            p.skip_sp();
            if p.eat(b')') {
                break;
            }
            if p.at_end() {
                return Err(ParseError("unterminated search group"));
            }
            keys.push(parse_key(p, depth + 1)?);
        }
        return Ok(Key::And(keys));
    }
    if p.peek().is_some_and(|c| c.is_ascii_digit() || c == b'*') {
        return Ok(Key::Seq(p.seq_set()?));
    }
    let name = p.atom()?.to_ascii_uppercase();
    let str_arg = |p: &mut Parser| -> PResult<String> {
        p.sp()?;
        p.astring()
    };
    Ok(match name.as_str() {
        "ALL" => Key::All,
        "ANSWERED" => Key::Answered,
        "DELETED" => Key::Deleted,
        "DRAFT" => Key::Draft,
        "FLAGGED" => Key::Flagged,
        "NEW" => Key::New,
        "OLD" => Key::Old,
        "RECENT" => Key::Recent,
        "SEEN" => Key::Seen,
        "UNANSWERED" => Key::Unanswered,
        "UNDELETED" => Key::Undeleted,
        "UNDRAFT" => Key::Undraft,
        "UNFLAGGED" => Key::Unflagged,
        "UNSEEN" => Key::Unseen,
        "KEYWORD" | "UNKEYWORD" => {
            let k = str_arg(p)?;
            if !k.eq_ignore_ascii_case("$MDNSent") {
                return Err(ParseError("unsupported keyword"));
            }
            if name == "KEYWORD" { Key::Keyword(k) } else { Key::Unkeyword(k) }
        }
        "BCC" => Key::Bcc(str_arg(p)?),
        "CC" => Key::Cc(str_arg(p)?),
        "FROM" => Key::From(str_arg(p)?),
        "TO" => Key::To(str_arg(p)?),
        "SUBJECT" => Key::Subject(str_arg(p)?),
        "BODY" => Key::Body(str_arg(p)?),
        "TEXT" => Key::Text(str_arg(p)?),
        "HEADER" => {
            let h = str_arg(p)?;
            let v = str_arg(p)?;
            Key::Header(h, v)
        }
        "BEFORE" => Key::Before(date_arg(p)?),
        "ON" => Key::On(date_arg(p)?),
        "SINCE" => Key::Since(date_arg(p)?),
        "SENTBEFORE" => Key::SentBefore(date_arg(p)?),
        "SENTON" => Key::SentOn(date_arg(p)?),
        "SENTSINCE" => Key::SentSince(date_arg(p)?),
        "LARGER" => {
            p.sp()?;
            Key::Larger(p.number()?)
        }
        "SMALLER" => {
            p.sp()?;
            Key::Smaller(p.number()?)
        }
        "NOT" => {
            p.sp()?;
            Key::Not(Box::new(parse_key(p, depth + 1)?))
        }
        "OR" => {
            p.sp()?;
            let a = parse_key(p, depth + 1)?;
            p.sp()?;
            let b = parse_key(p, depth + 1)?;
            Key::Or(Box::new(a), Box::new(b))
        }
        "UID" => {
            p.sp()?;
            Key::Uid(p.seq_set()?)
        }
        _ => return Err(ParseError("unknown search key")),
    })
}

// ---------------------------------------------------------------------------------------------- FETCH

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionKind {
    Whole,
    Header,
    HeaderFields(Vec<String>),
    HeaderFieldsNot(Vec<String>),
    Text,
    Mime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub path: Vec<u32>,
    pub kind: SectionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchAttr {
    Flags,
    Uid,
    InternalDate,
    Size,
    Envelope,
    Body,
    BodyStructure,
    Rfc822,
    Rfc822Header,
    Rfc822Text,
    Section { peek: bool, section: Section, partial: Option<(u64, u64)> },
}

pub fn parse_fetch_attrs(p: &mut Parser) -> PResult<Vec<FetchAttr>> {
    p.skip_sp();
    let mut out = Vec::new();
    if p.eat(b'(') {
        loop {
            p.skip_sp();
            if p.eat(b')') {
                break;
            }
            if p.at_end() {
                return Err(ParseError("unterminated fetch list"));
            }
            parse_fetch_attr(p, &mut out)?;
            if out.len() > 64 {
                return Err(ParseError("too many fetch attributes"));
            }
        }
    } else {
        parse_fetch_attr(p, &mut out)?;
    }
    p.end()?;
    if out.is_empty() {
        return Err(ParseError("no fetch attributes"));
    }
    Ok(out)
}

fn parse_fetch_attr(p: &mut Parser, out: &mut Vec<FetchAttr>) -> PResult<()> {
    let start = p.pos;
    while p.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'.') {
        p.pos += 1;
    }
    let name = String::from_utf8_lossy(&p.b[start..p.pos]).to_ascii_uppercase();
    match name.as_str() {
        "ALL" => out.extend([FetchAttr::Flags, FetchAttr::InternalDate, FetchAttr::Size, FetchAttr::Envelope]),
        "FAST" => out.extend([FetchAttr::Flags, FetchAttr::InternalDate, FetchAttr::Size]),
        "FULL" => out.extend([
            FetchAttr::Flags,
            FetchAttr::InternalDate,
            FetchAttr::Size,
            FetchAttr::Envelope,
            FetchAttr::Body,
        ]),
        "FLAGS" => out.push(FetchAttr::Flags),
        "UID" => out.push(FetchAttr::Uid),
        "INTERNALDATE" => out.push(FetchAttr::InternalDate),
        "RFC822.SIZE" => out.push(FetchAttr::Size),
        "ENVELOPE" => out.push(FetchAttr::Envelope),
        "BODYSTRUCTURE" => out.push(FetchAttr::BodyStructure),
        "RFC822" => out.push(FetchAttr::Rfc822),
        "RFC822.HEADER" => out.push(FetchAttr::Rfc822Header),
        "RFC822.TEXT" => out.push(FetchAttr::Rfc822Text),
        "BODY" | "BODY.PEEK" => {
            let peek = name == "BODY.PEEK";
            if !p.eat(b'[') {
                if peek {
                    return Err(ParseError("BODY.PEEK needs a section"));
                }
                out.push(FetchAttr::Body);
                return Ok(());
            }
            let section = parse_section(p)?;
            let partial = if p.eat(b'<') {
                let off = p.number()?;
                p.expect(b'.')?;
                let len = p.number()?;
                p.expect(b'>')?;
                if len == 0 {
                    return Err(ParseError("bad partial"));
                }
                Some((off, len))
            } else {
                None
            };
            out.push(FetchAttr::Section { peek, section, partial });
        }
        _ => return Err(ParseError("unknown fetch attribute")),
    }
    Ok(())
}

fn parse_section(p: &mut Parser) -> PResult<Section> {
    let mut path = Vec::new();
    while p.peek().is_some_and(|c| c.is_ascii_digit()) {
        let n = p.number()?;
        if n == 0 || n > u32::MAX as u64 || path.len() >= 32 {
            return Err(ParseError("bad part number"));
        }
        path.push(n as u32);
        if !p.eat(b'.') {
            break;
        }
    }
    let start = p.pos;
    while p.peek().is_some_and(|c| c.is_ascii_alphabetic() || c == b'.') {
        p.pos += 1;
    }
    let kw = String::from_utf8_lossy(&p.b[start..p.pos]).to_ascii_uppercase();
    let kind = match kw.as_str() {
        "" => SectionKind::Whole,
        "HEADER" => SectionKind::Header,
        "TEXT" => SectionKind::Text,
        "MIME" if !path.is_empty() => SectionKind::Mime,
        "HEADER.FIELDS" | "HEADER.FIELDS.NOT" => {
            p.sp()?;
            let list = p.astring_list()?;
            if kw == "HEADER.FIELDS" { SectionKind::HeaderFields(list) } else { SectionKind::HeaderFieldsNot(list) }
        }
        _ => return Err(ParseError("bad section")),
    };
    p.expect(b']')?;
    Ok(Section { path, kind })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets() {
        let s = Parser::new(b"1:3,7,10:*").seq_set().unwrap();
        assert!(s.contains(2, 20) && s.contains(7, 20) && s.contains(15, 20) && !s.contains(5, 20));
        assert_eq!(format_uid_set(&[1, 2, 3, 7]), "1:3,7");
        assert!(Parser::new(b"0").seq_set().is_err());
        // A lone `*` is no message set, a range may end (or start) in it.
        assert!(Parser::new(b"*").seq_set().is_err());
        assert!(Parser::new(b"1,*").seq_set().is_err());
        assert!(Parser::new(b"*:*").seq_set().is_ok());
        assert!(Parser::new(b"3:*").seq_set().is_ok());
    }

    #[test]
    fn fetch() {
        let a =
            parse_fetch_attrs(&mut Parser::new(b"(UID BODY.PEEK[HEADER.FIELDS (From \"To\")]<0.100> FLAGS)")).unwrap();
        assert_eq!(a.len(), 3);
        assert!(matches!(&a[1], FetchAttr::Section { peek: true, partial: Some((0, 100)), .. }));
        assert!(parse_fetch_attrs(&mut Parser::new(b"BODY[1.2.MIME]")).is_ok());
        assert!(parse_fetch_attrs(&mut Parser::new(b"BOGUS")).is_err());
        assert!(parse_fetch_attrs(&mut Parser::new(b"(FLAGS")).is_err());
    }

    #[test]
    fn search() {
        let k = parse_search(&mut Parser::new(b"UNSEEN OR FROM \"bob\" SUBJECT x NOT (LARGER 5) SINCE 1-Jan-2026 1:3"))
            .unwrap();
        assert!(matches!(k, Key::And(v) if v.len() == 5));
        assert!(parse_search(&mut Parser::new(b"CHARSET KOI8-R ALL")).is_err());
        assert!(parse_search(&mut Parser::new(b"FROM")).is_err());
        let deep = format!("{}ALL{}", "(".repeat(100), ")".repeat(100));
        assert!(parse_search(&mut Parser::new(deep.as_bytes())).is_err());
    }
}
