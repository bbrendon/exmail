//! Restrictions (MS-OXCDATA 2.12): parsing from ROP buffers and evaluation against a property source.
//!
//! Supported: And, Or, Not, Content, Property, CompareProps, Bitmask, Size, Exist, SubRestriction (against
//! sources that offer sub-objects) and Comment (evaluates its inner restriction). Count and Annotation parse
//! but never match. Nesting is limited so hostile requests cannot exhaust the stack.

use crate::props::{PropTag, PropValue, Style, pt};
use crate::wire::{Reader, WireError, WireResult};
use std::cmp::Ordering;

/// Deepest nesting accepted.
pub const MAX_DEPTH: usize = 24;
/// Most children of one And/Or accepted.
pub const MAX_CHILDREN: usize = 2048;

#[derive(Debug, Clone, PartialEq)]
pub enum Restriction {
    And(Vec<Restriction>),
    Or(Vec<Restriction>),
    Not(Box<Restriction>),
    Content { fuzzy: u32, tag: PropTag, value: PropValue },
    Property { op: u8, tag: PropTag, value: PropValue },
    CompareProps { op: u8, a: PropTag, b: PropTag },
    Bitmask { nez: bool, tag: PropTag, mask: u32 },
    Size { op: u8, tag: PropTag, size: u32 },
    Exist(PropTag),
    Sub { object: u32, inner: Box<Restriction> },
    Comment { inner: Option<Box<Restriction>> },
    Count { count: u32, inner: Box<Restriction> },
    /// A restriction type this server does not evaluate.
    Unsupported(u8),
}

pub const RELOP_LT: u8 = 0;
pub const RELOP_LE: u8 = 1;
pub const RELOP_GT: u8 = 2;
pub const RELOP_GE: u8 = 3;
pub const RELOP_EQ: u8 = 4;
pub const RELOP_NE: u8 = 5;
pub const RELOP_RE: u8 = 6;
/// `RELOP_MEMBER_OF_DL`: the entry id the property holds belongs to a member of the distribution list the value names.
pub const RELOP_MEMBER_OF_DL: u8 = 100;

impl Restriction {
    /// Writes the restriction in its ROP wire form (the inverse of [`Restriction::read`]; a Comment is written without
    /// annotation properties, and `Unsupported` as an always-false empty Or).
    pub fn write(&self, w: &mut crate::wire::Writer) {
        let tagged = |w: &mut crate::wire::Writer, tag: PropTag, v: &PropValue| {
            // A restriction on a multi-valued property sets the MV flag on the outer tag and compares one element: the
            // TaggedPropertyValue that follows carries the element's own (scalar) type (MS-OXCDATA RES_PROPERTY /
            // RES_CONTENT). The reader keeps the outer tag and parses the value by the inner one.
            w.u32(if tag.ptype() & pt::MV != 0 { tag.with_type(v.ptype()).0 } else { tag.0 });
            v.write(w, Style::Rop);
        };
        match self {
            Self::And(v) | Self::Or(v) => {
                w.u8(u8::from(matches!(self, Self::Or(_)))).u16(v.len() as u16);
                v.iter().for_each(|c| c.write(w));
            }
            Self::Not(c) => {
                w.u8(2);
                c.write(w);
            }
            Self::Content { fuzzy, tag, value } => {
                w.u8(3).u32(*fuzzy).u32(tag.0);
                tagged(w, *tag, value);
            }
            Self::Property { op, tag, value } => {
                w.u8(4).u8(*op).u32(tag.0);
                tagged(w, *tag, value);
            }
            Self::CompareProps { op, a, b } => {
                w.u8(5).u8(*op).u32(a.0).u32(b.0);
            }
            Self::Bitmask { nez, tag, mask } => {
                w.u8(6).u8(u8::from(*nez)).u32(tag.0).u32(*mask);
            }
            Self::Size { op, tag, size } => {
                w.u8(7).u8(*op).u32(tag.0).u32(*size);
            }
            Self::Exist(tag) => {
                w.u8(8).u32(tag.0);
            }
            Self::Sub { object, inner } => {
                w.u8(9).u32(*object);
                inner.write(w);
            }
            Self::Comment { inner } => {
                w.u8(0x0A).u8(0);
                match inner {
                    Some(i) => {
                        w.u8(1);
                        i.write(w);
                    }
                    None => {
                        w.u8(0);
                    }
                }
            }
            Self::Count { count, inner } => {
                w.u8(0x0B).u32(*count);
                inner.write(w);
            }
            Self::Unsupported(_) => {
                w.u8(1).u16(0);
            }
        }
    }

    /// The wire form as bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = crate::wire::Writer::new();
        self.write(&mut w);
        w.into_vec()
    }

    /// Reads one restriction (the `RestrictionData` of a ROP, without its size prefix).
    pub fn read(r: &mut Reader<'_>) -> WireResult<Self> {
        Self::read_depth(r, 0, Style::Rop)
    }

    /// Reads one restriction in the address book (NSPI) wire format, as sent in a MAPI/HTTP NspiGetMatches.
    ///
    /// It differs from the ROP form in four ways:
    /// And/Or counts are 32-bit (`Reader.ReadCountOrSize`); Property and Content values are nullable, with a
    /// HasValue byte before the tagged value (`Restriction.ReadNullablePropertyValue`); values themselves are read in
    /// the Nspi style (`Reader.ReadPropertyValueForType`); and a SubRestriction's inner restriction is nullable
    /// (`SubRestriction.InternalParse`).
    pub fn read_nspi(r: &mut Reader<'_>) -> WireResult<Self> {
        Self::read_depth(r, 0, Style::Nspi)
    }

    fn read_depth(r: &mut Reader<'_>, depth: usize, style: Style) -> WireResult<Self> {
        let nspi = style == Style::Nspi;
        let value = |r: &mut Reader<'_>| -> WireResult<PropValue> {
            if nspi && r.u8()? == 0 {
                return Ok(PropValue::Null);
            }
            Ok(PropValue::read_tagged(r, style)?.1)
        };
        if depth > MAX_DEPTH {
            return Err(WireError::Invalid("restriction nesting"));
        }
        let kind = r.u8()?;
        Ok(match kind {
            0x00 | 0x01 => {
                let n = if nspi { r.u32()? as usize } else { r.u16()? as usize };
                if n > MAX_CHILDREN {
                    return Err(WireError::Invalid("restriction width"));
                }
                // Every child needs at least its type byte.
                r.check_count(n, 1)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(Self::read_depth(r, depth + 1, style)?);
                }
                if kind == 0 { Self::And(v) } else { Self::Or(v) }
            }
            0x02 => Self::Not(Box::new(Self::read_depth(r, depth + 1, style)?)),
            0x03 => {
                let fuzzy = r.u32()?;
                let tag = PropTag(r.u32()?);
                Self::Content { fuzzy, tag, value: value(r)? }
            }
            0x04 => {
                let op = r.u8()?;
                let tag = PropTag(r.u32()?);
                Self::Property { op, tag, value: value(r)? }
            }
            0x05 => Self::CompareProps { op: r.u8()?, a: PropTag(r.u32()?), b: PropTag(r.u32()?) },
            0x06 => Self::Bitmask { nez: r.u8()? != 0, tag: PropTag(r.u32()?), mask: r.u32()? },
            0x07 => Self::Size { op: r.u8()?, tag: PropTag(r.u32()?), size: r.u32()? },
            0x08 => Self::Exist(PropTag(r.u32()?)),
            0x09 => {
                let object = r.u32()?;
                if nspi && r.u8()? == 0 {
                    Self::Unsupported(0x09)
                } else {
                    Self::Sub { object, inner: Box::new(Self::read_depth(r, depth + 1, style)?) }
                }
            }
            0x0A => {
                let n = r.u8()? as usize;
                for _ in 0..n {
                    PropValue::read_tagged(r, style)?;
                }
                let inner = if r.u8()? != 0 { Some(Box::new(Self::read_depth(r, depth + 1, style)?)) } else { None };
                Self::Comment { inner }
            }
            0x0B => {
                let count = r.u32()?;
                Self::Count { count, inner: Box::new(Self::read_depth(r, depth + 1, style)?) }
            }
            other => return Err(WireError::Invalid(if other == 0xFF { "reserved restriction type" } else { "unknown restriction type" })),
        })
    }

    /// Like [`Restriction::read_sized`] but also returns the wire bytes (what a search folder stores).
    pub fn read_sized_raw(r: &mut Reader<'_>) -> WireResult<Option<(Vec<u8>, Self)>> {
        let n = r.u16()? as usize;
        if n == 0 {
            return Ok(None);
        }
        let raw = r.bytes(n)?;
        let parsed = Self::read(&mut Reader::new(raw))?;
        Ok(Some((raw.to_vec(), parsed)))
    }

    /// Reads a `RestrictionDataSize`-prefixed restriction. An empty block is "no restriction".
    pub fn read_sized(r: &mut Reader<'_>) -> WireResult<Option<Self>> {
        let n = r.u16()? as usize;
        if n == 0 {
            return Ok(None);
        }
        let mut sub = r.sub(n)?;
        Ok(Some(Self::read(&mut sub)?))
    }

    /// Does the source satisfy the restriction?
    pub fn matches(&self, src: &dyn PropSource) -> bool {
        self.matches_with(src, &MatchOpts::default(), &mut MatchReport::default())
    }

    /// [`Restriction::matches`] with the rule evaluator's options. `report` says whether an address comparison met an
    /// invalid rule address.
    pub fn matches_with(&self, src: &dyn PropSource, opts: &MatchOpts, report: &mut MatchReport) -> bool {
        let cx = Cx { opts: *opts, invalid: std::cell::RefCell::new(None) };
        let r = self.eval(src, &cx, false);
        report.invalid_address = cx.invalid.into_inner();
        r
    }

    fn eval(&self, src: &dyn PropSource, cx: &Cx, in_recipient: bool) -> bool {
        match self {
            Self::And(v) => v.iter().all(|c| c.eval(src, cx, in_recipient)),
            Self::Or(v) => v.iter().any(|c| c.eval(src, cx, in_recipient)),
            Self::Not(c) => !c.eval(src, cx, in_recipient),
            Self::Content { fuzzy, tag, value } => {
                if let Some(text) = src.full_text(*tag) {
                    return full_text_match(text, value, *fuzzy);
                }
                let hit = content_match_with(src.get(*tag), value, *fuzzy, cx.opts.rules);
                // A sender search key that does not match is searched as text in
                // the sender's SMTP address (PidTagSenderSmtpAddress), substring, ignoring case.
                if !hit
                    && cx.opts.rules
                    && tag.id() == SENDER_SEARCH_KEY_ID
                    && let (PropValue::Binary(want), Some(smtp)) = (value, src.get(PropTag::new(SENDER_SMTP_ADDRESS, pt::UNICODE)))
                {
                    let want: String = want.iter().map(|b| if b.is_ascii() { *b as char } else { '?' }).collect();
                    return content_match_with(Some(smtp), &PropValue::Unicode(want), 1 | (1 << 16), true);
                }
                hit
            }
            Self::Property { op, tag, value } => match src.get(*tag) {
                Some(have) if *op == RELOP_MEMBER_OF_DL => match member_of(&have, value, cx.opts.directory) {
                    Ok(b) => b,
                    Err(why) => {
                        cx.invalid.borrow_mut().get_or_insert(why);
                        false
                    }
                },
                Some(have) => {
                    let base = if cx.opts.rules { compare_op_rules(*op, &have, value) } else { compare_op(*op, &have, value) };
                    // When the plain comparison
                    // fails on the sender / recipient search key, the two keys are compared as addresses.
                    let key = if in_recipient { SEARCH_KEY } else { SENDER_SEARCH_KEY };
                    match (base, &have, value) {
                        (false, PropValue::Binary(m), PropValue::Binary(r)) if cx.opts.compare_addresses && tag.id() == key => match compare_addresses_with(m, r, cx.opts.directory) {
                            Ok(b) => b,
                            Err(bad) => {
                                cx.invalid.borrow_mut().get_or_insert(bad);
                                false
                            }
                        },
                        _ => base,
                    }
                }
                // A missing property matches "not equal" (MS-OXCDATA: a restriction on an absent property is false;
                // Exchange evaluates NE as true).
                // The rule evaluator is stricter: `propertyValue != null && ...`, so "not equal" fails too.
                None => *op == RELOP_NE && !cx.opts.rules,
            },
            Self::CompareProps { op, a, b } => match (src.get(*a), src.get(*b)) {
                (Some(x), Some(y)) => {
                    if cx.opts.rules {
                        compare_op_rules(*op, &x, &y)
                    } else {
                        compare_op(*op, &x, &y)
                    }
                }
                _ => false,
            },
            Self::Bitmask { nez, tag, mask } => match src.get(*tag) {
                Some(PropValue::I32(v)) if cx.opts.rules => ((v as u32) & mask != 0) == *nez,
                Some(_) if cx.opts.rules => false,
                other => match other.and_then(|v| as_i64(&v)) {
                    Some(v) => ((v as u32) & mask != 0) == *nez,
                    None => false,
                },
            },
            Self::Size { op, tag, size } if cx.opts.rules => rule_size(*op, *tag, src.get(*tag), *size),
            Self::Size { op, tag, size } => match src.get(*tag) {
                Some(v) => compare_op(*op, &PropValue::I32(value_size(&v) as i32), &PropValue::I32(*size as i32)),
                None => false,
            },
            Self::Exist(tag) => src.get(*tag).is_some(),
            Self::Sub { object, inner } => {
                // The wire carries a property tag (PidTagMessageRecipients 0x0E12000D, PidTagMessageAttachments 0x0E13000D;
                // MS-OXCDATA 2.12.9); rules built inside exmail name the property id alone.
                let object = if *object > 0xFFFF { *object >> 16 } else { *object };
                src.sub_objects(object).iter().any(|s| inner.eval(s.as_ref(), cx, object == 0x0E12))
            }
            Self::Comment { inner } => inner.as_ref().is_none_or(|c| c.eval(src, cx, in_recipient)),
            Self::Count { inner, .. } => inner.eval(src, cx, in_recipient),
            Self::Unsupported(_) => false,
        }
    }

    /// Every property tag with whether the restriction needs the property's column itself (Exist, Size) rather than
    /// only comparing its value.
    pub fn tags_with_column_use(&self, out: &mut Vec<(PropTag, bool)>) {
        match self {
            Self::And(v) | Self::Or(v) => v.iter().for_each(|c| c.tags_with_column_use(out)),
            Self::Not(c) | Self::Count { inner: c, .. } => c.tags_with_column_use(out),
            Self::Comment { inner: Some(c) } => c.tags_with_column_use(out),
            Self::Size { tag, .. } | Self::Exist(tag) => out.push((*tag, true)),
            Self::Content { tag, .. } | Self::Property { tag, .. } | Self::Bitmask { tag, .. } => out.push((*tag, false)),
            Self::CompareProps { a, b, .. } => {
                out.push((*a, false));
                out.push((*b, false));
            }
            Self::Sub { .. } | Self::Comment { inner: None } | Self::Unsupported(_) => {}
        }
    }

    /// Every property tag the restriction looks at (so a table can precompute them).
    pub fn tags(&self, out: &mut Vec<PropTag>) {
        match self {
            Self::And(v) | Self::Or(v) => v.iter().for_each(|c| c.tags(out)),
            Self::Not(c) | Self::Count { inner: c, .. } => c.tags(out),
            Self::Sub { .. } => {}
            Self::Comment { inner } => {
                if let Some(c) = inner {
                    c.tags(out);
                }
            }
            Self::Content { tag, .. } | Self::Property { tag, .. } | Self::Bitmask { tag, .. } | Self::Size { tag, .. } | Self::Exist(tag) => out.push(*tag),
            Self::CompareProps { a, b, .. } => {
                out.push(*a);
                out.push(*b);
            }
            Self::Unsupported(_) => {}
        }
    }
}

/// PidTagSenderSearchKey / PidTagSearchKey (the recipient's), the properties the address comparison applies to.
const SENDER_SEARCH_KEY: u16 = 0x0C1D;
const SEARCH_KEY: u16 = 0x300B;
const SENDER_SEARCH_KEY_ID: u16 = 0x0C1D;
/// PidTagSenderSmtpAddress.
const SENDER_SMTP_ADDRESS: u16 = 0x5D01;

/// Options of one restriction evaluation.
#[derive(Debug, Clone, Copy, Default)]
pub struct MatchOpts<'a> {
    /// Compare sender / recipient search keys as addresses when they differ byte for byte.
    pub compare_addresses: bool,
    /// What the directory knows about the message's addresses. With it the comparison is the non-consumer one
    /// (`RuleUtil.IsSameUser`); without, the consumer one.
    pub directory: Option<&'a AddressDirectory>,
    /// Evaluate as the delivery-time rule evaluator does, not as a table or search
    /// folder: a missing property fails every comparison (also "not equal"), strings compare ignoring case and
    /// nonspacing marks, content flags map to `CompareOptions` the way `GetCompareOptions` does, a size is the type's
    /// size or the length of the value (0 when it is missing), a count restriction passes its inner restriction.
    pub rules: bool,
}

/// The directory data `RuleUtil.IsSameUser` reads for the addresses a message carries: per address (lower case), the
/// recipient's `legacyExchangeDN` and proxy address values. An address the directory does not know has no entry.
#[derive(Debug, Clone, Default)]
pub struct AddressDirectory {
    addresses: std::collections::HashMap<String, Vec<String>>,
    groups: std::collections::HashMap<String, std::sync::Arc<std::collections::HashSet<String>>>,
    dns: std::collections::HashMap<String, String>,
}

impl AddressDirectory {
    pub fn insert(&mut self, address: &str, identities: Vec<String>) {
        self.addresses.insert(address.to_ascii_lowercase(), identities);
    }
    fn identities(&self, address: &str) -> Option<&[String]> {
        self.addresses.get(&address.to_ascii_lowercase()).map(Vec::as_slice)
    }
    /// The legacy DN of the recipient an address resolves to (the delivery builds the entry ids of internal senders and
    /// recipients from it).
    pub fn set_legacy_dn(&mut self, address: &str, dn: &str) {
        self.dns.insert(address.to_ascii_lowercase(), dn.to_owned());
    }
    pub fn legacy_dn(&self, address: &str) -> Option<&str> {
        self.dns.get(&address.to_ascii_lowercase()).map(String::as_str)
    }
    /// A distribution list: its legacy DNs and the legacy DNs of every recipient in it, through nested lists
    pub fn insert_group(&mut self, dns: &[String], members: impl IntoIterator<Item = String>) {
        let members: std::sync::Arc<std::collections::HashSet<String>> = std::sync::Arc::new(members.into_iter().map(|m| m.to_ascii_lowercase()).collect());
        for dn in dns {
            self.groups.insert(dn.to_ascii_lowercase(), members.clone());
        }
    }
    /// Whether the list is known (resolved).
    pub fn has_group(&self, dn: &str) -> bool {
        self.groups.contains_key(&dn.to_ascii_lowercase())
    }
    fn is_member(&self, recipient_dn: &str, group_dn: &str) -> bool {
        self.groups.get(&group_dn.to_ascii_lowercase()).is_some_and(|m| m.contains(&recipient_dn.to_ascii_lowercase()))
    }
}

/// The
/// message value is the recipient's entry id, the rule's value the list's. A recipient entry id that names no legacy DN
/// is "not a member"; a list entry id that names none makes the rule invalid (`Err`, the text names it); a list the
/// directory does not know has no members.
fn member_of(have: &PropValue, want: &PropValue, directory: Option<&AddressDirectory>) -> Result<bool, String> {
    let PropValue::Binary(group) = want else { return Err(format!("the distribution list is not an entry id ({:#06x})", want.ptype())) };
    let PropValue::Binary(who) = have else { return Ok(false) };
    let Some(who) = crate::ids::entry_id_legacy_dn(who) else { return Ok(false) };
    let Some(group) = crate::ids::entry_id_legacy_dn(group) else {
        return Err(format!("the distribution list entry id {} names no Exchange address", group.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join("-")));
    };
    Ok(directory.is_some_and(|d| d.is_member(&who, &group)))
}

impl Restriction {
    /// The legacy DNs of the distribution lists the restriction tests membership of (for the delivery to resolve them).
    pub fn member_of_groups(&self, out: &mut Vec<String>) {
        match self {
            Self::And(v) | Self::Or(v) => v.iter().for_each(|c| c.member_of_groups(out)),
            Self::Not(c) | Self::Count { inner: c, .. } | Self::Sub { inner: c, .. } => c.member_of_groups(out),
            Self::Comment { inner: Some(c) } => c.member_of_groups(out),
            Self::Property { op: RELOP_MEMBER_OF_DL, value: PropValue::Binary(b), .. } => out.extend(crate::ids::entry_id_legacy_dn(b)),
            _ => {}
        }
    }
}

/// What an evaluation noticed besides its result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchReport {
    /// The first rule address the address comparison could not parse (the text Exchange logs); the rule is invalid.
    pub invalid_address: Option<String>,
}

struct Cx<'a> {
    opts: MatchOpts<'a>,
    invalid: std::cell::RefCell<Option<String>>,
}

/// A proxy address: `PREFIX:value`.
struct Proxy {
    prefix: String,
    value: String,
    valid: bool,
}

/// `None` for an empty key or one that starts with NUL.
fn proxy_from_search_key(key: &[u8]) -> Option<Proxy> {
    if key.first().is_none_or(|b| *b == 0) {
        return None;
    }
    let key = key.strip_suffix(&[0]).unwrap_or(key);
    let text: String = key.iter().map(|b| if b.is_ascii() { *b as char } else { '?' }).collect();
    let parse = |prefix: &str, value: &str| {
        let valid = if prefix.eq_ignore_ascii_case("smtp") {
            value.split_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@') && !value.chars().any(|c| c.is_whitespace() || "<>()[],;:\\\"".contains(c)))
        } else {
            !prefix.is_empty()
        };
        Proxy { prefix: prefix.to_string(), value: value.to_string(), valid }
    };
    let Some((prefix, value)) = text.split_once(':') else {
        return Some(Proxy { prefix: String::new(), value: text, valid: false });
    };
    let mut p = parse(prefix, value);
    if !p.valid && prefix.eq_ignore_ascii_case("smtp") {
        let b = value.as_bytes();
        if b.len() >= 2 && matches!((b[0], b[b.len() - 1]), (b'\'', b'\'') | (b'"', b'"') | (b'<', b'>')) {
            p = parse(prefix, &value[1..value.len() - 1]);
        }
    }
    Some(p)
}

/// `Err` carries the text of
/// the invalid rule address; the caller disables the rule.
pub fn compare_addresses(message_key: &[u8], rule_key: &[u8]) -> Result<bool, String> {
    compare_addresses_with(message_key, rule_key, None)
}

/// [`compare_addresses`] with a directory: Exchange's non-consumer path (`RuleUtil.IsSameUser`). The addresses are the
/// same when prefix and value are, else when the rule's value is the `legacyExchangeDN` or a proxy address value of the
/// recipient the message address resolves to.
pub fn compare_addresses_with(message_key: &[u8], rule_key: &[u8], directory: Option<&AddressDirectory>) -> Result<bool, String> {
    let rule = proxy_from_search_key(rule_key);
    match rule {
        Some(r) if r.valid && !r.value.is_empty() => {
            let Some(m) = proxy_from_search_key(message_key).filter(|m| m.valid) else { return Ok(false) };
            let Some(dir) = directory else { return Ok(m.value.eq_ignore_ascii_case(&r.value)) };
            if m.prefix.eq_ignore_ascii_case(&r.prefix) && m.value.eq_ignore_ascii_case(&r.value) {
                return Ok(true);
            }
            Ok(dir.identities(&m.value).is_some_and(|ids| ids.iter().any(|i| i.eq_ignore_ascii_case(&r.value))))
        }
        // A missing, invalid or empty rule address reads "<null>" (`ServerStrings.Null`) or its text.
        Some(r) => Err(if r.prefix.is_empty() { r.value } else { format!("{}:{}", r.prefix, r.value) }),
        None => Err("<null>".to_string()),
    }
}

/// The words of a content restriction on a full-text property. `prefix`: each is the start of a word somewhere in the text;
/// otherwise they are a phrase.
// With Prefix (2), PrefixOnAnyWord (0x10) or SubString (1,
// `BigFunnelTreatSubStringAsPrefix`) every token is `token*` under Op.and, else the tokens are one Op.searchPhrase.
pub struct FullTextQuery {
    pub words: Vec<String>,
    pub prefix: bool,
}

pub fn full_text_query(value: &PropValue, fuzzy: u32) -> Option<FullTextQuery> {
    let s = match value {
        PropValue::Unicode(s) => std::borrow::Cow::Borrowed(s.as_str()),
        PropValue::Str8(b) => String::from_utf8_lossy(b),
        _ => return None,
    };
    let words = s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect();
    let q = FullTextQuery { words, prefix: fuzzy & 0x13 != 0 };
    // PhraseMatch (0x20) together with one of those finds nothing (seen on the lab, one word or several).
    (!q.prefix || fuzzy & 0x20 == 0).then_some(q)
}

/// Whether `text` holds what a content restriction asks for.
pub fn full_text_match(text: &str, value: &PropValue, fuzzy: u32) -> bool {
    let Some(q) = full_text_query(value, fuzzy).filter(|q| !q.words.is_empty()) else { return false };
    let text = text.to_lowercase();
    let have: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if q.prefix {
        q.words.iter().all(|w| have.iter().any(|h| h.starts_with(w.as_str())))
    } else {
        have.windows(q.words.len()).any(|w| w.iter().zip(&q.words).all(|(a, b)| a == b))
    }
}

/// Where restrictions find property values.
pub trait PropSource {
    /// The value of a property; a tag of type PtypUnspecified matches any type of that id.
    fn get(&self, tag: PropTag) -> Option<PropValue>;
    /// The text behind a property that exists only in the full-text index (`PidTagSearchAllIndexedProps`, ...); a content
    /// restriction on it looks for words ([`full_text_match`]).
    fn full_text(&self, _tag: PropTag) -> Option<&str> {
        None
    }
    /// Sub-objects (recipients 0x0E12, attachments 0x0E13) as property sources.
    fn sub_objects(&self, _object: u32) -> Vec<Box<dyn PropSource>> {
        Vec::new()
    }
}

/// A plain list of values, for tests and for rows that have been fully computed.
pub struct MapSource<'a>(pub &'a [(PropTag, PropValue)]);

impl PropSource for MapSource<'_> {
    fn get(&self, tag: PropTag) -> Option<PropValue> {
        self.0
            .iter()
            .find(|(t, _)| t.id() == tag.id() && (t.ptype() == tag.ptype() || tag.ptype() == pt::UNSPECIFIED || is_text(t.ptype()) && is_text(tag.ptype())))
            .map(|(_, v)| v.clone())
    }
}

fn is_text(t: u16) -> bool {
    t & !pt::MV == pt::STRING8 || t & !pt::MV == pt::UNICODE
}

/// A value reduced to what comparisons need.
#[derive(Debug, Clone, PartialEq)]
enum Cmp<'a> {
    Int(i64),
    Float(f64),
    Time(u64),
    Text(std::borrow::Cow<'a, str>),
    Bin(&'a [u8]),
}

fn as_i64(v: &PropValue) -> Option<i64> {
    Some(match v {
        PropValue::I16(x) => *x as i64,
        PropValue::I32(x) => *x as i64,
        PropValue::I64(x) | PropValue::Currency(x) => *x,
        PropValue::Bool(b) => i64::from(*b),
        PropValue::Error(e) => *e as i64,
        _ => return None,
    })
}

fn scalar(v: &PropValue) -> Option<Cmp<'_>> {
    Some(match v {
        PropValue::I16(_) | PropValue::I32(_) | PropValue::I64(_) | PropValue::Currency(_) | PropValue::Bool(_) | PropValue::Error(_) => Cmp::Int(as_i64(v)?),
        PropValue::F32(x) => Cmp::Float(*x as f64),
        PropValue::F64(x) | PropValue::AppTime(x) => Cmp::Float(*x),
        PropValue::SysTime(t) => Cmp::Time(*t),
        PropValue::Unicode(s) => Cmp::Text(s.as_str().into()),
        PropValue::Str8(b) => Cmp::Text(String::from_utf8_lossy(b)),
        PropValue::Binary(b) | PropValue::ServerId(b) => Cmp::Bin(b),
        _ => return None,
    })
}

fn order(a: &Cmp<'_>, b: &Cmp<'_>) -> Option<Ordering> {
    Some(match (a, b) {
        (Cmp::Int(x), Cmp::Int(y)) => x.cmp(y),
        (Cmp::Float(x), Cmp::Float(y)) => x.partial_cmp(y)?,
        (Cmp::Int(x), Cmp::Float(y)) => (*x as f64).partial_cmp(y)?,
        (Cmp::Float(x), Cmp::Int(y)) => x.partial_cmp(&(*y as f64))?,
        (Cmp::Time(x), Cmp::Time(y)) => x.cmp(y),
        // Strings compare case-insensitively like Exchange's default collation.
        (Cmp::Text(x), Cmp::Text(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
        (Cmp::Bin(x), Cmp::Bin(y)) => x.cmp(y),
        _ => return None,
    })
}

/// Multi-value properties match when any element does.
fn elements(v: &PropValue) -> Vec<PropValue> {
    match v {
        PropValue::MvI16(x) => x.iter().map(|e| PropValue::I16(*e)).collect(),
        PropValue::MvI32(x) => x.iter().map(|e| PropValue::I32(*e)).collect(),
        PropValue::MvI64(x) => x.iter().map(|e| PropValue::I64(*e)).collect(),
        PropValue::MvStr8(x) => x.iter().map(|e| PropValue::Str8(e.clone())).collect(),
        PropValue::MvUnicode(x) => x.iter().map(|e| PropValue::Unicode(e.clone())).collect(),
        PropValue::MvBinary(x) => x.iter().map(|e| PropValue::Binary(e.clone())).collect(),
        PropValue::MvSysTime(x) => x.iter().map(|e| PropValue::SysTime(*e)).collect(),
        other => vec![other.clone()],
    }
}

/// Total-ish ordering of two values for sorting; `None` when the types cannot be compared.
pub fn compare_values(a: &PropValue, b: &PropValue) -> Option<Ordering> {
    order(&scalar(a)?, &scalar(b)?)
}

/// Applies a RELOP to two values.
pub fn compare_op(op: u8, have: &PropValue, want: &PropValue) -> bool {
    for h in elements(have) {
        let (Some(a), Some(b)) = (scalar(&h), scalar(want)) else { continue };
        let hit = match op {
            RELOP_RE => match (&a, &b) {
                (Cmp::Text(x), Cmp::Text(y)) => x.to_lowercase().contains(&y.to_lowercase()),
                _ => false,
            },
            _ => match order(&a, &b) {
                Some(o) => match op {
                    RELOP_LT => o == Ordering::Less,
                    RELOP_LE => o != Ordering::Greater,
                    RELOP_GT => o == Ordering::Greater,
                    RELOP_GE => o != Ordering::Less,
                    RELOP_EQ => o == Ordering::Equal,
                    RELOP_NE => o != Ordering::Equal,
                    _ => false,
                },
                // Incomparable types are "not equal".
                None => op == RELOP_NE,
            },
        };
        if hit {
            return true;
        }
    }
    false
}

/// [`compare_op`] as the rule evaluator does it. Strings compare with `CompareOptions` 27
/// (ignore case, nonspacing marks, kana type, width). Over a multi-valued property "not equal" holds only when every
/// element differs, any other operation when one element satisfies it.
pub fn compare_op_rules(op: u8, have: &PropValue, want: &PropValue) -> bool {
    let one = |h: &PropValue| -> bool {
        let (Some(a), Some(b)) = (scalar(h), scalar(want)) else { return op == RELOP_NE };
        let (a, b) = match (&a, &b) {
            (Cmp::Text(x), Cmp::Text(y)) => (Cmp::Text(fold(x, true, true).into()), Cmp::Text(fold(y, true, true).into())),
            _ => (a, b),
        };
        match order(&a, &b) {
            Some(o) => match op {
                RELOP_LT => o == Ordering::Less,
                RELOP_LE => o != Ordering::Greater,
                RELOP_GT => o == Ordering::Greater,
                RELOP_GE => o != Ordering::Less,
                RELOP_EQ => o == Ordering::Equal,
                RELOP_NE => o != Ordering::Equal,
                _ => false,
            },
            None => op == RELOP_NE,
        }
    };
    let elems = elements(have);
    if op == RELOP_NE {
        !elems.is_empty() && elems.iter().all(one)
    } else {
        elems.iter().any(one)
    }
}

/// A fixed-size type has its size whether or not the property
/// is there (`RuleUtil.GetPropTypeSize`); a string is two bytes per UTF-16 unit without the terminator, a binary its
/// length, a missing one 0 (`RuleUtil.GetSize`); a multi-valued string or binary matches when one element does.
fn rule_size(op: u8, tag: PropTag, have: Option<PropValue>, want: u32) -> bool {
    use pt::*;
    let ok = |size: usize| matches!(op, RELOP_LT..=RELOP_NE) && compare_op(op, &PropValue::I64(size as i64), &PropValue::I64(i64::from(want as i32)));
    let fixed = match tag.ptype() & !(MV | MVI) {
        I2 => 2,
        LONG | ERROR | R4 => 4,
        DOUBLE | APPTIME | CURRENCY | I8 | SYSTIME => 8,
        BOOLEAN => 1,
        CLSID => 16,
        STRING8 | UNICODE | BINARY => 0,
        _ => return false,
    };
    if fixed != 0 {
        return ok(fixed);
    }
    let size = |v: &PropValue| match v {
        PropValue::Unicode(s) => s.encode_utf16().count() * 2,
        PropValue::Str8(b) => b.len() * 2,
        PropValue::Binary(b) => b.len(),
        _ => 0,
    };
    match have {
        None => ok(0),
        Some(v) if tag.ptype() & MV != 0 => elements(&v).iter().any(|e| ok(size(e))),
        Some(v) => ok(size(&v)),
    }
}

/// Strips combining marks of the common Latin range (a cheap stand-in for locale-aware "ignore nonspace").
fn fold(s: &str, ignore_case: bool, ignore_nonspace: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let c = if ignore_nonspace { unaccent(c) } else { c };
        if ignore_case {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn unaccent(c: char) -> char {
    match c {
        'à'..='å' | 'À'..='Å' => 'a',
        'ç' | 'Ç' => 'c',
        'è'..='ë' | 'È'..='Ë' => 'e',
        'ì'..='ï' | 'Ì'..='Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò'..='ö' | 'Ò'..='Ö' | 'ø' | 'Ø' => 'o',
        'ù'..='ü' | 'Ù'..='Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' => 'y',
        other => other,
    }
}

#[cfg(test)]
fn content_match(have: Option<PropValue>, want: &PropValue, fuzzy: u32) -> bool {
    content_match_with(have, want, fuzzy, false)
}

/// `rules`: Exchange `RestrictionEvaluator.GetCompareOptions`: IgnoreNonSpace or Loose fold case and nonspacing marks,
/// IgnoreCase alone folds case, no flag compares case-sensitively.
fn content_match_with(have: Option<PropValue>, want: &PropValue, fuzzy: u32, rules: bool) -> bool {
    let Some(have) = have else { return false };
    let level = fuzzy & 0xFFFF;
    let high = fuzzy >> 16;
    let loose = high & 0x0004 != 0;
    // Lab: FL_IGNORENONSPACE on its own does not make an accented letter match its plain form; only FL_LOOSE folds.
    let (ic, inon) = if rules { (high & 0x0007 != 0, high & 0x0006 != 0) } else { (loose || high & 0x0001 != 0, loose) };
    for h in elements(&have) {
        let hit = match (scalar(&h), scalar(want)) {
            (Some(Cmp::Text(a)), Some(Cmp::Text(b))) => {
                let (a, b) = (fold(&a, ic, inon), fold(&b, ic, inon));
                // The word bits (0x10, 0x20) do not count here, Prefix only
                // alone, SubString also with others. Outlook's "Find more on the server" sends 3 for the message classes.
                match if rules { level } else { level & !0x30 } {
                    0 => a == b,
                    2 => a.starts_with(&b),
                    1 => a.contains(&b),
                    l if !rules && l & 1 != 0 => a.contains(&b),
                    _ => false,
                }
            }
            (Some(Cmp::Bin(a)), Some(Cmp::Bin(b))) => match level {
                0 => a == b,
                1 => b.is_empty() || a.windows(b.len()).any(|w| w == b),
                2 => a.starts_with(b),
                _ => false,
            },
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

/// Size in bytes of a value as stored (for the Size restriction).
pub fn value_size(v: &PropValue) -> usize {
    match v {
        PropValue::Unicode(s) => s.encode_utf16().count() * 2 + 2,
        PropValue::Str8(b) => b.len() + 1,
        PropValue::Binary(b) | PropValue::ServerId(b) | PropValue::Restriction(b) | PropValue::Actions(b) => b.len(),
        PropValue::I16(_) | PropValue::Bool(_) => 2,
        PropValue::I32(_) | PropValue::F32(_) | PropValue::Error(_) => 4,
        PropValue::Guid(_) => 16,
        PropValue::Null => 0,
        PropValue::MvUnicode(v) => v.iter().map(|s| s.encode_utf16().count() * 2 + 2).sum(),
        PropValue::MvBinary(v) => v.iter().map(Vec::len).sum(),
        _ => 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Writer;

    fn tag(id: u16, t: u16) -> PropTag {
        PropTag::new(id, t)
    }

    fn src() -> Vec<(PropTag, PropValue)> {
        vec![
            (tag(0x0037, pt::UNICODE), PropValue::Unicode("Quarterly Report".into())),
            (tag(0x0E07, pt::LONG), PropValue::I32(0x09)),
            (tag(0x0E08, pt::LONG), PropValue::I32(2048)),
            (tag(0x3001, pt::UNICODE), PropValue::Unicode("Zoë".into())),
            (tag(0x3002, pt::MV | pt::UNICODE), PropValue::MvUnicode(vec!["a".into(), "Needle".into()])),
        ]
    }

    fn prop(op: u8, t: PropTag, v: PropValue) -> Restriction {
        Restriction::Property { op, tag: t, value: v }
    }

    #[test]
    fn property_compare_and_logic() {
        let s = src();
        let m = MapSource(&s);
        let size = tag(0x0E08, pt::LONG);
        assert!(prop(RELOP_GT, size, PropValue::I32(1000)).matches(&m));
        assert!(!prop(RELOP_LT, size, PropValue::I32(1000)).matches(&m));
        assert!(prop(RELOP_EQ, size, PropValue::I32(2048)).matches(&m));
        // Different integer widths compare.
        assert!(prop(RELOP_EQ, size, PropValue::I64(2048)).matches(&m));
        // A missing property: only NE matches.
        let missing = tag(0x1234, pt::LONG);
        assert!(!prop(RELOP_EQ, missing, PropValue::I32(1)).matches(&m));
        assert!(prop(RELOP_NE, missing, PropValue::I32(1)).matches(&m));
        let and = Restriction::And(vec![prop(RELOP_GT, size, PropValue::I32(1)), Restriction::Exist(tag(0x0037, pt::UNICODE))]);
        assert!(and.matches(&m));
        assert!(!Restriction::Not(Box::new(and.clone())).matches(&m));
        assert!(Restriction::Or(vec![Restriction::Exist(missing), and]).matches(&m));
        assert!(Restriction::And(vec![]).matches(&m), "empty And is true");
        assert!(!Restriction::Or(vec![]).matches(&m), "empty Or is false");
    }

    #[test]
    fn content_bitmask_size_and_multivalue() {
        let s = src();
        let m = MapSource(&s);
        let subj = tag(0x0037, pt::UNICODE);
        let content = |level: u32, high: u32, v: &str| Restriction::Content { fuzzy: level | high << 16, tag: subj, value: PropValue::Unicode(v.into()) };
        assert!(content(1, 1, "report").matches(&m), "substring, ignore case");
        assert!(!content(1, 0, "report").matches(&m), "substring, case sensitive");
        assert!(content(2, 1, "QUARTER").matches(&m), "prefix");
        assert!(!content(2, 1, "Report").matches(&m));
        assert!(content(0, 1, "quarterly report").matches(&m), "full string");
        assert!(Restriction::Content { fuzzy: 1 | 4 << 16, tag: tag(0x3001, pt::UNICODE), value: PropValue::Unicode("zoe".into()) }.matches(&m), "loose ignores accents");
        // Content on a multi-value property tests each element; PtypString8 requests match Unicode values.
        assert!(Restriction::Content { fuzzy: 1 | 1 << 16, tag: tag(0x3002, pt::MV | pt::UNICODE), value: PropValue::Unicode("needle".into()) }.matches(&m));
        let flags = tag(0x0E07, pt::LONG);
        assert!(Restriction::Bitmask { nez: true, tag: flags, mask: 0x08 }.matches(&m));
        assert!(Restriction::Bitmask { nez: false, tag: flags, mask: 0x02 }.matches(&m));
        assert!(!Restriction::Bitmask { nez: true, tag: flags, mask: 0x02 }.matches(&m));
        assert!(Restriction::Size { op: RELOP_EQ, tag: subj, size: 34 }.matches(&m), "16 chars UTF-16 plus terminator");
        assert!(Restriction::CompareProps { op: RELOP_GT, a: tag(0x0E08, pt::LONG), b: flags }.matches(&m));
    }

    #[test]
    fn wire_round_trip_and_hostile_input() {
        // And( Property(EQ, PR_MESSAGE_FLAGS, 1), Not( Exist(PR_SUBJECT) ) )
        let mut w = Writer::new();
        w.u8(0).u16(2);
        w.u8(4).u8(RELOP_EQ).u32(tag(0x0E07, pt::LONG).0).u32(tag(0x0E07, pt::LONG).0).i32(1);
        w.u8(2).u8(8).u32(tag(0x0037, pt::UNICODE).0);
        let mut r = Reader::new(w.as_slice());
        let rs = Restriction::read(&mut r).unwrap();
        assert!(r.is_empty());
        assert!(matches!(&rs, Restriction::And(v) if v.len() == 2));
        let mut t = Vec::new();
        rs.tags(&mut t);
        assert_eq!(t.len(), 2);
        // Sized wrapper: empty means none.
        assert_eq!(Restriction::read_sized(&mut Reader::new(&[0, 0])).unwrap(), None);
        // A huge child count with no data behind it is rejected, not allocated.
        assert!(Restriction::read(&mut Reader::new(&[0, 0xFF, 0xFF])).is_err());
        // Deep nesting is rejected.
        let deep: Vec<u8> = std::iter::repeat_n(2u8, 200).chain([8, 0, 0, 0, 0]).collect();
        assert!(Restriction::read(&mut Reader::new(&deep)).is_err());
        assert!(Restriction::read(&mut Reader::new(&[0x42])).is_err());
    }

    #[test]
    fn fuzzy_levels_follow_the_lab() {
        let have = Some(PropValue::Unicode("Ünïcode Gamma".into()));
        let want = |t: &str| PropValue::Unicode(t.into());
        let (prefix, substring, ignore_case, ignore_nonspace, loose) = (2u32, 1u32, 1u32 << 16, 2u32 << 16, 4u32 << 16);
        // IgnoreNonSpace does not fold accents by itself; Loose folds case.
        assert!(!content_match(have.clone(), &want("unicode"), prefix | ignore_case | ignore_nonspace));
        assert!(content_match(have.clone(), &want("ünï"), prefix | ignore_case));
        assert!(content_match(have.clone(), &want("GAMMA"), substring | loose));
        // Case matters without IgnoreCase.
        assert!(!content_match(have.clone(), &want("gamma"), substring));
        // Prefix and substring together is substring; the word bits change nothing; an unknown level matches nothing.
        for (text, level, hit) in [("gamma", 3, true), ("delta", 3, false), ("gamma", 0x11, true), ("gamma", 0x12, false), ("gamma", 0x20, false), ("ünïcode gamma", 0x20, true), ("ünïcode", 4, false)] {
            assert_eq!(content_match(have.clone(), &want(text), level | ignore_case), hit, "{text} {level:X}");
        }
    }
    #[test]
    fn address_comparison_reads_search_keys_and_flags_invalid_rule_addresses() {
        assert_eq!(compare_addresses(b"SMTP:A@b.c\0", b"smtp:a@B.C"), Ok(true));
        assert_eq!(compare_addresses(b"SMTP:x@b.c", b"SMTP:a@b.c"), Ok(false));
        // A message key that is not an address is simply not equal.
        assert_eq!(compare_addresses(b"\0abc", b"SMTP:a@b.c"), Ok(false));
        // Angle brackets around an SMTP address are taken off (`StringUtil.Unwrap`).
        assert_eq!(compare_addresses(b"SMTP:a@b.c", b"SMTP:<a@b.c>"), Ok(true));
        assert_eq!(compare_addresses(b"EX:/o=x/cn=a\0", b"EX:/O=X/CN=A\0"), Ok(true));
        assert_eq!(compare_addresses(b"SMTP:a@b.c", b""), Err("<null>".into()));
        assert_eq!(compare_addresses(b"SMTP:a@b.c", b"\0x"), Err("<null>".into()));
        assert_eq!(compare_addresses(b"SMTP:a@b.c", b"SMTP:"), Err("SMTP:".into()));
        assert_eq!(compare_addresses(b"SMTP:a@b.c", b"junk"), Err("junk".into()));
        assert!(compare_addresses(b"SMTP:a@b.c", b"SMTP:no-at-sign").is_err());
    }

    #[test]
    fn the_directory_comparison_matches_the_legacy_dn_or_a_proxy_address_of_the_sender() {
        let mut dir = AddressDirectory::default();
        dir.insert("Ann@Fake.Test", vec!["ann@fake.test".into(), "a.ann@fake.test".into(), "/o=Fake/cn=Recipients/cn=ann".into()]);
        let cmp = |m: &[u8], r: &[u8]| compare_addresses_with(m, r, Some(&dir));
        assert_eq!(cmp(b"SMTP:ANN@FAKE.TEST\0", b"EX:/O=FAKE/CN=RECIPIENTS/CN=ANN\0"), Ok(true));
        assert_eq!(cmp(b"SMTP:ANN@FAKE.TEST\0", b"SMTP:A.ANN@FAKE.TEST\0"), Ok(true));
        assert_eq!(cmp(b"SMTP:ANN@FAKE.TEST\0", b"EX:/O=FAKE/CN=RECIPIENTS/CN=BOB\0"), Ok(false));
        // A sender the directory does not know only matches itself; an invalid rule address still disables the rule.
        assert_eq!(cmp(b"SMTP:X@OUT.TEST\0", b"EX:/O=FAKE/CN=RECIPIENTS/CN=ANN\0"), Ok(false));
        assert_eq!(cmp(b"SMTP:X@OUT.TEST\0", b"SMTP:x@out.test"), Ok(true));
        assert!(cmp(b"SMTP:ANN@FAKE.TEST\0", b"junk").is_err());
        // Without a directory the value text has to be the same.
        assert_eq!(compare_addresses(b"SMTP:ANN@FAKE.TEST\0", b"EX:/O=FAKE/CN=RECIPIENTS/CN=ANN\0"), Ok(false));
    }

    #[test]
    fn matches_with_reports_the_invalid_address_inside_a_recipient_sub_restriction() {
        struct Msg(Vec<(PropTag, PropValue)>, Vec<(PropTag, PropValue)>);
        impl PropSource for Msg {
            fn get(&self, tag: PropTag) -> Option<PropValue> {
                MapSource(&self.0).get(tag)
            }
            fn sub_objects(&self, object: u32) -> Vec<Box<dyn PropSource>> {
                if object == 0x0E12 { vec![Box::new(Msg(self.1.clone(), vec![]))] } else { vec![] }
            }
        }
        let key = PropTag::new(0x300B, pt::BINARY);
        let m = Msg(vec![], vec![(key, PropValue::Binary(b"SMTP:a@b.c".to_vec()))]);
        let r = |v: &[u8]| Restriction::Sub { object: 0x0E12, inner: Box::new(Restriction::Property { op: RELOP_EQ, tag: key, value: PropValue::Binary(v.to_vec()) }) };
        let opts = MatchOpts { compare_addresses: true, ..Default::default() };
        let mut rep = MatchReport::default();
        assert!(r(b"SMTP:A@b.c").matches_with(&m, &opts, &mut rep) && rep.invalid_address.is_none());
        assert!(!r(b"bad").matches_with(&m, &opts, &mut rep));
        assert_eq!(rep.invalid_address.as_deref(), Some("bad"));
        // Off by default: only the byte comparison.
        let mut rep = MatchReport::default();
        assert!(!r(b"SMTP:A@b.c").matches_with(&m, &MatchOpts::default(), &mut rep));
        assert!(rep.invalid_address.is_none());
        // The wire form names the property tag (0x0E12000D), not the id.
        let tagged = Restriction::Sub { object: 0x0E12_000D, inner: Box::new(Restriction::Property { op: RELOP_EQ, tag: key, value: PropValue::Binary(b"SMTP:a@b.c".to_vec()) }) };
        assert!(tagged.matches_with(&m, &MatchOpts::default(), &mut MatchReport::default()));
    }

    // ---- the delivery-time rule evaluator, one test per condition family

    fn rules_opts() -> MatchOpts<'static> {
        MatchOpts { rules: true, ..Default::default() }
    }

    fn rule_hit(r: &Restriction, props: &[(PropTag, PropValue)]) -> bool {
        r.matches_with(&MapSource(props), &rules_opts(), &mut MatchReport::default())
    }

    #[test]
    fn rules_a_missing_property_fails_every_comparison_even_not_equal() {
        let r = prop(RELOP_NE, tag(0x0017, pt::LONG), PropValue::I32(2));
        assert!(!rule_hit(&r, &[]), "PropertyRestriction needs a value");
        assert!(r.matches(&MapSource(&[])), "a table keeps 'not equal' for a missing property");
        assert!(rule_hit(&r, &[(tag(0x0017, pt::LONG), PropValue::I32(1))]));
        assert!(!rule_hit(&r, &[(tag(0x0017, pt::LONG), PropValue::I32(2))]));
    }

    #[test]
    fn rules_importance_and_sensitivity_are_equality_on_longs() {
        let imp = |v| prop(RELOP_EQ, tag(0x0017, pt::LONG), PropValue::I32(v));
        let have = [(tag(0x0017, pt::LONG), PropValue::I32(2))];
        assert!(rule_hit(&imp(2), &have) && !rule_hit(&imp(0), &have));
        let sens = Restriction::Not(Box::new(prop(RELOP_EQ, tag(0x0036, pt::LONG), PropValue::I32(2))));
        assert!(rule_hit(&sens, &[(tag(0x0036, pt::LONG), PropValue::I32(0))]));
    }

    #[test]
    fn rules_size_range_compares_the_message_size_and_a_string_by_utf16_bytes() {
        let size = |op, kb: i32| prop(op, tag(0x0E08, pt::LONG), PropValue::I32(kb * 1024));
        let r = Restriction::And(vec![size(RELOP_GT, 1), size(RELOP_LT, 4)]);
        assert!(rule_hit(&r, &[(tag(0x0E08, pt::LONG), PropValue::I32(2048))]));
        assert!(!rule_hit(&r, &[(tag(0x0E08, pt::LONG), PropValue::I32(1024))]), "the lower bound is exclusive");
        assert!(!rule_hit(&r, &[(tag(0x0E08, pt::LONG), PropValue::I32(4096))]), "the upper bound is exclusive");
        // RES_SIZE: a long has its type's size (4) even when it is missing; text counts two bytes per unit, no terminator.
        let on_long = Restriction::Size { op: RELOP_EQ, tag: tag(0x0E08, pt::LONG), size: 4 };
        assert!(rule_hit(&on_long, &[]));
        let on_text = |n| Restriction::Size { op: RELOP_EQ, tag: tag(0x0037, pt::UNICODE), size: n };
        assert!(rule_hit(&on_text(6), &[(tag(0x0037, pt::UNICODE), PropValue::Unicode("abc".into()))]));
        assert!(rule_hit(&on_text(0), &[]), "a missing string has the size 0");
        assert!(on_text(8).matches(&MapSource(&[(tag(0x0037, pt::UNICODE), PropValue::Unicode("abc".into()))])), "a table counts the terminator");
    }

    #[test]
    fn rules_date_range_compares_the_delivery_time() {
        let t = |op, v: u64| prop(op, tag(0x0E06, pt::SYSTIME), PropValue::SysTime(v));
        let r = Restriction::And(vec![t(RELOP_LT, 2000), t(RELOP_GT, 1000)]);
        let at = |v: u64| [(tag(0x0E06, pt::SYSTIME), PropValue::SysTime(v))];
        assert!(rule_hit(&r, &at(1500)) && !rule_hit(&r, &at(1000)) && !rule_hit(&r, &at(2000)) && !rule_hit(&r, &[]));
    }

    #[test]
    fn rules_content_flags_follow_get_compare_options() {
        let (sub, prefix, ic, nonspace, loose) = (1u32, 2u32, 1u32 << 16, 2u32 << 16, 4u32 << 16);
        let have = [(tag(0x0037, pt::UNICODE), PropValue::Unicode("Grüße Müller".into()))];
        let c = |flags, s: &str| Restriction::Content { fuzzy: flags, tag: tag(0x0037, pt::UNICODE), value: PropValue::Unicode(s.into()) };
        assert!(!rule_hit(&c(sub, "müller"), &have), "no flag: case-sensitive");
        assert!(rule_hit(&c(sub, "Müller"), &have));
        assert!(rule_hit(&c(sub | ic, "MÜLLER"), &have), "IgnoreCase");
        assert!(!rule_hit(&c(sub | ic, "muller"), &have), "IgnoreCase keeps the umlaut");
        assert!(rule_hit(&c(sub | nonspace, "MULLER"), &have), "IgnoreNonSpace folds case and marks (CompareOptions 27)");
        assert!(rule_hit(&c(prefix | loose, "gru"), &have), "Loose, prefix");
        assert!(!rule_hit(&c(prefix | loose, "mül"), &have));
        assert!(rule_hit(&c(0, "Grüße Müller"), &have), "full string");
        assert!(!rule_hit(&c(0, "Grüße"), &have));
        // A table keeps the lab's rule: IgnoreNonSpace alone does not fold an accent.
        assert!(!c(sub | nonspace, "MULLER").matches(&MapSource(&have)));
    }

    #[test]
    fn rules_header_body_subject_and_recipient_words_are_substring_ignore_case() {
        let have = [
            (tag(0x007D, pt::UNICODE), PropValue::Unicode("Received: from mx\r\nX-Spam: Yes".into())),
            (tag(0x1000, pt::UNICODE), PropValue::Unicode("Please find the Invoice attached".into())),
        ];
        let words = |id, s: &str| Restriction::Content { fuzzy: 1 | (1 << 16), tag: tag(id, pt::UNICODE), value: PropValue::Unicode(s.into()) };
        assert!(rule_hit(&words(0x007D, "x-spam: yes"), &have));
        assert!(rule_hit(&words(0x1000, "INVOICE"), &have));
        assert!(!rule_hit(&words(0x1000, "receipt"), &have));
        assert!(!rule_hit(&words(0x0037, "invoice"), &have), "no subject, no match");
    }

    #[test]
    fn rules_sender_search_key_falls_back_to_the_smtp_address_text() {
        let have = [
            (tag(0x0C1D, pt::BINARY), PropValue::Binary(b"EX:/O=ORG/CN=ANN\0".to_vec())),
            (tag(0x5D01, pt::UNICODE), PropValue::Unicode("Ann.Lee@Example.org".into())),
        ];
        let from = |s: &[u8]| Restriction::Content { fuzzy: 1, tag: tag(0x0C1D, pt::BINARY), value: PropValue::Binary(s.to_vec()) };
        assert!(rule_hit(&from(b"EX:/O=ORG"), &have));
        assert!(rule_hit(&from(b"ANN.LEE@EXAMPLE"), &have), "SenderSmtpAddress substring, ignore case");
        assert!(!rule_hit(&from(b"BOB"), &have));
        assert!(!from(b"ANN.LEE@EXAMPLE").matches(&MapSource(&have)), "only the rule evaluator falls back");
    }

    #[test]
    fn rules_multi_value_not_equal_needs_every_element_to_differ() {
        let cats = tag(0x8001, pt::MV | pt::UNICODE);
        let have = [(cats, PropValue::MvUnicode(vec!["Red".into(), "Blue".into()]))];
        let r = |op, v: &str| Restriction::Property { op, tag: cats, value: PropValue::Unicode(v.into()) };
        assert!(rule_hit(&r(RELOP_EQ, "BLUE"), &have), "assigned category, ignore case");
        assert!(!rule_hit(&r(RELOP_NE, "blue"), &have));
        assert!(rule_hit(&r(RELOP_NE, "green"), &have));
        assert!(!rule_hit(&r(RELOP_EQ, "green"), &[]), "no categories");
    }

    #[test]
    fn rules_count_passes_its_inner_restriction_and_bitmask_wants_a_long() {
        let inner = Restriction::Exist(tag(0x0037, pt::UNICODE));
        let count = Restriction::Count { count: 1, inner: Box::new(inner) };
        assert!(rule_hit(&count, &[(tag(0x0037, pt::UNICODE), PropValue::Unicode("x".into()))]) && !rule_hit(&count, &[]));
        assert!(count.matches(&MapSource(&[(tag(0x0037, pt::UNICODE), PropValue::Unicode("x".into()))])));
        let attach = Restriction::Bitmask { nez: true, tag: tag(0x0E07, pt::LONG), mask: 0x10 };
        assert!(rule_hit(&attach, &[(tag(0x0E07, pt::LONG), PropValue::I32(0x11))]));
        assert!(!rule_hit(&attach, &[(tag(0x0E07, pt::LONG), PropValue::Bool(true))]));
    }
}
