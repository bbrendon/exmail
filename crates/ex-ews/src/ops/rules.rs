//! GetInboxRules / UpdateInboxRules over the mailbox's rule table.
//!
//! A rule written here is an ordinary store rule: Outlook's rule table (RopGetRulesTable) shows it and delivery runs it.
//! Rules this module cannot express are returned as `IsNotSupported` and only their priority and enabled flag can change.

use crate::{
    Ctx,
    access::need,
    error::{EwsError, R},
    ids,
    render::resolve_folder,
    xml::{NS_M, NS_T, Node, Out},
};
use ex_rules::props::{PropTag, PropValue, pt};
use ex_rules::restrict::{RELOP_EQ, RELOP_GE, RELOP_GT, RELOP_LE, RELOP_LT, Restriction};
use ex_rules::rule::{self, ActionData, RuleAction, op, state};
use ex_store::{FolderRole, NamedPropKey, RuleRow};
use std::collections::HashSet;

const PS_PUBLIC_STRINGS: uuid::Uuid = uuid::Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046);
const MAX_NAME: usize = 256;
const MAX_STRING: usize = 255;
const MAX_ITEM_CLASS: usize = 128;
const MAX_OPERATIONS: usize = 256;
const PROVIDER_OLK: &str = "RuleOrganizer";
const PROVIDER_14: &str = "ExchangeMailboxRules14";

// Content fuzzy levels: SubString, Prefix; high word IgnoreCase / Loose.
const SUBSTRING_IC: u32 = 0x0001_0001;
const PREFIX_IC_LOOSE: u32 = 0x0005_0002;
const IC_LOOSE: u32 = 0x0005_0000;
const PREFIX_IC: u32 = 0x0001_0002;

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
const T_AUTO_FORWARDED: u16 = 0x0005;
const PS_COMMON: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
const PS_MESSAGING: uuid::Uuid = uuid::Uuid::from_u128(0x41f2_8f13_83f4_4114_a584_eedb_5a6b_0bff);
/// `Rule.NamedDefinitions`: the named properties the conditions read.
const NAMED_KEYS: [fn() -> NamedPropKey; 6] = [keywords_key, flag_request_key, classified_key, classification_guid_key, read_receipt_key, signed_key];

fn tag(id: u16, t: u16) -> PropTag {
    PropTag::new(id, t)
}

fn text(id: u16, s: &str) -> Restriction {
    Restriction::Content { fuzzy: SUBSTRING_IC, tag: tag(id, pt::UNICODE), value: PropValue::Unicode(s.to_owned()) }
}

fn search_key(addr: &str) -> Vec<u8> {
    format!("SMTP:{}\0", addr.to_ascii_uppercase()).into_bytes()
}

/// The named property behind the `Categories` predicate and the `AssignCategories` action (`InternalSchema.Categories`).
fn keywords_key() -> NamedPropKey {
    NamedPropKey::Name { guid: PS_PUBLIC_STRINGS, name: "Keywords".into() }
}

fn flag_request_key() -> NamedPropKey {
    NamedPropKey::Lid { guid: PS_COMMON, lid: 34096 }
}
fn classified_key() -> NamedPropKey {
    NamedPropKey::Lid { guid: PS_COMMON, lid: 34229 }
}
fn classification_guid_key() -> NamedPropKey {
    NamedPropKey::Lid { guid: PS_COMMON, lid: 34232 }
}
fn read_receipt_key() -> NamedPropKey {
    NamedPropKey::Name { guid: PS_MESSAGING, name: "IsReadReceipt".into() }
}
fn signed_key() -> NamedPropKey {
    NamedPropKey::Name { guid: PS_MESSAGING, name: "IsSigned".into() }
}

/// The ids of the named properties a rule's conditions use, in this mailbox (`None`: not created yet).
#[derive(Clone, Copy, Default)]
struct Names {
    keywords: Option<u16>,
    flag_request: Option<u16>,
    classified: Option<u16>,
    classification_guid: Option<u16>,
    read_receipt: Option<u16>,
    signed: Option<u16>,
}

/// `create[i]`: the property of `NAMED_KEYS[i]` is made when the mailbox has none.
async fn names(ctx: &Ctx, create: [bool; 6]) -> R<Names> {
    let mut ids = [None; 6];
    for (i, key) in NAMED_KEYS.iter().enumerate() {
        ids[i] = ctx.store().named_property_ids(ctx.aid(), &[key()], create[i]).await?.into_iter().next().flatten();
    }
    Ok(Names { keywords: ids[0], flag_request: ids[1], classified: ids[2], classification_guid: ids[3], read_receipt: ids[4], signed: ids[5] })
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

// ------------------------------------------------------------------ validation errors

struct VErr {
    field: String,
    code: &'static str,
    value: String,
}

/// The `RuleValidationError.ErrorMessage` of a code, formatted like `CoreResources.RuleError*`. `FieldValue` holds the offending value (and, for a size range, its bounds).
fn message_of(e: &VErr) -> String {
    match e.code {
        "EmptyValueFound" => "The value must not be empty.".into(),
        "InvalidValue" => "The value isn't valid.".into(),
        "DuplicatedPriority" => "Another rule in the request has the same priority.".into(),
        "RuleNotFound" => "The rule was not found.".into(),
        "CreateWithRuleId" => "The create rule operation shouldn't have the rule ID set in the request.".into(),
        "MissingParameter" => "The required parameter is missing.".into(),
        "MissingAction" => "Please choose at least one action.".into(),
        "MissingRangeValue" => "Please choose at least one end of the range.".into(),
        "StringValueTooBig" => {
            let max = if e.field == "DisplayName" {
                MAX_NAME
            } else if e.field.ends_with(":ItemClasses") {
                MAX_ITEM_CLASS
            } else {
                MAX_STRING
            };
            format!("The string is too long. The maximum allowed length is {max} characters.")
        }
        "InvalidSizeRange" => match e.value.split_once(',') {
            Some((min, max)) => format!("The size range is invalid. The minimum size {min} is greater than the maximum size {max}."),
            None => "The size range is invalid.".into(),
        },
        "FolderDoesNotExist" => "The specified folder doesn't exist.".into(),
        "InvalidAddress" => "The address isn't valid.".into(),
        "InvalidDateRange" => match e.value.split_once(',') {
            Some((a, b)) => format!("The date range is invalid. Start date {a} is later than end date {b}."),
            None => "The date range is invalid.".into(),
        },
        "MessageClassificationNotFound" => "The message classification wasn't found.".into(),
        "ConnectedAccountNotFound" => "The specified subscription was not found.".into(),
        "SizeLessThanZero" => "The size that's specified can't be less than zero.".into(),
        "NotSettable" => "The field is automatically generated and can't be set.".into(),
        "DuplicatedOperationOnTheSameRule" => "There is another rule operation for the same rule in the request.".into(),
        "UnexpectedError" => "An unexpected error occurred.".into(),
        "UnsupportedRule" => "The operation on this unsupported rule is not allowed.".into(),
        _ => "The rule operation failed.".into(),
    }
}

// ------------------------------------------------------------------ building a rule from XML

/// A string list (`ArrayOfStringsType`); the list must not be
/// empty, no element may be empty, and every element's length must be strictly less than `max`.
fn strings(n: &Node, field: &str, max: usize, errs: &mut Vec<VErr>) -> Vec<String> {
    let list: Vec<String> = n.children.iter().filter(|c| c.name == "String").map(|c| c.text.trim().to_owned()).collect();
    if list.is_empty() || list.iter().any(String::is_empty) {
        errs.push(VErr { field: field.to_owned(), code: "EmptyValueFound", value: String::new() });
    } else if let Some(long) = list.iter().find(|s| s.encode_utf16().count() >= max) {
        errs.push(VErr { field: field.to_owned(), code: "StringValueTooBig", value: long.clone() });
    }
    list
}

fn addresses(n: &Node, field: &str, errs: &mut Vec<VErr>) -> Vec<String> {
    let mut out = Vec::new();
    for a in n.children.iter().filter(|c| c.name == "Address") {
        let addr = a.t_text("EmailAddress").unwrap_or_default().trim().to_owned();
        if addr.is_empty() {
            errs.push(VErr { field: field.to_owned(), code: "EmptyValueFound", value: String::new() });
        } else if !addr.contains('@') || addr.contains(char::is_whitespace) {
            errs.push(VErr { field: field.to_owned(), code: "InvalidAddress", value: addr });
        } else {
            out.push(addr);
        }
    }
    if out.is_empty() && !errs.iter().any(|e| e.field == field) {
        errs.push(VErr { field: field.to_owned(), code: "EmptyValueFound", value: String::new() });
    }
    out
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


// ------------------------------------------------------------------ message types, flags, dates

/// `FlaggedForActionType` as the EWS element says it, with the text Exchange stores in the condition
/// (`LocalizedDescriptionAttribute.FromEnum(RequestedAction)`, the en-US `ClientStrings.RequestedAction*`).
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

const FLAG_STATUS_FLAGGED: i32 = 2;

/// The message classes of the `Is*` predicates that `FormsCondition` matches
/// (`ApprovalRequestCondition`, `MarkedAsOofCondition`, `MeetingMessageCondition`, `MeetingResponseCondition`,
/// `PermissionControlledCondition`, `VoicemailCondition`, `EncryptedCondition`).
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

fn class_restriction(name: &str, classes: &[&str]) -> Restriction {
    let flags = if name == "IsEncrypted" { IC_LOOSE } else { PREFIX_IC_LOOSE };
    Restriction::Or(classes.iter().map(|c| Restriction::Content { fuzzy: flags, tag: tag(T_CLASS, pt::UNICODE), value: PropValue::Unicode((*c).to_owned()) }).collect())
}

fn ndr_restriction() -> Restriction {
    let content = |fuzzy, s: &str| Restriction::Content { fuzzy, tag: tag(T_CLASS, pt::UNICODE), value: PropValue::Unicode(s.to_owned()) };
    Restriction::And(vec![content(PREFIX_IC, "REPORT"), content(SUBSTRING_IC, ".NDR")])
}

fn is_ndr(v: &[Restriction]) -> bool {
    matches!(v, [Restriction::Content { fuzzy: PREFIX_IC, tag: a, value: PropValue::Unicode(x) }, Restriction::Content { fuzzy: SUBSTRING_IC, tag: b, value: PropValue::Unicode(y) }]
        if a.id() == T_CLASS && b.id() == T_CLASS && x.eq_ignore_ascii_case("REPORT") && y.eq_ignore_ascii_case(".NDR"))
}

/// A named boolean property equal to true (`ReadReceiptCondition`, `SignedCondition`).
fn named_true(id: u16) -> Restriction {
    eq_bool(id, true)
}

const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// `ExDateTimeConverter.ParseTimeZoneRelated`: an offset or `Z` time is absolute; a time without either is in the request
/// time zone, which is UTC here.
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

fn time_text(ft: i64, tz: &crate::RequestZone) -> String {
    let micros = (ft - FILETIME_UNIX_EPOCH) / 10;
    chrono::DateTime::from_timestamp_micros(micros).map_or_else(String::new, |d| tz.xsd(d))
}

/// `Condition.CreateOneOrTwoTimesRestrictions`: the delivery time before the end (LT), then after the start (GT).
fn date_restriction(start: Option<i64>, end: Option<i64>) -> Restriction {
    let bound = |op, ft: i64| Restriction::Property { op, tag: tag(T_DELIVERY_TIME, pt::SYSTIME), value: PropValue::SysTime(ft.max(0) as u64) };
    and(end.map(|v| bound(RELOP_LT, v)).into_iter().chain(start.map(|v| bound(RELOP_GT, v))).collect())
}

/// The list must not be empty, no element may be empty or not a GUID.
fn guid_list(n: &Node, field: &str, errs: &mut Vec<VErr>) -> Vec<String> {
    let list: Vec<String> = n.children.iter().filter(|c| c.name == "String").map(|c| c.text.trim().to_owned()).collect();
    if list.is_empty() {
        errs.push(VErr { field: field.to_owned(), code: "EmptyValueFound", value: String::new() });
        return list;
    }
    let mut ok = Vec::new();
    for g in list {
        if g.is_empty() {
            errs.push(VErr { field: field.to_owned(), code: "EmptyValueFound", value: String::new() });
        } else if uuid::Uuid::parse_str(&g).is_err() {
            errs.push(VErr { field: field.to_owned(), code: "InvalidValue", value: g });
        } else {
            ok.push(g);
        }
    }
    ok
}

/// One predicate element -> its restriction (`None` for a false boolean, which adds nothing).
fn predicate(n: &Node, prefix: &str, nm: Names, errs: &mut Vec<VErr>) -> Option<Restriction> {
    let field = format!("{prefix}:{}", n.name);
    let on = n.trimmed().eq_ignore_ascii_case("true") || n.trimmed() == "1";
    Some(match n.name.as_str() {
        "Categories" => {
            let list = strings(n, &field, MAX_STRING, errs);
            let Some(id) = nm.keywords else {
                errs.push(VErr { field, code: "UnsupportedRule", value: String::new() });
                return None;
            };
            // One property restriction for one category, an AND for several.
            and(list
                .iter()
                .map(|s| Restriction::Property { op: RELOP_EQ, tag: tag(id, pt::MV | pt::UNICODE), value: PropValue::Unicode(s.clone()) })
                .collect())
        }
        "ContainsSubjectStrings" => or(strings(n, &field, MAX_STRING, errs).iter().map(|s| text(T_SUBJECT, s)).collect()),
        "ContainsBodyStrings" => or(strings(n, &field, MAX_STRING, errs).iter().map(|s| text(T_BODY, s)).collect()),
        "ContainsHeaderStrings" => or(strings(n, &field, MAX_STRING, errs).iter().map(|s| text(T_HEADERS, s)).collect()),
        "ContainsSubjectOrBodyStrings" => or(strings(n, &field, MAX_STRING, errs).iter().flat_map(|s| [text(T_SUBJECT, s), text(T_BODY, s)]).collect()),
        "ContainsSenderStrings" => or(strings(n, &field, MAX_STRING, errs)
            .iter()
            .map(|s| Restriction::Content { fuzzy: 1, tag: tag(T_SENDER_KEY, pt::BINARY), value: PropValue::Binary(s.to_ascii_uppercase().into_bytes()) })
            .collect()),
        "ItemClasses" => or(strings(n, &field, MAX_ITEM_CLASS, errs)
            .iter()
            .map(|s| Restriction::Content { fuzzy: PREFIX_IC_LOOSE, tag: tag(T_CLASS, pt::UNICODE), value: PropValue::Unicode(s.clone()) })
            .collect()),
        "FromAddresses" => or(addresses(n, &field, errs)
            .iter()
            .map(|a| Restriction::Property { op: RELOP_EQ, tag: tag(T_SENDER_KEY, pt::BINARY), value: PropValue::Binary(search_key(a)) })
            .collect()),
        "SentToAddresses" => or(addresses(n, &field, errs)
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
        "SentToMe" | "NotSentToMe" | "SentToOrCcMe" | "SentCcMe" | "SentOnlyToMe" => return None,
        "Importance" => match importance(n.trimmed()) {
            Some(v) => eq_int(T_IMPORTANCE, v),
            None => {
                errs.push(VErr { field, code: "InvalidValue", value: n.trimmed().to_owned() });
                return None;
            }
        },
        "Sensitivity" => match sensitivity(n.trimmed()) {
            Some(v) => eq_int(T_SENSITIVITY, v),
            None => {
                errs.push(VErr { field, code: "InvalidValue", value: n.trimmed().to_owned() });
                return None;
            }
        },
        "WithinSizeRange" => {
            let min = n.t_text("MinimumSize").and_then(|s| s.trim().parse::<i64>().ok());
            let max = n.t_text("MaximumSize").and_then(|s| s.trim().parse::<i64>().ok());
            if min.is_none() && max.is_none() {
                errs.push(VErr { field, code: "MissingRangeValue", value: String::new() });
                return None;
            }
            if min.is_some_and(|v| v < 0) || max.is_some_and(|v| v < 0) {
                errs.push(VErr { field, code: "SizeLessThanZero", value: String::new() });
                return None;
            }
            if let (Some(a), Some(b)) = (min, max)
                && a > b
            {
                errs.push(VErr { field, code: "InvalidSizeRange", value: format!("{a},{b}") });
                return None;
            }
            let bound = |op, kb: i64| Restriction::Property { op, tag: tag(T_SIZE, pt::LONG), value: PropValue::I32((kb.clamp(0, 2_097_151) * 1024) as i32) };
            and(min.map(|v| bound(RELOP_GT, v)).into_iter().chain(max.map(|v| bound(RELOP_LT, v))).collect())
        }
        // A recipient restriction over an OR of search-key substrings
        // (upper case, ASCII).
        "ContainsRecipientStrings" => {
            let contents: Vec<Restriction> = strings(n, &field, MAX_STRING, errs)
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
                errs.push(VErr { field, code: "InvalidValue", value: n.trimmed().to_owned() });
                return None;
            };
            let status = eq_int(T_FLAG_STATUS, FLAG_STATUS_FLAGGED);
            if n.trimmed() == "Any" {
                status
            } else {
                let Some(id) = nm.flag_request else {
                    errs.push(VErr { field, code: "UnsupportedRule", value: String::new() });
                    return None;
                };
                Restriction::And(vec![status, Restriction::Property { op: RELOP_EQ, tag: tag(id, pt::UNICODE), value: PropValue::Unicode((*text).to_owned()) }])
            }
        }
        name if CLASS_PREDICATES.iter().any(|(p, _)| *p == name) => {
            if !on {
                return None;
            }
            let classes = CLASS_PREDICATES.iter().find(|(p, _)| *p == name).map_or(&[][..], |(_, c)| *c);
            class_restriction(name, classes)
        }
        "IsAutomaticForward" if on => Restriction::Property { op: RELOP_EQ, tag: tag(T_AUTO_FORWARDED, pt::BOOLEAN), value: PropValue::Bool(true) },
        "IsNDR" if on => ndr_restriction(),
        "IsReadReceipt" | "IsSigned" if on => {
            let id = if n.name == "IsSigned" { nm.signed } else { nm.read_receipt };
            let Some(id) = id else {
                errs.push(VErr { field, code: "UnsupportedRule", value: String::new() });
                return None;
            };
            named_true(id)
        }
        "IsAutomaticForward" | "IsNDR" | "IsReadReceipt" | "IsSigned" => return None,
        // The GUIDs must name message classifications of the organization. This
        // server keeps none (Get-MessageClassification is empty), so a well-formed GUID is "not found".
        "MessageClassifications" => {
            for g in guid_list(n, &field, errs) {
                errs.push(VErr { field: field.clone(), code: "MessageClassificationNotFound", value: g });
            }
            return None;
        }
        // The GUIDs must name aggregation subscriptions of the mailbox; there are none.
        "FromConnectedAccounts" => {
            for g in guid_list(n, &field, errs) {
                errs.push(VErr { field: field.clone(), code: "ConnectedAccountNotFound", value: g });
            }
            return None;
        }
        "WithinDateRange" => {
            let given = |name: &str| n.t_text(name).map(str::trim).filter(|s| !s.is_empty());
            let (start, end) = (given("StartDateTime"), given("EndDateTime"));
            if start.is_none() && end.is_none() {
                errs.push(VErr { field, code: "MissingRangeValue", value: String::new() });
                return None;
            }
            let mut ok = true;
            let mut parse = |text: Option<&str>| -> Option<i64> {
                let t = text?;
                let v = parse_time(t);
                if v.is_none() {
                    ok = false;
                    errs.push(VErr { field: field.clone(), code: "InvalidValue", value: t.to_owned() });
                }
                v
            };
            let (a, b) = (parse(start), parse(end));
            if let (Some(x), Some(y), Some(st), Some(en)) = (a, b, start, end)
                && x > y
            {
                errs.push(VErr { field, code: "InvalidDateRange", value: format!("{st},{en}") });
                return None;
            }
            if !ok {
                return None;
            }
            date_restriction(a, b)
        }
        other => {
            errs.push(VErr { field: format!("{prefix}:{other}"), code: "UnsupportedRule", value: String::new() });
            return None;
        }
    })
}

/// Conditions, then each exception as a negation (exceptions are `NOT(restriction)` in the AND list).
fn condition(rule: &Node, nm: Names, errs: &mut Vec<VErr>) -> Restriction {
    let mut parts = Vec::new();
    if let Some(c) = rule.t("Conditions") {
        parts.extend(c.children.iter().filter_map(|n| predicate(n, "Condition", nm, errs)));
    }
    if let Some(e) = rule.t("Exceptions") {
        parts.extend(e.children.iter().filter_map(|n| predicate(n, "Exception", nm, errs)).map(|r| Restriction::Not(Box::new(r))));
    }
    // No predicates is `Exist(PR_MESSAGE_CLASS)`, which matches every message.
    if parts.is_empty() { Restriction::Exist(tag(T_CLASS, pt::UNICODE)) } else { and(parts) }
}

/// What the actions of a rule add up to.
struct Built {
    actions: Vec<RuleAction>,
    exit: bool,
    provider: &'static str,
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

async fn actions(ctx: &Ctx, rule: &Node, errs: &mut Vec<VErr>) -> R<Built> {
    let mut b = Built { actions: Vec::new(), exit: false, provider: PROVIDER_OLK };
    let Some(a) = rule.t("Actions") else {
        errs.push(VErr { field: "Actions".into(), code: "MissingAction", value: String::new() });
        return Ok(b);
    };
    let fwd = |kind, flavor, addrs: &[String]| RuleAction { kind, flavor, flags: 0, data: recipients(addrs) };
    for n in &a.children {
        let field = format!("Action:{}", n.name);
        let on = n.trimmed().eq_ignore_ascii_case("true") || n.trimmed() == "1";
        match n.name.as_str() {
            "MoveToFolder" | "CopyToFolder" | "Delete" => {
                let row = if n.name == "Delete" {
                    if !on {
                        continue;
                    }
                    b.exit = true;
                    ctx.store().folder_by_role(ctx.aid(), FolderRole::DeletedItems).await.ok().map(|f| f.id)
                } else {
                    let target = n.children.iter().find(|c| matches!(c.name.as_str(), "FolderId" | "DistinguishedFolderId"));
                    match target {
                        Some(t) => match resolve_folder(ctx, t, need::VISIBLE).await {
                            Ok((c, f)) if c.aid() == ctx.aid() => Some(f.id),
                            _ => {
                                errs.push(VErr { field, code: "FolderDoesNotExist", value: t.attr("Id").unwrap_or_default().to_owned() });
                                continue;
                            }
                        },
                        None => {
                            errs.push(VErr { field, code: "MissingParameter", value: String::new() });
                            continue;
                        }
                    }
                };
                let Some(row) = row else { continue };
                b.actions.push(RuleAction::to_folder(if n.name == "CopyToFolder" { op::COPY } else { op::MOVE }, row));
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
            "PermanentDelete" | "MarkAsRead" | "StopProcessingRules" => {}
            "MarkImportance" => match importance(n.trimmed()) {
                Some(v) => {
                    b.provider = PROVIDER_14;
                    b.actions.push(RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(tag(T_IMPORTANCE, pt::LONG), PropValue::I32(v)) });
                }
                None => errs.push(VErr { field, code: "InvalidValue", value: n.trimmed().to_owned() }),
            },
            "AssignCategories" => {
                let list = strings(n, &field, MAX_STRING, errs);
                if list.is_empty() {
                    continue;
                }
                let id = ctx.store().named_property_ids(ctx.aid(), &[keywords_key()], true).await?.into_iter().next().flatten().ok_or_else(|| EwsError::new("ErrorInternalServerError"))?;
                b.provider = PROVIDER_14;
                b.actions.push(RuleAction { kind: op::TAG, flavor: 0, flags: 0, data: ActionData::Tag(tag(id, pt::UNICODE | pt::MV), PropValue::MvUnicode(list)) });
            }
            "ForwardToRecipients" | "ForwardAsAttachmentToRecipients" | "RedirectToRecipients" => {
                let list = addresses(n, &field, errs);
                if list.is_empty() {
                    continue;
                }
                let flavor = match n.name.as_str() {
                    "ForwardToRecipients" => 0,
                    "ForwardAsAttachmentToRecipients" => rule::FWD_AS_ATTACHMENT,
                    _ => rule::FWD_PRESERVE_SENDER | rule::FWD_DO_NOT_MUNGE,
                };
                b.actions.push(fwd(op::FORWARD, flavor, &list));
            }
            _ => errs.push(VErr { field, code: "UnsupportedRule", value: String::new() }),
        }
    }
    if b.actions.is_empty() && !b.exit && !errs.iter().any(|e| e.field.starts_with("Action:")) {
        errs.push(VErr { field: "Actions".into(), code: "MissingAction", value: String::new() });
    }
    Ok(b)
}

/// Rule id as the client sees it: base64 of the eight store-id bytes in the machine's byte order, exactly
/// `RuleId.ToBase64String` (`BitConverter.GetBytes(storeRuleId)`).
fn rule_id_text(id: i64) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(id.to_le_bytes())
}

fn parse_rule_id(s: &str) -> Option<i64> {
    use base64::Engine;
    let b = base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()?;
    Some(i64::from_le_bytes(b.try_into().ok()?))
}

// ------------------------------------------------------------------ reading a rule back

/// A predicate in the form GetInboxRules reports it.
enum Pred {
    Strings(&'static str, Vec<String>),
    Addrs(&'static str, Vec<String>),
    Flag(&'static str),
    Importance(i32),
    Sensitivity(i32),
    Size(Option<i64>, Option<i64>),
    /// `FlaggedForAction` with the EWS name of the action.
    Flagged(&'static str),
    /// `WithinDateRange`: the start and end as FILETIME.
    Dates(Option<i64>, Option<i64>),
}

fn unicode(v: &PropValue) -> Option<String> {
    match v {
        PropValue::Unicode(s) => Some(s.clone()),
        _ => None,
    }
}

fn key_addr(v: &PropValue) -> Option<String> {
    let PropValue::Binary(b) = v else { return None };
    let s = String::from_utf8_lossy(b);
    Some(s.strip_prefix("SMTP:")?.trim_end_matches('\0').to_ascii_lowercase())
}

fn bool_prop(r: &Restriction, id: u16) -> Option<bool> {
    match r {
        Restriction::Property { op: RELOP_EQ, tag: t, value: PropValue::Bool(b) } if t.id() == id => Some(*b),
        _ => None,
    }
}

/// The predicate one restriction element stands for (`Ok(None)`: the match-all `Exist`). `nm` holds the named
/// property id of the `Categories` condition, when the mailbox has one.
fn read_pred(r: &Restriction, nm: Names) -> Result<Option<Pred>, ()> {
    use Restriction as R;
    match r {
        R::Exist(t) if t.id() == T_CLASS => Ok(None),
        R::Content { .. } | R::Or(_) => {
            let list: Vec<&Restriction> = if let R::Or(v) = r { v.iter().collect() } else { vec![r] };
            // Content lists of one property, or the subject/body pairs.
            let mut by: Vec<(u16, String)> = Vec::new();
            for c in &list {
                match c {
                    R::Content { tag: t, value: PropValue::Unicode(s), .. } => by.push((t.id(), s.clone())),
                    R::Content { tag: t, value: PropValue::Binary(b), .. } if t.id() == T_SENDER_KEY => by.push((T_SENDER_KEY, String::from_utf8_lossy(b).into_owned())),
                    R::Property { .. } | R::Sub { .. } => return read_addrs(&list),
                    _ => return Err(()),
                }
            }
            let ids: HashSet<u16> = by.iter().map(|(i, _)| *i).collect();
            let names = |name: &'static str| Ok(Some(Pred::Strings(name, by.iter().map(|(_, s)| s.clone()).collect())));
            if ids.len() == 1 {
                return match by[0].0 {
                    T_SUBJECT => names("ContainsSubjectStrings"),
                    T_BODY => names("ContainsBodyStrings"),
                    T_HEADERS => names("ContainsHeaderStrings"),
                    T_SENDER_KEY => names("ContainsSenderStrings"),
                    T_CLASS => {
                        let texts: Vec<&str> = by.iter().map(|(_, s)| s.as_str()).collect();
                        let same = |set: &[&str]| texts.len() == set.len() && set.iter().all(|c| texts.iter().any(|t| t.eq_ignore_ascii_case(c)));
                        match CLASS_PREDICATES.iter().find(|(_, set)| same(set)) {
                            Some((name, _)) => Ok(Some(Pred::Flag(name))),
                            None => names("ItemClasses"),
                        }
                    }
                    T_RECIP_KEY => Err(()),
                    _ => Err(()),
                };
            }
            if ids == HashSet::from([T_SUBJECT, T_BODY]) && by.len().is_multiple_of(2) && by.chunks(2).all(|p| p[0].0 == T_SUBJECT && p[1].0 == T_BODY && p[0].1 == p[1].1) {
                return Ok(Some(Pred::Strings("ContainsSubjectOrBodyStrings", by.chunks(2).map(|p| p[0].1.clone()).collect())));
            }
            Err(())
        }
        // Equality on the multi-valued Keywords property.
        R::Property { op: RELOP_EQ, tag: t, value: PropValue::Unicode(s) } if nm.keywords.is_some_and(|id| t.id() == id && t.ptype() == (pt::MV | pt::UNICODE)) => {
            Ok(Some(Pred::Strings("Categories", vec![s.clone()])))
        }
        R::Property { op: RELOP_EQ, tag: t, value } => match (t.id(), value) {
            (T_TO_ME, PropValue::Bool(true)) => Ok(Some(Pred::Flag("SentToMe"))),
            (T_TO_ME, PropValue::Bool(false)) => Ok(Some(Pred::Flag("NotSentToMe"))),
            (T_RECIP_ME, PropValue::Bool(true)) => Ok(Some(Pred::Flag("SentToOrCcMe"))),
            (T_IMPORTANCE, PropValue::I32(v)) => Ok(Some(Pred::Importance(*v))),
            (T_SENSITIVITY, PropValue::I32(v)) => Ok(Some(Pred::Sensitivity(*v))),
            (T_FLAG_STATUS, PropValue::I32(FLAG_STATUS_FLAGGED)) => Ok(Some(Pred::Flagged("Any"))),
            (T_AUTO_FORWARDED, PropValue::Bool(true)) => Ok(Some(Pred::Flag("IsAutomaticForward"))),
            (id, PropValue::Bool(true)) if nm.read_receipt == Some(id) => Ok(Some(Pred::Flag("IsReadReceipt"))),
            (id, PropValue::Bool(true)) if nm.signed == Some(id) => Ok(Some(Pred::Flag("IsSigned"))),
            (T_SENDER_KEY, _) => read_addrs(&[r]),
            _ => Err(()),
        },
        // A recipient restriction over search-key substrings.
        R::Sub { object: 0x0E12, inner } if recipient_words(inner).is_some() => Ok(recipient_words(inner).map(|w| Pred::Strings("ContainsRecipientStrings", w))),
        R::Sub { .. } => read_addrs(&[r]),
        R::Bitmask { nez: true, tag: t, mask: 0x10 } if t.id() == T_FLAGS => Ok(Some(Pred::Flag("HasAttachments"))),
        R::And(v) => {
            if is_ndr(v) {
                return Ok(Some(Pred::Flag("IsNDR")));
            }
            if let Some(p) = read_and(v, nm) {
                return p;
            }
            // SentCcMe, SentOnlyToMe and a size range with both bounds.
            if v.len() == 3 && bool_prop(&v[0], T_CC_ME) == Some(true) && bool_prop(&v[1], T_RECIP_ME) == Some(true) && bool_prop(&v[2], T_TO_ME) == Some(false) {
                return Ok(Some(Pred::Flag("SentCcMe")));
            }
            if v.len() == 3 && bool_prop(&v[0], T_TO_ME) == Some(true) && matches!(&v[1], R::Not(_)) {
                return Ok(Some(Pred::Flag("SentOnlyToMe")));
            }
            let bounds: Vec<(u8, i64)> = v
                .iter()
                .filter_map(|c| match c {
                    R::Property { op, tag: t, value: PropValue::I32(n) } if t.id() == T_SIZE => Some((*op, i64::from(*n) / 1024)),
                    _ => None,
                })
                .collect();
            if bounds.len() == 2 && v.len() == 2 {
                let min = bounds.iter().find(|b| b.0 == RELOP_GT).map(|b| b.1);
                let max = bounds.iter().find(|b| b.0 == RELOP_LT).map(|b| b.1);
                return Ok(Some(Pred::Size(min, max)));
            }
            Err(())
        }
        R::Property { op, tag: t, value: PropValue::SysTime(v) } if t.id() == T_DELIVERY_TIME => match *op {
            RELOP_GT | RELOP_GE => Ok(Some(Pred::Dates(Some(*v as i64), None))),
            RELOP_LT | RELOP_LE => Ok(Some(Pred::Dates(None, Some(*v as i64)))),
            _ => Err(()),
        },
        R::Property { op, tag: t, value: PropValue::I32(n) } if t.id() == T_SIZE => match *op {
            RELOP_GT => Ok(Some(Pred::Size(Some(i64::from(*n) / 1024), None))),
            RELOP_LT => Ok(Some(Pred::Size(None, Some(i64::from(*n) / 1024)))),
            _ => Err(()),
        },
        _ => Err(()),
    }
}

/// The search-key strings of a recipient restriction's inner content restrictions (`ContainsRecipientStringCondition`).
fn recipient_words(inner: &Restriction) -> Option<Vec<String>> {
    let one = |r: &Restriction| match r {
        Restriction::Content { tag: t, value: PropValue::Binary(b), .. } if t.id() == T_RECIP_KEY => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    };
    match inner {
        Restriction::Or(v) if !v.is_empty() => v.iter().map(one).collect(),
        r => one(r).map(|w| vec![w]),
    }
}

/// The two-element ANDs: flagged for an action, a date range, a message classification.
/// `None`: not one of them; `Some(Err)`: one of them with a value this server cannot express.
fn read_and(v: &[Restriction], nm: Names) -> Option<Result<Option<Pred>, ()>> {
    use Restriction as R;
    let [a, b] = v else { return None };
    match (a, b) {
        (R::Property { op: RELOP_EQ, tag: t, value: PropValue::I32(FLAG_STATUS_FLAGGED) }, R::Property { op: RELOP_EQ, tag: u, value: PropValue::Unicode(text) })
            if t.id() == T_FLAG_STATUS && nm.flag_request == Some(u.id()) =>
        {
            Some(FLAGGED.iter().find(|(_, l)| l.eq_ignore_ascii_case(text)).map(|(n, _)| Some(Pred::Flagged(n))).ok_or(()))
        }
        (R::Property { op: o1, tag: t1, value: PropValue::SysTime(x) }, R::Property { op: o2, tag: t2, value: PropValue::SysTime(y) }) if t1.id() == T_DELIVERY_TIME && t2.id() == T_DELIVERY_TIME => {
            let (end, start) = match (*o1, *o2) {
                (RELOP_LT, RELOP_GT) => (*x, *y),
                (RELOP_GT, RELOP_LT) => (*y, *x),
                _ => return Some(Err(())),
            };
            Some(Ok(Some(Pred::Dates(Some(start as i64), Some(end as i64)))))
        }
        (R::Property { op: RELOP_EQ, tag: t, value: PropValue::Bool(true) }, rest) if nm.classified == Some(t.id()) => {
            let guid = |r: &R| match r {
                R::Property { op: RELOP_EQ, tag: u, value: PropValue::Unicode(g) } if nm.classification_guid == Some(u.id()) => Some(g.clone()),
                _ => None,
            };
            let guids: Option<Vec<String>> = match rest {
                R::And(items) if !items.is_empty() => items.iter().map(guid).collect(),
                r => guid(r).map(|g| vec![g]),
            };
            Some(guids.map(|g| Some(Pred::Strings("MessageClassifications", g))).ok_or(()))
        }
        _ => None,
    }
}

/// FromAddresses (sender search keys) or SentToAddresses (recipient search keys in a recipient sub-restriction).
fn read_addrs(list: &[&Restriction]) -> Result<Option<Pred>, ()> {
    let mut from = Vec::new();
    let mut to = Vec::new();
    for c in list {
        match c {
            Restriction::Property { op: RELOP_EQ, tag: t, value } if t.id() == T_SENDER_KEY => from.push(key_addr(value).ok_or(())?),
            Restriction::Sub { object: 0x0E12, inner } => match &**inner {
                Restriction::Property { op: RELOP_EQ, tag: t, value } if t.id() == T_RECIP_KEY => to.push(key_addr(value).ok_or(())?),
                _ => return Err(()),
            },
            _ => return Err(()),
        }
    }
    match (from.is_empty(), to.is_empty()) {
        (false, true) => Ok(Some(Pred::Addrs("FromAddresses", from))),
        (true, false) => Ok(Some(Pred::Addrs("SentToAddresses", to))),
        _ => Err(()),
    }
}

/// The conditions and exceptions of a stored condition, `Err` when any part is outside what EWS can express.
///
/// The stored condition is the AND of the predicates, each exception negated. A predicate that is itself an AND
/// (several categories, SentOnlyToMe, a size range) stays one element when [`read_pred`] recognizes it; an AND it does
/// not recognize is split, and a `Not` above it is distributed, so that the conditions of one element are read back
/// as one predicate.
fn read_condition(c: Option<&[u8]>, nm: Names) -> Result<(Vec<Pred>, Vec<Pred>), ()> {
    let Some(bytes) = c else { return Ok((vec![], vec![])) };
    let r = Restriction::read(&mut ex_rules::wire::Reader::new(bytes)).map_err(|_| ())?;
    let (mut cond, mut exc) = (Vec::new(), Vec::new());
    fn walk(r: &Restriction, negated: bool, nm: Names, cond: &mut Vec<Pred>, exc: &mut Vec<Pred>, depth: usize) -> Result<(), ()> {
        if depth < 32 {
            if let Restriction::Not(inner) = r {
                return walk(inner, !negated, nm, cond, exc, depth + 1);
            }
            if let Restriction::And(v) = r
                && read_pred(r, nm).is_err()
            {
                for c in v {
                    walk(c, negated, nm, cond, exc, depth + 1)?;
                }
                return Ok(());
            }
        }
        if let Some(p) = read_pred(r, nm)? {
            if negated { exc.push(p) } else { cond.push(p) };
        }
        Ok(())
    }
    walk(&r, false, nm, &mut cond, &mut exc, 0)?;
    // An AND holds one restriction per category; report them as the one `Categories` predicate.
    fn merge(v: &mut Vec<Pred>) {
        let mut all = Vec::new();
        v.retain(|p| match p {
            Pred::Strings("Categories", list) => {
                all.extend(list.iter().cloned());
                false
            }
            _ => true,
        });
        if !all.is_empty() {
            v.push(Pred::Strings("Categories", all));
        }
    }
    merge(&mut cond);
    merge(&mut exc);
    Ok((cond, exc))
}

fn write_preds(o: &mut Out, name: &str, preds: &[Pred], tz: &crate::RequestZone) {
    if preds.is_empty() {
        return;
    }
    // Schema order (`RulePredicatesType`).
    const ORDER: [&str; 34] = [
        "Categories", "ContainsBodyStrings", "ContainsHeaderStrings", "ContainsRecipientStrings", "ContainsSenderStrings", "ContainsSubjectOrBodyStrings",
        "ContainsSubjectStrings", "FlaggedForAction", "FromAddresses", "FromConnectedAccounts", "HasAttachments", "Importance", "IsApprovalRequest",
        "IsAutomaticForward", "IsAutomaticReply", "IsEncrypted", "IsMeetingRequest", "IsMeetingResponse", "IsNDR", "IsPermissionControlled", "IsReadReceipt",
        "IsSigned", "IsVoicemail", "ItemClasses", "MessageClassifications", "NotSentToMe", "SentCcMe", "SentOnlyToMe", "SentToAddresses", "SentToMe",
        "SentToOrCcMe", "Sensitivity", "WithinDateRange", "WithinSizeRange",
    ];
    let key = |p: &Pred| match p {
        Pred::Strings(n, _) | Pred::Addrs(n, _) | Pred::Flag(n) => *n,
        Pred::Importance(_) => "Importance",
        Pred::Sensitivity(_) => "Sensitivity",
        Pred::Size(..) => "WithinSizeRange",
        Pred::Flagged(_) => "FlaggedForAction",
        Pred::Dates(..) => "WithinDateRange",
    };
    let mut sorted: Vec<&Pred> = preds.iter().collect();
    sorted.sort_by_key(|p| ORDER.iter().position(|n| *n == key(p)).unwrap_or(99));
    o.start(name, &[]);
    for p in sorted {
        match p {
            Pred::Strings(n, list) => {
                o.start(&format!("t:{n}"), &[]);
                list.iter().for_each(|s| o.el("t:String", s));
                o.end(&format!("t:{n}"));
            }
            Pred::Addrs(n, list) => {
                o.start(&format!("t:{n}"), &[]);
                for a in list {
                    o.start("t:Address", &[]);
                    o.el("t:Name", a);
                    o.el("t:EmailAddress", a);
                    o.el("t:RoutingType", "SMTP");
                    o.end("t:Address");
                }
                o.end(&format!("t:{n}"));
            }
            Pred::Flag(n) => o.el(&format!("t:{n}"), "true"),
            Pred::Importance(v) => o.el("t:Importance", ["Low", "Normal", "High"].get(*v as usize).copied().unwrap_or("Normal")),
            Pred::Sensitivity(v) => o.el("t:Sensitivity", ["Normal", "Personal", "Private", "Confidential"].get(*v as usize).copied().unwrap_or("Normal")),
            Pred::Flagged(a) => o.el("t:FlaggedForAction", a),
            Pred::Dates(start, end) => {
                o.start("t:WithinDateRange", &[]);
                if let Some(v) = start {
                    o.el("t:StartDateTime", &time_text(*v, tz));
                }
                if let Some(v) = end {
                    o.el("t:EndDateTime", &time_text(*v, tz));
                }
                o.end("t:WithinDateRange");
            }
            Pred::Size(min, max) => {
                o.start("t:WithinSizeRange", &[]);
                if let Some(m) = min {
                    o.el("t:MinimumSize", &m.to_string());
                }
                if let Some(m) = max {
                    o.el("t:MaximumSize", &m.to_string());
                }
                o.end("t:WithinSizeRange");
            }
        }
    }
    o.end(name);
}

/// Position of an action in `RuleActionsType`. `.NET` XmlSerializer writes the properties in schema order, not in the
/// order the rule stored them.
fn action_order(a: &RuleAction, deleted: Option<i64>) -> usize {
    match (a.kind, &a.data) {
        (op::TAG, ActionData::Tag(t, PropValue::MvUnicode(_))) if t.id() >= 0x8000 => 0,
        (op::COPY, ActionData::Folder { .. }) => 1,
        (op::MOVE, ActionData::Folder { .. }) if a.folder_row() == deleted => 2,
        (op::FORWARD, ActionData::Recipients(_)) if a.flavor & rule::FWD_AS_ATTACHMENT != 0 => 3,
        (op::FORWARD, ActionData::Recipients(_)) if a.flavor & rule::FWD_PRESERVE_SENDER == 0 => 4,
        (op::TAG, ActionData::Tag(t, PropValue::I32(_))) if t.id() == T_IMPORTANCE => 5,
        (op::MARK_AS_READ, _) => 6,
        (op::MOVE, ActionData::Folder { .. }) => 7,
        (op::DELETE, _) => 8,
        (op::DELEGATE, ActionData::Recipients(_)) => 9,
        (op::FORWARD, ActionData::Recipients(_)) => 9,
        _ => 10,
    }
}

/// What GetInboxRules shows of the stored actions; `Err` when an action has no EWS form.
async fn write_actions(ctx: &Ctx, row: &RuleRow, o: &mut Out) -> Result<(), ()> {
    let list = rule::parse_actions(row.actions.as_deref().unwrap_or(&[0, 0])).map_err(|_| ())?;
    let mut x = Out::new();
    let deleted = ctx.store().folder_by_role(ctx.aid(), FolderRole::DeletedItems).await.ok().map(|f| f.id);
    let mut ordered: Vec<&RuleAction> = list.iter().collect();
    ordered.sort_by_key(|a| action_order(a, deleted));
    for a in ordered {
        match (a.kind, &a.data) {
            (op::MOVE | op::COPY, ActionData::Folder { in_store: true, .. }) => {
                let f = a.folder_row().ok_or(())?;
                if a.kind == op::MOVE && Some(f) == deleted {
                    x.el("t:Delete", "true");
                } else {
                    let n = if a.kind == op::MOVE { "t:MoveToFolder" } else { "t:CopyToFolder" };
                    x.start(n, &[]);
                    x.empty("t:FolderId", &[("Id", &ids::encode_folder(&ctx.ids, f))]);
                    x.end(n);
                }
            }
            (op::DELETE, _) => x.el("t:PermanentDelete", "true"),
            (op::MARK_AS_READ, _) => x.el("t:MarkAsRead", "true"),
            (op::TAG, ActionData::Tag(t, PropValue::I32(v))) if t.id() == T_IMPORTANCE => {
                x.el("t:MarkImportance", ["Low", "Normal", "High"].get(*v as usize).copied().unwrap_or("Normal"));
            }
            (op::TAG, ActionData::Tag(t, PropValue::MvUnicode(list))) if t.id() >= 0x8000 => {
                x.start("t:AssignCategories", &[]);
                list.iter().for_each(|s| x.el("t:String", s));
                x.end("t:AssignCategories");
            }
            (op::FORWARD | op::DELEGATE, ActionData::Recipients(rows)) => {
                let name = if a.kind == op::DELEGATE || a.flavor & rule::FWD_PRESERVE_SENDER != 0 {
                    "t:RedirectToRecipients"
                } else if a.flavor & rule::FWD_AS_ATTACHMENT != 0 {
                    "t:ForwardAsAttachmentToRecipients"
                } else if a.flavor & 8 != 0 {
                    return Err(());
                } else {
                    "t:ForwardToRecipients"
                };
                x.start(name, &[]);
                for r in rows {
                    let addr = r.iter().find_map(|(t, v)| if t.id() == 0x39FE { unicode(v) } else { None }).or_else(|| r.iter().find_map(|(t, v)| if t.id() == 0x3003 { unicode(v) } else { None })).ok_or(())?;
                    let nm = r.iter().find_map(|(t, v)| if t.id() == 0x3001 { unicode(v) } else { None }).unwrap_or_else(|| addr.clone());
                    x.start("t:Address", &[]);
                    x.el("t:Name", &nm);
                    x.el("t:EmailAddress", &addr);
                    x.el("t:RoutingType", "SMTP");
                    x.end("t:Address");
                }
                x.end(name);
            }
            _ => return Err(()),
        }
    }
    if row.state & state::EXIT_AFTER_EXECUTION != 0 {
        x.el("t:StopProcessingRules", "true");
    }
    let inner = x.finish();
    if inner.is_empty() {
        return Ok(());
    }
    o.start("t:Actions", &[]);
    o.raw(&inner);
    o.end("t:Actions");
    Ok(())
}

fn is_inbox_rule(r: &RuleRow) -> bool {
    let p = r.provider.to_ascii_lowercase();
    (matches!(p.as_str(), "msft:tdx rules" | "exchangemailboxrules14" | "clutteroverrideruleprovider") || p.starts_with("ruleorganizer")) && !r.name.eq_ignore_ascii_case("#NET FOLDERS#")
}

async fn inbox_row(ctx: &Ctx) -> R<i64> {
    Ok(ctx.store().folder_by_role(ctx.aid(), FolderRole::Inbox).await?.id)
}

fn has_element(n: &Node, name: &str) -> bool {
    n.name == name || n.children.iter().any(|c| has_element(c, name))
}

/// The associated `IPM.RuleOrganizer` messages of the inbox (the legacy Outlook rule blob).
async fn outlook_rule_blobs(ctx: &Ctx, inbox: i64) -> R<Vec<i64>> {
    Ok(ctx
        .store()
        .items_filtered(ctx.aid(), inbox, Some(true))
        .await?
        .into_iter()
        .filter(|i| i.item_class.eq_ignore_ascii_case("IPM.RuleOrganizer"))
        .map(|i| i.id)
        .collect())
}

/// The mailbox a request names (only the caller's own here).
async fn check_mailbox(ctx: &Ctx, req: &Node) -> R<()> {
    match req.m("MailboxSmtpAddress").map(|n| n.trimmed()).filter(|a| !a.is_empty()) {
        None => Ok(()),
        Some(a) if a.eq_ignore_ascii_case(&ctx.acct.primary_address) => Ok(()),
        Some(a) if !a.contains('@') || a.contains(char::is_whitespace) => Err(EwsError::new("ErrorNonExistentMailbox")),
        Some(a) => match ctx.store().account_by_address(a).await {
            Ok(Some(acct)) if acct.id != ctx.acct.id => Err(EwsError::new("ErrorAccessDenied")),
            Ok(Some(_)) => Ok(()),
            _ => Err(EwsError::new("ErrorNonExistentMailbox")),
        },
    }
}

fn error_response(name: &str, e: &EwsError, extra: &str) -> String {
    let mut o = Out::new();
    o.start(&format!("m:{name}Response"), &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
    o.el("m:MessageText", &e.message);
    o.el("m:ResponseCode", e.code);
    o.el("m:DescriptiveLinkKey", "0");
    o.raw(extra);
    o.end(&format!("m:{name}Response"));
    o.finish()
}

pub async fn get_inbox_rules(ctx: &Ctx, req: &Node) -> R<String> {
    inbox_rules_response(ctx, req, false).await
}

/// The rules of the Inbox as `Get-InboxRule -IncludeHidden` lists them: every rule of the folder, whatever its provider.
pub async fn all_inbox_rules(ctx: &Ctx, req: &Node) -> R<String> {
    inbox_rules_response(ctx, req, true).await
}

async fn inbox_rules_response(ctx: &Ctx, req: &Node, hidden: bool) -> R<String> {
    if let Err(e) = check_mailbox(ctx, req).await {
        return Ok(error_response("GetInboxRules", &e, ""));
    }
    let inbox = inbox_row(ctx).await?;
    let nm = names(ctx, [false; 6]).await?;
    let blobs = outlook_rule_blobs(ctx, inbox).await?;
    let rows: Vec<RuleRow> = ctx.store().rules(ctx.aid(), inbox).await?.into_iter().filter(|r| hidden || is_inbox_rule(r)).collect();
    let mut o = Out::new();
    o.start("m:GetInboxRulesResponse", &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Success")]);
    o.el("m:ResponseCode", "NoError");
    o.bool_el("m:OutlookRuleBlobExists", !blobs.is_empty());
    if !rows.is_empty() {
        o.start("m:InboxRules", &[]);
        for (i, row) in rows.iter().enumerate() {
            o.start("t:Rule", &[]);
            o.el("t:RuleId", &rule_id_text(row.id));
            let shown = match (hidden, row.name.is_empty()) {
                (true, true) if row.provider == "Schedule+ EMS Interface" => format!("Delegate Rule {}", row.id),
                (true, true) => row.id.to_string(),
                _ => row.name.clone(),
            };
            o.el("t:DisplayName", &shown);
            // The priority is the position in the list (`ParseRules` renumbers), not the stored sequence.
            o.el("t:Priority", &(i + 1).to_string());
            o.bool_el("t:IsEnabled", row.state & state::ENABLED != 0);
            let cond = read_condition(row.condition.as_deref(), nm);
            let mut body = Out::new();
            let supported = match &cond {
                Ok((c, e)) => {
                    write_preds(&mut body, "t:Conditions", c, &ctx.tz);
                    write_preds(&mut body, "t:Exceptions", e, &ctx.tz);
                    write_actions(ctx, row, &mut body).await.is_ok()
                }
                Err(()) => false,
            };
            if !supported {
                o.bool_el("t:IsNotSupported", true);
            }
            if row.state & state::ERROR != 0 {
                o.bool_el("t:IsInError", true);
            }
            if supported {
                o.raw(&body.finish());
            }
            o.end("t:Rule");
        }
        o.end("m:InboxRules");
    }
    o.end("m:GetInboxRulesResponse");
    Ok(o.finish())
}

/// One operation of an UpdateInboxRules request, validated.
enum Op {
    Create { priority: i32, row: RuleRow },
    Set { id: i64, priority: i32, patch: Patch },
    Delete { id: i64 },
}

enum Patch {
    Full(Box<RuleRow>),
    /// A rule EWS cannot express: its name, enabled flag and error flag must be sent unchanged.
    Keep,
}

fn filetime_now() -> i64 {
    chrono::Utc::now().timestamp() * 10_000_000 + 116_444_736_000_000_000
}

fn provider_data() -> Vec<u8> {
    let mut w = ex_rules::wire::Writer::new();
    w.u32(1).u32(0).bytes(&filetime_now().to_le_bytes());
    w.into_vec()
}

pub async fn update_inbox_rules(ctx: &Ctx, req: &Node) -> R<String> {
    if let Err(e) = check_mailbox(ctx, req).await {
        return Ok(error_response("UpdateInboxRules", &e, ""));
    }
    let ops_node = req.m("Operations").ok_or_else(|| EwsError::new("ErrorInvalidRequest"))?;
    if ops_node.children.is_empty() || ops_node.children.len() > MAX_OPERATIONS {
        return Err(EwsError::new("ErrorInvalidRequest"));
    }
    let inbox = inbox_row(ctx).await?;
    let blobs = outlook_rule_blobs(ctx, inbox).await?;
    let remove_blob = req.m("RemoveOutlookRuleBlob").is_some_and(|n| n.trimmed().eq_ignore_ascii_case("true") || n.trimmed() == "1");
    if !remove_blob && !blobs.is_empty() {
        return Ok(error_response(
            "UpdateInboxRules",
            &EwsError::msg("ErrorOutlookRuleBlobExists", "The Windows Outlook rule blob exists, rules cannot be updated without removing the blob first."),
            "",
        ));
    }
    // A Categories predicate needs the mailbox's Keywords named property; create it only for a request that asks for one.
    let nm = names(
        ctx,
        [
            has_element(req, "Categories"),
            has_element(req, "FlaggedForAction"),
            false,
            false,
            has_element(req, "IsReadReceipt"),
            has_element(req, "IsSigned"),
        ],
    )
    .await?;
    let stored = ctx.store().rules(ctx.aid(), inbox).await?;
    let mut ops: Vec<(usize, Op)> = Vec::new();
    let mut errors: Vec<(usize, Vec<VErr>)> = Vec::new();
    let mut priorities = HashSet::new();
    let mut touched = HashSet::new();
    for (i, n) in ops_node.children.iter().enumerate() {
        let mut errs: Vec<VErr> = Vec::new();
        let rule_node = n.t("Rule");
        let id_text = rule_node.and_then(|r| r.t_text("RuleId")).or_else(|| n.t_text("RuleId")).map(str::trim).filter(|s| !s.is_empty());
        let existing = id_text.and_then(parse_rule_id).and_then(|id| stored.iter().find(|r| r.id == id && is_inbox_rule(r)));
        match n.name.as_str() {
            "DeleteRuleOperation" => match (id_text, existing) {
                (None, _) => errs.push(VErr { field: "RuleId".into(), code: "MissingParameter", value: String::new() }),
                // An id that does not deserialize is InvalidValue, a well-formed one
                // without a rule is RuleNotFound.
                (Some(t), None) => errs.push(VErr { field: "RuleId".into(), code: if parse_rule_id(t).is_none() { "InvalidValue" } else { "RuleNotFound" }, value: t.to_owned() }),
                (Some(t), Some(r)) => {
                    if !touched.insert(r.id) {
                        errs.push(VErr { field: "RuleId".into(), code: "DuplicatedOperationOnTheSameRule", value: t.to_owned() });
                    } else {
                        ops.push((i, Op::Delete { id: r.id }));
                    }
                }
            },
            "CreateRuleOperation" | "SetRuleOperation" => {
                let Some(rn) = rule_node else {
                    errs.push(VErr { field: "RuleId".into(), code: "MissingParameter", value: String::new() });
                    errors.push((i, errs));
                    continue;
                };
                let create = n.name == "CreateRuleOperation";
                if create && id_text.is_some() {
                    errs.push(VErr { field: "RuleId".into(), code: "CreateWithRuleId", value: id_text.unwrap_or_default().to_owned() });
                }
                if !create {
                    match (id_text, existing) {
                        (None, _) => errs.push(VErr { field: "RuleId".into(), code: "MissingParameter", value: String::new() }),
                        // An id that does not deserialize is InvalidValue, a well-formed one
                // without a rule is RuleNotFound.
                (Some(t), None) => errs.push(VErr { field: "RuleId".into(), code: if parse_rule_id(t).is_none() { "InvalidValue" } else { "RuleNotFound" }, value: t.to_owned() }),
                        (Some(t), Some(r)) => {
                            if !touched.insert(r.id) {
                                errs.push(VErr { field: "RuleId".into(), code: "DuplicatedOperationOnTheSameRule", value: t.to_owned() });
                            }
                        }
                    }
                }
                let name = rn.t_text("DisplayName").unwrap_or_default().trim().to_owned();
                if name.is_empty() {
                    errs.push(VErr { field: "DisplayName".into(), code: "EmptyValueFound", value: String::new() });
                } else if name.encode_utf16().count() > MAX_NAME {
                    errs.push(VErr { field: "DisplayName".into(), code: "StringValueTooBig", value: name.clone() });
                }
                let priority = rn.t_text("Priority").and_then(|p| p.trim().parse::<i32>().ok()).unwrap_or(0);
                if priority < 1 {
                    errs.push(VErr { field: "Priority".into(), code: "InvalidValue", value: priority.to_string() });
                } else if !priorities.insert(priority) {
                    errs.push(VErr { field: "Priority".into(), code: "DuplicatedPriority", value: priority.to_string() });
                }
                if rn.t("IsNotSupported").is_some() {
                    errs.push(VErr { field: "IsNotSupported".into(), code: "NotSettable", value: rn.t_text("IsNotSupported").unwrap_or_default().to_owned() });
                }
                let enabled = rn.t_text("IsEnabled").map(|s| s.trim().eq_ignore_ascii_case("true") || s.trim() == "1").unwrap_or(true);
                let unsupported_stored = existing.is_some_and(|r| read_condition(r.condition.as_deref(), nm).is_err());
                if !create && unsupported_stored {
                    // Only the priority may change; the
                    // name, enabled flag and error flag must come back exactly as they were, and no predicate or action
                    // may be specified.
                    if let Some(r) = existing {
                        if !name.eq_ignore_ascii_case(&r.name) {
                            errs.push(VErr { field: "DisplayName".into(), code: "UnsupportedRule", value: name.clone() });
                        }
                        let was = r.state & state::ENABLED != 0;
                        if enabled != was {
                            errs.push(VErr { field: "IsEnabled".into(), code: "UnsupportedRule", value: if enabled { "True" } else { "False" }.into() });
                        }
                    }
                    if rn.t("IsInError").is_some() {
                        let v = rn.t_text("IsInError").unwrap_or_default().trim().to_owned();
                        errs.push(VErr { field: "IsInError".into(), code: "UnsupportedRule", value: v });
                    }
                    for (element, field) in [("Conditions", "Conditions"), ("Exceptions", "Exceptions")] {
                        if rn.t(element).is_some_and(|n| !n.children.is_empty()) {
                            errs.push(VErr { field: field.into(), code: "UnsupportedRule", value: "Specified".into() });
                        }
                    }
                    if rn.t("Actions").is_some_and(|n| !n.children.is_empty()) {
                        errs.push(VErr { field: "Actions".into(), code: "UnsupportedRule", value: "Specified".into() });
                    }
                    if errs.is_empty() {
                        ops.push((i, Op::Set { id: existing.map_or(0, |r| r.id), priority, patch: Patch::Keep }));
                    }
                    if !errs.is_empty() {
                        errors.push((i, errs));
                    }
                    continue;
                }
                let cond = condition(rn, nm, &mut errs);
                let built = actions(ctx, rn, &mut errs).await?;
                if errs.is_empty() {
                    let mut st = if enabled { state::ENABLED } else { 0 };
                    if built.exit {
                        st |= state::EXIT_AFTER_EXECUTION;
                    }
                    if rn.t_text("IsInError").is_some_and(|s| s.trim().eq_ignore_ascii_case("true")) {
                        st |= state::ERROR;
                    }
                    if let Some(r) = existing {
                        st |= r.state & state::ONLY_WHEN_OOF;
                    }
                    let row = RuleRow {
                        id: existing.map_or(0, |r| r.id),
                        folder_id: inbox,
                        sequence: 0,
                        state: st,
                        user_flags: 0,
                        level: 0,
                        provider: built.provider.to_owned(),
                        name,
                        provider_data: provider_data(),
                        condition: Some(cond.to_bytes()),
                        actions: Some(rule::encode_actions(&built.actions)),
                    };
                    ops.push((i, if create { Op::Create { priority, row } } else { Op::Set { id: row.id, priority, patch: Patch::Full(Box::new(row)) } }));
                }
            }
            _ => errs.push(VErr { field: "RuleId".into(), code: "UnexpectedError", value: String::new() }),
        }
        if !errs.is_empty() {
            errors.push((i, errs));
        }
    }
    if !errors.is_empty() {
        let mut x = Out::new();
        x.start("m:RuleOperationErrors", &[]);
        for (i, errs) in &errors {
            x.start("t:RuleOperationError", &[]);
            x.el("t:OperationIndex", &i.to_string());
            x.start("t:ValidationErrors", &[]);
            for e in errs {
                x.start("t:Error", &[]);
                x.el("t:FieldURI", &e.field);
                x.el("t:ErrorCode", e.code);
                x.el("t:ErrorMessage", &message_of(e));
                x.el("t:FieldValue", &e.value);
                x.end("t:Error");
            }
            x.end("t:ValidationErrors");
            x.end("t:RuleOperationError");
        }
        x.end("m:RuleOperationErrors");
        return Ok(error_response("UpdateInboxRules", &EwsError::msg("ErrorInboxRulesValidationError", "A validation error occurred while executing the rule operation."), &x.finish()));
    }
    // Apply: the inbox rules in priority order, then the sequences are renumbered from 10.
    let mut removes: Vec<i64> = Vec::new();
    let mut list: Vec<(i32, usize, RuleRow)> = Vec::new();
    for (pos, r) in stored.iter().filter(|r| is_inbox_rule(r)).enumerate() {
        list.push((pos as i32 + 1, pos, r.clone()));
    }
    let mut seq = list.len();
    for (_, op) in ops {
        match op {
            Op::Delete { id } => {
                list.retain(|(_, _, r)| r.id != id);
                removes.push(id);
            }
            Op::Create { priority, row } => {
                seq += 1;
                list.push((priority, seq, row));
            }
            Op::Set { id, priority, patch } => {
                if let Some(e) = list.iter_mut().find(|(_, _, r)| r.id == id) {
                    e.0 = priority;
                    match patch {
                        Patch::Full(row) => e.2 = *row,
                        Patch::Keep => {}
                    }
                }
            }
        }
    }
    list.sort_by_key(|(p, order, _)| (*p, *order));
    let upserts: Vec<RuleRow> = list
        .into_iter()
        .enumerate()
        .map(|(i, (_, _, mut r))| {
            r.sequence = 10 + i as i32;
            r
        })
        .collect();
    // Check the rules quota like RopModifyRules does.
    let total: usize = upserts.iter().map(|r| r.name.len() + r.provider.len() + r.provider_data.len() + r.condition.as_ref().map_or(0, Vec::len) + r.actions.as_ref().map_or(0, Vec::len)).sum();
    if total > 256 * 1024 {
        return Ok(error_response("UpdateInboxRules", &EwsError::msg("ErrorRulesOverQuota", "The rules quota has been exceeded."), ""));
    }
    ctx.store().apply_rules(ctx.aid(), inbox, false, &upserts, &removes).await?;
    for id in blobs {
        ctx.store().delete_message(ctx.aid(), id).await?;
    }
    let mut o = Out::new();
    o.start("m:UpdateInboxRulesResponse", &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Success")]);
    o.el("m:ResponseCode", "NoError");
    o.end("m:UpdateInboxRulesResponse");
    Ok(o.finish())
}

// ------------------------------------------------------------------ administration (Exchange Management Shell)

/// Whether the Inbox holds the Outlook rule blob (`IPM.RuleOrganizer`).
pub async fn outlook_blob_exists(store: &ex_store::Store, account_id: i64) -> Result<bool, ex_store::Error> {
    let inbox = store.folder_by_role(account_id, FolderRole::Inbox).await?.id;
    Ok(store.items_filtered(account_id, inbox, Some(true)).await?.iter().any(|i| i.item_class.eq_ignore_ascii_case("IPM.RuleOrganizer")))
}

pub async fn delete_outlook_blob(store: &ex_store::Store, account_id: i64) -> Result<(), ex_store::Error> {
    let inbox = store.folder_by_role(account_id, FolderRole::Inbox).await?.id;
    for i in store.items_filtered(account_id, inbox, Some(true)).await? {
        if i.item_class.eq_ignore_ascii_case("IPM.RuleOrganizer") {
            store.delete_message(account_id, i.id).await?;
        }
    }
    Ok(())
}

/// `Enable-InboxRule` / `Disable-InboxRule`: flips the enabled flag of the rule whose `RuleIdentity` (the store rule id as an
/// unsigned number) is `rule_number`. The rule's content is not read, so a rule without an EWS form can be switched as well
/// `Ok(false)`: no such rule.
pub async fn set_rule_enabled(store: &ex_store::Store, account_id: i64, rule_number: u64, on: bool) -> Result<bool, ex_store::Error> {
    let inbox = store.folder_by_role(account_id, FolderRole::Inbox).await?.id;
    let Some(mut row) = store.rules(account_id, inbox).await?.into_iter().find(|r| r.id as u64 == rule_number) else { return Ok(false) };
    if on {
        row.state |= state::ENABLED;
    } else {
        row.state &= !state::ENABLED;
    }
    store.apply_rules(account_id, inbox, false, &[row], &[]).await?;
    Ok(true)
}
