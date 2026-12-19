//! Inbox rules: the EWS `Rule` of the source (`GetInboxRules`) as exmail's stored rule (MS-OXORULE rule table row).
//!
//! The mapping is the one exmail's own `UpdateInboxRules` applies (crates/ex-ews/src/ops/rules.rs), which ports
//!
//! A rule is imported only when every element of it can be built AND executed by exmail's delivery (the properties the
//! delivery agent supplies) AND read back by exmail's `GetInboxRules` (so Outlook's rule dialog and OWA show it).
//! Anything else is not imported; `map_rule` then says why, so the caller reports it.

use crate::xml::Node;
use ex_rules::props::{PropTag, PropValue, pt};
use ex_rules::restrict::{RELOP_EQ, RELOP_GT, RELOP_LT, Restriction};
use ex_rules::rule::{self, ActionData, RuleAction, op, state};
use ex_store::RuleRow;
use std::collections::HashMap;

pub const PROVIDER_OLK: &str = "RuleOrganizer";
pub const PROVIDER_14: &str = "ExchangeMailboxRules14";

const MAX_NAME: usize = 256;
const MAX_STRING: usize = 255;
const SUBSTRING_IC: u32 = 0x0001_0001;
const PREFIX_IC_LOOSE: u32 = 0x0005_0002;

/// The property ids of a delivered message that exmail's delivery agent supplies to rule conditions (ex-smtp
/// `inbox_rules::message_props`); a condition on any other property cannot be evaluated there.
pub const SUPPLIED: &[u16] = &[
    0x007D, 0x0E08, 0x0E06, 0x0017, 0x0036, 0x4076, 0x0037, 0x1000, 0x0039, 0x0C1A, 0x0C1F, 0x5D01, 0x0C1E, 0x0C1D, 0x0042, 0x0065, 0x5D02, 0x0064, 0x003B, 0x0E04, 0x0E03, 0x0057, 0x0058, 0x0059,
    0x0E1B, 0x0E07, 0x001A,
    // PidTagDisplayBcc, PidTagReadReceiptRequested, PidTagOriginatorDeliveryReportRequested (`message_props`).
    0x0E02, 0x0029, 0x0023,
    // PidTagFlagStatus: a delivered message is not flagged, so the property is absent (the delivery's rule actions can set it).
    0x1090,
];

const T_SUBJECT: u16 = 0x0037;
const T_BODY: u16 = 0x1000;
const T_HEADERS: u16 = 0x007D;
const T_SENDER_KEY: u16 = 0x0C1D;
const T_CLASS: u16 = 0x001A;
const T_RECIP_KEY: u16 = 0x300B;
const T_TO_ME: u16 = 0x0057;
const T_CC_ME: u16 = 0x0058;
const T_RECIP_ME: u16 = 0x0059;
const T_DISPLAY_TO: u16 = 0x0E04;
const T_DISPLAY_CC: u16 = 0x0E03;
const T_FLAGS: u16 = 0x0E07;
const T_SIZE: u16 = 0x0E08;
const T_IMPORTANCE: u16 = 0x0017;
const T_SENSITIVITY: u16 = 0x0036;
const T_FLAG_STATUS: u16 = 0x1090;
const T_DELIVERY_TIME: u16 = 0x0E06;
const FLAG_STATUS_FLAGGED: i32 = 2;
const IC_LOOSE: u32 = 0x0005_0000;
const PREFIX_IC: u32 = 0x0001_0002;
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// The named properties the conditions read, in `Env` order: FlagRequest, IsReadReceipt, IsSigned.
pub fn named_keys() -> [ex_store::NamedPropKey; 3] {
    const PS_COMMON: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
    const PS_MESSAGING: uuid::Uuid = uuid::Uuid::from_u128(0x41f2_8f13_83f4_4114_a584_eedb_5a6b_0bff);
    [
        ex_store::NamedPropKey::Lid { guid: PS_COMMON, lid: 34096 },
        ex_store::NamedPropKey::Name { guid: PS_MESSAGING, name: "IsReadReceipt".into() },
        ex_store::NamedPropKey::Name { guid: PS_MESSAGING, name: "IsSigned".into() },
    ]
}

/// The message classes of the `Is*` predicates (`FormsCondition`, `EncryptedCondition`), as in ex-ews.
const CLASS_PREDICATES: [(&str, &[&str]); 7] = [
    ("IsApprovalRequest", &["IPM.Note.Microsoft.Approval.Request"]),
    ("IsAutomaticReply", &["IPM.Note.Rules.OofTemplate.Microsoft"]),
    ("IsEncrypted", &["IPM.Note.Secure", "IPM.Note.SMIME.SignedEncrypted", "IPM.Note.SMIME.Encrypted"]),
    ("IsMeetingRequest", &["IPM.Schedule.Meeting.Request", "IPM.Schedule.Meeting.Canceled"]),
    ("IsMeetingResponse", &["IPM.Schedule.Meeting.Resp.Pos", "IPM.Schedule.Meeting.Resp.Neg", "IPM.Schedule.Meeting.Resp.Tent"]),
    ("IsPermissionControlled", &["IPM.Note.rpmsg.Microsoft.Voicemail.UM.CA", "IPM.Note.rpmsg.Microsoft.Voicemail.UM"]),
    (
        "IsVoicemail",
        &[
            "IPM.Note.Microsoft.Voicemail.UM.CA",
            "IPM.Note.rpmsg.Microsoft.Voicemail.UM.CA",
            "IPM.Note.rpmsg.Microsoft.Voicemail.UM",
            "IPM.Note.Microsoft.Voicemail.UM",
            "IPM.Note.Microsoft.Missed.Voice",
        ],
    ),
];

/// `FlaggedForAction` value -> the flag request text.
const FLAGGED: [(&str, &str); 11] = [
    ("Any", "Any"),
    ("Call", "Call"),
    ("DoNotForward", "Do Not Forward"),
    ("FollowUp", "Follow Up"),
    ("FYI", "For Your Information"),
    ("Forward", "Forward"),
    ("NoResponseNecessary", "No Response Necessary"),
    ("Read", "Read"),
    ("Reply", "Reply"),
    ("ReplyToAll", "Reply All"),
    ("Review", "Review"),
];

/// What the mapping needs to know about the target mailbox.
pub struct Env<'a> {
    /// Source folder id (the `Id` of a `FolderId`) -> target folder row.
    pub folders: &'a HashMap<String, i64>,
    /// Distinguished folder name (`inbox`, `deleteditems`, ...) -> target folder row.
    pub distinguished: &'a HashMap<String, i64>,
    /// The id of the named property `Keywords` (PS_PUBLIC_STRINGS) in the target mailbox, once resolved.
    pub keywords: Option<u16>,
    /// The ids of the named properties `FlaggedForAction`, `IsSigned` and `IsReadReceipt` read (see [`NAMED_KEYS`]).
    pub flag_request: Option<u16>,
    pub read_receipt: Option<u16>,
    pub signed: Option<u16>,
    /// A dry run has no target folders: every folder resolves (to row 0).
    pub dry: bool,
    /// Legacy DN of the source organization (lower case) -> the SMTP address the source's address book gave for it.
    pub resolved: &'a HashMap<String, String>,
    /// The reply templates written to the target Inbox, by source item id.
    pub templates: &'a crate::rules_fai::Templates,
}

/// One source rule as `GetInboxRules` lists it.
#[derive(Debug, Clone)]
pub struct SourceRule<'a> {
    pub id: String,
    pub name: String,
    pub priority: i64,
    pub enabled: bool,
    pub in_error: bool,
    pub not_supported: bool,
    pub node: &'a Node,
}

/// The rules of a `GetInboxRules` response, in source priority order.
pub fn source_rules(resp: &Node) -> Vec<SourceRule<'_>> {
    let mut v: Vec<SourceRule<'_>> = resp
        .find("InboxRules")
        .map(|r| r.all("Rule").collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, n)| SourceRule {
            id: n.text_of("RuleId").unwrap_or_default().to_owned(),
            name: n.text_of("DisplayName").unwrap_or_default().to_owned(),
            priority: n.int_of("Priority").unwrap_or(i as i64 + 1),
            enabled: n.bool_of("IsEnabled").unwrap_or(true),
            in_error: n.bool_of("IsInError").unwrap_or(false),
            not_supported: n.bool_of("IsNotSupported").unwrap_or(false),
            node: n,
        })
        .collect();
    v.sort_by_key(|r| r.priority);
    v
}

/// The legacy DNs (`RoutingType` EX) the rules name as recipients, to be resolved on the source.
pub fn legacy_addresses(rules: &[SourceRule<'_>]) -> Vec<String> {
    let mut all = Vec::new();
    for r in rules {
        r.node.find_all("Address", &mut all);
    }
    let mut out: Vec<String> = all
        .into_iter()
        .filter(|a| a.text_of("RoutingType").is_some_and(|t| t.eq_ignore_ascii_case("EX")))
        .filter_map(|a| a.text_of("EmailAddress").map(str::to_owned))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The recipient name in the last component of a legacy DN (`.../cn=Recipients/cn=Accounting` -> `Accounting`; the
/// `<32 hex>-` prefix Exchange puts before the alias is dropped). `None` for anything that is not a DN with a name.
pub fn legacy_dn_name(dn: &str) -> Option<String> {
    let last = dn.rsplit('/').next()?;
    last.get(..3).filter(|p| p.eq_ignore_ascii_case("cn="))?;
    let name = &last[3..];
    let name = match name.split_once('-') {
        Some((h, rest)) if h.len() == 32 && h.chars().all(|c| c.is_ascii_hexdigit()) => rest,
        _ => name,
    };
    let name = name.trim();
    (!name.is_empty() && !name.eq_ignore_ascii_case("recipients")).then(|| name.to_owned())
}

/// Whether any rule has an `AssignCategories` action (then the target needs the `Keywords` named property).
pub fn needs_keywords(rules: &[SourceRule<'_>]) -> bool {
    rules.iter().any(|r| {
        r.node.c("Actions").is_some_and(|a| a.c("AssignCategories").is_some())
            || ["Conditions", "Exceptions"].iter().any(|part| r.node.c(part).is_some_and(|c| c.c("Categories").is_some()))
    })
}

/// Whether any rule has a condition or exception that reads one of the [`named_keys`] properties.
pub fn needs_named(rules: &[SourceRule<'_>]) -> bool {
    rules.iter().any(|r| {
        ["Conditions", "Exceptions"].iter().any(|part| r.node.c(part).is_some_and(|c| ["FlaggedForAction", "IsSigned", "IsReadReceipt"].iter().any(|n| c.c(n).is_some())))
    })
}

/// Identity of the built rule: changes when anything a pass would write changes.
pub fn fingerprint(r: &RuleRow) -> String {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    for part in [r.provider.as_bytes(), r.name.as_bytes(), &r.state.to_le_bytes(), r.condition.as_deref().unwrap_or(&[]), r.actions.as_deref().unwrap_or(&[])] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn tag(id: u16, t: u16) -> PropTag {
    PropTag::new(id, t)
}

fn text(id: u16, s: &str) -> Restriction {
    Restriction::Content { fuzzy: SUBSTRING_IC, tag: tag(id, pt::UNICODE), value: PropValue::Unicode(s.to_owned()) }
}

fn search_key(addr: &str) -> Vec<u8> {
    format!("SMTP:{}\0", addr.to_ascii_uppercase()).into_bytes()
}

fn or(mut v: Vec<Restriction>) -> Restriction {
    if v.len() == 1 { v.remove(0) } else { Restriction::Or(v) }
}

fn and(mut v: Vec<Restriction>) -> Restriction {
    if v.len() == 1 { v.remove(0) } else { Restriction::And(v) }
}

fn eq_bool(id: u16, v: bool) -> Restriction {
    Restriction::Property { op: RELOP_EQ, tag: tag(id, pt::BOOLEAN), value: PropValue::Bool(v) }
}

fn eq_int(id: u16, v: i32) -> Restriction {
    Restriction::Property { op: RELOP_EQ, tag: tag(id, pt::LONG), value: PropValue::I32(v) }
}

/// The id of a named property the target mailbox must have; a dry run has no mailbox and takes a placeholder.
fn need(id: Option<u16>, what: &str, env: &Env) -> M<u16> {
    id.or(env.dry.then_some(0x8000)).ok_or_else(|| format!("the target has no {what} property"))
}

fn is_on(n: &Node) -> bool {
    n.trimmed().eq_ignore_ascii_case("true") || n.trimmed() == "1"
}

fn importance(s: &str) -> Option<i32> {
    match s {
        "Low" => Some(0),
        "Normal" => Some(1),
        "High" => Some(2),
        _ => None,
    }
}

fn sensitivity(s: &str) -> Option<i32> {
    match s {
        "Normal" => Some(0),
        "Personal" => Some(1),
        "Private" => Some(2),
        "Confidential" => Some(3),
        _ => None,
    }
}

type M<T> = Result<T, String>;

fn strings(n: &Node) -> M<Vec<String>> {
    let list: Vec<String> = n.all("String").map(|c| c.trimmed().to_owned()).collect();
    if list.is_empty() || list.iter().any(String::is_empty) {
        return Err(format!("{} has an empty value", n.name));
    }
    if list.iter().any(|s| s.chars().count() > MAX_STRING) {
        return Err(format!("{} has a value longer than {MAX_STRING} characters", n.name));
    }
    Ok(list)
}

/// The SMTP addresses of an `EmailAddressWrapper` list. A non-SMTP address (a legacy DN of the source organization)
/// cannot be matched by exmail: it is reported.
fn addresses(n: &Node, env: &Env) -> M<Vec<String>> {
    let mut out = Vec::new();
    for a in n.all("Address") {
        let addr = a.text_of("EmailAddress").unwrap_or_default();
        let routing = a.text_of("RoutingType").unwrap_or("SMTP");
        if routing.eq_ignore_ascii_case("EX") {
            // A legacy DN of the source organization: the caller resolved it through the source's address book.
            match env.resolved.get(&addr.to_ascii_lowercase()) {
                Some(smtp) => {
                    out.push(smtp.clone());
                    continue;
                }
                None => {
                    return Err(format!(
                        "{} has the EX address {addr}, which is not an SMTP address, and it did not resolve to one in the old address book (recipient deleted, not found or ambiguous)",
                        n.name
                    ));
                }
            }
        }
        if !routing.eq_ignore_ascii_case("SMTP") {
            return Err(format!("{} has the {routing} address {addr}, which is not an SMTP address", n.name));
        }
        if addr.is_empty() || !addr.contains('@') || addr.contains(char::is_whitespace) {
            return Err(format!("{} has the invalid address '{addr}'", n.name));
        }
        out.push(addr.to_owned());
    }
    if out.is_empty() {
        return Err(format!("{} has no address", n.name));
    }
    Ok(out)
}

/// Predicate elements of the EWS schema that Exchange builds a restriction for, but that exmail's delivery cannot
/// evaluate or its `GetInboxRules` cannot show. Importing them would make the rule fire wrongly (or not at all).
fn why_not(name: &str) -> &'static str {
    match name {
        // exmail keeps no message classifications (Get-MessageClassification is empty) and no connected accounts, so a
        // source GUID names nothing here (ex-ews answers MessageClassificationNotFound / ConnectedAccountNotFound).
        "MessageClassifications" => "message classifications are not supported by exmail (it keeps no classification the source GUIDs could name)",
        "FromConnectedAccounts" => "connected accounts are not supported by exmail (it keeps no aggregation subscriptions)",
        // The delivery agent does not supply PidTagAutoForwarded, so the condition would never match.
        "IsAutomaticForward" => "exmail's delivery does not mark a message as automatically forwarded, so the condition could not match",
        _ => "not an element exmail's rules engine knows",
    }
}

/// `ParseDateRangeRuleField`'s time text -> FILETIME.
fn parse_time(s: &str) -> Option<i64> {
    let t = s.trim();
    let dt = chrono::DateTime::parse_from_rfc3339(t).map(|d| d.timestamp_micros()).ok().or_else(|| {
        ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d"]
            .iter()
            .find_map(|f| chrono::NaiveDateTime::parse_from_str(t, f).ok().or_else(|| chrono::NaiveDate::parse_from_str(t, f).ok().and_then(|d| d.and_hms_opt(0, 0, 0))))
            .map(|d| d.and_utc().timestamp_micros())
    })?;
    dt.checked_mul(10)?.checked_add(FILETIME_UNIX_EPOCH)
}

/// One predicate element -> its restriction (`None` for a false boolean, which adds nothing).
/// The `Condition` builders in `Data.Storage` (mirrors ex-ews `predicate`).
fn predicate(n: &Node, part: &str, env: &Env) -> M<Option<Restriction>> {
    let on = is_on(n);
    let bad = |what: &str| format!("{part} {}: {what}", n.name);
    Ok(Some(match n.name.as_str() {
        "ContainsSubjectStrings" => or(strings(n)?.iter().map(|s| text(T_SUBJECT, s)).collect()),
        "ContainsBodyStrings" => or(strings(n)?.iter().map(|s| text(T_BODY, s)).collect()),
        "ContainsHeaderStrings" => or(strings(n)?.iter().map(|s| text(T_HEADERS, s)).collect()),
        "ContainsSubjectOrBodyStrings" => or(strings(n)?.iter().flat_map(|s| [text(T_SUBJECT, s), text(T_BODY, s)]).collect()),
        "ContainsSenderStrings" => or(strings(n)?
            .iter()
            .map(|s| Restriction::Content { fuzzy: 1, tag: tag(T_SENDER_KEY, pt::BINARY), value: PropValue::Binary(s.to_ascii_uppercase().into_bytes()) })
            .collect()),
        "ItemClasses" => or(strings(n)?
            .iter()
            .map(|s| Restriction::Content { fuzzy: PREFIX_IC_LOOSE, tag: tag(T_CLASS, pt::UNICODE), value: PropValue::Unicode(s.clone()) })
            .collect()),
        "FromAddresses" => or(addresses(n, env)?
            .iter()
            .map(|a| Restriction::Property { op: RELOP_EQ, tag: tag(T_SENDER_KEY, pt::BINARY), value: PropValue::Binary(search_key(a)) })
            .collect()),
        "SentToAddresses" => or(addresses(n, env)?
            .iter()
            .map(|a| Restriction::Sub {
                object: 0x0E12,
                inner: Box::new(Restriction::Property { op: RELOP_EQ, tag: tag(T_RECIP_KEY, pt::BINARY), value: PropValue::Binary(search_key(a)) }),
            })
            .collect()),
        "SentToMe" if on => eq_bool(T_TO_ME, true),
        "NotSentToMe" if on => eq_bool(T_TO_ME, false),
        "SentToOrCcMe" if on => eq_bool(T_RECIP_ME, true),
        "SentCcMe" if on => Restriction::And(vec![eq_bool(T_CC_ME, true), eq_bool(T_RECIP_ME, true), eq_bool(T_TO_ME, false)]),
        "SentOnlyToMe" if on => Restriction::And(vec![
            eq_bool(T_TO_ME, true),
            Restriction::Not(Box::new(Restriction::Content { fuzzy: 1, tag: tag(T_DISPLAY_TO, pt::UNICODE), value: PropValue::Unicode(";".into()) })),
            Restriction::Property { op: RELOP_EQ, tag: tag(T_DISPLAY_CC, pt::UNICODE), value: PropValue::Unicode(String::new()) },
        ]),
        "HasAttachments" => Restriction::Bitmask { nez: on, tag: tag(T_FLAGS, pt::LONG), mask: 0x10 },
        "SentToMe" | "NotSentToMe" | "SentToOrCcMe" | "SentCcMe" | "SentOnlyToMe" => return Ok(None),
        "Importance" => eq_int(T_IMPORTANCE, importance(n.trimmed()).ok_or_else(|| bad(&format!("invalid value '{}'", n.trimmed())))?),
        "Sensitivity" => eq_int(T_SENSITIVITY, sensitivity(n.trimmed()).ok_or_else(|| bad(&format!("invalid value '{}'", n.trimmed())))?),
        "WithinSizeRange" => {
            let min = n.int_of("MinimumSize");
            let max = n.int_of("MaximumSize");
            if min.is_none() && max.is_none() {
                return Err(bad("no size given"));
            }
            if min.is_some_and(|v| v < 0) || max.is_some_and(|v| v < 0) {
                return Err(bad("negative size"));
            }
            if let (Some(a), Some(b)) = (min, max)
                && a > b
            {
                return Err(bad("minimum above maximum"));
            }
            let bound = |op, kb: i64| Restriction::Property { op, tag: tag(T_SIZE, pt::LONG), value: PropValue::I32((kb.clamp(0, 2_097_151) * 1024) as i32) };
            and(min.map(|v| bound(RELOP_GT, v)).into_iter().chain(max.map(|v| bound(RELOP_LT, v))).collect())
        }
        // One property restriction for one category, an AND for several.
        "Categories" => {
            let id = need(env.keywords, "Keywords", env)?;
            and(strings(n)?.iter().map(|s| Restriction::Property { op: RELOP_EQ, tag: tag(id, pt::MV | pt::UNICODE), value: PropValue::Unicode(s.clone()) }).collect())
        }
        // A recipient restriction over an OR of search-key substrings.
        "ContainsRecipientStrings" => {
            let contents: Vec<Restriction> = strings(n)?
                .iter()
                .map(|s| {
                    let key: Vec<u8> = s.to_uppercase().chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect();
                    Restriction::Content { fuzzy: 1, tag: tag(T_RECIP_KEY, pt::BINARY), value: PropValue::Binary(key) }
                })
                .collect();
            Restriction::Sub { object: 0x0E12, inner: Box::new(or(contents)) }
        }
        "FlaggedForAction" => {
            let Some((_, text)) = FLAGGED.iter().find(|(name, _)| *name == n.trimmed()) else {
                return Err(bad(&format!("invalid value '{}'", n.trimmed())));
            };
            let status = eq_int(T_FLAG_STATUS, FLAG_STATUS_FLAGGED);
            if n.trimmed() == "Any" {
                status
            } else {
                let id = need(env.flag_request, "FlagRequest", env)?;
                Restriction::And(vec![status, Restriction::Property { op: RELOP_EQ, tag: tag(id, pt::UNICODE), value: PropValue::Unicode((*text).to_owned()) }])
            }
        }
        "WithinDateRange" => {
            let given = |name: &str| n.text_of(name).map(str::trim).filter(|s| !s.is_empty());
            let (start, end) = (given("StartDateTime"), given("EndDateTime"));
            if start.is_none() && end.is_none() {
                return Err(bad("no start or end given"));
            }
            let parse = |t: Option<&str>| t.map(|t| parse_time(t).ok_or_else(|| bad(&format!("invalid date '{t}'")))).transpose();
            let (a, b) = (parse(start)?, parse(end)?);
            if let (Some(x), Some(y)) = (a, b)
                && x > y
            {
                return Err(bad("start after end"));
            }
            let bound = |op, ft: i64| Restriction::Property { op, tag: tag(T_DELIVERY_TIME, pt::SYSTIME), value: PropValue::SysTime(ft.max(0) as u64) };
            and(b.map(|v| bound(RELOP_LT, v)).into_iter().chain(a.map(|v| bound(RELOP_GT, v))).collect())
        }
        name if CLASS_PREDICATES.iter().any(|(p, _)| *p == name) => {
            if !on {
                return Ok(None);
            }
            let classes = CLASS_PREDICATES.iter().find(|(p, _)| *p == name).map_or(&[][..], |(_, c)| *c);
            let flags = if name == "IsEncrypted" { IC_LOOSE } else { PREFIX_IC_LOOSE };
            Restriction::Or(classes.iter().map(|c| Restriction::Content { fuzzy: flags, tag: tag(T_CLASS, pt::UNICODE), value: PropValue::Unicode((*c).to_owned()) }).collect())
        }
        "IsNDR" if on => {
            let content = |fuzzy, s: &str| Restriction::Content { fuzzy, tag: tag(T_CLASS, pt::UNICODE), value: PropValue::Unicode(s.to_owned()) };
            Restriction::And(vec![content(PREFIX_IC, "REPORT"), content(SUBSTRING_IC, ".NDR")])
        }
        "IsReadReceipt" | "IsSigned" if on => {
            let (id, what) = if n.name == "IsSigned" { (env.signed, "IsSigned") } else { (env.read_receipt, "IsReadReceipt") };
            Restriction::Property { op: RELOP_EQ, tag: tag(need(id, what, env)?, pt::BOOLEAN), value: PropValue::Bool(true) }
        }
        // A predicate set to false (an unchecked box) restricts nothing.
        other if matches!(other, "IsAutomaticForward" | "IsNDR" | "IsReadReceipt" | "IsSigned") && !on && !n.trimmed().is_empty() => {
            return Ok(None);
        }
        other => return Err(bad(why_not(other))),
    }))
}

fn recipients(addrs: &[String]) -> ActionData {
    ActionData::Recipients(
        addrs
            .iter()
            .map(|a| {
                vec![
                    (tag(0x3001, pt::UNICODE), PropValue::Unicode(a.clone())),
                    (tag(0x3002, pt::UNICODE), PropValue::Unicode("SMTP".into())),
                    (tag(0x3003, pt::UNICODE), PropValue::Unicode(a.clone())),
                    (tag(0x39FE, pt::UNICODE), PropValue::Unicode(a.clone())),
                    (tag(0x0C15, pt::LONG), PropValue::I32(1)),
                ]
            })
            .collect(),
    )
}

/// The target folder an action names: a migrated folder by its source id, or a distinguished one.
fn target_folder(n: &Node, env: &Env) -> M<i64> {
    let t = n.children.iter().find(|c| matches!(c.name.as_str(), "FolderId" | "DistinguishedFolderId")).ok_or_else(|| format!("{} names no folder", n.name))?;
    let id = t.attr("Id").unwrap_or_default();
    let row = if t.name == "DistinguishedFolderId" { env.distinguished.get(&id.to_ascii_lowercase()).copied() } else { env.folders.get(id).copied() };
    match row {
        Some(r) => Ok(r),
        None if env.dry => Ok(0),
        None => Err(format!("{} names a folder that was not migrated (excluded or not copied)", n.name)),
    }
}

struct Built {
    actions: Vec<RuleAction>,
    exit: bool,
    provider: &'static str,
}

fn build_actions(a: &Node, env: &Env) -> M<Built> {
    let mut b = Built { actions: Vec::new(), exit: false, provider: PROVIDER_OLK };
    let fwd = |flavor, addrs: &[String]| RuleAction { kind: op::FORWARD, flavor, flags: 0, data: recipients(addrs) };
    for n in &a.children {
        let on = is_on(n);
        match n.name.as_str() {
            "MoveToFolder" | "CopyToFolder" => {
                let row = target_folder(n, env)?;
                b.actions.push(RuleAction::to_folder(if n.name == "CopyToFolder" { op::COPY } else { op::MOVE }, row));
            }
            "Delete" if on => {
                let row = env.distinguished.get("deleteditems").copied().or(env.dry.then_some(0)).ok_or("the target has no Deleted Items folder")?;
                b.exit = true;
                b.actions.push(RuleAction::to_folder(op::MOVE, row));
            }
            "PermanentDelete" if on => {
                b.exit = true;
                b.actions.push(RuleAction { kind: op::DELETE, flavor: 0, flags: 0, data: ActionData::None });
            }
            "MarkAsRead" if on => {
                b.provider = PROVIDER_14;
                b.actions.push(RuleAction { kind: op::MARK_AS_READ, flavor: 0, flags: 0, data: ActionData::None });
            }
            "StopProcessingRules" if on => b.exit = true,
            "Delete" | "PermanentDelete" | "MarkAsRead" | "StopProcessingRules" => {}
            "MarkImportance" => {
                let v = importance(n.trimmed()).ok_or_else(|| format!("MarkImportance has the invalid value '{}'", n.trimmed()))?;
                b.provider = PROVIDER_14;
                b.actions.push(RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(tag(T_IMPORTANCE, pt::LONG), PropValue::I32(v)) });
            }
            "AssignCategories" => {
                let list = strings(n)?;
                let id = env.keywords.ok_or("the target has no Keywords property")?;
                b.provider = PROVIDER_14;
                b.actions.push(RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(tag(id, pt::UNICODE | pt::MV), PropValue::MvUnicode(list)) });
            }
            "ForwardToRecipients" | "ForwardAsAttachmentToRecipients" | "RedirectToRecipients" => {
                let list = addresses(n, env)?;
                let flavor = match n.name.as_str() {
                    "ForwardToRecipients" => 0,
                    "ForwardAsAttachmentToRecipients" => rule::FWD_AS_ATTACHMENT,
                    _ => rule::FWD_PRESERVE_SENDER | rule::FWD_DO_NOT_MUNGE,
                };
                b.actions.push(fwd(flavor, &list));
            }
            "SendSMSAlertToRecipients" => return Err("action SendSMSAlertToRecipients is not supported by exmail".into()),
            // The id names the source's template: it becomes the copy in the target Inbox.
            "ServerReplyWithMessage" => {
                let id = n.attr("Id").unwrap_or_default();
                let Some(&(inbox, item, guid)) = env.templates.by_src.get(id) else {
                    return Err("action ServerReplyWithMessage names a template message that was not found in the source Inbox".into());
                };
                b.actions.push(RuleAction {
                    kind: op::REPLY,
                    flavor: 0,
                    flags: 0,
                    data: ActionData::Reply { folder: ex_rules::ids::fid_for_folder_row(inbox), message: ex_rules::ids::mid_for_item_row(item), guid: guid.unwrap_or_default() },
                });
            }
            other => return Err(format!("unknown action {other}")),
        }
    }
    if b.actions.is_empty() && !b.exit {
        return Err("the rule has no action".into());
    }
    Ok(b)
}

/// Builds the stored rule (`id`, `folder_id` and `sequence` left for the caller), or says why the rule cannot be
/// imported.
pub fn map_rule(src: &SourceRule<'_>, env: &Env) -> M<RuleRow> {
    if src.not_supported {
        return Err("the source marks the rule IsNotSupported: EWS does not expose its conditions or actions (for example a rule made by Outlook that EWS cannot express)".into());
    }
    if src.name.is_empty() {
        return Err("the rule has no name".into());
    }
    if src.name.chars().count() > MAX_NAME {
        return Err(format!("the name is longer than {MAX_NAME} characters"));
    }
    let mut parts = Vec::new();
    if let Some(c) = src.node.c("Conditions") {
        for n in &c.children {
            parts.extend(predicate(n, "condition", env)?);
        }
    }
    if let Some(e) = src.node.c("Exceptions") {
        for n in &e.children {
            parts.extend(predicate(n, "exception", env)?.map(|r| Restriction::Not(Box::new(r))));
        }
    }
    // No predicates is `Exist(PR_MESSAGE_CLASS)`, which matches every message.
    let cond = if parts.is_empty() { Restriction::Exist(tag(T_CLASS, pt::UNICODE)) } else { and(parts) };
    let actions = src.node.c("Actions").ok_or("the rule has no actions")?;
    let built = build_actions(actions, env)?;
    let mut st = if src.enabled { state::ENABLED } else { 0 };
    if built.exit {
        st |= state::EXIT_AFTER_EXECUTION;
    }
    if src.in_error {
        st |= state::ERROR;
    }
    let condition = cond.to_bytes();
    let actions = rule::encode_actions(&built.actions);
    if condition.len() > rule::MAX_BLOB || actions.len() > rule::MAX_BLOB {
        return Err("the rule is too large".into());
    }
    Ok(RuleRow { id: 0, folder_id: 0, sequence: 0, state: st, user_flags: 0, level: 0, provider: built.provider.to_owned(), name: src.name.clone(), provider_data: provider_data(), condition: Some(condition), actions: Some(actions) })
}

fn provider_data() -> Vec<u8> {
    let filetime = chrono::Utc::now().timestamp() * 10_000_000 + 116_444_736_000_000_000;
    let mut w = ex_rules::wire::Writer::new();
    w.u32(1).u32(0).bytes(&filetime.to_le_bytes());
    w.into_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::parse;

    fn env<'a>(folders: &'a HashMap<String, i64>, dist: &'a HashMap<String, i64>) -> Env<'a> {
        Env { folders, distinguished: dist, keywords: Some(0x8001), flag_request: Some(0x8002), read_receipt: Some(0x8003), signed: Some(0x8004), dry: false, resolved: Box::leak(Box::new(HashMap::from([("/o=org/cn=recipients/cn=bob".to_owned(), "bob@x.test".to_owned())]))), templates: Box::leak(Box::default()) }
    }

    fn map(xml: &str) -> M<RuleRow> {
        let folders = HashMap::from([("SRC-ARCHIVE".to_owned(), 77)]);
        let dist = HashMap::from([("deleteditems".to_owned(), 5), ("inbox".to_owned(), 1)]);
        let doc = parse(format!("<GetInboxRulesResponse><InboxRules>{xml}</InboxRules></GetInboxRulesResponse>").as_bytes()).unwrap();
        let rules = source_rules(&doc);
        map_rule(&rules[0], &env(&folders, &dist))
    }

    fn rule(inner: &str) -> String {
        format!("<Rule><RuleId>R1</RuleId><DisplayName>My rule</DisplayName><Priority>1</Priority><IsEnabled>true</IsEnabled>{inner}</Rule>")
    }

    #[test]
    fn conditions_exceptions_and_actions_become_a_restriction_and_rule_actions() {
        let r = map(&rule(
            "<Conditions><ContainsSubjectStrings><String>invoice</String><String>bill</String></ContainsSubjectStrings><FromAddresses><Address><Name>B</Name><EmailAddress>bob@x.test</EmailAddress><RoutingType>SMTP</RoutingType></Address></FromAddresses><HasAttachments>true</HasAttachments></Conditions>\
             <Exceptions><SentCcMe>true</SentCcMe></Exceptions>\
             <Actions><MoveToFolder><FolderId Id=\"SRC-ARCHIVE\" ChangeKey=\"x\"/></MoveToFolder><MarkAsRead>true</MarkAsRead><StopProcessingRules>true</StopProcessingRules></Actions>",
        ))
        .unwrap();
        assert_eq!(r.provider, PROVIDER_14);
        assert_eq!(r.state, state::ENABLED | state::EXIT_AFTER_EXECUTION);
        let cond = Restriction::read(&mut ex_rules::wire::Reader::new(r.condition.as_deref().unwrap())).unwrap();
        let Restriction::And(v) = cond else { panic!("{cond:?}") };
        assert_eq!(v.len(), 4);
        assert!(matches!(&v[0], Restriction::Or(o) if o.len() == 2));
        assert!(matches!(&v[2], Restriction::Bitmask { nez: true, mask: 0x10, .. }));
        assert!(matches!(&v[3], Restriction::Not(_)));
        let acts = rule::parse_actions(r.actions.as_deref().unwrap()).unwrap();
        assert_eq!(acts.len(), 2);
        assert_eq!((acts[0].kind, acts[0].folder_row()), (op::MOVE, Some(77)));
        assert_eq!(acts[1].kind, op::MARK_AS_READ);
    }

    #[test]
    fn no_predicates_match_every_message_and_delete_moves_to_deleted_items() {
        let r = map(&rule("<Actions><Delete>true</Delete></Actions>")).unwrap();
        assert_eq!(r.provider, PROVIDER_OLK);
        let cond = Restriction::read(&mut ex_rules::wire::Reader::new(r.condition.as_deref().unwrap())).unwrap();
        assert!(matches!(cond, Restriction::Exist(_)));
        let acts = rule::parse_actions(r.actions.as_deref().unwrap()).unwrap();
        assert_eq!((acts[0].kind, acts[0].folder_row()), (op::MOVE, Some(5)));
        assert_eq!(r.state, state::ENABLED | state::EXIT_AFTER_EXECUTION);
    }

    #[test]
    fn disabled_stays_disabled_and_forward_flavours_follow_exchange() {
        let xml = "<Rule><RuleId>R</RuleId><DisplayName>f</DisplayName><Priority>2</Priority><IsEnabled>false</IsEnabled><Actions>\
            <ForwardToRecipients><Address><EmailAddress>a@x.test</EmailAddress></Address></ForwardToRecipients>\
            <RedirectToRecipients><Address><EmailAddress>b@x.test</EmailAddress></Address></RedirectToRecipients>\
            <ForwardAsAttachmentToRecipients><Address><EmailAddress>c@x.test</EmailAddress></Address></ForwardAsAttachmentToRecipients>\
            <AssignCategories><String>Red</String></AssignCategories><MarkImportance>High</MarkImportance><PermanentDelete>false</PermanentDelete></Actions></Rule>";
        let r = map(xml).unwrap();
        assert_eq!(r.state & state::ENABLED, 0);
        let acts = rule::parse_actions(r.actions.as_deref().unwrap()).unwrap();
        assert_eq!(acts.len(), 5);
        assert_eq!(acts[0].flavor, 0);
        assert_eq!(acts[1].flavor, rule::FWD_PRESERVE_SENDER | rule::FWD_DO_NOT_MUNGE);
        assert_eq!(acts[2].flavor, rule::FWD_AS_ATTACHMENT);
    }

    #[test]
    fn legacy_dn_recipients_use_the_resolved_smtp_address() {
        let r = map(&rule(
            "<Conditions><SentToAddresses><Address><Name>Bob</Name><EmailAddress>/O=Org/CN=Recipients/CN=Bob</EmailAddress><RoutingType>EX</RoutingType></Address></SentToAddresses></Conditions>\
             <Actions><ForwardToRecipients><Address><EmailAddress>/o=org/cn=recipients/cn=bob</EmailAddress><RoutingType>EX</RoutingType></Address></ForwardToRecipients></Actions>",
        ))
        .unwrap();
        let cond = Restriction::read(&mut ex_rules::wire::Reader::new(r.condition.as_deref().unwrap())).unwrap();
        let Restriction::Sub { inner, .. } = cond else { panic!("{cond:?}") };
        let Restriction::Property { value: PropValue::Binary(k), .. } = *inner else { panic!() };
        assert_eq!(k, b"SMTP:BOB@X.TEST\0");
    }

    #[test]
    fn size_range_uses_kilobyte_bounds() {
        let r = map(&rule("<Conditions><WithinSizeRange><MinimumSize>10</MinimumSize><MaximumSize>20</MaximumSize></WithinSizeRange></Conditions><Actions><MarkAsRead>true</MarkAsRead></Actions>")).unwrap();
        let cond = Restriction::read(&mut ex_rules::wire::Reader::new(r.condition.as_deref().unwrap())).unwrap();
        let Restriction::And(v) = cond else { panic!() };
        assert!(matches!(&v[0], Restriction::Property { op: RELOP_GT, value: PropValue::I32(10240), .. }));
        assert!(matches!(&v[1], Restriction::Property { op: RELOP_LT, value: PropValue::I32(20480), .. }));
    }

    #[test]
    fn what_cannot_be_imported_is_reported_with_a_reason() {
        let act = "<Actions><MarkAsRead>true</MarkAsRead></Actions>";
        for (inner, needle) in [
            (format!("<Conditions><WithinDateRange><StartDateTime>2026-03-01T00:00:00Z</StartDateTime><EndDateTime>2026-01-01T00:00:00Z</EndDateTime></WithinDateRange></Conditions>{act}"), "start after end"),
            (format!("<Conditions><MessageClassifications><String>x</String></MessageClassifications></Conditions>{act}"), "classification"),
            (format!("<Exceptions><FromConnectedAccounts><String>x</String></FromConnectedAccounts></Exceptions>{act}"), "connected accounts"),
            (format!("<Conditions><IsAutomaticForward>true</IsAutomaticForward></Conditions>{act}"), "automatically forwarded"),
            (format!("<Conditions><FlaggedForAction>Bogus</FlaggedForAction></Conditions>{act}"), "invalid value"),
            (format!("<Conditions><FromAddresses><Address><EmailAddress>/o=Org/cn=x</EmailAddress><RoutingType>EX</RoutingType></Address></FromAddresses></Conditions>{act}"), "did not resolve"),
            (format!("<Conditions><FromAddresses><Address><EmailAddress>x</EmailAddress><RoutingType>X400</RoutingType></Address></FromAddresses></Conditions>{act}"), "not an SMTP"),
            ("<Actions><MoveToFolder><FolderId Id=\"UNKNOWN\"/></MoveToFolder></Actions>".to_owned(), "not migrated"),
            ("<Actions><ServerReplyWithMessage Id=\"x\"/></Actions>".to_owned(), "ServerReplyWithMessage"),
            ("<Actions><SendSMSAlertToRecipients/></Actions>".to_owned(), "SendSMS"),
            ("<Conditions><SentToMe>true</SentToMe></Conditions>".to_owned(), "no actions"),
        ] {
            let e = map(&rule(&inner)).unwrap_err();
            assert!(e.contains(needle), "{needle}: {e}");
        }
        // Unchecked boxes restrict nothing; a source-side IsNotSupported rule carries nothing to import.
        assert!(map(&rule(&format!("<Conditions><IsNDR>false</IsNDR></Conditions>{act}"))).is_ok());
        let e = map("<Rule><RuleId>R</RuleId><DisplayName>x</DisplayName><Priority>1</Priority><IsEnabled>true</IsEnabled><IsNotSupported>true</IsNotSupported></Rule>").unwrap_err();
        assert!(e.contains("IsNotSupported"));
    }

    fn cond(xml: &str) -> Restriction {
        let r = map(&rule(&format!("{xml}<Actions><MarkAsRead>true</MarkAsRead></Actions>"))).unwrap();
        Restriction::read(&mut ex_rules::wire::Reader::new(r.condition.as_deref().unwrap())).unwrap()
    }

    #[test]
    fn conditions_exmail_evaluates_at_delivery_are_migrated() {
        // message type: an OR of class prefixes; an exception is a NOT
        let Restriction::Or(v) = cond("<Conditions><IsMeetingRequest>true</IsMeetingRequest></Conditions>") else { panic!() };
        assert_eq!(v.len(), 2);
        assert!(matches!(cond("<Exceptions><IsNDR>true</IsNDR></Exceptions>"), Restriction::Not(_)));
        // delivery-time range: both bounds on PidTagMessageDeliveryTime
        let Restriction::And(v) = cond("<Conditions><WithinDateRange><StartDateTime>2026-01-01T00:00:00Z</StartDateTime><EndDateTime>2026-02-01T00:00:00Z</EndDateTime></WithinDateRange></Conditions>") else { panic!() };
        assert!(matches!(&v[0], Restriction::Property { op: RELOP_LT, value: PropValue::SysTime(_), .. }));
        assert!(matches!(&v[1], Restriction::Property { op: RELOP_GT, value: PropValue::SysTime(_), .. }));
        // categories and flags read the named properties of the target mailbox
        assert!(matches!(cond("<Conditions><Categories><String>Red</String></Categories></Conditions>"), Restriction::Property { tag, .. } if tag.id() == 0x8001));
        let Restriction::And(v) = cond("<Conditions><FlaggedForAction>Reply</FlaggedForAction></Conditions>") else { panic!() };
        assert!(matches!(&v[1], Restriction::Property { tag, value: PropValue::Unicode(t), .. } if tag.id() == 0x8002 && t == "Reply"));
        assert!(matches!(cond("<Conditions><IsSigned>true</IsSigned></Conditions>"), Restriction::Property { tag, .. } if tag.id() == 0x8004));
        assert!(matches!(cond("<Conditions><ContainsRecipientStrings><String>bob</String></ContainsRecipientStrings></Conditions>"), Restriction::Sub { object: 0x0E12, .. }));
    }

    #[test]
    fn fingerprint_changes_with_the_rule_but_not_the_provider_data() {
        let a = map(&rule("<Actions><MarkAsRead>true</MarkAsRead></Actions>")).unwrap();
        let b = map(&rule("<Actions><MarkAsRead>true</MarkAsRead></Actions>")).unwrap();
        let c = map(&rule("<Actions><Delete>true</Delete></Actions>")).unwrap();
        assert_eq!(fingerprint(&a), fingerprint(&b));
        assert_ne!(fingerprint(&a), fingerprint(&c));
    }
}
