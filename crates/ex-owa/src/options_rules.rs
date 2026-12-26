//! Options → Inbox and sweep rules: `GetInboxRule`, `NewInboxRule`, `SetInboxRule`, `RemoveInboxRule`, `EnableInboxRule`,
//! `DisableInboxRule`.
//!
//! The rules are the mailbox's own server-side rules (the rule table Outlook shows and SMTP delivery runs); the commands go
//! through EWS `GetInboxRules` / `UpdateInboxRules` (`ex-ews/src/ops/rules.rs`), so there is one rules store. The OWA `InboxRule`
//! members (the properties of `Get-InboxRule`) are converted from and to the EWS rule. Conditions and actions EWS cannot express
//! come back as a rule with `SupportedByTask` false and keep only their priority and enabled flag.

use crate::{
    actions::Answer,
    ewsjson::{Dom, parse_xml},
    options::{failure, success},
};
use base64::Engine;
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const VERSION: &str = "V2017_08_18";
const NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn child<'a>(d: &'a Dom, n: &str) -> Option<&'a Dom> {
    d.children.iter().find(|c| c.name == n)
}

fn text<'a>(d: &'a Dom, n: &str) -> Option<&'a str> {
    child(d, n).map(|c| c.text.trim())
}

fn flag(d: &Dom, n: &str) -> bool {
    text(d, n).is_some_and(|t| t.eq_ignore_ascii_case("true"))
}

fn strings(d: &Dom, n: &str) -> Option<Vec<String>> {
    child(d, n).map(|c| c.children.iter().map(|s| s.text.trim().to_owned()).collect())
}

/// `PeopleIdentity` as `Get-InboxRule` lists a recipient: the rule stores the address only, so the name is the address
/// (lab: `DisplayName` equals `Address`, `AddressOrigin` 3).
fn people(d: &Dom, n: &str) -> Option<Vec<Value>> {
    child(d, n).map(|c| {
        c.children
            .iter()
            .map(|a| {
                let addr = text(a, "EmailAddress").unwrap_or_default();
                json!({"Address": addr, "AddressOrigin": 3, "DisplayName": addr, "RoutingType": "SMTP", "SmtpAddress": addr})
            })
            .collect()
    })
}

fn folder(d: &Dom, n: &str) -> Option<Value> {
    let f = child(d, n)?.children.first()?;
    let id = f.attr("Id")?;
    Some(json!({"DisplayName": id, "RawIdentity": id}))
}

/// The EWS RuleId is `RuleId.ToBase64String`: the store id's bytes in machine byte order (`BitConverter`). OWA shows it
/// as the decimal store rule id in the identity, so decode and encode it the same way.
fn rule_number(id: &str) -> Option<u64> {
    let b = base64::engine::general_purpose::STANDARD.decode(id.trim()).ok()?;
    Some(u64::from_le_bytes(b.try_into().ok()?))
}

fn rule_id(n: u64) -> String {
    base64::engine::general_purpose::STANDARD.encode(n.to_le_bytes())
}

/// The members of `Get-InboxRule` that stand for one condition or action set; `except` is the `ExceptIf` side.
const WORD_LISTS: [(&str, &str); 6] = [
    ("SubjectContainsWords", "ContainsSubjectStrings"),
    ("BodyContainsWords", "ContainsBodyStrings"),
    ("SubjectOrBodyContainsWords", "ContainsSubjectOrBodyStrings"),
    ("HeaderContainsWords", "ContainsHeaderStrings"),
    ("FromAddressContainsWords", "ContainsSenderStrings"),
    ("RecipientAddressContainsWords", "ContainsRecipientStrings"),
];
const BOOLS: [(&str, &str); 6] = [
    ("HasAttachment", "HasAttachments"),
    ("SentOnlyToMe", "SentOnlyToMe"),
    ("MyNameInToBox", "SentToMe"),
    ("MyNameInCcBox", "SentCcMe"),
    ("MyNameInToOrCcBox", "SentToOrCcMe"),
    ("MyNameNotInToBox", "NotSentToMe"),
];

/// The `RequestedAction` values (`NullableInboxRuleMessageFlag`) with the EWS `FlaggedForActionType` name and the text of
/// `ClientStrings.RequestedAction*`.
const FLAGGED: [(&str, &str, &str); 11] = [
    ("Any", "Any", "Any"),
    ("Call", "Call", "Call"),
    ("DoNotForward", "DoNotForward", "Do Not Forward"),
    ("FollowUp", "FollowUp", "Follow Up"),
    ("ForYourInformation", "FYI", "For Your Information"),
    ("Forward", "Forward", "Forward"),
    ("NoResponseNecessary", "NoResponseNecessary", "No Response Necessary"),
    ("Read", "Read", "Read"),
    ("Reply", "Reply", "Reply"),
    ("ReplyToAll", "ReplyToAll", "Reply All"),
    ("Review", "Review", "Review"),
];

/// `InboxRuleMessageType` with the EWS predicate it is, in the order of `InboxRuleDataProvider.ConditionMappings`, and the
/// text of `ServerStrings.InboxRuleMessageType*`.
const MESSAGE_TYPES: [(&str, &str, &str); 11] = [
    ("AutomaticReply", "IsAutomaticReply", "Automatic reply"),
    ("AutomaticForward", "IsAutomaticForward", "Automatically Forwarded"),
    ("Encrypted", "IsEncrypted", "Encrypted"),
    ("Calendaring", "IsMeetingRequest", "Meeting Request"),
    ("CalendaringResponse", "IsMeetingResponse", "Meeting Response"),
    ("PermissionControlled", "IsPermissionControlled", "Permission-Controlled"),
    ("Voicemail", "IsVoicemail", "Voice Mail"),
    ("Signed", "IsSigned", "Signed"),
    ("ApprovalRequest", "IsApprovalRequest", "Request for Approval"),
    ("ReadReceipt", "IsReadReceipt", "Read Receipt"),
    ("NonDeliveryReport", "IsNDR", "Non-Delivery Report"),
];

const NULL_FLAG: &str = "NullInboxRuleMessageFlag";
const NULL_TYPE: &str = "NullInboxRuleMessageType";

/// The members that are only in the answer when set (`EmitDefaultValue` false): the size and date ranges.
fn optional_member(k: &str) -> bool {
    k.ends_with("WithinSizeRangeMinimum") || k.ends_with("WithinSizeRangeMaximum") || k.ends_with("ReceivedAfterDate") || k.ends_with("ReceivedBeforeDate")
}

/// `ExDateTime` of a rule date (`ExDateTimeConverter.Parse`): offset or `Z` times as they are, a time without either is UTC.
fn parse_rule_time(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let t = s.trim();
    chrono::DateTime::parse_from_rfc3339(t).map(|d| d.with_timezone(&chrono::Utc)).ok().or_else(|| {
        ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d"]
            .iter()
            .find_map(|f| chrono::NaiveDateTime::parse_from_str(t, f).ok().or_else(|| chrono::NaiveDate::parse_from_str(t, f).ok().and_then(|d| d.and_hms_opt(0, 0, 0))))
            .map(|d| d.and_utc())
    })
}

/// `InboxRule.GetDateString` with the default `DescriptionTimeFormat` `ddd, dd MMM yyyy HH':'mm' 'tt`.
fn date_text(s: &str) -> String {
    rule_date_text(s, "ddd, dd MMM yyyy HH':'mm' 'tt")
}

/// `InboxRule.GetDateString(date)` with a `DescriptionTimeFormat` (a .NET custom date and time format: `d dd ddd dddd M MM MMM MMMM yy yyyy h hh H HH m mm s ss tt`,
/// `'quoted'` text and other characters as they are; the time zone is UTC, `DescriptionTimeZone` of the rule). A text that is no time stays as it is.
pub fn rule_date_text(s: &str, format: &str) -> String {
    use chrono::{Datelike, Timelike};
    let Some(d) = parse_rule_time(s) else { return s.to_owned() };
    let f: Vec<char> = format.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < f.len() {
        let c = f[i];
        let run = f[i..].iter().take_while(|x| **x == c).count();
        i += run;
        match c {
            '\'' => {
                // quoted text up to the next quote
                let end = f[i..].iter().position(|x| *x == '\'').map_or(f.len(), |p| i + p);
                out.extend(&f[i..end]);
                i = (end + 1).min(f.len());
            }
            'd' => match run {
                1 => out.push_str(&d.day().to_string()),
                2 => out.push_str(&format!("{:02}", d.day())),
                3 => out.push_str(&d.format("%a").to_string()),
                _ => out.push_str(&d.format("%A").to_string()),
            },
            'M' => match run {
                1 => out.push_str(&d.month().to_string()),
                2 => out.push_str(&format!("{:02}", d.month())),
                3 => out.push_str(&d.format("%b").to_string()),
                _ => out.push_str(&d.format("%B").to_string()),
            },
            'y' => match run {
                1 | 2 => out.push_str(&format!("{:02}", d.year().rem_euclid(100))),
                _ => out.push_str(&format!("{:0width$}", d.year(), width = run.min(5))),
            },
            'h' => {
                let h = if d.hour() % 12 == 0 { 12 } else { d.hour() % 12 };
                out.push_str(&if run == 1 { h.to_string() } else { format!("{h:02}") });
            }
            'H' => out.push_str(&if run == 1 { d.hour().to_string() } else { format!("{:02}", d.hour()) }),
            'm' => out.push_str(&if run == 1 { d.minute().to_string() } else { format!("{:02}", d.minute()) }),
            's' => out.push_str(&if run == 1 { d.second().to_string() } else { format!("{:02}", d.second()) }),
            't' => out.push_str(if d.hour() < 12 { if run == 1 { "A" } else { "AM" } } else if run == 1 { "P" } else { "PM" }),
            _ => out.extend(std::iter::repeat_n(c, run)),
        }
    }
    out
}

const PEOPLE: [(&str, &str); 2] = [("From", "FromAddresses"), ("SentTo", "SentToAddresses")];

fn blank_rule() -> Map<String, Value> {
    let mut m = Map::new();
    for p in ["", "ExceptIf"] {
        for k in ["BodyContainsWords", "FromAddressContainsWords", "HeaderContainsWords", "RecipientAddressContainsWords", "SubjectContainsWords", "SubjectOrBodyContainsWords", "From", "SentTo", "FromSubscription", "HasClassification"] {
            m.insert(format!("{p}{k}"), Value::Null);
        }
        for k in ["HasAttachment", "MyNameInCcBox", "MyNameInToBox", "MyNameInToOrCcBox", "MyNameNotInToBox", "SentOnlyToMe"] {
            m.insert(format!("{p}{k}"), json!(false));
        }
        m.insert(format!("{p}FlaggedForAction"), json!("NullInboxRuleMessageFlag"));
        m.insert(format!("{p}RequestedAction"), json!("NullInboxRuleMessageFlag"));
        m.insert(format!("{p}MessageTypeMatches"), json!("NullInboxRuleMessageType"));
        m.insert(format!("{p}WithImportance"), json!("NullImportance"));
        m.insert(format!("{p}WithSensitivity"), json!("NullSensitivity"));
    }
    for k in ["ApplyCategory", "ApplySystemCategory", "CopyToFolder", "DeleteSystemCategory", "ForwardAsAttachmentTo", "ForwardTo", "MoveToFolder", "RedirectTo", "SendTextMessageNotificationTo"] {
        m.insert(k.into(), Value::Null);
    }
    for k in ["DeleteMessage", "MarkAsRead", "PinMessage", "StopProcessingRules"] {
        m.insert(k.into(), json!(false));
    }
    m.insert("MarkImportance".into(), json!("NullImportance"));
    m
}

/// A rule of `GetInboxRules` as the members of `Get-InboxRule`. The folder members hold the EWS folder id until [`present`]
/// turns them into the identities the cmdlet shows; `Description` is added there as well.
fn to_owa(rule: &Dom, guid: &str) -> Map<String, Value> {
    let mut m = blank_rule();
    for (prefix, sec) in [("", "Conditions"), ("ExceptIf", "Exceptions")] {
        let Some(s) = child(rule, sec) else { continue };
        for (k, e) in WORD_LISTS {
            if let Some(v) = strings(s, e) {
                // `ContainsSenderStrings` and `ContainsRecipientStrings` are kept as search keys (upper case); the cmdlet showed what was typed (lab: lower case).
                let v: Vec<String> = if e == "ContainsSenderStrings" || e == "ContainsRecipientStrings" { v.iter().map(|w| w.to_lowercase()).collect() } else { v };
                m.insert(format!("{prefix}{k}"), json!(v));
            }
        }
        for (k, e) in BOOLS {
            m.insert(format!("{prefix}{k}"), json!(flag(s, e)));
        }
        for (k, e) in PEOPLE {
            if let Some(v) = people(s, e) {
                m.insert(format!("{prefix}{k}"), json!(v));
            }
        }
        if let Some(i) = text(s, "Importance") {
            m.insert(format!("{prefix}WithImportance"), json!(i));
        }
        if let Some(i) = text(s, "Sensitivity") {
            // EWS says `Confidential`, the cmdlet enum `CompanyConfidential`.
            m.insert(format!("{prefix}WithSensitivity"), json!(if i == "Confidential" { "CompanyConfidential" } else { i }));
        }
        if let Some(a) = text(s, "FlaggedForAction").and_then(|a| FLAGGED.iter().find(|(_, ews, _)| *ews == a)) {
            m.insert(format!("{prefix}FlaggedForAction"), json!(a.0));
            m.insert(format!("{prefix}RequestedAction"), json!(a.0));
        }
        if let Some((name, _, _)) = MESSAGE_TYPES.iter().rev().find(|(_, ews, _)| flag(s, ews)) {
            m.insert(format!("{prefix}MessageTypeMatches"), json!(name));
        }
        if let Some(z) = child(s, "WithinDateRange") {
            for (k, e) in [("ReceivedAfterDate", "StartDateTime"), ("ReceivedBeforeDate", "EndDateTime")] {
                if let Some(t) = text(z, e).filter(|t| !t.is_empty()) {
                    m.insert(format!("{prefix}{k}"), json!(t));
                }
            }
        }
        for (k, e) in [("HasClassification", "MessageClassifications"), ("FromSubscription", "FromConnectedAccounts")] {
            if let Some(v) = strings(s, e).filter(|v| !v.is_empty()) {
                let ids: Vec<Value> = v.iter().map(|g| json!({"DisplayName": g, "RawIdentity": g})).collect();
                m.insert(format!("{prefix}{k}"), json!(ids));
            }
        }
        // The rule keeps the range in KB; the cmdlet shows bytes (lab: 5000000 bytes read back as 4999168).
        if let Some(z) = child(s, "WithinSizeRange") {
            for (k, e) in [("WithinSizeRangeMinimum", "MinimumSize"), ("WithinSizeRangeMaximum", "MaximumSize")] {
                if let Some(kb) = text(z, e).and_then(|t| t.parse::<u64>().ok()) {
                    m.insert(format!("{prefix}{k}"), json!(kb.saturating_mul(1024)));
                }
            }
        }
    }
    // `GetInboxRules` writes the actions directly under the rule (ex-ews); the schema wraps them in `Actions`.
    if let Some(a) = Some(child(rule, "Actions").unwrap_or(rule)) {
        for (k, e) in [("MoveToFolder", "MoveToFolder"), ("CopyToFolder", "CopyToFolder")] {
            if let Some(f) = folder(a, e) {
                m.insert(k.into(), f);
            }
        }
        m.insert("DeleteMessage".into(), json!(flag(a, "Delete")));
        m.insert("MarkAsRead".into(), json!(flag(a, "MarkAsRead")));
        // A rule that deletes the message always stops processing (lab: `DeleteMessage` alone reads back with
        // `StopProcessingRules` true).
        m.insert("StopProcessingRules".into(), json!(flag(a, "StopProcessingRules") || flag(a, "Delete")));
        if let Some(i) = text(a, "MarkImportance") {
            m.insert("MarkImportance".into(), json!(i));
        }
        if let Some(c) = strings(a, "AssignCategories") {
            m.insert("ApplyCategory".into(), json!(c));
        }
        for (k, e) in [("ForwardTo", "ForwardToRecipients"), ("RedirectTo", "RedirectToRecipients"), ("ForwardAsAttachmentTo", "ForwardAsAttachmentToRecipients")] {
            if let Some(v) = people(a, e) {
                m.insert(k.into(), json!(v));
            }
        }
    }
    let name = text(rule, "DisplayName").unwrap_or_default();
    let id = rule_number(text(rule, "RuleId").unwrap_or_default()).unwrap_or(0);
    let identity = format!("{guid}\\{id}");
    m.insert("Name".into(), json!(name));
    m.insert("Priority".into(), json!(text(rule, "Priority").and_then(|p| p.parse::<i64>().ok()).unwrap_or(1)));
    m.insert("Identity".into(), json!({"DisplayName": identity, "RawIdentity": identity}));
    m.insert("DescriptionTimeFormat".into(), json!("ddd, dd MMM yyyy HH':'mm' 'tt"));
    m.insert("DescriptionTimeZone".into(), json!("tzone://Microsoft/Utc"));
    m.insert("Enabled".into(), json!(flag(rule, "IsEnabled")));
    m.insert("ErrorType".into(), json!(0));
    m.insert("InError".into(), json!(flag(rule, "IsInError")));
    m.insert("SupportedByTask".into(), json!(!flag(rule, "IsNotSupported")));
    m.insert("WarningMessages".into(), Value::Null);
    m
}

/// `RuleDescription.BuildDescriptionStringFromCollection`: `'a' or 'b'`; after 200 characters the list ends with the delimiter and `...`.
fn quote_list(items: &[String], delim: &str) -> String {
    let mut v = String::from("'");
    let mut first = true;
    for i in items {
        if v.chars().count() > 200 {
            v.push_str(delim);
            v.push_str("...");
            break;
        }
        if first {
            first = false;
        } else {
            v.push(' ');
            v.push_str(delim);
            v.push_str(" '");
        }
        v.push_str(i);
        v.push('\'');
    }
    v
}

fn string_items(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn person_items(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|p| p["DisplayName"].as_str().or_else(|| p["Address"].as_str())).map(str::to_owned).collect()
}

/// `ByteQuantifiedSize.ToString`: the largest unit that keeps the value at 1 or more, up to three decimals, and the byte count.
fn size_text(bytes: u64) -> String {
    let d = bytes.to_string();
    let mut grouped = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut u, mut v) = (0, bytes as f64);
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let num = if u == 0 { bytes.to_string() } else { format!("{v:.3}").trim_end_matches('0').trim_end_matches('.').to_owned() };
    format!("{num} {} ({grouped} bytes)", units[u])
}

fn sensitivity_text(s: &str) -> &str {
    if s == "CompanyConfidential" { "Company Confidential" } else { s }
}

/// `InboxRule.Description` (`BuildDescription`): conditions, exceptions and actions in the order of
/// `InboxRuleDataProvider.ConditionMappings` / `ActionMappings`, the texts of `RulesTasksStrings.InboxRuleDescription*`
/// (checked against the lab). `folders` maps a folder member to the folder's name.
fn description(m: &Map<String, Value>, folders: &HashMap<&'static str, String>) -> Value {
    let null = Value::Null;
    let lines = |p: &str| -> Vec<String> {
        let g = |k: &str| m.get(&format!("{p}{k}")).unwrap_or(&null);
        let on = |k: &str| g(k) == &json!(true);
        let words = |k: &str, t: &str| Some(string_items(g(k))).filter(|w| !w.is_empty()).map(|w| t.replace("{0}", &quote_list(&w, "or")));
        let people = |k: &str, t: &str| Some(person_items(g(k))).filter(|w| !w.is_empty()).map(|w| t.replace("{0}", &quote_list(&w, "or")));
        let mut l = Vec::new();
        l.extend(words("BodyContainsWords", "the body of the message contains the words {0}"));
        if let Some(a) = g("RequestedAction").as_str().and_then(|a| FLAGGED.iter().find(|f| f.0 == a)) {
            l.push(match a.0 {
                "Any" => "the sender requested any action".to_owned(),
                "ForYourInformation" => "the sender requested no follow-up (the message was sent only \"for your information\")".to_owned(),
                "NoResponseNecessary" => "the sender indicated that no response is necessary".to_owned(),
                _ => format!("the sender requested you to {}", a.2),
            });
        }
        l.extend(people("From", "the message was received from {0}"));
        l.extend(words("FromAddressContainsWords", "the sender's address contains these words: {0}"));
        l.extend(words("HeaderContainsWords", "the header of the message contains the words {0}"));
        if on("HasAttachment") {
            l.push("the message has an attachment".to_owned());
        }
        let classes: Vec<String> = g("HasClassification").as_array().into_iter().flatten().filter_map(|i| i["DisplayName"].as_str()).map(str::to_owned).collect();
        if !classes.is_empty() {
            l.push(format!("the message is classified as {}", quote_list(&classes, "or")));
        }
        if let Some(t) = g("MessageTypeMatches").as_str().and_then(|t| MESSAGE_TYPES.iter().find(|m| m.0 == t)) {
            l.push(format!("the message is {}.", t.2));
        }
        for (k, t) in [
            ("MyNameInCcBox", "my name is in the Cc box"),
            ("MyNameInToBox", "my name is in the To box"),
            ("MyNameInToOrCcBox", "my name is in the To or Cc box"),
            ("MyNameNotInToBox", "my name is not in the To box"),
        ] {
            if on(k) {
                l.push(t.to_owned());
            }
        }
        match (g("ReceivedAfterDate").as_str(), g("ReceivedBeforeDate").as_str()) {
            (Some(a), Some(b)) => l.push(format!("the message was received between {} and {}", date_text(a), date_text(b))),
            (Some(a), None) => l.push(format!("the message was received after {}", date_text(a))),
            (None, Some(b)) => l.push(format!("the message was received before {}", date_text(b))),
            _ => {}
        }
        l.extend(words("RecipientAddressContainsWords", "a recipient address contains the words {0}"));
        if on("SentOnlyToMe") {
            l.push("the message was sent only to me.".to_owned());
        }
        l.extend(people("SentTo", "the message was sent to {0}"));
        l.extend(words("SubjectContainsWords", "the message includes specific words in the subject {0}"));
        l.extend(words("SubjectOrBodyContainsWords", "the message includes specific words in the subject or body {0}"));
        if let Some(i) = g("WithImportance").as_str().filter(|i| *i != "NullImportance") {
            l.push(format!("the message was sent with {i} importance"));
        }
        match (g("WithinSizeRangeMinimum").as_u64(), g("WithinSizeRangeMaximum").as_u64()) {
            (Some(a), Some(b)) => l.push(format!("the message size is between {} and {}", size_text(a), size_text(b))),
            (None, Some(b)) => l.push(format!("the message is smaller than {}", size_text(b))),
            (Some(a), None) => l.push(format!("the message is larger than {}", size_text(a))),
            _ => {}
        }
        if let Some(s) = g("WithSensitivity").as_str().filter(|i| *i != "NullSensitivity") {
            l.push(format!("the message has \"{}\" sensitivity", sensitivity_text(s)));
        }
        l
    };
    let mut actions = Vec::new();
    let g = |k: &str| m.get(k).unwrap_or(&null);
    if let Some(c) = Some(string_items(g("ApplyCategory"))).filter(|c| !c.is_empty()) {
        actions.push(format!("apply the following category: '{}'", quote_list(&c, "and")));
    }
    if let Some(f) = folders.get("CopyToFolder") {
        actions.push(format!("copy the message to the following folder: '{f}'"));
    }
    if g("DeleteMessage") == &json!(true) {
        actions.push("delete the message".into());
    }
    if let Some(p) = Some(person_items(g("ForwardAsAttachmentTo"))).filter(|p| !p.is_empty()) {
        actions.push(format!("forward the message to {} as an attachment", quote_list(&p, "and")));
    }
    if let Some(p) = Some(person_items(g("ForwardTo"))).filter(|p| !p.is_empty()) {
        actions.push(format!("forward the message to {}", quote_list(&p, "and")));
    }
    if g("MarkAsRead") == &json!(true) {
        actions.push("mark the message as Read".into());
    }
    if let Some(i) = g("MarkImportance").as_str().filter(|i| *i != "NullImportance") {
        actions.push(format!("mark the message as {i} importance"));
    }
    if let Some(f) = folders.get("MoveToFolder") {
        actions.push(format!("move the message to folder '{f}'"));
    }
    if g("PinMessage") == &json!(true) {
        actions.push("pin the message".into());
    }
    if let Some(p) = Some(person_items(g("RedirectTo"))).filter(|p| !p.is_empty()) {
        actions.push(format!("redirect the message to {}", quote_list(&p, "and")));
    }
    if g("StopProcessingRules") == &json!(true) {
        actions.push("stop processing more rules on this message".into());
    }
    json!({
        "ActionDescriptions": actions, "ActivationDescription": null, "ConditionDescriptions": lines(""), "ExceptionDescriptions": lines("ExceptIf"),
        "ExpiryDescription": null, "RuleDescriptionActivation": "Activation date:", "RuleDescriptionExceptIf": "Except if the message:",
        "RuleDescriptionExpiry": "Expiry date:", "RuleDescriptionIf": "If the message:", "RuleDescriptionTakeActions": "Take the following actions:",
    })
}

// ------------------------------------------------------------------------------------------------------- to EWS

fn str_list(el: &str, v: &Value) -> String {
    let items: String = v.as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| format!("<t:String>{}</t:String>", esc(s))).collect();
    format!("<t:{el}>{items}</t:{el}>")
}

fn addr_list(el: &str, v: &Value) -> String {
    let items: String = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["SmtpAddress"].as_str().or_else(|| p["SMTPAddress"].as_str()).or_else(|| p["Address"].as_str()).map(|a| (a, a)))
        .map(|(n, a)| format!("<t:Address><t:Name>{}</t:Name><t:EmailAddress>{}</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Address>", esc(n), esc(a)))
        .collect();
    format!("<t:{el}>{items}</t:{el}>")
}

fn nonempty(v: &Value) -> bool {
    v.as_array().is_some_and(|a| !a.is_empty())
}

fn null_enum(v: &Value, none: &str) -> Option<String> {
    v.as_str().filter(|s| *s != none && !s.is_empty()).map(str::to_owned)
}

/// The EWS `Rule` for `Get-InboxRule` style members (`m` has every member, see [`blank_rule`]).
fn to_ews(m: &Map<String, Value>, rule_id: Option<&str>, priority: i64, enabled: bool) -> String {
    let side = |p: &str| -> String {
        let g = |k: &str| m.get(&format!("{p}{k}")).unwrap_or(&Value::Null);
        let mut x = String::new();
        for (k, e) in WORD_LISTS {
            if nonempty(g(k)) {
                x += &str_list(e, g(k));
            }
        }
        for (k, e) in BOOLS {
            if g(k) == &json!(true) {
                x += &format!("<t:{e}>true</t:{e}>");
            }
        }
        for (k, e) in PEOPLE {
            if nonempty(g(k)) {
                x += &addr_list(e, g(k));
            }
        }
        if let Some(i) = null_enum(g("WithImportance"), "NullImportance") {
            x += &format!("<t:Importance>{}</t:Importance>", esc(&i));
        }
        if let Some(i) = null_enum(g("WithSensitivity"), "NullSensitivity") {
            let i = if i == "CompanyConfidential" { "Confidential".to_owned() } else { i };
            x += &format!("<t:Sensitivity>{}</t:Sensitivity>", esc(&i));
        }
        if let Some(a) = g("RequestedAction").as_str().and_then(|a| FLAGGED.iter().find(|f| f.0 == a)) {
            x += &format!("<t:FlaggedForAction>{}</t:FlaggedForAction>", a.1);
        }
        if let Some(t) = g("MessageTypeMatches").as_str().and_then(|t| MESSAGE_TYPES.iter().find(|m| m.0 == t)) {
            x += &format!("<t:{0}>true</t:{0}>", t.1);
        }
        for (k, e) in [("HasClassification", "MessageClassifications"), ("FromSubscription", "FromConnectedAccounts")] {
            let ids: Vec<String> = g(k).as_array().into_iter().flatten().filter_map(|i| i["RawIdentity"].as_str().or_else(|| i["DisplayName"].as_str()).or_else(|| i.as_str())).map(str::to_owned).collect();
            if !ids.is_empty() {
                x += &str_list(e, &json!(ids));
            }
        }
        let (after, before) = (g("ReceivedAfterDate").as_str().filter(|t| !t.is_empty()), g("ReceivedBeforeDate").as_str().filter(|t| !t.is_empty()));
        if after.is_some() || before.is_some() {
            x += "<t:WithinDateRange>";
            if let Some(t) = after {
                x += &format!("<t:StartDateTime>{}</t:StartDateTime>", esc(t));
            }
            if let Some(t) = before {
                x += &format!("<t:EndDateTime>{}</t:EndDateTime>", esc(t));
            }
            x += "</t:WithinDateRange>";
        }
        let (lo, hi) = (g("WithinSizeRangeMinimum").as_u64(), g("WithinSizeRangeMaximum").as_u64());
        if lo.is_some() || hi.is_some() {
            x += "<t:WithinSizeRange>";
            if let Some(v) = lo {
                x += &format!("<t:MinimumSize>{}</t:MinimumSize>", v / 1024);
            }
            if let Some(v) = hi {
                x += &format!("<t:MaximumSize>{}</t:MaximumSize>", v / 1024);
            }
            x += "</t:WithinSizeRange>";
        }
        x
    };
    let mut actions = String::new();
    for k in ["MoveToFolder", "CopyToFolder"] {
        if let Some(id) = m[k]["RawIdentity"].as_str() {
            actions += &format!("<t:{k}><t:FolderId Id=\"{}\"/></t:{k}>", esc(id));
        }
    }
    for (k, e) in [("DeleteMessage", "Delete"), ("MarkAsRead", "MarkAsRead"), ("StopProcessingRules", "StopProcessingRules")] {
        if m[k] == json!(true) {
            actions += &format!("<t:{e}>true</t:{e}>");
        }
    }
    if let Some(i) = null_enum(&m["MarkImportance"], "NullImportance") {
        actions += &format!("<t:MarkImportance>{}</t:MarkImportance>", esc(&i));
    }
    if nonempty(&m["ApplyCategory"]) {
        actions += &str_list("AssignCategories", &m["ApplyCategory"]);
    }
    for (k, e) in [("ForwardTo", "ForwardToRecipients"), ("RedirectTo", "RedirectToRecipients"), ("ForwardAsAttachmentTo", "ForwardAsAttachmentToRecipients")] {
        if nonempty(&m[k]) {
            actions += &addr_list(e, &m[k]);
        }
    }
    let id = rule_id.map(|i| format!("<t:RuleId>{i}</t:RuleId>")).unwrap_or_default();
    let name = esc(m["Name"].as_str().unwrap_or_default());
    format!(
        "<t:Rule>{id}<t:DisplayName>{name}</t:DisplayName><t:Priority>{priority}</t:Priority><t:IsEnabled>{enabled}</t:IsEnabled>\
         <t:Conditions>{}</t:Conditions><t:Exceptions>{}</t:Exceptions><t:Actions>{actions}</t:Actions></t:Rule>",
        side(""),
        side("ExceptIf")
    )
}

// ------------------------------------------------------------------------------------------------------ commands

async fn ews(r: &AppState, acct: &Account, xml: String) -> Result<Dom, String> {
    let out = ex_ews::run_operation(r.clone(), acct.clone(), "Exchange2016", xml.as_bytes()).await.map_err(|f| f.message)?;
    parse_xml(&out)
}

async fn current(r: &AppState, acct: &Account) -> Result<Vec<Dom>, String> {
    let d = ews(r, acct, format!("<m:GetInboxRules {NS}><m:MailboxSmtpAddress>{}</m:MailboxSmtpAddress></m:GetInboxRules>", esc(&acct.primary_address))).await?;
    Ok(child(&d, "InboxRules").map(|c| c.children.clone()).unwrap_or_default())
}

fn guid(acct: &Account) -> String {
    ex_core::ids::mailbox_guid(&acct.primary_address).to_string()
}

fn alias(acct: &Account) -> &str {
    acct.primary_address.split('@').next().unwrap_or_default()
}

/// `contoso.com/Users/alias`: the identity of the mailbox as the cmdlets show it (lab: `contoso.com/Users/reatest1`).
fn canonical(r: &AppState, acct: &Account) -> String {
    let domain = r.config.domains.first().cloned().or_else(|| acct.primary_address.split_once('@').map(|(_, d)| d.to_owned())).unwrap_or_default();
    format!("{domain}/Users/{}", alias(acct))
}

fn unexpected() -> Answer {
    Answer::Json(failure(VERSION, 0, "Unexpected error.", false))
}

fn find_desc<'a>(d: &'a Dom, n: &str) -> Option<&'a Dom> {
    if d.name == n {
        return Some(d);
    }
    d.children.iter().find_map(|c| find_desc(c, n))
}

const ROOT: &str = "<t:DistinguishedFolderId Id=\"msgfolderroot\"/>";

/// Id, name and parent id of a folder (`GetFolder`); `target` is a `FolderId` or `DistinguishedFolderId` element.
async fn get_folder(r: &AppState, acct: &Account, target: &str) -> Option<(String, String, String)> {
    let xml = format!(
        "<m:GetFolder {NS}><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/>\
         <t:FieldURI FieldURI=\"folder:ParentFolderId\"/></t:AdditionalProperties></m:FolderShape><m:FolderIds>{target}</m:FolderIds></m:GetFolder>"
    );
    let d = ews(r, acct, xml).await.ok()?;
    if find_desc(&d, "ResponseCode")?.text.trim() != "NoError" {
        return None;
    }
    let f = find_desc(&d, "Folders")?.children.first()?;
    let id = child(f, "FolderId")?.attr("Id")?.to_owned();
    let parent = child(f, "ParentFolderId").and_then(|p| p.attr("Id")).unwrap_or_default().to_owned();
    Some((id, text(f, "DisplayName")?.to_owned(), parent))
}

/// Folder name and the path below the mailbox root (`Inbox\Sub`) of a folder id.
async fn folder_path(r: &AppState, acct: &Account, root: &str, id: &str) -> Option<(String, String)> {
    let mut names = Vec::new();
    let mut cur = id.to_owned();
    for _ in 0..16 {
        let (_, name, parent) = get_folder(r, acct, &format!("<t:FolderId Id=\"{}\"/>", esc(&cur))).await?;
        names.push(name);
        if parent.is_empty() || parent == root {
            break;
        }
        cur = parent;
    }
    names.reverse();
    Some((names.last()?.clone(), names.join("\\")))
}

/// The id of the folder at `path` below the mailbox root.
async fn folder_by_path(r: &AppState, acct: &Account, path: &str) -> Option<String> {
    let mut cur = get_folder(r, acct, ROOT).await?.0;
    for seg in path.split('\\').filter(|s| !s.is_empty()) {
        let xml = format!(
            "<m:FindFolder {NS} Traversal=\"Shallow\"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/>\
             </t:AdditionalProperties></m:FolderShape><m:ParentFolderIds><t:FolderId Id=\"{}\"/></m:ParentFolderIds></m:FindFolder>",
            esc(&cur)
        );
        let d = ews(r, acct, xml).await.ok()?;
        let hit = find_desc(&d, "Folders")?.children.iter().find(|f| text(f, "DisplayName").is_some_and(|n| n.eq_ignore_ascii_case(seg)))?;
        cur = child(hit, "FolderId")?.attr("Id")?.to_owned();
    }
    Some(cur)
}

/// A folder member of a request (`MoveToFolder` / `CopyToFolder`, an `Identity`) as the EWS id: the cmdlet takes a folder path
/// (`<mailbox>:\Inbox`) or an id. Lab: an id that is not one is the fault `ErrorInvalidIdMalformedException`; a path that does
/// not exist is a cmdlet error.
async fn resolve_folder(r: &AppState, acct: &Account, v: &Value) -> Result<Option<String>, Answer> {
    let raw = v.get("RawIdentity").and_then(Value::as_str).or_else(|| v.get("DisplayName").and_then(Value::as_str)).unwrap_or_default();
    if raw.is_empty() {
        return Ok(None);
    }
    if let Some(i) = raw.find(":\\") {
        return match folder_by_path(r, acct, &raw[i + 2..]).await {
            Some(id) => Ok(Some(id)),
            None => Err(Answer::Json(failure(
                VERSION,
                2,
                &format!("Can't find mailbox folder \"{raw}\". Please make sure you typed the name correctly. Reason: The operation couldn't be performed because '{raw}' couldn't be found."),
                false,
            ))),
        };
    }
    match get_folder(r, acct, &format!("<t:FolderId Id=\"{}\"/>", esc(raw))).await {
        Some((id, ..)) => Ok(Some(id)),
        None => Err(Answer::Fault("ErrorInvalidIdMalformedException", "Id is malformed.")),
    }
}

/// The rule as `InboxRule` of the answer: folders as mailbox folder identities, the description added.
async fn present(r: &AppState, acct: &Account, mut m: Map<String, Value>) -> Value {
    let canon = canonical(r, acct);
    let mut names: HashMap<&'static str, String> = HashMap::new();
    let root = get_folder(r, acct, ROOT).await.map(|f| f.0).unwrap_or_default();
    for k in ["MoveToFolder", "CopyToFolder"] {
        let Some(id) = m.get(k).and_then(|f| f["RawIdentity"].as_str()).map(str::to_owned) else { continue };
        match folder_path(r, acct, &root, &id).await {
            Some((name, path)) => {
                m.insert(k.into(), json!({"DisplayName": name, "RawIdentity": format!("{canon}:\\{path}")}));
                names.insert(k, name);
            }
            // The folder can't be resolved: `[folder not found]` in the description and no folder.
            None => {
                m.insert(k.into(), Value::Null);
                names.insert(k, "[folder not found]".to_owned());
            }
        }
    }
    let d = description(&m, &names);
    m.insert("Description".into(), d);
    Value::Object(m)
}

pub(crate) async fn get(r: &AppState, acct: &Account) -> Answer {
    get_with(r, acct, false).await
}

/// `Get-InboxRule`; `include_hidden`: every rule of the Inbox (`-IncludeHidden`), the ones that are not Inbox rules included.
pub(crate) async fn get_with(r: &AppState, acct: &Account, include_hidden: bool) -> Answer {
    let rules = if include_hidden {
        match ex_ews::all_inbox_rules(r.clone(), acct.clone()).await.map_err(|f| f.message).and_then(|x| parse_xml(&x)) {
            Ok(d) => child(&d, "InboxRules").map(|c| c.children.clone()).unwrap_or_default(),
            Err(_) => return unexpected(),
        }
    } else {
        match current(r, acct).await {
            Ok(v) => v,
            Err(_) => return unexpected(),
        }
    };
    let g = guid(acct);
    let mut list = Vec::new();
    for d in &rules {
        list.push(present(r, acct, to_owa(d, &g)).await);
    }
    Answer::Json(success(VERSION, json!({"InboxRuleCollection": {"InboxRules": list}})))
}

fn validation(dom: &Dom) -> Answer {
    if find_desc(dom, "ErrorCode").is_some_and(|c| c.text.trim() == "MissingAction") {
        return Answer::Json(failure(VERSION, 2, "An Inbox rule must include at least one action.", false));
    }
    let msg = dom.children.iter().find(|c| c.name == "MessageText").map(|c| c.text.clone()).unwrap_or_else(|| "The rule is not valid.".into());
    Answer::Json(failure(VERSION, 2, &msg, true))
}

async fn update(r: &AppState, acct: &Account, op: String, remove_blob: bool) -> Answer {
    // The legacy Outlook rule blob is deleted when the rules are saved (the cmdlets ask first, see `shell_rules`).
    let blob = if remove_blob { "<m:RemoveOutlookRuleBlob>true</m:RemoveOutlookRuleBlob>" } else { "" };
    let xml = format!("<m:UpdateInboxRules {NS}>{blob}<m:Operations>{op}</m:Operations></m:UpdateInboxRules>");
    match ews(r, acct, xml).await {
        Ok(d) if text(&d, "ResponseCode") == Some("NoError") => Answer::Json(success(VERSION, json!({}))),
        Ok(d) => validation(&d),
        Err(m) => Answer::Json(failure(VERSION, 2, &m, true)),
    }
}

/// Fills the members of `data` over `m` (the request carries only what the user changed).
fn apply(m: &mut Map<String, Value>, data: &Map<String, Value>) {
    for (k, v) in data {
        // The size and date members are only in the answer when they are set, so `blank_rule` has no place for them.
        let size = optional_member(k);
        if size && v.is_null() {
            m.remove(k);
        } else if (m.contains_key(k) || size) && k != "Identity" && k != "Description" {
            m.insert(k.clone(), v.clone());
        }
        // `FlaggedForAction` and `RequestedAction` are the same condition (`NewInboxRuleData`).
        for (a, b) in [("RequestedAction", "FlaggedForAction"), ("ExceptIfRequestedAction", "ExceptIfFlaggedForAction")] {
            if k == a || k == b {
                m.insert((if k == a { b } else { a }).to_owned(), v.clone());
            }
        }
    }
}

const IMPORTANCE: [&str; 4] = ["NullImportance", "Low", "Normal", "High"];
const SENSITIVITY: [&str; 5] = ["NullSensitivity", "Normal", "Personal", "Private", "CompanyConfidential"];

/// The members whose enum value `DataContractJsonSerializer` refuses (lab: `ArgumentException` naming the enum type).
fn bad_enum(data: &Map<String, Value>) -> Option<Answer> {
    let flags: Vec<&str> = std::iter::once(NULL_FLAG).chain(FLAGGED.iter().map(|f| f.0)).collect();
    let types: Vec<&str> = std::iter::once(NULL_TYPE).chain(MESSAGE_TYPES.iter().map(|t| t.0)).collect();
    let sets: [(&[&str], &str, &[&str]); 4] = [
        (&["WithImportance", "ExceptIfWithImportance", "MarkImportance"], "NullableImportance", &IMPORTANCE),
        (&["WithSensitivity", "ExceptIfWithSensitivity"], "NullableSensitivity", &SENSITIVITY),
        (&["RequestedAction", "ExceptIfRequestedAction", "FlaggedForAction", "ExceptIfFlaggedForAction"], "NullableInboxRuleMessageFlag", &flags),
        (&["MessageTypeMatches", "ExceptIfMessageTypeMatches"], "NullableInboxRuleMessageType", &types),
    ];
    for (keys, ty, ok) in sets {
        for k in keys {
            if let Some(v) = data.get(*k).and_then(Value::as_str).filter(|v| !ok.contains(v)) {
                return Some(Answer::FaultOwned("ArgumentException", format!("Invalid value '{v}' for enum 'Microsoft.Exchange.Services.Wcf.Types.{ty}'")));
            }
        }
    }
    None
}

/// Conditions and actions of `New-InboxRule` that the mailbox rule table (EWS `Rule`) cannot hold here.
fn unsupported_member(data: &Map<String, Value>) -> bool {
    data.iter().any(|(k, v)| match k.as_str() {
        "FromSubscription" | "ExceptIfFromSubscription" | "HasClassification" | "ExceptIfHasClassification" | "ApplySystemCategory" | "DeleteSystemCategory"
        | "SendTextMessageNotificationTo" => !(v.is_null() || v.as_array().is_some_and(Vec::is_empty)),
        "PinMessage" => v == &json!(true),
        _ => false,
    })
}

/// `InboxRule.ValidateWrite`: at least one of the action members is set.
fn has_action(m: &Map<String, Value>) -> bool {
    let t = |k: &str| m.get(k) == Some(&json!(true));
    let some = |k: &str| m.get(k).is_some_and(|v| !v.is_null());
    ["DeleteMessage", "MarkAsRead", "PinMessage", "StopProcessingRules"].iter().any(|k| t(k))
        || ["MoveToFolder", "CopyToFolder"].iter().any(|k| some(k))
        || ["ApplyCategory", "ApplySystemCategory", "DeleteSystemCategory", "ForwardAsAttachmentTo", "ForwardTo", "RedirectTo", "SendTextMessageNotificationTo"]
            .iter()
            .any(|k| nonempty(&m[*k]))
        || m.get("MarkImportance").and_then(Value::as_str).is_some_and(|i| i != "NullImportance")
}

/// Checks shared by New and Set once the request's members are merged into `m`. The faults are `DataValidationException`s
/// (lab), the cmdlet errors answer with `ErrorCode` 2.
fn check_rule(m: &Map<String, Value>, data: &Map<String, Value>) -> Option<Answer> {
    if let Some(a) = bad_enum(data) {
        return Some(a);
    }
    if m["Name"].as_str().is_none_or(|n| n.trim().is_empty()) {
        return Some(Answer::Fault("DataValidationException", "You must provide a value for this property."));
    }
    if let Some(p) = data.get("Priority").and_then(Value::as_i64).filter(|p| *p < 0 || *p > 2_147_483_637) {
        return Some(Answer::FaultOwned("DataValidationException", format!("The property, ({p}), is out of range. The valid range is from 0 to 2147483637.")));
    }
    if unsupported_member(data) {
        // No Exchange text: the rule table here has no form for these members, and storing the rule without them would change what it does.
        return Some(Answer::Json(failure(VERSION, 2, "The Inbox rule can't be saved because it uses a condition or action that this server doesn't support.", false)));
    }
    for (a, b, t) in [
        ("WithinSizeRangeMinimum", "WithinSizeRangeMaximum", "In the size range condition, the minimum size must be smaller than the maximum size."),
        ("ExceptIfWithinSizeRangeMinimum", "ExceptIfWithinSizeRangeMaximum", "In the size range exception, the minimum size must be smaller than the maximum size."),
    ] {
        if let (Some(lo), Some(hi)) = (m.get(a).and_then(Value::as_u64), m.get(b).and_then(Value::as_u64))
            && lo > hi
        {
            return Some(Answer::Json(failure(VERSION, 2, t, false)));
        }
    }
    for (a, b) in [("ReceivedAfterDate", "ReceivedBeforeDate"), ("ExceptIfReceivedAfterDate", "ExceptIfReceivedBeforeDate")] {
        if let (Some(lo), Some(hi)) = (m.get(a).and_then(Value::as_str).and_then(parse_rule_time), m.get(b).and_then(Value::as_str).and_then(parse_rule_time))
            && lo > hi
        {
            return Some(Answer::Json(failure(VERSION, 2, "Specified argument was out of the range of valid values.\nParameter name: rangeLow cannot be > rangeHigh", false)));
        }
    }
    if !has_action(m) {
        return Some(Answer::Json(failure(VERSION, 2, "An Inbox rule must include at least one action.", false)));
    }
    None
}

/// The request's folder members as EWS folder ids (see [`resolve_folder`]), in a copy of the request data.
async fn with_folders(r: &AppState, acct: &Account, data: &Map<String, Value>) -> Result<Map<String, Value>, Answer> {
    let mut out = data.clone();
    for k in ["MoveToFolder", "CopyToFolder"] {
        if let Some(v) = data.get(k).filter(|v| !v.is_null()) {
            let id = resolve_folder(r, acct, v).await?;
            out.insert(k.into(), id.map_or(Value::Null, |id| json!({"DisplayName": id, "RawIdentity": id})));
        }
    }
    Ok(out)
}

fn rule_priority(d: &Dom) -> i64 {
    text(d, "Priority").and_then(|p| p.parse::<i64>().ok()).unwrap_or(0)
}

/// Operations that move the existing rules to the positions of `order` (rule ids, first = priority 1); `skip` is written by the caller.
fn renumber_ops(rules: &[Dom], order: &[String], skip: Option<&str>, g: &str) -> String {
    let mut ops = String::new();
    for (i, id) in order.iter().enumerate() {
        let want = i as i64 + 1;
        if Some(id.as_str()) == skip {
            continue;
        }
        let Some(d) = rules.iter().find(|d| text(d, "RuleId") == Some(id.as_str())) else { continue };
        if rule_priority(d) == want {
            continue;
        }
        let xml = if flag(d, "IsNotSupported") {
            minimal_rule(d, id, want, flag(d, "IsEnabled"))
        } else {
            to_ews(&to_owa(d, g), Some(id), want, flag(d, "IsEnabled"))
        };
        ops += &format!("<t:SetRuleOperation>{xml}</t:SetRuleOperation>");
    }
    ops
}

/// A rule EWS cannot express keeps its content; only the priority and the enabled flag are written.
fn minimal_rule(d: &Dom, id: &str, priority: i64, enabled: bool) -> String {
    format!(
        "<t:Rule><t:RuleId>{id}</t:RuleId><t:DisplayName>{}</t:DisplayName><t:Priority>{priority}</t:Priority><t:IsEnabled>{enabled}</t:IsEnabled></t:Rule>",
        esc(text(d, "DisplayName").unwrap_or_default())
    )
}

fn ordered_ids(rules: &[Dom]) -> Vec<String> {
    let mut v: Vec<(i64, String)> = rules.iter().filter_map(|d| Some((rule_priority(d), text(d, "RuleId")?.to_owned()))).collect();
    v.sort();
    v.into_iter().map(|(_, id)| id).collect()
}

/// `New-InboxRule`: without a priority the rule goes first; with one, after the rule that has that priority
/// (`InboxRuleDataProvider.InsertRuleIntoCollection` with the new rule's sequence of `Priority + 10`; lab: priority 1 gives 2,
/// 0 gives 1, 50 gives the last place).
pub(crate) async fn new(r: &AppState, acct: &Account, req: &Value) -> Answer {
    new_with(r, acct, req, false).await
}

pub(crate) async fn new_with(r: &AppState, acct: &Account, req: &Value, remove_blob: bool) -> Answer {
    let Some(data) = req.get("InboxRule").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type NewInboxRuleRequest");
    };
    let Ok(rules) = current(r, acct).await else { return unexpected() };
    let mut m = blank_rule();
    m.insert("Name".into(), json!(""));
    if let Some(a) = bad_enum(data) {
        return a;
    }
    let data = match with_folders(r, acct, data).await {
        Ok(d) => d,
        Err(a) => return a,
    };
    apply(&mut m, &data);
    if let Some(a) = check_rule(&m, &data) {
        return a;
    }
    let mut order = ordered_ids(&rules);
    let pos = match data.get("Priority").and_then(Value::as_i64) {
        Some(p) if !order.is_empty() => ((p + 1) as usize).clamp(1, order.len() + 1),
        _ => 1,
    };
    order.insert(pos - 1, String::new());
    let g = guid(acct);
    let mut ops = renumber_ops(&rules, &order, Some(""), &g);
    ops += &format!("<t:CreateRuleOperation>{}</t:CreateRuleOperation>", to_ews(&m, None, pos as i64, true));
    let done = update(r, acct, ops, remove_blob).await;
    let Answer::Json(mut v) = done else { return done };
    if v["WasSuccessful"] == json!(true) {
        // `NewInboxRuleResponse.InboxRule`: the rule as stored, the identity with the mailbox's canonical name.
        let created = current(r, acct).await.ok().and_then(|l| l.into_iter().find(|d| rule_priority(d) == pos as i64));
        if let (Some(d), Some(o)) = (created, v.as_object_mut()) {
            o.insert("InboxRule".into(), present(r, acct, to_owa(&d, &canonical(r, acct))).await);
        }
    }
    Answer::Json(v)
}

/// The mailbox part of an `Identity` (`<mailbox>\<rule id>`) names this mailbox: its guid, canonical name, alias or address.
fn mailbox_matches(r: &AppState, acct: &Account, mbx: &str) -> bool {
    [guid(acct), canonical(r, acct), alias(acct).to_owned(), acct.primary_address.clone()].iter().any(|n| n.eq_ignore_ascii_case(mbx))
}

/// The rule an `Identity` names. Lab: a mailbox that does not exist is `The specified mailbox "x" doesn't exist.`; any other
/// identity that names no rule is `The operation couldn't be performed because '<identity>' couldn't be found.`
async fn find(r: &AppState, acct: &Account, identity: &Value) -> Result<(Dom, String), Answer> {
    let Some(raw) = identity.get("RawIdentity").and_then(Value::as_str).or_else(|| identity.get("DisplayName").and_then(Value::as_str)) else {
        return Err(Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object."));
    };
    let not_found = || Answer::Json(failure(VERSION, 2, &format!("The operation couldn't be performed because '{raw}' couldn't be found."), false));
    let Some((mbx, num)) = raw.rsplit_once('\\') else { return Err(not_found()) };
    if !mailbox_matches(r, acct, mbx) {
        return Err(Answer::Json(failure(VERSION, 2, &format!("The specified mailbox \"{mbx}\" doesn't exist."), false)));
    }
    let Some(id) = num.parse::<u64>().ok().map(rule_id) else { return Err(not_found()) };
    let Ok(rules) = current(r, acct).await else { return Err(unexpected()) };
    match rules.into_iter().find(|d| text(d, "RuleId") == Some(id.as_str())) {
        Some(d) => Ok((d, id)),
        None => Err(not_found()),
    }
}

pub(crate) async fn set(r: &AppState, acct: &Account, req: &Value) -> Answer {
    set_with(r, acct, req, false).await
}

pub(crate) async fn set_with(r: &AppState, acct: &Account, req: &Value, remove_blob: bool) -> Answer {
    let Some(data) = req.get("InboxRule").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type SetInboxRuleRequest");
    };
    let (rule, id) = match find(r, acct, data.get("Identity").unwrap_or(&Value::Null)).await {
        Ok(x) => x,
        Err(a) => return a,
    };
    set_rule(r, acct, rule, id, data, None, remove_blob).await
}

/// `Set-InboxRule`: only the members of the request change. A new priority puts the rule at that place
/// (`InboxRuleDataProvider.InsertRuleIntoCollection`: the rule takes the number it asked for).
async fn set_rule(r: &AppState, acct: &Account, rule: Dom, id: String, data: &Map<String, Value>, enabled: Option<bool>, remove_blob: bool) -> Answer {
    let Ok(rules) = current(r, acct).await else { return unexpected() };
    let g = guid(acct);
    let mut order = ordered_ids(&rules);
    let cur_pos = order.iter().position(|i| *i == id).unwrap_or(0);
    let want = data.get("Priority").and_then(Value::as_i64).filter(|p| *p >= 0).map(|p| (p.max(1) as usize).clamp(1, order.len().max(1)));
    if let Some(w) = want {
        order.remove(cur_pos);
        order.insert((w - 1).min(order.len()), id.clone());
    }
    let pos = order.iter().position(|i| *i == id).map_or(1, |p| p as i64 + 1);
    let en = enabled.unwrap_or_else(|| flag(&rule, "IsEnabled"));
    let mut ops = renumber_ops(&rules, &order, Some(&id), &g);
    if flag(&rule, "IsNotSupported") {
        // Only the priority and the enabled flag of such a rule can change.
        ops += &format!("<t:SetRuleOperation>{}</t:SetRuleOperation>", minimal_rule(&rule, &id, pos, en));
        return update(r, acct, ops, remove_blob).await;
    }
    let mut m = to_owa(&rule, &g);
    if let Some(a) = bad_enum(data) {
        return a;
    }
    let data = match with_folders(r, acct, data).await {
        Ok(d) => d,
        Err(a) => return a,
    };
    apply(&mut m, &data);
    if let Some(a) = check_rule(&m, &data) {
        return a;
    }
    ops += &format!("<t:SetRuleOperation>{}</t:SetRuleOperation>", to_ews(&m, Some(&id), pos, en));
    update(r, acct, ops, remove_blob).await
}

pub(crate) async fn remove(r: &AppState, acct: &Account, req: &Value) -> Answer {
    remove_with(r, acct, req, false).await
}

pub(crate) async fn remove_with(r: &AppState, acct: &Account, req: &Value, remove_blob: bool) -> Answer {
    let (_, id) = match find(r, acct, req.get("Identity").unwrap_or(&Value::Null)).await {
        Ok(x) => x,
        Err(a) => return a,
    };
    update(r, acct, format!("<t:DeleteRuleOperation><t:RuleId>{id}</t:RuleId></t:DeleteRuleOperation>"), remove_blob).await
}

pub(crate) async fn enable(r: &AppState, acct: &Account, req: &Value, on: bool) -> Answer {
    let (rule, id) = match find(r, acct, req.get("Identity").unwrap_or(&Value::Null)).await {
        Ok(x) => x,
        Err(a) => return a,
    };
    set_rule(r, acct, rule, id, &Map::new(), Some(on), false).await
}
