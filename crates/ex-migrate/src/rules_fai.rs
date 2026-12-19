//! Inbox rules that `GetInboxRules` cannot show (`IsNotSupported`), read from the rule messages themselves.
//!
//! Exchange keeps every rule as a message in the associated contents (FAI) of the Inbox: class `IPM.ExtendedRule.Message`
//! or `IPM.Rule.Version2.Message`, with `PidTagRuleMessageName/Provider/State/Level/Sequence/ProviderData` and the
//! condition and actions as binary properties (`PidTagExtendedRuleMessageCondition` 0x0E9A and `...Actions` 0x0E99 for
//! extended rules; 0x65F0 / 0x65EF for the others).
//!
//! The blobs of an extended rule (`IPM.ExtendedRule.Message`), as the lab's own `Junk E-mail Rule` message holds them
//! (Exchange SE 15.2.2562.57, read over EWS; fixtures in the tests):
//! - condition: `NamedPropertyInformation`, then the restriction in the MS-OXCDATA types but with 32-bit And/Or counts;
//! - actions: `NamedPropertyInformation`, a u32 version (1), a u32 action count, then per action a u32 length and the
//!   block (type u8, flavor u32, flags u32, data); the data of a move/copy is a u32-sized store entry id and a u32-sized
//!   folder entry id (no "in this store" flag), a tag action is a tagged property value;
//! - `NamedPropertyInformation`: u16 count; with no named property nothing follows, else the u16 property ids, a u32
//!   size and the entries (kind u8, GUID, u32 id or a u8 byte length and the UTF-16 name, NUL terminated).
//!
//! The store keeps these blobs opaque (`MapiMessage.deliverForbiddenProps`; the rules run in the native engine), so there
//! is no managed serializer to port: the layout is MS-OXORULE 2.2.4 as fixed by those lab bytes. What the lab did not show
//! (forward/delegate recipient widths, comment annotations) is read as the ROP form and refused when it does not fill the
//! block, never guessed. Non-extended rule messages (`IPM.Rule.Version2.Message`) keep the 16-bit ROP form.
//!
//! A rule is imported when every part decodes and every folder it names is found among the migrated folders; what exmail's
//! delivery cannot run is imported disabled (so Outlook and OWA still list it) and said so; a rule that has
//! client-side actions (`OP_DEFER_ACTION`) is kept as Outlook wrote it: Outlook runs those, the server only holds them.
//! The raw properties are exported next to `inbox-rules.json`.

use crate::{rules::SUPPLIED, source::ext_prop, xml::Node};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_rules::{
    props::{PropTag, PropValue, Style},
    restrict::{RELOP_MEMBER_OF_DL, Restriction},
    rule::{self, ActionData, RuleAction, op, state},
    wire::{Reader, WireError, Writer},
};
use ex_store::{NamedPropKey, RuleRow};
use std::collections::HashMap;

/// Most rule messages read from the Inbox, and the largest blob taken from one.
pub const MAX_MESSAGES: usize = 500;
pub const MAX_BLOB: usize = rule::MAX_BLOB;
const MAX_NAMED: usize = 1024;

/// The properties read from a rule message (`GetItem` extended properties).
pub const PROPS: &[(&str, &str)] = &[
    ("0x65e9", "Integer"),
    ("0x65ea", "Integer"),
    ("0x65eb", "String"),
    ("0x65ec", "String"),
    ("0x65ed", "Integer"),
    ("0x65ee", "Binary"),
    ("0x65ef", "Binary"),
    ("0x65f0", "Binary"),
    ("0x65f3", "Integer"),
    ("0x0e99", "Binary"),
    ("0x0e9a", "Binary"),
    // The junk e-mail rule's own properties (`PidTagJunkIncludeContacts`, `PidTagJunkThreshold`).
    ("0x6100", "Integer"),
    ("0x6101", "Integer"),
];

/// The class of a reply template message
/// and of the out-of-office template (`ReplyTemplate`, `OofReplyWorkItem`): associated messages of the Inbox that a
/// `OP_REPLY` / `OP_OOF_REPLY` action names by message entry id and by the template's `PidTagReplyTemplateId` (0x65C2).
pub const REPLY_TEMPLATE_CLASS: &str = "IPM.Note.Rules.ReplyTemplate.Microsoft";
pub const OOF_TEMPLATE_CLASS: &str = "IPM.Note.Rules.OofTemplate.Microsoft";
pub const MAX_TEMPLATES: usize = 500;
/// Largest template body taken (a template is a short message).
const MAX_TEMPLATE_BODY: usize = 1 << 20;

pub fn is_template_class(class: &str) -> bool {
    class.eq_ignore_ascii_case(REPLY_TEMPLATE_CLASS) || class.eq_ignore_ascii_case(OOF_TEMPLATE_CLASS)
}

/// A reply template message of the source Inbox.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplyTemplate {
    /// The source item id (what an EWS `ServerReplyWithMessage` names).
    pub src_id: String,
    pub class: String,
    pub subject: String,
    pub body: String,
    /// The SMTP addresses of the template's recipients (the reply goes to them besides the sender).
    pub to: Vec<String>,
    /// `PidTagReplyTemplateId`, the 16 bytes a rule action carries as its template GUID.
    pub guid: Option<uuid::Uuid>,
}

impl ReplyTemplate {
    pub fn from_item(n: &Node) -> Option<Self> {
        let class = n.text_of("ItemClass")?.to_owned();
        if !is_template_class(&class) {
            return None;
        }
        let src_id = n.c("ItemId").and_then(|i| i.attr("Id"))?.to_owned();
        let guid = ext_prop(n, "0x65c2").and_then(|v| B64.decode(v.trim().as_bytes()).ok()).and_then(|b| <[u8; 16]>::try_from(b.as_slice()).ok()).map(uuid::Uuid::from_bytes_le).filter(|g| !g.is_nil());
        let body = n.c("Body").map(|b| b.trimmed().to_owned()).filter(|b| b.len() <= MAX_TEMPLATE_BODY).unwrap_or_default();
        let to = n.c("ToRecipients").map(|r| r.all("Mailbox").filter_map(|m| m.text_of("EmailAddress")).map(|a| a.trim().to_owned()).filter(|a| a.contains('@')).collect()).unwrap_or_default();
        Some(Self { src_id, class, subject: n.text_of("Subject").unwrap_or_default().to_owned(), body, to, guid })
    }

    /// The template as the delivery reads it (`ReplyWorkItem`: the template's subject, recipients and body).
    pub fn mime(&self) -> Vec<u8> {
        let clean = |s: &str| s.replace(['\r', '\n'], " ");
        let subject = clean(&self.subject);
        let subject = if subject.is_ascii() { subject } else { format!("=?utf-8?B?{}?=", B64.encode(subject.as_bytes())) };
        let mut out = String::new();
        if !self.to.is_empty() {
            out.push_str(&format!("To: {}\r\n", self.to.iter().map(|a| clean(a)).collect::<Vec<_>>().join(", ")));
        }
        out.push_str(&format!("Subject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"));
        let enc = B64.encode(self.body.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
        for chunk in enc.as_bytes().chunks(76) {
            out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
            out.push_str("\r\n");
        }
        out.into_bytes()
    }
}

/// The templates written to the target Inbox: (Inbox folder row, template item row), by template GUID and by source item id.
#[derive(Debug, Clone, Default)]
pub struct Templates {
    pub by_guid: HashMap<uuid::Uuid, (i64, i64)>,
    pub by_src: HashMap<String, (i64, i64, Option<uuid::Uuid>)>,
}

/// A rule message as stored in the Inbox.
#[derive(Debug, Clone, Default)]
pub struct RuleMessage {
    pub class: String,
    pub name: String,
    pub provider: String,
    pub state: i32,
    pub user_flags: i32,
    pub level: i32,
    pub sequence: i32,
    pub provider_data: Option<Vec<u8>>,
    /// `PidTagExtendedRuleMessageCondition` / `...Actions`.
    pub ext_condition: Option<Vec<u8>>,
    pub ext_actions: Option<Vec<u8>>,
    /// `PidTagRuleMessageCondition` / `...Actions` (rule messages that are not extended).
    pub condition: Option<Vec<u8>>,
    pub actions: Option<Vec<u8>>,
    /// `PidTagJunkIncludeContacts` / `PidTagJunkThreshold` (the junk e-mail rule: contacts are trusted, spam filter level).
    pub junk_include_contacts: Option<i32>,
    pub junk_threshold: Option<i32>,
    /// The extended condition was there but larger than [`MAX_BLOB`], so it was not read.
    pub ext_condition_oversize: bool,
}

/// Name and provider of the junk e-mail rule.
pub const JUNK_RULE_NAME: &str = "Junk E-mail Rule";
pub const JUNK_RULE_PROVIDER: &str = "JunkEmailRule";

impl RuleMessage {
    /// The junk e-mail rule (`Data.Storage.JunkEmailRule`): an extended rule of that name and provider.
    pub fn is_junk_rule(&self) -> bool {
        self.name == JUNK_RULE_NAME || self.provider == JUNK_RULE_PROVIDER
    }

    /// The condition alone (the junk rule's lists are all in it; its actions are not needed).
    pub fn decode_condition(&self) -> Result<Restriction, String> {
        read_extended_condition(self.ext_condition.as_deref().ok_or("the rule message has no condition property")?)
    }

    pub fn is_extended(&self) -> bool {
        self.class.eq_ignore_ascii_case("IPM.ExtendedRule.Message")
    }

    /// Reads the item of a `GetItem` answer; `None` when it is not a rule message.
    pub fn from_item(n: &Node) -> Option<Self> {
        let class = n.text_of("ItemClass")?.to_owned();
        let lc = class.to_ascii_lowercase();
        if !(lc == "ipm.extendedrule.message" || lc == "ipm.rule.version2.message" || lc == "ipm.rule.message") {
            return None;
        }
        let int = |k: &str| ext_prop(n, k).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        let bin = |k: &str| ext_prop(n, k).and_then(blob);
        Some(Self {
            class,
            name: ext_prop(n, "0x65ec").unwrap_or_default().to_owned(),
            provider: ext_prop(n, "0x65eb").unwrap_or_default().to_owned(),
            state: int("0x65e9"),
            user_flags: int("0x65ea"),
            level: int("0x65ed"),
            sequence: int("0x65f3"),
            provider_data: bin("0x65ee"),
            ext_condition: ext_prop(n, "0x0e9a").and_then(|v| blob_up_to(v, MAX_CONDITION)),
            ext_actions: bin("0x0e99"),
            condition: bin("0x65f0"),
            actions: bin("0x65ef"),
            junk_include_contacts: ext_prop(n, "0x6100").and_then(|v| v.parse().ok()),
            junk_threshold: ext_prop(n, "0x6101").and_then(|v| v.parse().ok()),
            ext_condition_oversize: ext_prop(n, "0x0e9a").is_some_and(|v| !v.trim().is_empty() && blob_up_to(v, MAX_CONDITION).is_none()),
        })
    }

    /// For `inbox-rule-messages.json`: every property, the blobs in base64 (bounded), and what the decoder made of them.
    pub fn export(&self) -> serde_json::Value {
        let b = |v: &Option<Vec<u8>>| v.as_ref().map(|v| B64.encode(&v[..v.len().min(MAX_BLOB)]));
        serde_json::json!({
            "class": self.class, "name": self.name, "provider": self.provider, "state": self.state, "user_flags": self.user_flags,
            "level": self.level, "sequence": self.sequence, "provider_data": b(&self.provider_data),
            "extended_condition": b(&self.ext_condition), "extended_actions": b(&self.ext_actions),
            "condition": b(&self.condition), "actions": b(&self.actions),
            "decoded": match self.decode() { Ok(d) => format!("ok: {}", d.summary()), Err(e) => format!("not decoded: {e}") },
        })
    }

    pub fn decode(&self) -> Result<Decoded, String> {
        let (cond, acts) = if self.is_extended() || self.ext_condition.is_some() {
            (self.ext_condition.as_deref(), self.ext_actions.as_deref())
        } else {
            (self.condition.as_deref(), self.actions.as_deref())
        };
        let cond = cond.ok_or("the rule message has no condition property")?;
        let acts = acts.ok_or("the rule message has no actions property")?;
        if cond.len() > MAX_BLOB {
            return Err(format!("the condition is larger than {} KiB", MAX_BLOB / 1024));
        }
        // The layout follows the properties, not the class: a rule written through `New-InboxRule` is an
        // `IPM.Rule.Version2.Message` that holds its blobs in 0x0E9A/0x0E99 in the extended layout (lab, Exchange SE).
        decode(cond, acts, self.is_extended() || self.ext_condition.is_some())
    }
}

/// Largest extended rule condition the store accepts (`ExtendedRuleConditionConstraint`: `DefaultExtendedRuleSizeLimit`).
pub const MAX_CONDITION: usize = 522_240;

fn blob(b64: &str) -> Option<Vec<u8>> {
    blob_up_to(b64, MAX_BLOB)
}

fn blob_up_to(b64: &str, limit: usize) -> Option<Vec<u8>> {
    // 4/3 of the limit plus padding.
    if b64.len() > limit / 3 * 4 + 8 {
        return None;
    }
    B64.decode(b64.trim().as_bytes()).ok().filter(|v| !v.is_empty() && v.len() <= limit)
}

/// A decoded rule: the condition and actions in the form the rules table keeps them, with the named properties their
/// property ids stand for.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub named: Vec<(u16, NamedPropKey)>,
    pub condition: Restriction,
    pub actions: Vec<RuleAction>,
}

impl Decoded {
    pub fn summary(&self) -> String {
        let kinds: Vec<String> = self.actions.iter().map(|a| action_name(a.kind).to_owned()).collect();
        format!("{} named propert(ies), actions: {}", self.named.len(), kinds.join(", "))
    }

    pub fn client_only(&self) -> bool {
        self.actions.iter().any(|a| a.kind == op::DEFER)
    }
}

pub fn action_name(kind: u8) -> &'static str {
    match kind {
        op::MOVE => "move to folder",
        op::COPY => "copy to folder",
        op::REPLY => "reply with a template",
        op::OOF_REPLY => "out-of-office reply template",
        op::DEFER => "client-side action (OP_DEFER_ACTION)",
        op::BOUNCE => "reject the message",
        op::FORWARD => "forward",
        op::DELEGATE => "forward to a delegate",
        op::TAG => "set a property",
        op::DELETE => "delete",
        op::MARK_AS_READ => "mark as read",
        _ => "unknown action",
    }
}

fn utf16(b: &[u8]) -> Option<String> {
    if !b.len().is_multiple_of(2) {
        return None;
    }
    let (pairs, _) = b.as_chunks::<2>();
    String::from_utf16(&pairs.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()).ok()
}

type Named = Vec<(u16, NamedPropKey)>;

fn wire(what: &'static str) -> impl Fn(WireError) -> String {
    move |e| format!("{what}: {e}")
}

/// `NamedPropertyInformation`: the count of named properties (u16). With none, nothing follows (seen on the lab's junk rule
/// condition); else the property ids, the size of the entries (u32) and per property the kind (0 numeric, 1 string), the
/// property set GUID and the id or the name (byte length u8, UTF-16 with its NUL). `empty_has_size`: the layout where a
/// zero count is still followed by a zero size (tried for the actions only, which the lab showed with one property).
fn read_named(r: &mut Reader<'_>, empty_has_size: bool) -> Result<Named, String> {
    let e = wire("named property header");
    let n = r.u16().map_err(&e)? as usize;
    if n == 0 {
        if empty_has_size && r.u32().map_err(&e)? != 0 {
            return Err("named property header: entries without properties".into());
        }
        return Ok(Vec::new());
    }
    if n > MAX_NAMED {
        return Err("named property header: too many properties".into());
    }
    r.check_count(n, 2).map_err(&e)?;
    let ids: Vec<u16> = (0..n).map(|_| r.u16()).collect::<Result<_, _>>().map_err(&e)?;
    let size = r.u32().map_err(&e)? as usize;
    let mut s = r.sub(size).map_err(&e)?;
    let mut out = Vec::with_capacity(n);
    for id in ids {
        let kind = s.u8().map_err(&e)?;
        let guid = s.guid().map_err(&e)?;
        let key = match kind {
            0 => NamedPropKey::Lid { guid, lid: s.u32().map_err(&e)? },
            1 => {
                let len = s.u8().map_err(&e)? as usize;
                let mut name = utf16(s.bytes(len).map_err(&e)?).ok_or("named property header: bad name")?;
                // The name is stored with its terminating NUL.
                if name.ends_with('\0') {
                    name.pop();
                }
                NamedPropKey::Name { guid, name }
            }
            k => return Err(format!("named property header: unknown kind {k}")),
        };
        out.push((id, key));
    }
    if !s.is_empty() {
        return Err("named property header: trailing bytes".into());
    }
    Ok(out)
}

/// The inverse of [`read_named`] (the way the lab's store wrote them), for fixtures.
fn write_named(w: &mut Writer, names: &[(u16, NamedPropKey)]) {
    w.u16(names.len() as u16);
    if names.is_empty() {
        return;
    }
    for (id, _) in names {
        w.u16(*id);
    }
    let mut s = Writer::new();
    for (_, k) in names {
        match k {
            NamedPropKey::Lid { guid, lid } => {
                s.u8(0).guid(guid).u32(*lid);
            }
            NamedPropKey::Name { guid, name } => {
                let u: Vec<u8> = name.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
                s.u8(1).guid(guid).u8(u.len().min(254) as u8).bytes(&u[..u.len().min(254)]);
            }
        }
    }
    w.u32(s.len() as u32).bytes(s.as_slice());
}

const MAX_DEPTH: usize = ex_rules::restrict::MAX_DEPTH;
/// Children of one And/Or read (a junk rule's contacts list can be long; the blob size bounds it as well).
const MAX_CHILDREN: usize = 70_000;

/// A property value inside an extended rule blob: like the ROP form, but the byte counts of binary values are 32 bits
/// (seen in production Outlook rules: the one-off entry id of a sender in a Comment restriction and the search key in
/// a Property restriction both carry a u32 size).
fn read_value_ext(r: &mut Reader<'_>, ptype: u16) -> Result<PropValue, WireError> {
    use ex_rules::props::pt;
    let bin = |r: &mut Reader<'_>| -> Result<Vec<u8>, WireError> {
        let n = r.u32()? as usize;
        Ok(r.bytes(n)?.to_vec())
    };
    match ptype {
        pt::BINARY => Ok(PropValue::Binary(bin(r)?)),
        t if t == pt::MV | pt::BINARY => {
            let n = r.u32()? as usize;
            if n > MAX_CHILDREN {
                return Err(WireError::Invalid("too many multi-value entries"));
            }
            r.check_count(n, 4)?;
            Ok(PropValue::MvBinary((0..n).map(|_| bin(r)).collect::<Result<_, _>>()?))
        }
        t => PropValue::read(r, t, Style::Rop),
    }
}

fn read_tagged_ext(r: &mut Reader<'_>) -> Result<(PropTag, PropValue), WireError> {
    let tag = PropTag(r.u32()?);
    let v = read_value_ext(r, tag.ptype())?;
    Ok((tag, v))
}

fn write_value_ext(w: &mut Writer, v: &PropValue) {
    match v {
        PropValue::Binary(b) => {
            w.u32(b.len() as u32).bytes(b);
        }
        PropValue::MvBinary(l) => {
            w.u32(l.len() as u32);
            for b in l {
                w.u32(b.len() as u32).bytes(b);
            }
        }
        v => v.write(w, Style::Rop),
    }
}

/// A restriction of an extended rule: the MS-OXCDATA types, but the And/Or counts are 32 bits.
fn read_restriction(r: &mut Reader<'_>, depth: usize) -> Result<Restriction, String> {
    let e = wire("restriction");
    if depth > MAX_DEPTH {
        return Err("restriction: nested too deeply".into());
    }
    let tagged = |r: &mut Reader<'_>| read_tagged_ext(r).map_err(wire("restriction"));
    Ok(match r.u8().map_err(&e)? {
        kind @ (0 | 1) => {
            let n = r.u32().map_err(&e)? as usize;
            if n > MAX_CHILDREN {
                return Err("restriction: too many children".into());
            }
            // Every child needs at least its type byte.
            r.check_count(n, 1).map_err(&e)?;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(read_restriction(r, depth + 1)?);
            }
            if kind == 0 { Restriction::And(v) } else { Restriction::Or(v) }
        }
        2 => Restriction::Not(Box::new(read_restriction(r, depth + 1)?)),
        3 => {
            let fuzzy = r.u32().map_err(&e)?;
            let tag = PropTag(r.u32().map_err(&e)?);
            Restriction::Content { fuzzy, tag, value: tagged(r)?.1 }
        }
        4 => {
            let op = r.u8().map_err(&e)?;
            let tag = PropTag(r.u32().map_err(&e)?);
            Restriction::Property { op, tag, value: tagged(r)?.1 }
        }
        5 => Restriction::CompareProps { op: r.u8().map_err(&e)?, a: PropTag(r.u32().map_err(&e)?), b: PropTag(r.u32().map_err(&e)?) },
        6 => Restriction::Bitmask { nez: r.u8().map_err(&e)? != 0, tag: PropTag(r.u32().map_err(&e)?), mask: r.u32().map_err(&e)? },
        7 => Restriction::Size { op: r.u8().map_err(&e)?, tag: PropTag(r.u32().map_err(&e)?), size: r.u32().map_err(&e)? },
        8 => Restriction::Exist(PropTag(r.u32().map_err(&e)?)),
        9 => {
            let object = r.u32().map_err(&e)?;
            Restriction::Sub { object, inner: Box::new(read_restriction(r, depth + 1)?) }
        }
        0x0A => {
            // Annotation properties (dropped), then the annotated restriction if there is one.
            let n = r.u8().map_err(&e)? as usize;
            for _ in 0..n {
                tagged(r)?;
            }
            let inner = if r.u8().map_err(&e)? != 0 { Some(Box::new(read_restriction(r, depth + 1)?)) } else { None };
            Restriction::Comment { inner }
        }
        0x0B => {
            let count = r.u32().map_err(&e)?;
            Restriction::Count { count, inner: Box::new(read_restriction(r, depth + 1)?) }
        }
        other => return Err(format!("restriction: unknown type {other:#x}")),
    })
}

/// The inverse of [`read_restriction`] (comments are written without annotations), for fixtures.
fn write_restriction(w: &mut Writer, r: &Restriction) {
    let tagged = |w: &mut Writer, tag: PropTag, v: &PropValue| {
        w.u32(if tag.ptype() & ex_rules::props::pt::MV != 0 { tag.with_type(v.ptype()).0 } else { tag.0 });
        write_value_ext(w, v);
    };
    match r {
        Restriction::And(v) | Restriction::Or(v) => {
            w.u8(u8::from(matches!(r, Restriction::Or(_)))).u32(v.len() as u32);
            v.iter().for_each(|c| write_restriction(w, c));
        }
        Restriction::Not(c) => {
            w.u8(2);
            write_restriction(w, c);
        }
        Restriction::Content { fuzzy, tag, value } => {
            w.u8(3).u32(*fuzzy).u32(tag.0);
            tagged(w, *tag, value);
        }
        Restriction::Property { op, tag, value } => {
            w.u8(4).u8(*op).u32(tag.0);
            tagged(w, *tag, value);
        }
        Restriction::CompareProps { op, a, b } => {
            w.u8(5).u8(*op).u32(a.0).u32(b.0);
        }
        Restriction::Bitmask { nez, tag, mask } => {
            w.u8(6).u8(u8::from(*nez)).u32(tag.0).u32(*mask);
        }
        Restriction::Size { op, tag, size } => {
            w.u8(7).u8(*op).u32(tag.0).u32(*size);
        }
        Restriction::Exist(t) => {
            w.u8(8).u32(t.0);
        }
        Restriction::Sub { object, inner } => {
            w.u8(9).u32(*object);
            write_restriction(w, inner);
        }
        Restriction::Comment { inner } => {
            w.u8(0x0A).u8(0);
            match inner {
                Some(i) => {
                    w.u8(1);
                    write_restriction(w, i);
                }
                None => {
                    w.u8(0);
                }
            }
        }
        Restriction::Count { count, inner } => {
            w.u8(0x0B).u32(*count);
            write_restriction(w, inner);
        }
        Restriction::Unsupported(_) => {
            w.u8(1).u32(0);
        }
    }
}

/// The condition of an extended rule message (`PidTagExtendedRuleMessageCondition`) with the named properties its property
/// ids stand for. Anything cut short or with something left over is refused.
pub fn read_extended_condition_named(b: &[u8]) -> Result<(Named, Restriction), String> {
    let mut r = Reader::new(b);
    let named = read_named(&mut r, false)?;
    let res = read_restriction(&mut r, 0)?;
    if !r.is_empty() {
        return Err("condition: trailing bytes".into());
    }
    Ok((named, res))
}

/// [`read_extended_condition_named`] without the names (the junk e-mail rule's lists use well-known properties only).
pub fn read_extended_condition(b: &[u8]) -> Result<Restriction, String> {
    read_extended_condition_named(b).map(|(_, r)| r)
}

/// Writes the blob [`read_extended_condition_named`] reads (for fixtures and tests).
pub fn encode_extended_condition(named: &[(u16, NamedPropKey)], r: &Restriction) -> Vec<u8> {
    let mut w = Writer::new();
    write_named(&mut w, named);
    write_restriction(&mut w, r);
    w.into_vec()
}

/// One action block of an extended rule (without its u32 length).
fn read_action(b: &[u8]) -> Result<RuleAction, String> {
    let e = wire("action");
    let mut r = Reader::new(b);
    let kind = r.u8().map_err(&e)?;
    if matches!(kind, op::MOVE | op::COPY) {
        let (flavor, flags) = (r.u32().map_err(&e)?, r.u32().map_err(&e)?);
        // u32-sized store and folder entry ids; no "in this store" flag (`ScrubMoveCopyActions`: always this mailbox).
        let sl = r.u32().map_err(&e)? as usize;
        let store_eid = r.bytes(sl).map_err(&e)?.to_vec();
        let fl = r.u32().map_err(&e)? as usize;
        let folder = r.bytes(fl).map_err(&e)?.to_vec();
        if !r.is_empty() {
            return Err("action: trailing bytes".into());
        }
        return Ok(RuleAction { kind, flavor, flags, data: ActionData::Folder { in_store: true, store_eid, folder } });
    }
    // Every other action has the fields of the ROP form (the lab showed tag; the rest is read as such and must fill the block).
    let len = u16::try_from(b.len()).map_err(|_| "action: block too large".to_owned())?;
    let mut classic = Writer::new();
    classic.u16(1).u16(len).bytes(b);
    let mut list = rule::parse_actions(classic.as_slice()).map_err(&e)?;
    match (list.pop(), list.is_empty()) {
        (Some(a), true) => Ok(a),
        _ => Err("action: not one action".into()),
    }
}

fn read_actions_with(b: &[u8], empty_has_size: bool) -> Result<(Named, Vec<RuleAction>), String> {
    let e = wire("actions");
    let mut r = Reader::new(b);
    let named = read_named(&mut r, empty_has_size)?;
    let version = r.u32().map_err(&e)?;
    if version != 1 {
        return Err(format!("actions: unknown version {version:#x}"));
    }
    let n = r.u32().map_err(&e)? as usize;
    if n > rule::MAX_ACTIONS {
        return Err("actions: too many actions".into());
    }
    // Every block has its length and the type, flavor and flags.
    r.check_count(n, 13).map_err(&e)?;
    let mut list = Vec::with_capacity(n);
    for _ in 0..n {
        let len = r.u32().map_err(&e)? as usize;
        list.push(read_action(r.bytes(len).map_err(&e)?)?);
    }
    if !r.is_empty() {
        return Err("actions: trailing bytes".into());
    }
    Ok((named, list))
}

/// The actions of an extended rule message (`PidTagExtendedRuleMessageActions`) with their named properties.
pub fn read_extended_actions(b: &[u8]) -> Result<(Named, Vec<RuleAction>), String> {
    match read_actions_with(b, false) {
        Ok(v) => Ok(v),
        // An empty property list written with its (zero) size: not seen, accepted when the rest fits exactly.
        Err(first) => read_actions_with(b, true).map_err(|_| first),
    }
}

/// Writes the blob [`read_extended_actions`] reads (for fixtures and tests).
pub fn encode_extended_actions(named: &[(u16, NamedPropKey)], list: &[RuleAction]) -> Vec<u8> {
    let mut w = Writer::new();
    write_named(&mut w, named);
    w.u32(1).u32(list.len() as u32);
    for a in list {
        let body = match &a.data {
            ActionData::Folder { store_eid, folder, .. } => {
                let mut b = Writer::new();
                b.u8(a.kind).u32(a.flavor).u32(a.flags).u32(store_eid.len() as u32).bytes(store_eid).u32(folder.len() as u32).bytes(folder);
                b.into_vec()
            }
            _ => {
                let mut b = Writer::new();
                rule::write_action(&mut b, a);
                b.as_slice()[2..].to_vec()
            }
        };
        w.u32(body.len() as u32).bytes(&body);
    }
    w.into_vec()
}

/// The size of a classic `RuleActions` value at the start of `b`.
fn actions_extent(b: &[u8]) -> Option<usize> {
    let mut r = Reader::new(b);
    let n = r.u16().ok()? as usize;
    if n > rule::MAX_ACTIONS {
        return None;
    }
    for _ in 0..n {
        let len = r.u16().ok()? as usize;
        r.skip(len).ok()?;
    }
    Some(r.pos())
}

/// Decodes the two blobs of a rule message: extended rules have the named property header and 32-bit counts; the others
/// (`IPM.Rule.Version2.Message`) are the plain ROP forms. The result must use every byte.
pub fn decode(condition: &[u8], actions: &[u8], extended: bool) -> Result<Decoded, String> {
    if extended {
        let (cn, cond) = read_extended_condition_named(condition)?;
        let (an, acts) = read_extended_actions(actions)?;
        let mut named = cn;
        for (id, k) in an {
            match named.iter().find(|(i, _)| *i == id) {
                None => named.push((id, k)),
                Some((_, have)) if *have != k => return Err(format!("property {id:04X} has two different names in the rule")),
                Some(_) => {}
            }
        }
        return Ok(Decoded { named, condition: cond, actions: acts });
    }
    let mut r = Reader::new(condition);
    let cond = Restriction::read(&mut r).map_err(|e| format!("restriction: {e}"))?;
    if !r.is_empty() {
        return Err("restriction: trailing bytes".into());
    }
    if actions_extent(actions) != Some(actions.len()) {
        return Err("actions: the action list does not fill the property".into());
    }
    let acts = rule::parse_actions(actions).map_err(|e| format!("actions: {e}"))?;
    Ok(Decoded { named: Vec::new(), condition: cond, actions: acts })
}

// ------------------------------------------------------------------ mapping to the target

/// What the mapping needs from the target mailbox.
pub struct FaiEnv<'a> {
    /// Source folders: the bytes of the EWS folder id and the target row.
    pub folders: &'a [(Vec<u8>, i64)],
    /// Named property -> id in the target mailbox.
    pub named: &'a HashMap<NamedPropKey, u16>,
    /// The id of the `Keywords` property in the target mailbox, once resolved.
    pub keywords: Option<u16>,
    /// A dry run has no target: folders and named properties resolve to nothing in particular.
    pub dry: bool,
    /// The SMTP address of the legacy DNs (lower case) the source address book resolved: an `EX:<DN>` search key in a
    /// sender or recipient condition becomes the `SMTP:` key of that address.
    pub addresses: &'a HashMap<String, String>,
    /// The target's distribution lists the source's lists (legacy DN, lower case) resolved to: the entry id of the target's
    /// list. A "sender is a member of" condition names the source's list by entry id; it is rewritten to this one.
    pub groups: &'a HashMap<String, Vec<u8>>,
    /// The reply templates written to the target Inbox, by template GUID.
    pub templates: &'a Templates,
}

impl FaiEnv<'_> {
    /// Whether the delivery can evaluate a membership test against this (already translated) list entry id. A dry run has
    /// no target lists: a list the source's address book resolved counts.
    fn knows_group(&self, entry_id: &[u8]) -> bool {
        self.groups.values().any(|g| g == entry_id) || self.dry && ex_rules::ids::entry_id_legacy_dn(entry_id).is_some_and(|dn| self.addresses.contains_key(&dn.to_ascii_lowercase()))
    }
}

/// The sender / recipient search keys (`PidTagSenderSearchKey`, `PidTagSentRepresentingSearchKey`, `PidTagSearchKey`).
fn is_address_key(t: PropTag) -> bool {
    matches!(t.id(), 0x0C1D | 0x003B | 0x300B)
}

/// The legacy DN inside an `EX:<DN>` search key value.
fn ex_key_dn(v: &PropValue) -> Option<String> {
    let PropValue::Binary(b) = v else { return None };
    let b = b.strip_suffix(&[0]).unwrap_or(b);
    let t = std::str::from_utf8(b).ok()?;
    t.get(..3).filter(|p| p.eq_ignore_ascii_case("EX:")).map(|_| t[3..].to_owned())
}

/// The legacy DNs the address search key conditions of a rule name (to be resolved in the source address book).
pub fn search_key_dns(d: &Decoded) -> Vec<String> {
    fn walk(r: &Restriction, out: &mut Vec<String>) {
        match r {
            Restriction::And(v) | Restriction::Or(v) => v.iter().for_each(|c| walk(c, out)),
            Restriction::Not(c) | Restriction::Count { inner: c, .. } | Restriction::Sub { inner: c, .. } => walk(c, out),
            Restriction::Comment { inner: Some(c) } => walk(c, out),
            Restriction::Property { op: RELOP_MEMBER_OF_DL, value: PropValue::Binary(b), .. } => out.extend(ex_rules::ids::entry_id_legacy_dn(b)),
            Restriction::Property { tag, value, .. } if is_address_key(*tag) => out.extend(ex_key_dn(value)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(&d.condition, &mut out);
    // Forward and redirect recipients Outlook wrote as address book entries (no SMTP address in the row).
    for a in &d.actions {
        if let (op::FORWARD | op::DELEGATE, ActionData::Recipients(rows)) = (a.kind, &a.data) {
            out.extend(rows.iter().filter(|r| row_smtp(r).is_none()).filter_map(|r| row_dn(r)));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The named properties a decoded rule needs the target to know.
pub fn named_keys(d: &Decoded) -> Vec<NamedPropKey> {
    d.named.iter().map(|(_, k)| k.clone()).collect()
}

/// The named properties the delivery agent supplies and evaluates (ex-smtp `inbox_rules` `NamedProp`): the categories
/// (`Keywords`, `PS_PUBLIC_STRINGS`), the follow-up flag text, and the signed / read-receipt flags.
fn keywords_key() -> NamedPropKey {
    const PS_PUBLIC_STRINGS: uuid::Uuid = uuid::Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046);
    NamedPropKey::Name { guid: PS_PUBLIC_STRINGS, name: "Keywords".into() }
}

/// The ids (as they are after [`map_tag`]) the target gives the named properties the delivery supplies. A dry run keeps
/// the source's ids.
fn delivery_named_ids(env: &FaiEnv, d: Option<&Decoded>) -> Vec<u16> {
    let mut keys = vec![keywords_key()];
    keys.extend(crate::rules::named_keys());
    let mut ids: Vec<u16> = keys.iter().filter_map(|k| env.named.get(k).copied()).chain(env.keywords).collect();
    if let (true, Some(d)) = (env.dry, d) {
        ids.extend(d.named.iter().filter(|(_, k)| keys.contains(k)).map(|(i, _)| *i));
    }
    ids
}

/// The ids the delivery's tag action treats as categories (`TagWorkItem`: the `Keywords` property).
fn keywords_ids(env: &FaiEnv, d: &Decoded) -> Vec<u16> {
    let key = keywords_key();
    let mut ids: Vec<u16> = env.named.get(&key).copied().into_iter().chain(env.keywords).collect();
    if env.dry {
        ids.extend(d.named.iter().filter(|(_, k)| *k == key).map(|(i, _)| *i));
    }
    ids
}

fn row_str(row: &[(PropTag, PropValue)], id: u16) -> Option<String> {
    row.iter().find_map(|(t, v)| match v {
        PropValue::Unicode(s) if t.id() == id => Some(s.clone()),
        PropValue::Str8(b) if t.id() == id => Some(String::from_utf8_lossy(b).trim_end_matches('\0').to_owned()),
        _ => None,
    })
}

/// The SMTP address the delivery's forward takes from a recipient row (ex-smtp `recipient_addresses`: PR_SMTP_ADDRESS,
/// PR_EMAIL_ADDRESS, then 0x6001, each only when it holds an `@`).
fn row_smtp(row: &[(PropTag, PropValue)]) -> Option<String> {
    [0x39FEu16, 0x3003, 0x6001].iter().find_map(|id| row.iter().find_map(|(t, v)| match v {
        PropValue::Unicode(s) if t.id() == *id && s.contains('@') => Some(s.clone()),
        PropValue::Str8(b) if t.id() == *id && b.contains(&b'@') => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }))
}

/// The legacy DN of an address book recipient row: its `EX` address, entry id or `EX:` search key.
fn row_dn(row: &[(PropTag, PropValue)]) -> Option<String> {
    let addr = row_str(row, 0x3003).filter(|a| a.starts_with('/'));
    let eid = row.iter().find_map(|(t, v)| match v {
        PropValue::Binary(b) if t.id() == 0x0FFF => ex_rules::ids::entry_id_legacy_dn(b),
        _ => None,
    });
    let key = row.iter().find_map(|(t, v)| if t.id() == 0x300B { ex_key_dn(v) } else { None });
    addr.or(eid).or(key)
}

/// The recipients of a forward or redirect with the SMTP address the delivery sends to: a row that names an address book
/// entry gets the address its legacy DN resolved to; `Err` names the recipient that stays unresolved.
fn resolve_recipients(rows: &[Vec<(PropTag, PropValue)>], env: &FaiEnv) -> (Vec<Vec<(PropTag, PropValue)>>, Vec<String>) {
    let mut out = Vec::with_capacity(rows.len());
    let mut unresolved = Vec::new();
    for row in rows {
        let mut row = row.clone();
        if row_smtp(&row).is_none() {
            match row_dn(&row).and_then(|dn| env.addresses.get(&dn.to_ascii_lowercase()).cloned()) {
                Some(smtp) => row.push((PropTag::new(0x39FE, ex_rules::props::pt::UNICODE), PropValue::Unicode(smtp))),
                None => unresolved.push(row_str(&row, 0x3001).or_else(|| row_dn(&row)).unwrap_or_else(|| "a recipient".into())),
            }
        }
        out.push(row);
    }
    (out, unresolved)
}

fn map_tag(t: PropTag, d: &Decoded, env: &FaiEnv) -> Result<PropTag, String> {
    if t.id() < 0x8000 {
        return Ok(t);
    }
    let key = d.named.iter().find(|(i, _)| *i == t.id()).map(|(_, k)| k).ok_or_else(|| format!("property {:04X} has no name in the rule", t.id()))?;
    match env.named.get(key) {
        Some(id) => Ok(PropTag::new(*id, t.ptype())),
        None if env.dry => Ok(t),
        None => Err(format!("the target cannot name the property {key:?}")),
    }
}

fn map_restriction(r: &Restriction, d: &Decoded, env: &FaiEnv) -> Result<Restriction, String> {
    let m = |t: PropTag| map_tag(t, d, env);
    Ok(match r {
        Restriction::And(v) => Restriction::And(v.iter().map(|c| map_restriction(c, d, env)).collect::<Result<_, _>>()?),
        Restriction::Or(v) => Restriction::Or(v.iter().map(|c| map_restriction(c, d, env)).collect::<Result<_, _>>()?),
        Restriction::Not(c) => Restriction::Not(Box::new(map_restriction(c, d, env)?)),
        Restriction::Content { fuzzy, tag, value } => Restriction::Content { fuzzy: *fuzzy, tag: m(*tag)?, value: value.clone() },
        Restriction::Property { op, tag, value } => {
            // Exchange stamps `EX:<legacyExchangeDN>` search keys for internal senders and recipients; exmail's delivery
            // compares the sender's address with the rule's (`CompareAddresses`), so the address the DN belongs to does.
            let value = match ex_key_dn(value).and_then(|dn| env.addresses.get(&dn.to_ascii_lowercase())) {
                Some(smtp) if is_address_key(*tag) => PropValue::Binary(format!("SMTP:{}\0", smtp.to_ascii_uppercase()).into_bytes()),
                _ => value.clone(),
            };
            // "Sender is a member of the list": the source's list entry id becomes the target list's.
            let value = match (op, &value) {
                (&RELOP_MEMBER_OF_DL, PropValue::Binary(b)) => ex_rules::ids::entry_id_legacy_dn(b).and_then(|dn| env.groups.get(&dn.to_ascii_lowercase())).map_or(value.clone(), |g| PropValue::Binary(g.clone())),
                _ => value,
            };
            Restriction::Property { op: *op, tag: m(*tag)?, value }
        }
        Restriction::CompareProps { op, a, b } => Restriction::CompareProps { op: *op, a: m(*a)?, b: m(*b)? },
        Restriction::Bitmask { nez, tag, mask } => Restriction::Bitmask { nez: *nez, tag: m(*tag)?, mask: *mask },
        Restriction::Size { op, tag, size } => Restriction::Size { op: *op, tag: m(*tag)?, size: *size },
        Restriction::Exist(t) => Restriction::Exist(m(*t)?),
        Restriction::Sub { object, inner } => Restriction::Sub { object: *object, inner: Box::new(map_restriction(inner, d, env)?) },
        Restriction::Comment { inner } => Restriction::Comment { inner: inner.as_ref().map(|c| map_restriction(c, d, env).map(Box::new)).transpose()? },
        Restriction::Count { count, inner } => Restriction::Count { count: *count, inner: Box::new(map_restriction(inner, d, env)?) },
        Restriction::Unsupported(k) => return Err(format!("restriction type {k:#x}")),
    })
}

/// Whether the delivery agent supplies every property the restriction looks at (a property it does not supply is
/// "absent", which makes `NOT` conditions true: such a rule would fire on every message).
#[cfg(test)]
fn evaluable(r: &Restriction, sub: u32, env: &FaiEnv) -> Result<(), String> {
    evaluable_with(r, sub, env, &delivery_named_ids(env, None))
}

/// [`evaluable`] with the ids of the named properties the delivery supplies (a condition on one of those is evaluated).
fn evaluable_with(r: &Restriction, sub: u32, env: &FaiEnv, named_ok: &[u16]) -> Result<(), String> {
    let evaluable = |r: &Restriction, sub: u32, env: &FaiEnv| evaluable_with(r, sub, env, named_ok);
    let known_with = |t: PropTag, smtp_key: bool| -> Result<(), String> {
        // Address-book senders/recipients carry `EX:/O=...` search keys, the delivery supplies `SMTP:` ones: such a test never
        // matches and, under a NOT, always does. Not run until translated. A comparison with an `SMTP:` key (what Outlook
        // writes for an Internet address) is the delivery's own form and runs.
        if !smtp_key && matches!(t.id(), 0x0C1D | 0x003B | 0x300B) {
            return Err(format!("the condition tests the address search key {:04X}, which the delivery agent fills with the sender's SMTP address, and the address book entry the condition names could not be resolved to one", t.id()));
        }
        let ok = match sub {
            0x0E12 => matches!(t.id(), 0x3001 | 0x39FE | 0x3003 | 0x3002 | 0x300B | 0x0C15),
            0x0E13 => matches!(t.id(), 0x3707 | 0x3001 | 0x0E20),
            0 => SUPPLIED.contains(&t.id()) || (t.id() >= 0x8000 && named_ok.contains(&t.id())),
            _ => false,
        };
        if ok { Ok(()) } else { Err(format!("the condition looks at the property {:04X}, which the delivery agent does not evaluate", t.id())) }
    };
    let known = |t: PropTag| known_with(t, false);
    match r {
        Restriction::And(v) | Restriction::Or(v) => v.iter().try_for_each(|c| evaluable(c, sub, env)),
        Restriction::Not(c) | Restriction::Count { inner: c, .. } => evaluable(c, sub, env),
        Restriction::Comment { inner } => inner.as_ref().map_or(Ok(()), |c| evaluable(c, sub, env)),
        // The delivery supplies the entry ids of an internal sender (and of the recipients) and walks the target's lists
        // (`RuleUtil.IsMemberOf`); a list it cannot find on the target would never match.
        Restriction::Property { op: RELOP_MEMBER_OF_DL, tag, value: PropValue::Binary(b) } => {
            let supplied = match sub {
                0 => matches!(tag.id(), 0x0C19 | 0x0041),
                0x0E12 => tag.id() == 0x0FFF,
                _ => false,
            };
            if !supplied {
                Err(format!("the condition tests membership of the entry id {:04X}, which the delivery agent does not evaluate", tag.id()))
            } else if ex_rules::ids::entry_id_legacy_dn(b).is_none() {
                Err("the distribution list the condition names is not an address book entry".into())
            } else if !env.knows_group(b) {
                Err(format!("the distribution list the condition names ({}) is not a distribution list of this server", ex_rules::ids::entry_id_legacy_dn(b).unwrap_or_default()))
            } else {
                Ok(())
            }
        }
        Restriction::Property { op: RELOP_MEMBER_OF_DL, .. } => Err("the condition tests membership of a value that is not an entry id".into()),
        Restriction::Property { tag, value: PropValue::Binary(b), .. } if b.starts_with(b"SMTP:") => known_with(*tag, true),
        Restriction::Content { tag, .. } | Restriction::Property { tag, .. } | Restriction::Bitmask { tag, .. } | Restriction::Size { tag, .. } | Restriction::Exist(tag) => known(*tag),
        Restriction::CompareProps { a, b, .. } => known(*a).and_then(|_| known(*b)),
        Restriction::Sub { object, inner } => {
            // The wire carries the property tag (0x0E12000D, 0x0E13000D); the evaluator takes either form.
            let id = if *object > 0xFFFF { *object >> 16 } else { *object };
            if sub != 0 || !matches!(id, 0x0E12 | 0x0E13) {
                return Err(format!("the condition looks into the sub-object {object:#x}"));
            }
            evaluable(inner, id, env)
        }
        Restriction::Unsupported(k) => Err(format!("the condition has a restriction of type {k:#x}")),
    }
}

/// The 6-byte global counter windows a folder id of a rule action can have in the EWS id of the folder.
fn counters(folder: &[u8]) -> Vec<[u8; 6]> {
    let mut out: Vec<[u8; 6]> = Vec::new();
    let mut add = |b: &[u8]| {
        if let Ok(a) = <[u8; 6]>::try_from(b) {
            out.push(a);
            let mut r = a;
            r.reverse();
            out.push(r);
        }
    };
    match folder.len() {
        // ServerEID: type byte 1, the 8-byte folder id (replica id and global counter), message id, instance.
        21 => {
            add(&folder[1..7]);
            add(&folder[3..9]);
        }
        // A folder entry id: flags, provider uid, folder type, database guid, global counter, padding.
        46 => add(&folder[38..44]),
        _ => {}
    }
    out
}

fn find_folder(folder: &[u8], env: &FaiEnv) -> Result<i64, String> {
    let cands = counters(folder);
    if cands.is_empty() {
        return Err(format!("a folder identifier of {} bytes that is neither a server nor an entry id", folder.len()));
    }
    // Only where the source ids differ from each other (a low counter is mostly zeros, which every id has somewhere).
    let varies = |o: usize| env.folders.iter().filter_map(|(id, _)| id.get(o..o + 6)).collect::<std::collections::HashSet<_>>().len() > 1;
    let hit = |id: &[u8], c: &[u8; 6]| id.windows(6).enumerate().any(|(o, w)| w == c && varies(o));
    let mut found: Vec<i64> = env.folders.iter().filter(|(id, _)| cands.iter().any(|c| hit(id, c))).map(|(_, row)| *row).collect();
    found.sort_unstable();
    found.dedup();
    match found.as_slice() {
        [one] => Ok(*one),
        [] => Err("a folder that is not among the migrated folders (or that this tool cannot tell from its identifier)".into()),
        _ => Err("a folder identifier that fits several folders".into()),
    }
}

/// The outcome of mapping one rule message.
pub struct Mapped {
    pub row: RuleRow,
    /// Said in the summary: what was kept for Outlook, or why the rule is disabled.
    pub note: Option<String>,
}

/// Builds the stored rule from a rule message. `Err`: the reason the rule is not imported at all.
pub fn map_message(m: &RuleMessage, env: &FaiEnv) -> Result<Mapped, String> {
    if m.name.is_empty() {
        return Err("the rule message has no name".into());
    }
    let d = m.decode()?;
    let mut parts: Vec<String> = Vec::new();
    // Condition: named properties of the source become the target's.
    let cond = map_restriction(&d.condition, &d, env)?;
    if let Err(e) = evaluable_with(&cond, 0, env, &delivery_named_ids(env, Some(&d))) {
        parts.push(e);
    }
    // The rule table holds the ROP form (16-bit counts, no annotations): it must read back as what was decoded.
    let condition = cond.to_bytes();
    let mut back = Reader::new(&condition);
    if Restriction::read(&mut back).as_ref() != Ok(&cond) || !back.is_empty() {
        return Err("the condition is wider or deeper than the rule table takes".into());
    }
    // Actions.
    let mut actions = Vec::with_capacity(d.actions.len());
    for a in &d.actions {
        let mut a = a.clone();
        match (&a.kind, &a.data) {
            (&(op::MOVE | op::COPY), ActionData::Folder { in_store, folder, .. }) if *in_store || m.ext_actions.is_some() => {
                let row = if env.dry { Ok(0) } else { find_folder(folder, env) };
                let row = row.map_err(|e| format!("the action '{}' names {e}", action_name(a.kind)))?;
                let mut x = RuleAction::to_folder(a.kind, row);
                (x.flavor, x.flags) = (a.flavor, a.flags);
                a = x;
            }
            (&(op::MOVE | op::COPY), _) => parts.push(format!("'{}' targets a folder outside this mailbox, which only the client can do", action_name(a.kind))),
            (&op::TAG, ActionData::Tag(t, v)) => {
                let t = map_tag(*t, &d, env)?;
                // The delivery applies importance, sensitivity, the follow-up flag (PidTagFlagStatus) and the
                // named Categories property.
                let ok = matches!(t.id(), 0x0017 | 0x0036 | 0x1090) || keywords_ids(env, &d).contains(&t.id());
                if !ok {
                    parts.push(format!("the action sets the property {:04X}, which exmail's delivery does not set", t.id()));
                }
                a.data = ActionData::Tag(t, v.clone());
            }
            (&(op::FORWARD | op::DELEGATE), ActionData::Recipients(rows)) => {
                let (rows, unresolved) = resolve_recipients(rows, env);
                if !unresolved.is_empty() {
                    parts.push(format!("'{}' names {} that could not be resolved to an SMTP address", action_name(a.kind), unresolved.join(", ")));
                }
                a.data = ActionData::Recipients(rows);
            }
            // The entry id names the source's message: it becomes the copy in the target Inbox.
            (&(op::REPLY | op::OOF_REPLY), ActionData::Reply { guid, .. }) => {
                let hit = env.templates.by_guid.get(guid);
                match hit {
                    Some((inbox, item)) => {
                        a.data = ActionData::Reply { folder: ex_rules::ids::fid_for_folder_row(*inbox), message: ex_rules::ids::mid_for_item_row(*item), guid: *guid };
                    }
                    None => parts.push(format!("'{}' names a template message that was not found in the source Inbox", action_name(a.kind))),
                }
            }
            _ => {}
        }
        actions.push(a);
    }
    let encoded = rule::encode_actions(&actions);
    // Lengths are 16 bits in the rule table: an action that does not survive the round trip is too large.
    if rule::parse_actions(&encoded).ok().as_ref() != Some(&actions) {
        return Err("an action is larger than the rule table takes".into());
    }
    if condition.len() > MAX_BLOB || encoded.len() > MAX_BLOB {
        return Err("the rule is too large".into());
    }
    let mut st = m.state;
    let client = d.client_only();
    let mut note = None;
    if !parts.is_empty() {
        // An `OnlyWhenOOFEx` rule loads without the Enabled bit (RuleLoader.CanSkipRule), so off means both bits clear.
        st &= !(state::ENABLED | state::ONLY_WHEN_OOF_EX);
        note = Some(format!("imported disabled, because {}", parts.join("; ")));
    } else if client {
        note = Some("client-side rule (Outlook runs it; the server only holds it): kept as it was made, with its client-side action data".into());
    }
    let provider = if m.provider.is_empty() { crate::rules::PROVIDER_OLK.to_owned() } else { m.provider.clone() };
    Ok(Mapped {
        row: RuleRow {
            id: 0,
            folder_id: 0,
            sequence: 0,
            state: st,
            user_flags: m.user_flags,
            level: m.level,
            provider,
            name: m.name.clone(),
            provider_data: m.provider_data.clone().unwrap_or_default(),
            condition: Some(condition),
            actions: Some(encoded),
        },
        note,
    })
}

/// Pairs the rules `GetInboxRules` could not show with their rule messages: by name, in the order of the rule table
/// (the message sequence against the priority of the rule).
pub fn pair<'m>(wanted: &[(usize, &str, i64)], msgs: &'m [RuleMessage]) -> HashMap<usize, &'m RuleMessage> {
    let mut used = vec![false; msgs.len()];
    let mut out = HashMap::new();
    let mut order: Vec<&(usize, &str, i64)> = wanted.iter().collect();
    order.sort_by_key(|w| w.2);
    for (idx, name, _) in order {
        let mut cands: Vec<usize> = (0..msgs.len()).filter(|i| !used[*i] && msgs[*i].name == *name).collect();
        cands.sort_by_key(|i| msgs[*i].sequence);
        if let Some(i) = cands.first() {
            used[*i] = true;
            out.insert(*idx, &msgs[*i]);
        }
    }
    out
}

/// `PidTagExtendedRuleMessageCondition` of the lab's own `Junk E-mail Rule` (Exchange SE 15.2.2562.57, an untouched
/// mailbox: all lists empty), as EWS `GetItem` returned it (base64).
#[cfg(test)]
pub(crate) const LAB_JUNK_CONDITION: &str = "AAAAAgAAAAECAAAAAQAAAAAAAgAAAAECAAAAAAIAAAAIAwB2QAQCAwB2QAMAdkD/////AQAAAAACAQIAAAABAAAAAAkNABIOAQAAAAACAQMAAAABAAAAAAkNABIOAQAAAAABAAAAAA==";

/// `PidTagExtendedRuleMessageActions` of the same message (same capture): a move to the Junk Email folder and a tag action
/// that sets the named property `http://schemas.microsoft.com/exchange/junkemailmovestamp` (id 0x8323, PtypInteger64).
#[cfg(test)]
pub(crate) const LAB_JUNK_ACTIONS: &str = "AQAjg4QAAAABKQMCAAAAAADAAAAAAAAARnJoAHQAdABwADoALwAvAHMAYwBoAGUAbQBhAHMALgBtAGkAYwByAG8AcwBvAGYAdAAuAGMAbwBtAC8AZQB4AGMAaABhAG4AZwBlAC8AagB1AG4AawBlAG0AYQBpAGwAbQBvAHYAZQBzAHQAYQBtAHAAAAABAAAAAgAAAE8AAAABAAAAAAAAAAAQAAAAagfvYkkxIEm4DEw+4c8mmC4AAAAAAAAA9icoSNaHCkuB2XAPM0LsOAEAYHunY5vDTUmnbtte2HDBNQAAAAABIgAAFQAAAAkAAAAAAAAAABQAI4PO22ydAAAAAA==";

#[cfg(test)]
mod tests {
    use super::*;
    use ex_rules::props::pt;
    use uuid::Uuid;

    #[test]
    fn address_search_keys_are_not_run_by_the_delivery() {
        let r = Restriction::Not(Box::new(Restriction::Property { op: 4, tag: PropTag::new(0x0C1D, pt::BINARY), value: PropValue::Binary(b"EX:/O=X".to_vec()) }));
        assert!(evaluable(&r, 0, &env(&[], &HashMap::new())).unwrap_err().contains("0C1D"));
    }

    pub fn ext_condition(names: &[(u16, NamedPropKey)], r: &Restriction) -> Vec<u8> {
        encode_extended_condition(names, r)
    }

    pub fn ext_actions(names: &[(u16, NamedPropKey)], a: &[RuleAction]) -> Vec<u8> {
        encode_extended_actions(names, a)
    }

    fn subject_has(s: &str) -> Restriction {
        Restriction::Content { fuzzy: 0x0001_0001, tag: PropTag::new(0x0037, pt::UNICODE), value: PropValue::Unicode(s.into()) }
    }

    fn msg(cond: Vec<u8>, acts: Vec<u8>) -> RuleMessage {
        RuleMessage {
            class: "IPM.ExtendedRule.Message".into(),
            name: "From Outlook".into(),
            provider: "RuleOrganizer".into(),
            state: state::ENABLED,
            sequence: 11,
            ext_condition: Some(cond),
            ext_actions: Some(acts),
            ..Default::default()
        }
    }

    static NO_GROUPS: std::sync::LazyLock<HashMap<String, Vec<u8>>> = std::sync::LazyLock::new(HashMap::new);
    static NO_TEMPLATES: std::sync::LazyLock<Templates> = std::sync::LazyLock::new(Templates::default);
    static NO_ADDRESSES: std::sync::LazyLock<HashMap<String, String>> = std::sync::LazyLock::new(HashMap::new);

    fn env<'a>(folders: &'a [(Vec<u8>, i64)], named: &'a HashMap<NamedPropKey, u16>) -> FaiEnv<'a> {
        FaiEnv { folders, named, keywords: Some(0x8010), dry: false, addresses: &NO_ADDRESSES, groups: &NO_GROUPS, templates: &NO_TEMPLATES }
    }

    #[test]
    fn extended_blobs_decode_and_a_client_only_rule_is_kept_for_outlook() {
        let defer = RuleAction { kind: op::DEFER, flavor: 0, flags: 0, data: ActionData::Defer(vec![1, 2, 3, 4]) };
        let m = msg(ext_condition(&[], &subject_has("invoice")), ext_actions(&[], std::slice::from_ref(&defer)));
        let d = m.decode().unwrap();
        assert!(d.client_only() && d.named.is_empty());
        let got = map_message(&m, &env(&[], &HashMap::new())).unwrap();
        assert_eq!(got.row.state, state::ENABLED);
        assert_eq!(got.row.provider, "RuleOrganizer");
        assert_eq!(got.row.condition.as_deref(), Some(subject_has("invoice").to_bytes().as_slice()));
        assert_eq!(rule::parse_actions(got.row.actions.as_deref().unwrap()).unwrap(), vec![defer]);
        assert!(got.note.unwrap().contains("client-side rule"));
    }

    #[test]
    fn named_properties_are_renumbered_and_move_actions_find_their_folder() {
        let guid = Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046);
        let kw = NamedPropKey::Name { guid, name: "Keywords".into() };
        let names = vec![(0x8003u16, kw.clone())];
        let cond = Restriction::Exist(PropTag::new(0x8003, pt::UNICODE | pt::MV));
        // The folder id of the action: a server id whose counter is inside the source folder's EWS id.
        let mut eid = vec![1u8];
        eid.extend_from_slice(&[0, 1, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        eid.extend_from_slice(&[0; 12]);
        let act = RuleAction { kind: op::MOVE, flavor: 0, flags: 7, data: ActionData::Folder { in_store: true, store_eid: vec![], folder: eid } };
        let tag = RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(PropTag::new(0x8003, pt::UNICODE | pt::MV), PropValue::MvUnicode(vec!["Red".into()])) };
        let m = msg(ext_condition(&names, &cond), ext_actions(&names, &[tag, act]));
        let folders = vec![(vec![9, 9, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 9], 42), (vec![9, 9, 1, 2, 3, 4, 5, 6, 9], 43)];
        let named = HashMap::from([(kw, 0x8010u16)]);
        let got = map_message(&m, &env(&folders, &named)).unwrap();
        // The condition looks at the categories (`Keywords`), which the delivery agent supplies: the rule stays enabled.
        assert_eq!(got.row.state & state::ENABLED, state::ENABLED);
        assert!(got.note.is_none(), "{:?}", got.note);
        let c = Restriction::read(&mut Reader::new(got.row.condition.as_deref().unwrap())).unwrap();
        assert_eq!(c, Restriction::Exist(PropTag::new(0x8010, pt::UNICODE | pt::MV)));
        let acts = rule::parse_actions(got.row.actions.as_deref().unwrap()).unwrap();
        assert_eq!(acts[0].data, ActionData::Tag(PropTag::new(0x8010, pt::UNICODE | pt::MV), PropValue::MvUnicode(vec!["Red".into()])));
        assert_eq!((acts[1].kind, acts[1].folder_row(), acts[1].flags), (op::MOVE, Some(42), 7));
        // A folder nobody can identify: the rule is not imported, with the reason.
        let e = map_message(&m, &env(&[(vec![0; 20], 1)], &named)).err().unwrap();
        assert!(e.contains("move to folder") && e.contains("not among the migrated folders"), "{e}");
    }

    #[test]
    fn what_the_delivery_cannot_run_disables_the_rule_and_says_why() {
        let reply = RuleAction { kind: op::REPLY, flavor: 0, flags: 0, data: ActionData::Reply { folder: ex_rules::ids::StoreId::new(1, 0), message: ex_rules::ids::StoreId::new(2, 0), guid: Uuid::nil() } };
        let m = msg(ext_condition(&[], &subject_has("x")), ext_actions(&[], &[reply]));
        let got = map_message(&m, &env(&[], &HashMap::new())).unwrap();
        assert_eq!(got.row.state & state::ENABLED, 0);
        assert!(got.note.unwrap().contains("template message"));
        let odd = Restriction::Property { op: 4, tag: PropTag::new(0x3A11, pt::UNICODE), value: PropValue::Unicode("x".into()) };
        let del = RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None };
        let got = map_message(&msg(ext_condition(&[], &odd), ext_actions(&[], &[del])), &env(&[], &HashMap::new())).unwrap();
        assert_eq!(got.row.state & state::ENABLED, 0);
        assert!(got.note.unwrap().contains("3A11"));
    }

    #[test]
    fn a_flag_action_is_kept_enabled() {
        // PidTagFlagStatus 2 (Flagged) is what Outlook's "flag the message" action stores; delivery applies it
        // through TagWorkItem, so the imported rule must stay enabled.
        let flag = RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(PropTag::new(0x1090, pt::LONG), PropValue::I32(2)) };
        let got = map_message(&msg(ext_condition(&[], &subject_has("x")), ext_actions(&[], &[flag])), &env(&[], &HashMap::new())).unwrap();
        assert_eq!(got.row.state & state::ENABLED, state::ENABLED, "{:?}", got.note);
        assert!(got.note.is_none());
    }

    #[test]
    fn classic_layout_and_garbage() {
        // A rule message that is not extended: no named property header.
        let del = RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None };
        let mut m = msg(subject_has("a").to_bytes(), rule::encode_actions(&[del]));
        m.class = "IPM.Rule.Version2.Message".into();
        m.condition = m.ext_condition.take();
        m.actions = m.ext_actions.take();
        assert!(m.decode().is_ok());
        assert_eq!(map_message(&m, &env(&[], &HashMap::new())).unwrap().row.state, state::ENABLED);
        // Truncated, trailing bytes, hostile counts: errors, no panic.
        for bad in [vec![], vec![0xFF; 3], vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], {
            let mut v = ext_condition(&[], &subject_has("x"));
            v.push(0);
            v
        }] {
            assert!(decode(&bad, &bad, true).is_err() && decode(&bad, &bad, false).is_err());
        }
        let mut huge = vec![0xFF, 0xFF];
        huge.extend_from_slice(&[0u8; 8]);
        assert!(read_named(&mut Reader::new(&huge), false).is_err());
    }

    /// A `GetItem` answer in the shape the lab (and Exchange 2016) gives: tags without leading zeros, an
    /// `IPM.Rule.Version2.Message` whose blobs are in 0x0E9A / 0x0E99 in the extended layout (what `New-InboxRule` writes).
    #[test]
    fn a_version2_rule_message_with_blobs_in_the_extended_properties_is_read_and_decoded() {
        let del = RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None };
        let (c, a) = (ext_condition(&[], &subject_has("invoice")), ext_actions(&[], &[del]));
        let xml = format!(
            r#"<t:Message xmlns:t="t"><t:ItemClass>IPM.Rule.Version2.Message</t:ItemClass>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x65e9" PropertyType="Integer"/><t:Value>1</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x65eb" PropertyType="String"/><t:Value>ExchangeMailboxRules14</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x65ec" PropertyType="String"/><t:Value>Invoices</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0xe99" PropertyType="Binary"/><t:Value>{}</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0xe9a" PropertyType="Binary"/><t:Value>{}</t:Value></t:ExtendedProperty></t:Message>"#,
            B64.encode(&a),
            B64.encode(&c)
        );
        let m = RuleMessage::from_item(&crate::xml::parse(xml.as_bytes()).unwrap()).unwrap();
        assert_eq!((m.name.as_str(), m.provider.as_str(), m.state), ("Invoices", "ExchangeMailboxRules14", 1));
        assert!(!m.is_extended() && m.ext_condition.is_some() && m.ext_actions.is_some());
        let d = m.decode().unwrap();
        assert_eq!(d.actions.len(), 1);
        assert_eq!(map_message(&m, &env(&[], &HashMap::new())).unwrap().row.state, state::ENABLED);
    }

    fn lab(b64: &str) -> Vec<u8> {
        B64.decode(b64).unwrap()
    }

    fn junk_stamp() -> NamedPropKey {
        NamedPropKey::Name { guid: Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046), name: "http://schemas.microsoft.com/exchange/junkemailmovestamp".into() }
    }

    #[test]
    fn the_labs_junk_rule_condition_is_read_and_written_back_byte_for_byte() {
        let bytes = lab(LAB_JUNK_CONDITION);
        let (named, r) = read_extended_condition_named(&bytes).unwrap();
        assert!(named.is_empty());
        let Restriction::And(top) = &r else { panic!("{r:?}") };
        assert_eq!(top.len(), 2);
        assert_eq!(encode_extended_condition(&named, &r), bytes);
        // One byte short, one byte too many, nothing at all.
        assert!(read_extended_condition(&bytes[..bytes.len() - 1]).is_err());
        assert!(read_extended_condition(&[&bytes[..], &[0]].concat()).is_err());
        assert!(read_extended_condition(&[]).is_err());
    }

    #[test]
    fn the_labs_junk_rule_actions_are_read_and_written_back_byte_for_byte() {
        let bytes = lab(LAB_JUNK_ACTIONS);
        let (named, acts) = read_extended_actions(&bytes).unwrap();
        // The name was stored with its NUL; the key has none (it must equal what the target registers).
        assert_eq!(named, vec![(0x8323, junk_stamp())]);
        assert_eq!(acts.len(), 2);
        let ActionData::Folder { in_store, store_eid, folder } = &acts[0].data else { panic!("{:?}", acts[0]) };
        assert!(*in_store && acts[0].kind == op::MOVE);
        assert_eq!((store_eid.len(), folder.len()), (16, 46));
        assert_eq!(acts[1].kind, op::TAG);
        assert_eq!(acts[1].data, ActionData::Tag(PropTag::new(0x8323, pt::I8), PropValue::I64(0x9d6c_dbce)));
        // The writer produces the lab's bytes (the NUL goes back on the name).
        assert_eq!(encode_extended_actions(&named, &acts), bytes);
        // Cut short anywhere: an error, never a panic or a partial list.
        for n in 0..bytes.len() {
            assert!(read_extended_actions(&bytes[..n]).is_err(), "prefix of {n} bytes");
        }
        assert!(read_extended_actions(&[&bytes[..], &[0]].concat()).is_err());
    }

    #[test]
    fn the_labs_junk_rule_decodes_as_a_whole_and_maps_into_the_target() {
        let (c, a) = (lab(LAB_JUNK_CONDITION), lab(LAB_JUNK_ACTIONS));
        let d = decode(&c, &a, true).unwrap();
        assert_eq!(d.named, vec![(0x8323, junk_stamp())]);
        assert!(!d.client_only());
        let mut m = msg(c, a);
        m.name = JUNK_RULE_NAME.into();
        m.provider = JUNK_RULE_PROVIDER.into();
        assert!(m.is_junk_rule() && m.decode_condition().is_ok());
        // The folder entry id's global counter is 0x122: it is found inside the source folder's identifier.
        let folders = vec![(vec![9, 9, 0, 0, 0, 0, 1, 0x22, 9], 5), (vec![9, 9, 1, 2, 3, 4, 5, 6, 9], 6)];
        let named = HashMap::from([(junk_stamp(), 0x8011u16)]);
        let got = map_message(&m, &env(&folders, &named)).unwrap();
        let acts = rule::parse_actions(got.row.actions.as_deref().unwrap()).unwrap();
        assert_eq!((acts[0].kind, acts[0].folder_row()), (op::MOVE, Some(5)));
        assert_eq!(acts[1].data, ActionData::Tag(PropTag::new(0x8011, pt::I8), PropValue::I64(0x9d6c_dbce)));
        // The condition is stored in the rule table's own (16-bit count) form.
        let stored = Restriction::read(&mut Reader::new(got.row.condition.as_deref().unwrap())).unwrap();
        assert!(matches!(stored, Restriction::And(ref v) if v.len() == 2));
    }

    #[test]
    fn every_restriction_type_survives_the_32_bit_form() {
        let t = |id, ty| PropTag::new(id, ty);
        let all = Restriction::And(vec![
            Restriction::Or(vec![subject_has("a"), Restriction::Not(Box::new(Restriction::Exist(t(0x0E1B, pt::BOOLEAN))))]),
            Restriction::Property { op: 2, tag: t(0x0E08, pt::LONG), value: PropValue::I32(-1) },
            Restriction::CompareProps { op: 4, a: t(0x0037, pt::UNICODE), b: t(0x0070, pt::UNICODE) },
            Restriction::Bitmask { nez: true, tag: t(0x0E07, pt::LONG), mask: 8 },
            Restriction::Size { op: 3, tag: t(0x0E08, pt::LONG), size: 1000 },
            Restriction::Sub { object: 0x0E12, inner: Box::new(Restriction::Or(vec![])) },
            Restriction::Comment { inner: Some(Box::new(Restriction::Exist(t(0x0037, pt::UNICODE)))) },
            Restriction::Comment { inner: None },
            Restriction::Count { count: 3, inner: Box::new(Restriction::And(vec![])) },
        ]);
        let b = encode_extended_condition(&[], &all);
        assert_eq!(read_extended_condition(&b).unwrap(), all);
        // 32-bit counts: the first And has its count in four bytes.
        assert_eq!(&b[..9], &[0, 0, 0, 9, 0, 0, 0, 0x01, 2][..]);
    }

    #[test]
    fn hostile_extended_blobs_are_errors_within_bounds() {
        let lab_a = lab(LAB_JUNK_ACTIONS);
        // A count of billions: refused before anything is allocated.
        assert!(read_extended_condition(&[0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(read_extended_condition(&[0, 0, 1, 0xFF, 0xFF, 0xFF, 0x7F]).is_err());
        let mut many = vec![0, 0, 0, 0xFF, 0xFF, 0x00, 0x00];
        many.extend_from_slice(&[8; 30]);
        assert!(read_extended_condition(&many).is_err());
        // Nested far deeper than the rule table reads.
        let mut deep = vec![0u8, 0];
        deep.extend(std::iter::repeat_n(2u8, 5000));
        deep.extend_from_slice(&[8, 1, 0, 3, 0]);
        assert!(read_extended_condition(&deep).is_err());
        // Named property counts and sizes that promise more than there is.
        assert!(read_extended_condition(&[0xFF, 0xFF, 0, 0]).is_err());
        assert!(read_extended_condition(&[1, 0, 0x23, 0x83, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        // Action counts, lengths and versions.
        let mut a = lab_a.clone();
        a[144..148].copy_from_slice(&[0xFF; 4]);
        assert!(read_extended_actions(&a).is_err());
        let mut a = lab_a.clone();
        a[148..152].copy_from_slice(&[0xFF; 4]);
        assert!(read_extended_actions(&a).is_err());
        let mut a = lab_a.clone();
        a[140] = 2;
        assert!(read_extended_actions(&a).is_err());
        // A move whose entry id sizes run past the block.
        let mut a = lab_a.clone();
        a[161..165].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0x7F]);
        assert!(read_extended_actions(&a).is_err());
        // Bytes of every kind: errors or a value, never a panic.
        let mut seed = 0x1234_5678_u32;
        for round in 0..2000 {
            let mut b = if round % 2 == 0 { lab(LAB_JUNK_CONDITION) } else { lab_a.clone() };
            for _ in 0..3 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let i = (seed >> 8) as usize % b.len();
                b[i] = (seed >> 24) as u8;
            }
            let _ = (read_extended_condition(&b), read_extended_actions(&b), decode(&b, &b, true), decode(&b, &b, false));
        }
    }

    #[test]
    fn rules_are_paired_by_name_in_table_order() {
        let mk = |name: &str, seq: i32| RuleMessage { name: name.into(), sequence: seq, ..Default::default() };
        let msgs = vec![mk("a", 12), mk("b", 11), mk("a", 10)];
        let got = pair(&[(0, "a", 1), (1, "a", 2), (2, "zz", 3)], &msgs);
        assert_eq!(got[&0].sequence, 10);
        assert_eq!(got[&1].sequence, 12);
        assert!(!got.contains_key(&2));
    }

    /// The condition Outlook writes for "from <Internet address>" (synthetic address; the layout is what production
    /// Exchange 2016 rule messages of provider RuleOrganizer hold): named property count 0, then a Comment restriction whose
    /// annotations are the address-book entry (the byte count of a binary value is 32 bits) and, inside, a sender search key.
    fn outlook_from_condition(addr: &str) -> Vec<u8> {
        let mut w = Writer::new();
        let one_off: Vec<u8> = {
            let mut e = Writer::new();
            e.u32(0).bytes(&[0x81, 0x2b, 0x1f, 0xa4, 0xbe, 0xa3, 0x10, 0x19, 0x9d, 0x6e, 0x00, 0xdd, 0x01, 0x0f, 0x54, 0x02]).u32(0x9001_0000);
            for part in ["Sender", "SMTP", addr] {
                e.bytes(&part.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
            }
            e.into_vec()
        };
        w.u16(0); // no named properties
        w.u8(0x0A).u8(4); // Comment, four annotations
        w.u32(0x6000_0003).i32(1);
        w.u32(0x0001_0102).u32(one_off.len() as u32).bytes(&one_off);
        w.u32(0x0001_001F).bytes(&"Sender\0".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
        w.u32(0x3900_0003).i32(0);
        w.u8(1); // the restricted condition follows
        let key = format!("SMTP:{}\0", addr.to_ascii_uppercase()).into_bytes();
        w.u8(4).u8(4).u32(0x0C1D_0102).u32(0x0C1D_0102).u32(key.len() as u32).bytes(&key);
        w.into_vec()
    }

    #[test]
    fn binary_values_of_an_extended_condition_have_32_bit_sizes() {
        let b = outlook_from_condition("noreply@example.test");
        let r = read_extended_condition(&b).unwrap();
        let Restriction::Comment { inner: Some(inner) } = &r else { panic!("{r:?}") };
        let Restriction::Property { op: 4, tag, value: PropValue::Binary(k) } = &**inner else { panic!("{inner:?}") };
        assert_eq!((tag.id(), k.as_slice()), (0x0C1D, &b"SMTP:NOREPLY@EXAMPLE.TEST\0"[..]));
        // The writer produces the same bytes (apart from the annotations, which are not kept).
        let again = read_extended_condition(&encode_extended_condition(&[], &r)).unwrap();
        assert_eq!(again, r);
        // Multi-valued binaries too, and a size that runs past the blob is an error.
        let mv = Restriction::Property { op: 4, tag: PropTag::new(0x8001, pt::MV | pt::BINARY), value: PropValue::MvBinary(vec![vec![1, 2], vec![], vec![3]]) };
        assert_eq!(read_extended_condition(&encode_extended_condition(&[], &mv)).unwrap(), mv);
        assert!(read_extended_condition(&b[..b.len() - 3]).is_err());
    }

    #[test]
    fn a_rule_on_an_smtp_sender_key_is_enabled_but_an_exchange_key_is_not_run() {
        let named = HashMap::new();
        let m = msg(outlook_from_condition("noreply@example.test"), ext_actions(&[], &[RuleAction::to_folder(op::MOVE, 5)]));
        let got = map_message(&m, &FaiEnv { dry: true, ..env(&[], &named) }).unwrap();
        assert!(got.note.is_none(), "{:?}", got.note);
        assert_eq!(got.row.state & state::ENABLED, state::ENABLED);
        // The same shape with an address-book (EX) key stays disabled, with the reason.
        let ex = Restriction::Property { op: 4, tag: PropTag::new(0x0C1D, pt::BINARY), value: PropValue::Binary(b"EX:/O=X/CN=Y\0".to_vec()) };
        let m = msg(ext_condition(&[], &ex), ext_actions(&[], &[RuleAction::to_folder(op::MOVE, 5)]));
        let got = map_message(&m, &FaiEnv { dry: true, ..env(&[], &named) }).unwrap();
        assert!(got.note.unwrap().contains("0C1D") && got.row.state & state::ENABLED == 0);
    }

    #[test]
    fn a_recipient_sub_restriction_with_the_property_tag_and_the_flag_status_are_evaluable() {
        let key = |k: &[u8]| Restriction::Property { op: 4, tag: PropTag::new(0x300B, pt::BINARY), value: PropValue::Binary(k.to_vec()) };
        let sub = Restriction::Sub { object: 0x0E12_000D, inner: Box::new(key(b"SMTP:A@B.TEST\0")) };
        evaluable(&sub, 0, &env(&[], &HashMap::new())).unwrap();
        assert!(evaluable(&Restriction::Sub { object: 0x0E12_000D, inner: Box::new(key(b"EX:/O=A")) }, 0, &env(&[], &HashMap::new())).is_err());
        assert!(evaluable(&Restriction::Sub { object: 0x0E99_000D, inner: Box::new(key(b"SMTP:A@B.TEST\0")) }, 0, &env(&[], &HashMap::new())).is_err());
        let flagged = Restriction::Property { op: 4, tag: PropTag::new(0x1090, pt::LONG), value: PropValue::I32(2) };
        evaluable(&flagged, 0, &env(&[], &HashMap::new())).unwrap();
    }

    // Synthetic organization: an internal sender's `EX:` search key becomes the SMTP key the delivery stamps; one the
    // address book could not resolve stays an `EX:` key and the rule stays disabled.
    #[test]
    fn an_internal_sender_key_is_translated_to_the_smtp_address_of_its_legacy_dn() {
        let named = HashMap::new();
        let dn = "/O=FAKE ORG/OU=EXCHANGE ADMINISTRATIVE GROUP (FYDIBOHF23SPDLT)/CN=RECIPIENTS/CN=0123456789ABCDEF0123456789ABCDEF-ANN";
        let ex = |dn: &str, t: u16| Restriction::Property { op: 4, tag: PropTag::new(t, pt::BINARY), value: PropValue::Binary(format!("EX:{dn}\0").into_bytes()) };
        let known: HashMap<String, String> = [(dn.to_ascii_lowercase(), "ann@fake.test".to_owned())].into();
        let e = FaiEnv { addresses: &known, dry: true, ..env(&[], &named) };
        let acts = ext_actions(&[], &[RuleAction::to_folder(op::MOVE, 5)]);
        // Sender, and a recipient inside the sub-restriction.
        let smtp = |t: u16| Restriction::Property { op: 4, tag: PropTag::new(t, pt::BINARY), value: PropValue::Binary(b"SMTP:ANN@FAKE.TEST\0".to_vec()) };
        let cases = [
            (ex(dn, 0x0C1D), smtp(0x0C1D)),
            (Restriction::Sub { object: 0x0E12_000D, inner: Box::new(ex(dn, 0x300B)) }, Restriction::Sub { object: 0x0E12_000D, inner: Box::new(smtp(0x300B)) }),
        ];
        for (cond, want) in cases {
            let got = map_message(&msg(ext_condition(&[], &cond), acts.clone()), &e).unwrap();
            assert!(got.note.is_none(), "{:?}", got.note);
            assert_eq!(got.row.state & state::ENABLED, state::ENABLED);
            assert_eq!(Restriction::read(&mut Reader::new(got.row.condition.as_deref().unwrap())).unwrap(), want);
        }
        // Not resolved: unchanged and disabled.
        let got = map_message(&msg(ext_condition(&[], &ex("/O=FAKE ORG/CN=GONE", 0x0C1D)), acts), &e).unwrap();
        assert!(got.row.state & state::ENABLED == 0 && got.note.unwrap().contains("0C1D"));
        let d = decode(&ext_condition(&[], &ex(dn, 0x0C1D)), &ext_actions(&[], &[]), true).unwrap();
        assert_eq!(search_key_dns(&d), vec![dn.to_owned()]);
    }
    // Synthetic organization: a "sender is a member of" condition names the source's list by its address book entry id. It
    // is rewritten to the target's list when the source's address book resolved the list to an address the target has as a
    // list; otherwise the rule stays disabled, with the reason.
    #[test]
    fn a_membership_condition_names_the_targets_list_or_the_rule_stays_disabled() {
        let named = HashMap::new();
        let src_dn = "/o=Fake Org/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=aabbccddeeff00112233445566778899-Accounting";
        let src_id = ex_rules::ids::address_book_entry_id_typed(src_dn, 1);
        let target_id = ex_rules::ids::address_book_entry_id_typed(&ex_core::ids::legacy_dn("accounting@target.test"), 1);
        let member = |tag: u16, id: &[u8]| Restriction::Property { op: RELOP_MEMBER_OF_DL, tag: PropTag::new(tag, pt::BINARY), value: PropValue::Binary(id.to_vec()) };
        let acts = ext_actions(&[], &[RuleAction::to_folder(op::MOVE, 5)]);
        let cond = Restriction::And(vec![member(0x0C19, &src_id), subject_has("invoice")]);
        let m = msg(ext_condition(&[], &cond), acts.clone());
        let d = decode(&ext_condition(&[], &cond), &acts, true).unwrap();
        assert_eq!(search_key_dns(&d), vec![src_dn.to_owned()]);
        // Resolved: the target's entry id replaces the source's and the rule is enabled.
        let groups: HashMap<String, Vec<u8>> = [(src_dn.to_ascii_lowercase(), target_id.clone())].into();
        let got = map_message(&m, &FaiEnv { groups: &groups, dry: true, ..env(&[], &named) }).unwrap();
        assert!(got.note.is_none(), "{:?}", got.note);
        assert_eq!(got.row.state & state::ENABLED, state::ENABLED);
        let back = Restriction::read(&mut Reader::new(got.row.condition.as_deref().unwrap())).unwrap();
        assert_eq!(back, Restriction::And(vec![member(0x0C19, &target_id), subject_has("invoice")]));
        // Not resolved on the target: unchanged and disabled.
        let got = map_message(&m, &FaiEnv { dry: true, ..env(&[], &named) }).unwrap();
        assert!(got.row.state & state::ENABLED == 0 && got.note.unwrap().contains("not a distribution list of this server"));
        // A dry run has no target lists: a list the source's address book resolved counts.
        let known: HashMap<String, String> = [(src_dn.to_ascii_lowercase(), "accounting@source.test".to_owned())].into();
        let got = map_message(&m, &FaiEnv { dry: true, addresses: &known, ..env(&[], &named) }).unwrap();
        assert_eq!(got.row.state & state::ENABLED, state::ENABLED);
        // A recipient's membership (inside the recipient sub-restriction) is evaluated too; an unsupplied property is not.
        let sub = Restriction::Sub { object: 0x0E12_000D, inner: Box::new(member(0x0FFF, &target_id)) };
        evaluable(&sub, 0, &FaiEnv { groups: &groups, ..env(&[], &named) }).unwrap();
        assert!(evaluable(&member(0x0C18, &target_id), 0, &FaiEnv { groups: &groups, ..env(&[], &named) }).is_err());
        // A list that is not an address book entry (an SMTP one-off) cannot be resolved.
        assert!(evaluable(&member(0x0C19, b"junk"), 0, &FaiEnv { groups: &groups, ..env(&[], &named) }).unwrap_err().contains("not an address book entry"));
    }

    // Outlook's category, follow-up flag, signed and read-receipt conditions name the target's named properties; the
    // delivery supplies them, so the rule is enabled. A named property the delivery does not supply keeps it disabled.
    #[test]
    fn conditions_on_the_named_properties_the_delivery_supplies_run() {
        const PS_COMMON: Uuid = Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
        const PS_PUBLIC: Uuid = Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046);
        let kw = NamedPropKey::Name { guid: PS_PUBLIC, name: "Keywords".into() };
        let flag = NamedPropKey::Lid { guid: PS_COMMON, lid: 34096 };
        let other = NamedPropKey::Name { guid: PS_PUBLIC, name: "Whatever".into() };
        let names = [(0x8000, kw.clone()), (0x8001, flag.clone()), (0x8002, other.clone())];
        let cat = Restriction::Property { op: 4, tag: PropTag::new(0x8000, pt::MV | pt::UNICODE), value: PropValue::Unicode("Red".into()) };
        let req = Restriction::Property { op: 4, tag: PropTag::new(0x8001, pt::UNICODE), value: PropValue::Unicode("Reply".into()) };
        let odd = Restriction::Property { op: 4, tag: PropTag::new(0x8002, pt::UNICODE), value: PropValue::Unicode("x".into()) };
        let acts = ext_actions(&[], &[RuleAction { kind: op::MARK_AS_READ, flavor: 0, flags: 0, data: ActionData::None }]);
        let target: HashMap<NamedPropKey, u16> = [(kw, 0x8105), (flag, 0x8106), (other, 0x8107)].into();
        let none = HashMap::new();
        for (cond, mapped_id) in [(cat, 0x8105u16), (req, 0x8106)] {
            let m = msg(ext_condition(&names, &cond), acts.clone());
            // Dry run: the source's ids stand for the names.
            let got = map_message(&m, &FaiEnv { dry: true, ..env(&[], &none) }).unwrap();
            assert!(got.note.is_none(), "dry run: {:?}", got.note);
            // Live: the target's ids; the rule is enabled and tests them.
            let got = map_message(&m, &FaiEnv { keywords: None, ..env(&[], &target) }).unwrap();
            assert!(got.note.is_none(), "{:?}", got.note);
            let back = Restriction::read(&mut Reader::new(got.row.condition.as_deref().unwrap())).unwrap();
            assert!(matches!(back, Restriction::Property { tag, .. } if tag.id() == mapped_id));
        }
        let m = msg(ext_condition(&names, &odd), acts);
        for e in [FaiEnv { dry: true, ..env(&[], &none) }, FaiEnv { keywords: None, ..env(&[], &target) }] {
            let got = map_message(&m, &e).unwrap();
            assert!(got.row.state & state::ENABLED == 0 && got.note.unwrap().contains("does not evaluate"));
        }
    }

    #[test]
    fn read_receipt_and_bcc_conditions_are_supplied() {
        let none = HashMap::new();
        let e = env(&[], &none);
        for id in [0x0029u16, 0x0023] {
            evaluable(&Restriction::Property { op: 4, tag: PropTag::new(id, pt::BOOLEAN), value: PropValue::Bool(true) }, 0, &e).unwrap();
        }
        evaluable(&Restriction::Content { fuzzy: 1, tag: PropTag::new(0x0E02, pt::UNICODE), value: PropValue::Unicode("a".into()) }, 0, &e).unwrap();
    }

    // A forward recipient Outlook wrote as an address book entry has no SMTP address in its row, so the delivery would
    // send nothing; it takes the address the entry's legacy DN resolved to, or the rule stays disabled.
    #[test]
    fn forward_recipients_that_are_address_book_entries_get_their_smtp_address() {
        let dn = "/O=FAKE ORG/OU=EXCHANGE ADMINISTRATIVE GROUP (FYDIBOHF23SPDLT)/CN=RECIPIENTS/CN=0123456789ABCDEF0123456789ABCDEF-ANN";
        let row = |dn: &str| -> Vec<(PropTag, PropValue)> {
            vec![
                (PropTag::new(0x3001, pt::UNICODE), PropValue::Unicode("Ann".into())),
                (PropTag::new(0x3002, pt::UNICODE), PropValue::Unicode("EX".into())),
                (PropTag::new(0x3003, pt::UNICODE), PropValue::Unicode(dn.into())),
            ]
        };
        let fwd = |dn: &str| RuleAction { kind: op::FORWARD, flavor: 0, flags: 0, data: ActionData::Recipients(vec![row(dn)]) };
        let known: HashMap<String, String> = [(dn.to_ascii_lowercase(), "ann@fake.test".to_owned())].into();
        let none = HashMap::new();
        let e = FaiEnv { addresses: &known, dry: true, ..env(&[], &none) };
        let m = msg(ext_condition(&[], &subject_has("x")), ext_actions(&[], &[fwd(dn)]));
        assert_eq!(search_key_dns(&m.decode().unwrap()), vec![dn.to_owned()]);
        let got = map_message(&m, &e).unwrap();
        assert!(got.note.is_none(), "{:?}", got.note);
        let acts = rule::parse_actions(got.row.actions.as_deref().unwrap()).unwrap();
        let ActionData::Recipients(rows) = &acts[0].data else { panic!() };
        assert_eq!(row_smtp(&rows[0]).as_deref(), Some("ann@fake.test"));
        // Unresolved: kept, disabled, named.
        let m = msg(ext_condition(&[], &subject_has("x")), ext_actions(&[], &[fwd("/O=FAKE ORG/CN=GONE")]));
        let got = map_message(&m, &e).unwrap();
        assert!(got.row.state & state::ENABLED == 0 && got.note.unwrap().contains("Ann"));
        // A row that already has an SMTP address is left alone.
        let mut r = row("/O=X/CN=Y");
        r.push((PropTag::new(0x39FE, pt::UNICODE), PropValue::Unicode("bob@fake.test".into())));
        let a = RuleAction { kind: op::DELEGATE, flavor: 0, flags: 0, data: ActionData::Recipients(vec![r]) };
        let got = map_message(&msg(ext_condition(&[], &subject_has("x")), ext_actions(&[], &[a])), &e).unwrap();
        assert!(got.note.is_none());
    }
}
