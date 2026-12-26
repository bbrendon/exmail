//! `/ecp/RulesEditor/TransportRules.svc`: the mail flow rules list and editor (`RuleDataService` as `JournalRules.svc`, see `rules.rs`).
//!
//!
//! The catalogue is the one exmail's cmdlets and transport agent implement (26 conditions, 15 actions, the same 26 as exceptions; analysis/110c).
//! A member of the contract outside it, with a value, is refused as a missing role is (`Fault::denied`), never stored.

use super::rules::{Obj, field, identities, identity, names, replace, text, unique_name};
use super::{Results, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::{Fault, Host};
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/ruleseditor/transportrules.svc";

pub fn is_path(path: &str) -> bool {
    path == PATH
}

const METHODS: [&str; 10] = [
    "GetList", "GetObject", "GetObjectForList", "NewObject", "SetObject", "RemoveObjects", "DisableRule", "EnableRule", "IncreasePriority", "DecreasePriority",
];

/// `Utils.DefaultEnhancedStatusCode`, `Utils.DefaultRejectText`.
const DEFAULT_STATUS: &str = "5.7.1";
const DEFAULT_TEXT: &str = "Delivery not authorized, message refused";

#[derive(Clone, Copy, PartialEq)]
enum K {
    /// string, enum name
    Str,
    /// string[]
    List,
    /// `PeopleIdentity[]`
    People,
    /// `bool?` (`value == true`)
    Bool,
    /// `int?` (`SCLOver`, `SetSCL`, `Priority`); written as a string by the getters
    Int,
    /// `long?` in KB (`ByteQuantifiedSize.FromKB`)
    Kb,
    /// `DateTime?`
    Date,
}

/// The members of `TransportRuleParameters` and `TransportRule` exmail implements, in the order of the contract's own classes.
const OFFERED: &[(&str, K)] = &[
    ("Name", K::Str), ("Mode", K::Str), ("StopRuleProcessing", K::Bool), ("ActivationDate", K::Date), ("ExpiryDate", K::Date), ("Comments", K::Str),
    ("RuleErrorAction", K::Str), ("SenderAddressLocation", K::Str), ("Priority", K::Int),
    ("From", K::People), ("FromMemberOf", K::People), ("FromScope", K::Str), ("SentTo", K::People), ("SentToMemberOf", K::People), ("SentToScope", K::Str),
    ("SubjectContainsWords", K::List), ("SubjectOrBodyContainsWords", K::List), ("HeaderContainsMessageHeader", K::Str), ("HeaderContainsWords", K::List),
    ("FromAddressContainsWords", K::List), ("RecipientAddressContainsWords", K::List), ("AnyOfRecipientAddressContainsWords", K::List),
    ("AttachmentExtensionMatchesWords", K::List), ("SenderDomainIs", K::List), ("RecipientDomainIs", K::List),
    ("SubjectMatchesPatterns", K::List), ("SubjectOrBodyMatchesPatterns", K::List), ("HeaderMatchesMessageHeader", K::Str), ("HeaderMatchesPatterns", K::List),
    ("FromAddressMatchesPatterns", K::List), ("AttachmentNameMatchesPatterns", K::List), ("RecipientAddressMatchesPatterns", K::List),
    ("AnyOfRecipientAddressMatchesPatterns", K::List), ("SCLOver", K::Int), ("AttachmentSizeOver", K::Kb), ("MessageSizeOver", K::Kb), ("WithImportance", K::Str),
    ("PrependSubject", K::Str), ("ApplyHtmlDisclaimerLocation", K::Str), ("ApplyHtmlDisclaimerText", K::Str), ("ApplyHtmlDisclaimerFallbackAction", K::Str),
    ("SetSCL", K::Int), ("SetHeaderName", K::Str), ("SetHeaderValue", K::Str), ("RemoveHeader", K::Str),
    ("AddToRecipients", K::People), ("CopyTo", K::People), ("BlindCopyTo", K::People), ("ModerateMessageByUser", K::People), ("ModerateMessageByManager", K::Bool),
    ("RedirectMessageTo", K::People), ("RejectMessageEnhancedStatusCode", K::Str), ("RejectMessageReasonText", K::Str), ("DeleteMessage", K::Bool),
    // `ExceptIf` + the 26 conditions
    ("ExceptIfFrom", K::People), ("ExceptIfFromMemberOf", K::People), ("ExceptIfFromScope", K::Str), ("ExceptIfSentTo", K::People),
    ("ExceptIfSentToMemberOf", K::People), ("ExceptIfSentToScope", K::Str), ("ExceptIfSubjectContainsWords", K::List), ("ExceptIfSubjectOrBodyContainsWords", K::List),
    ("ExceptIfHeaderContainsMessageHeader", K::Str), ("ExceptIfHeaderContainsWords", K::List), ("ExceptIfFromAddressContainsWords", K::List),
    ("ExceptIfRecipientAddressContainsWords", K::List), ("ExceptIfAnyOfRecipientAddressContainsWords", K::List), ("ExceptIfAttachmentExtensionMatchesWords", K::List),
    ("ExceptIfSenderDomainIs", K::List), ("ExceptIfRecipientDomainIs", K::List), ("ExceptIfSubjectMatchesPatterns", K::List), ("ExceptIfSubjectOrBodyMatchesPatterns", K::List),
    ("ExceptIfHeaderMatchesMessageHeader", K::Str), ("ExceptIfHeaderMatchesPatterns", K::List), ("ExceptIfFromAddressMatchesPatterns", K::List),
    ("ExceptIfAttachmentNameMatchesPatterns", K::List), ("ExceptIfRecipientAddressMatchesPatterns", K::List), ("ExceptIfAnyOfRecipientAddressMatchesPatterns", K::List),
    ("ExceptIfSCLOver", K::Int), ("ExceptIfAttachmentSizeOver", K::Kb), ("ExceptIfMessageSizeOver", K::Kb), ("ExceptIfWithImportance", K::Str),
];

/// The other `DataMember`s of `TransportRuleParameters` (conditions and actions exmail has no implementation of: AD attributes, classifications, IP ranges,
/// rights protection, OME, incident reports, manager checks...). A request with a value for one is refused.
const REFUSED: &[&str] = &[
    "DlpPolicy",
    "BetweenMemberOf1",
    "BetweenMemberOf2",
    "ManagerAddresses",
    "ManagerForEvaluatedUser",
    "SenderManagementRelationship",
    "ADComparisonAttribute",
    "ADComparisonOperator",
    "AnyOfToHeader",
    "AnyOfToHeaderMemberOf",
    "AnyOfCcHeader",
    "AnyOfCcHeaderMemberOf",
    "AnyOfToCcHeader",
    "AnyOfToCcHeaderMemberOf",
    "HasClassification",
    "SenderInRecipientList",
    "RecipientInSenderList",
    "MessageContainsDataClassifications",
    "MessageContainsAllDataClassifications",
    "AttachmentContainsWords",
    "HasNoClassification",
    "AttachmentIsUnsupported",
    "SenderADAttributeContainsWords",
    "RecipientADAttributeContainsWords",
    "AttachmentHasExecutableContent",
    "AttachmentPropertyContainsWords",
    "AttachmentMatchesPatterns",
    "SenderADAttributeMatchesPatterns",
    "RecipientADAttributeMatchesPatterns",
    "SenderIpRanges",
    "ContentCharacterSetContainsWords",
    "AttachmentProcessingLimitExceeded",
    "SetAuditSeverity",
    "MessageTypeMatches",
    "HasSenderOverride",
    "AttachmentIsPasswordProtected",
    "ApplyClassification",
    "ApplyRightsProtectionTemplate",
    "AddManagerAsRecipientType",
    "GenerateIncidentReport",
    "IncidentReportContent",
    "GenerateNotification",
    "RouteMessageOutboundRequireTls",
    "ApplyOME",
    "RemoveOME",
    "RouteMessageOutboundConnector",
    "SenderNotifySettings",
    "Quarantine",
    "ExceptIfBetweenMemberOf1",
    "ExceptIfBetweenMemberOf2",
    "ExceptIfManagerAddresses",
    "ExceptIfManagerForEvaluatedUser",
    "ExceptIfSenderManagementRelationship",
    "ExceptIfADComparisonAttribute",
    "ExceptIfADComparisonOperator",
    "ExceptIfSenderInRecipientList",
    "ExceptIfRecipientInSenderList",
    "ExceptIfAnyOfToHeader",
    "ExceptIfAnyOfToHeaderMemberOf",
    "ExceptIfAnyOfCcHeader",
    "ExceptIfAnyOfCcHeaderMemberOf",
    "ExceptIfAnyOfToCcHeader",
    "ExceptIfAnyOfToCcHeaderMemberOf",
    "ExceptIfHasClassification",
    "ExceptIfAttachmentContainsWords",
    "ExceptIfHasNoClassification",
    "ExceptIfAttachmentIsUnsupported",
    "ExceptIfSenderADAttributeContainsWords",
    "ExceptIfRecipientADAttributeContainsWords",
    "ExceptIfContentCharacterSetContainsWords",
    "ExceptIfAttachmentPropertyContainsWords",
    "ExceptIfAttachmentMatchesPatterns",
    "ExceptIfSenderADAttributeMatchesPatterns",
    "ExceptIfRecipientADAttributeMatchesPatterns",
    "ExceptIfSenderIpRanges",
    "ExceptIfAttachmentProcessingLimitExceeded",
    "ExceptIfMessageContainsAllDataClassifications",
    "ExceptIfMessageContainsDataClassifications",
    "ExceptIfMessageTypeMatches",
    "ExceptIfHasSenderOverride",
    "ExceptIfAttachmentHasExecutableContent",
    "ExceptIfAttachmentIsPasswordProtected"
];

fn offered(name: &str) -> Option<K> {
    OFFERED.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, k)| *k)
}

fn bad(method: &str, detail: &str) -> Fault {
    Fault::Exception {
        ty: "System.ServiceModel.Dispatcher.NetDispatcherFaultException",
        message: format!("The formatter threw an exception while trying to deserialize the message: Error in deserializing body of request message for operation '{method}'. {detail}"),
        cause: None,
    }
}

/// `PrincipalPermission` roles of the service methods.
fn role(m: &str) -> &'static str {
    match m {
        "GetList" => "Get-TransportRule?ResultSize&Filter@R:Organization",
        "GetObject" | "GetObjectForList" => "Get-TransportRule?Identity@R:Organization",
        "NewObject" => "New-TransportRule@W:Organization",
        "SetObject" => "Get-TransportRule?Identity@R:Organization+Set-TransportRule?Identity@W:Organization",
        "RemoveObjects" => "Remove-TransportRule?Identity@W:Organization",
        "DisableRule" => "Disable-TransportRule?Identity@W:Organization",
        "EnableRule" => "Enable-TransportRule?Identity@W:Organization",
        _ => "Get-TransportRule?Identity@R:Organization+Set-TransportRule?Identity&Priority@W:Organization",
    }
}

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let Some(m) = METHODS.into_iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    let args = parse_args(m, body)?;
    if !host.is_in_role(role(m)) {
        return Err(Fault::denied());
    }
    match m {
        "GetList" => get_list(host, &args).await.map(Some),
        "GetObject" | "GetObjectForList" => {
            let id = identity(&args, "identity").ok_or_else(|| fault_if_null("identity"))?;
            let mut r = Results::new(if m == "GetObject" { "TransportRule" } else { "RuleRow" });
            if let Some(o) = one(host, &mut r, &id).await {
                let mut row = row(&o, m == "GetObject");
                resolve_people(host, &mut row).await;
                r.output.push(row);
            }
            Ok(Some(r.json()))
        }
        "NewObject" => {
            let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
            let mut r = Results::new("RuleRow");
            let mut p = parameters(m, props, true)?;
            // `properties.Name = GetUniqueRuleName(properties.Name, GetList(null, null).Output)`
            let existing = list(host, &mut r, Vec::new()).await;
            r.cmdlets.clear();
            if let Some(n) = props.get("Name").and_then(|n| n.as_str()) {
                replace(&mut p, "Name", Value::Str(unique_name(n, &names(&existing))));
            }
            if let Some(objs) = r.run(host, "New-TransportRule", p).await {
                r.output = objs.iter().map(|o| row(o, false)).collect();
            }
            Ok(Some(r.json()))
        }
        "SetObject" => {
            let id = identity(&args, "identity").ok_or_else(|| fault_if_null("identity"))?;
            let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
            let mut r = Results::new("RuleRow");
            let mut p = parameters(m, props, false)?;
            if let Some(n) = props.get("Name").and_then(|n| n.as_str()) {
                let existing = list(host, &mut r, Vec::new()).await;
                r.cmdlets.clear();
                replace(&mut p, "Name", Value::Str(unique_name(n, &names(&existing))));
            }
            p.insert(0, ("Identity".to_owned(), Value::Str(id.clone())));
            if p.len() > 1 && r.run(host, "Set-TransportRule", p).await.is_none() {
                return Ok(Some(r.json()));
            }
            // `ReturnObjectType.Full`: `GetObject`
            if let Some(o) = one(host, &mut r, &id).await {
                let mut row = row(&o, true);
                resolve_people(host, &mut row).await;
                r.output.push(row);
            }
            Ok(Some(r.json()))
        }
        "RemoveObjects" | "DisableRule" | "EnableRule" => {
            let ids = identity_list(&args)?;
            let cmd = match m {
                "RemoveObjects" => "Remove-TransportRule",
                "DisableRule" => "Disable-TransportRule",
                _ => "Enable-TransportRule",
            };
            let mut r = Results::new("RuleRow");
            for id in &ids {
                let _ = r.run(host, cmd, vec![("Identity".to_owned(), Value::Str(id.clone()))]).await;
            }
            r.cmdlets.dedup();
            if m == "RemoveObjects" {
                r.type_name = "PowerShellResults:ECP".to_owned();
                r.output_kind = 2;
                return Ok(Some(r.json()));
            }
            // `InvokeAndGetObject<RuleRow>`: up to five identities are read again with `GetObjectForList`; the first failure stops
            if r.errors.is_empty() && ids.len() <= 5 {
                let mut again = Results::new("RuleRow");
                for id in &ids {
                    if let Some(o) = one(host, &mut again, id).await {
                        again.output.push(row(&o, false));
                    }
                    if !again.errors.is_empty() {
                        break;
                    }
                }
                r.cmdlets.extend(again.cmdlets);
                r.errors.extend(again.errors);
                r.warnings.extend(again.warnings);
                r.output = again.output;
                r.cmdlets.dedup();
            }
            Ok(Some(r.json()))
        }
        _ => change_priority(host, &args, if m == "IncreasePriority" { -1 } else { 1 }).await.map(Some),
    }
}

/// `FaultIfNullOrEmpty` of the identities, as the members of the request.
fn identity_list(args: &super::Args) -> Result<Vec<String>, Fault> {
    match args.get("identities") {
        Some(serde_json::Value::Array(a)) if !a.is_empty() && !a.iter().any(serde_json::Value::is_null) => Ok(identities(args)),
        _ => Err(fault_if_null("identities")),
    }
}

/// `RuleDataService.ChangePriority<TransportRule>`.
async fn change_priority(host: &LiveHost, args: &super::Args, offset: i64) -> Result<String, Fault> {
    // `identities.FaultIfNotExactlyOne()`
    let ids = identity_list(args)?;
    if ids.len() > 1 {
        return Err(Fault::Fault("identities".to_owned()));
    }
    let mut g = Results::new("TransportRule");
    // `if (powerShellResults.Failed) return powerShellResults`: the operation returns `PowerShellResults`, and the `PowerShellResults<TransportRule>` is no
    // known type of the contract, so the serializer fails and the lab answers an empty 503 (analysis/live/ecp/bodies/tr10c-*, analysis/110c).
    let Some(o) = one(host, &mut g, &ids[0]).await else { return Err(Fault::Unavailable) };
    let n = match field(&o, "Priority") {
        Some(V::Int(i)) => *i + offset,
        _ => offset,
    };
    if n < 0 {
        // `return new PowerShellResults()`
        let mut r = Results::new("");
        r.type_name = "PowerShellResults:ECP".to_owned();
        r.output_kind = 2;
        return Ok(r.json());
    }
    let mut r = Results::new("");
    r.type_name = "PowerShellResults:ECP".to_owned();
    r.output_kind = 2;
    let p = vec![("Identity".to_owned(), Value::Str(ids[0].clone())), ("Priority".to_owned(), Value::Int(n))];
    let _ = r.run(host, "Set-TransportRule", p).await;
    // `ErrorRecords.Length == 1 && Exception is InvalidPriorityException`: the move past the last rule is no error
    if r.errors.len() == 1 && r.errors[0].message.starts_with("The specified rule priority is invalid.") {
        r.errors.clear();
    }
    Ok(r.json())
}

async fn list(host: &LiveHost, r: &mut Results, params: Vec<(String, Value)>) -> Vec<Obj> {
    r.run(host, "Get-TransportRule", params).await.unwrap_or_default()
}

/// `TransportRules.GetObjectForNew`, which the copy page calls while it renders: the rule, named as a copy. The web route does
/// not have it (see [`METHODS`]).
pub async fn get_object_for_new(host: &LiveHost, body: &[u8]) -> Result<Option<String>, Fault> {
    let args = parse_args("GetObject", body)?;
    if !host.is_in_role("Get-TransportRule@R:Organization") {
        return Err(Fault::denied());
    }
    let Some(id) = identity(&args, "identity") else { return Ok(None) };
    let mut r = Results::new("TransportRule");
    if let Some(o) = one(host, &mut r, &id).await {
        let mut row = row(&o, true);
        resolve_people(host, &mut row).await;
        let format = host.text_in("Strings", "CopyOf").ok_or_else(Fault::denied)?;
        for (k, v) in row.2.iter_mut() {
            if k == "Name" {
                *v = V::Str(format.replace("{0}", &text(&o, "Name")));
            }
        }
        r.output.push(row);
    }
    Ok(Some(r.json()))
}

async fn one(host: &LiveHost, r: &mut Results, id: &str) -> Option<Obj> {
    r.run(host, "Get-TransportRule", vec![("Identity".to_owned(), Value::Str(id.to_owned()))]).await.and_then(|v| v.into_iter().next())
}

/// The values of one rule as `Get-TransportRule` answers them, for the details pane (`RuleDetails`), with the dates written as
/// the page writes them. `None` for no rule or no permission.
pub async fn details(host: &LiveHost, identity: &str) -> Option<String> {
    if !host.is_in_role("Get-TransportRule?Identity@R:Organization") || identity.is_empty() || identity.len() > 1024 {
        return None;
    }
    let mut r = Results::new("TransportRule");
    let o = one(host, &mut r, identity).await?;
    let supported = row(&o, false).2.iter().any(|(n, v)| n == "Supported" && *v == V::Bool(true));
    let times = host.user_time().await?;
    let mut m = serde_json::Map::new();
    for (name, v) in &o {
        let value = match v {
            V::Null => continue,
            V::Bool(b) => serde_json::Value::Bool(*b),
            V::Int(i) => serde_json::Value::from(*i),
            V::List(l) => l.iter().map(|i| serde_json::Value::String(i.to_text())).collect(),
            other => serde_json::Value::String(other.to_text()),
        };
        m.insert(name.clone(), value);
    }
    // the rule's own date and time, not converted to the user's zone
    for name in ["ActivationDate", "ExpiryDate"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(&text(&o, name), "%m/%d/%Y %I:%M:%S %p") {
            m.insert(name.to_owned(), serde_json::Value::String(times.show_as_is(d)));
        }
    }
    m.insert("Supported".to_owned(), serde_json::Value::Bool(supported));
    Some(serde_json::Value::Object(m).to_string())
}

/// `GetList(filter, sort)`: `TransportRuleFilter` (`ResultSize` 500, `DlpPolicy`, `SearchText`) and `SortOptions.GetSortFunction<RuleRow>`.
async fn get_list(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let filter = args.get("filter").filter(|f| f.is_object());
    let member = |n: &str| filter.and_then(|f| f.as_object()).and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v));
    let mut params = vec![("ResultSize".to_owned(), Value::Int(member("ResultSize").and_then(serde_json::Value::as_i64).unwrap_or(500).clamp(1, 500)))];
    if let Some(d) = member("DlpPolicy").and_then(|v| v.as_str()) {
        params.push(("DlpPolicy".to_owned(), Value::Str(d.to_owned())));
    }
    // `SearchTextFilter.TranslateBasicFilter`: `Description -like '*text*'`, with the stars trimmed; exmail has no rule description text to match
    let search = member("SearchText").and_then(|v| v.as_str()).unwrap_or("").trim_end_matches('*').trim_start_matches('*');
    if !search.is_empty() {
        return Err(Fault::denied());
    }
    // `SortOptions`: a property of `RuleRow` (names without case)
    let sort = args.get("sort").filter(|s| s.is_object());
    let prop = sort.and_then(|s| s.get("PropertyName")).and_then(|v| v.as_str()).unwrap_or("");
    let desc = sort.and_then(|s| s.get("Direction")).and_then(serde_json::Value::as_i64) == Some(1);
    let key = ["CaptionText", "Name", "Priority", "Enabled", "Supported", "DlpPolicy", "RuleMode"].into_iter().find(|n| n.eq_ignore_ascii_case(prop));
    if !prop.is_empty() && key.is_none() {
        return Err(Fault::Fault(ExprHost::string(host, "InvalidSortProperty").unwrap_or_else(|| "The specified sort property is not valid.".to_owned())));
    }
    let mut r = Results::new("RuleRow");
    let Some(objs) = r.run(host, "Get-TransportRule", params).await else { return Ok(r.json()) };
    let mut rows: Vec<super::Row> = objs.iter().map(|o| row(o, false)).collect();
    if let Some(k) = key {
        let value = |row: &super::Row| row.2.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or(V::Null);
        let cmp = |a: &super::Row, b: &super::Row| match (value(a), value(b)) {
            (V::Int(x), V::Int(y)) => x.cmp(&y),
            (V::Bool(x), V::Bool(y)) => x.cmp(&y),
            (x, y) => x.to_text().to_lowercase().cmp(&y.to_text().to_lowercase()),
        };
        // `OrderBy`/`OrderByDescending` are stable
        if desc {
            rows.sort_by(|a, b| cmp(b, a));
        } else {
            rows.sort_by(cmp);
        }
    }
    r.output = rows;
    Ok(r.json())
}

// ------------------------------------------------------------------------------------------------ request

fn string_list(v: &serde_json::Value, method: &str, name: &str) -> Result<Vec<String>, Fault> {
    let a = v.as_array().ok_or_else(|| bad(method, &format!("Expecting an array for '{name}'.")))?;
    a.iter().take(1000).map(|s| s.as_str().map(str::to_owned).ok_or_else(|| bad(method, &format!("Expecting a string in '{name}'.")))).collect()
}

/// `value.ToIdParameters()` of `PeopleIdentity[]`: the address of each.
fn people_list(v: &serde_json::Value, method: &str, name: &str) -> Result<Vec<String>, Fault> {
    let a = v.as_array().ok_or_else(|| bad(method, &format!("Expecting an array for '{name}'.")))?;
    let mut out = Vec::new();
    for p in a.iter().take(1000) {
        let o = p.as_object().ok_or_else(|| bad(method, &format!("Expecting an object in '{name}'.")))?;
        let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).and_then(|(_, v)| v.as_str()).filter(|s| !s.is_empty());
        if let Some(a) = get("SMTPAddress").or_else(|| get("Address")).or_else(|| get("RawIdentity")).or_else(|| get("DisplayName")) {
            out.push(a.to_owned());
        }
    }
    Ok(out)
}

/// An `int?` member of the contract: `DataContractJsonSerializer` also reads it from a string, as the edit dialog sends
/// `Priority` (lab: `"1"` and `" 1 "` reach the cmdlet, `"1.5"`, `""` and `"abc"` fail to deserialize).
fn int_value(v: &serde_json::Value) -> Option<i64> {
    let n = match v {
        serde_json::Value::String(s) => s.trim_matches([' ', '\t', '\r', '\n']).parse::<i32>().ok()?.into(),
        _ => v.as_i64()?,
    };
    i32::try_from(n).ok().map(i64::from)
}

/// `DateTime` as `DataContractJsonSerializer` reads it: `/Date(ms)/`, with an optional offset.
fn date_value(v: &serde_json::Value, method: &str, name: &str) -> Result<String, Fault> {
    let s = v.as_str().ok_or_else(|| bad(method, &format!("Expecting a date for '{name}'.")))?;
    let inner = s.strip_prefix("/Date(").or_else(|| s.strip_prefix("\\/Date(")).and_then(|r| r.strip_suffix(")/").or_else(|| r.strip_suffix(")\\/")));
    let digits: String = inner.unwrap_or("").chars().enumerate().take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && *c == '-')).map(|(_, c)| c).collect();
    let ms: i64 = digits.parse().map_err(|_| bad(method, &format!("There was an error deserializing the object of type System.Nullable`1[System.DateTime] for '{name}'.")))?;
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339()).ok_or_else(|| bad(method, &format!("The value for '{name}' is not a valid date.")))
}

/// The cmdlet parameters of the members the client sent (`SetObjectProperties`: only those; `IgnoreNullOrEmpty` is true for `New`, false for `Set`, where
/// `null` clears a member). A member outside the catalogue with a value is refused. Setters: `value == true` for `bool?`, `FromKB` for sizes,
/// `RejectMessageEnhancedStatusCode`/`RejectMessageReasonText` (empty clears both).
fn parameters(method: &str, props: &serde_json::Value, new: bool) -> Result<Vec<(String, Value)>, Fault> {
    let o = props.as_object().ok_or_else(|| bad(method, "The request body must be an object."))?;
    let mut p: Vec<(String, Value)> = Vec::new();
    let mut reject_cleared = false;
    for (name, v) in o {
        let Some(kind) = offered(name) else {
            if REFUSED.iter().any(|r| r.eq_ignore_ascii_case(name)) && !empty_value(v) {
                return Err(Fault::denied());
            }
            // not a member of the contract: ignored
            continue;
        };
        let canon = OFFERED.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or(name.as_str(), |(n, _)| n);
        if new && empty_value(v) && kind != K::Bool {
            continue;
        }
        let value = match kind {
            K::Str => match v {
                serde_json::Value::Null => Value::Null,
                serde_json::Value::String(s) => Value::Str(s.clone()),
                _ => return Err(bad(method, &format!("Expecting a string for '{name}'."))),
            },
            K::List => if v.is_null() { Value::Null } else { Value::List(string_list(v, method, name)?) },
            K::People => {
                if v.is_null() {
                    Value::Null
                } else {
                    let l = people_list(v, method, name)?;
                    if l.is_empty() { Value::Null } else { Value::List(l) }
                }
            }
            K::Bool => Value::Bool(v.as_bool() == Some(true)),
            K::Int => match v {
                serde_json::Value::Null => Value::Null,
                _ => Value::Int(int_value(v).ok_or_else(|| bad(method, &format!("Expecting an integer for '{name}'.")))?),
            },
            K::Kb => match v {
                serde_json::Value::Null => Value::Null,
                // `ByteQuantifiedSize.FromKB((ulong)value)`
                _ => Value::Str(format!("{}KB", v.as_u64().ok_or_else(|| bad(method, &format!("Expecting a number for '{name}'.")))?)),
            },
            K::Date => if v.is_null() { Value::Null } else { Value::Str(date_value(v, method, name)?) },
        };
        let is_reject = canon == "RejectMessageEnhancedStatusCode" || canon == "RejectMessageReasonText";
        if is_reject && (matches!(&value, Value::Null) || matches!(&value, Value::Str(s) if s.is_empty())) {
            if !reject_cleared {
                reject_cleared = true;
                replace(&mut p, "RejectMessageReasonText", Value::Null);
                replace(&mut p, "RejectMessageEnhancedStatusCode", Value::Null);
            }
            continue;
        }
        replace(&mut p, canon, value);
    }
    Ok(p)
}

/// `IgnoreNullOrEmpty`: null, an empty string, an empty array.
fn empty_value(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.is_empty(),
        serde_json::Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

// ------------------------------------------------------------------------------------------------ rows

/// `PeopleIdentity` of an address (the shape of `rules.rs`, from the lab's `Recipient`).
fn person(address: &str) -> V {
    V::Obj(vec![
        ("__type".into(), V::Str("PeopleIdentity:ECP".into())),
        ("Address".into(), V::Str(address.to_owned())),
        ("AddressOrigin".into(), V::Int(3)),
        ("DisplayName".into(), V::Str(address.to_owned())),
        ("RecipientFlag".into(), V::Int(0)),
        ("RoutingType".into(), V::Str("SMTP".into())),
        ("SMTPAddress".into(), V::Str(address.to_owned())),
    ])
}

/// `ToPeopleIdentityArray(ADRecipientOrAddress[])`: an address that names a recipient of this server is its `PeopleIdentity` (legacy DN, origin 2, routing type
/// `EX`, display name and primary address of the recipient, `RecipientFlag` of its type), any other address one of origin 3 and routing type `SMTP`.
async fn resolve_people(host: &LiveHost, row: &mut super::Row) {
    for (_, v) in row.2.iter_mut() {
        let V::List(l) = v else { continue };
        for p in l.iter_mut() {
            let V::Obj(m) = p else { continue };
            if !matches!(m.first(), Some((k, V::Str(t))) if k == "__type" && t == "PeopleIdentity:ECP") {
                continue;
            }
            let addr = m.iter().find(|(k, _)| k == "SMTPAddress").map(|(_, v)| v.to_text()).unwrap_or_default();
            let found = host.run("Get-Recipient", vec![("Identity".to_owned(), Value::Str(addr.clone()))]).await.ok().and_then(|o| o.objects.into_iter().next());
            let get = |r: &Obj, n: &str| r.iter().find(|(k, _)| k == n).map(|(_, v)| v.to_text()).filter(|t| !t.is_empty());
            *p = match found {
                Some(r) => {
                    let primary = get(&r, "PrimarySmtpAddress").unwrap_or_else(|| addr.clone());
                    // `RecipientType.ToRecipientAddressFlag`: the group types are `DistributionList`
                    let flag = matches!(get(&r, "RecipientType").as_deref(), Some("MailUniversalDistributionGroup" | "MailUniversalSecurityGroup" | "MailNonUniversalGroup" | "DynamicDistributionGroup")) as i64;
                    people_identity(&ex_core::ids::legacy_dn(&primary), 2, get(&r, "DisplayName").unwrap_or_else(|| addr.clone()), flag, "EX", &primary)
                }
                None => people_identity(&addr, 3, addr.clone(), 0, "SMTP", &addr),
            };
        }
    }
}

fn people_identity(address: &str, origin: i64, display: String, flag: i64, routing: &str, smtp: &str) -> V {
    V::Obj(vec![
        ("__type".into(), V::Str("PeopleIdentity:ECP".into())),
        ("Address".into(), V::Str(address.to_owned())),
        ("AddressOrigin".into(), V::Int(origin)),
        ("DisplayName".into(), V::Str(display)),
        ("RecipientFlag".into(), V::Int(flag)),
        ("RoutingType".into(), V::Str(routing.to_owned())),
        ("SMTPAddress".into(), V::Str(smtp.to_owned())),
    ])
}

fn strings(v: &V) -> Vec<String> {
    match v {
        V::List(l) => l.iter().map(V::to_text).filter(|s| !s.is_empty()).collect(),
        V::Str(s) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

/// `/Date(ms+hhmm)/` of the shell's local date text (`%-m/%-d/%Y %-I:%M:%S %p`): `DataContractJsonSerializer` writes a local `DateTime` with its UTC offset
/// (lab: `/Date(1798761600000-0800)/`); null when there is none.
fn date_member(v: Option<&V>) -> V {
    use chrono::{Local, NaiveDateTime, Offset, TimeZone};
    let Some(V::Str(s)) = v else { return V::Null };
    let parsed = NaiveDateTime::parse_from_str(s, "%m/%d/%Y %I:%M:%S %p").ok().and_then(|n| Local.from_local_datetime(&n).earliest());
    parsed.map_or(V::Null, |d| {
        let secs = d.offset().fix().local_minus_utc();
        let (sign, a) = if secs < 0 { ('-', -secs) } else { ('+', secs) };
        V::Str(format!("/Date({}{sign}{:02}{:02})/", d.timestamp_millis(), a / 3600, a % 3600 / 60))
    })
}

/// `ByteQuantifiedSize.ToKB()` of the shell's size text (`100 KB (102,400 bytes)`).
fn kb(v: &V) -> Option<i64> {
    let t = v.to_text();
    let bytes: String = t.split('(').nth(1)?.chars().take_while(|c| *c != ' ').filter(char::is_ascii_digit).collect();
    bytes.parse::<i64>().ok().map(|b| b / 1024)
}

/// `RuleRow` (`full`: `TransportRule`). Members: `RuleRow`'s, then the class's own alphabetically (ordinal); `EmitDefaultValue = false`
/// members only when they have a value.
fn row(o: &Obj, full: bool) -> super::Row {
    let name = text(o, "Name");
    let guid = text(o, "Guid");
    let id = V::Id { raw: if guid.is_empty() { name.clone() } else { guid }, display: name.clone() };
    let has_action = |n: &str| match field(o, n) {
        Some(V::Bool(b)) => *b,
        Some(v) => !strings(v).is_empty(),
        None => false,
    };
    let actions = [
        "PrependSubject", "ApplyHtmlDisclaimerText", "SetSCL", "SetHeaderName", "RemoveHeader", "AddToRecipients", "CopyTo", "BlindCopyTo", "ModerateMessageByUser",
        "ModerateMessageByManager", "RedirectMessageTo", "RejectMessageEnhancedStatusCode", "RejectMessageReasonText", "DeleteMessage",
    ];
    let supported = actions.iter().any(|a| has_action(a) || matches!(field(o, a), Some(V::Int(_)))) && !name.starts_with("__");
    let version = text(o, "RuleVersion");
    let mut ver = version.split('.').map(|p| p.parse::<i64>().unwrap_or(0));
    let (major, minor, build, revision) = (ver.next().unwrap_or(0), ver.next().unwrap_or(0), ver.next().unwrap_or(0), ver.next().unwrap_or(0));
    let mode = text(o, "Mode");
    let mut m: Vec<(String, V)> = vec![
        ("CaptionText".into(), V::Str(name.clone())), // Strings.EditRuleCaption(name) is the name
        ("DlpPolicy".into(), V::Null),
        ("Enabled".into(), V::Bool(text(o, "State") == "Enabled")),
        ("Name".into(), V::Str(name.clone())),
        ("Priority".into(), match field(o, "Priority") { Some(V::Int(i)) => V::Int(*i), _ => V::Int(0) }),
        ("RuleMode".into(), if mode.is_empty() { V::Null } else { V::Str(mode.clone()) }),
        // `System.Version` as `DataContractJsonSerializer` writes its fields
        ("RuleVersion".into(), V::Obj(vec![("__type".into(), V::Str("Version:#System".into())), ("_Build".into(), V::Int(build)), ("_Major".into(), V::Int(major)), ("_Minor".into(), V::Int(minor)), ("_Revision".into(), V::Int(revision))])),
        ("Supported".into(), V::Bool(supported)),
    ];
    if full {
        let mut own: Vec<(String, V)> = vec![
            ("ActivationDate".into(), date_member(field(o, "ActivationDate"))),
            ("ExpiryDate".into(), date_member(field(o, "ExpiryDate"))),
            ("Mode".into(), if mode.is_empty() { V::Null } else { V::Str(mode) }),
            ("Comments".into(), match field(o, "Comments") { Some(V::Str(s)) if !s.is_empty() => V::Str(s.clone()), _ => V::Null }),
            ("RuleErrorAction".into(), V::Str(text(o, "RuleErrorAction"))),
            ("SenderAddressLocation".into(), V::Str(text(o, "SenderAddressLocation"))),
            // `ToStringArray<IPRange>` answers an empty array, not null: the two are written although they are `EmitDefaultValue = false`
            ("SenderIpRanges".into(), V::List(Vec::new())),
            ("ExceptIfSenderIpRanges".into(), V::List(Vec::new())),
        ];
        for (n, k) in OFFERED {
            // the members the editor writes that the class has as well
            if matches!(*n, "Name" | "Mode" | "ActivationDate" | "ExpiryDate" | "Comments" | "RuleErrorAction" | "SenderAddressLocation" | "Priority") {
                continue;
            }
            let Some(v) = field(o, n) else { continue };
            let val = match k {
                K::List => {
                    let l = strings(v);
                    if l.is_empty() { continue }
                    V::List(l.into_iter().map(V::Str).collect())
                }
                K::People => {
                    let l = strings(v);
                    if l.is_empty() { continue }
                    V::List(l.iter().map(|a| person(a)).collect())
                }
                K::Bool => {
                    if !matches!(v, V::Bool(true)) { continue }
                    V::Bool(true)
                }
                K::Int => match v {
                    V::Null => continue,
                    V::Int(i) => V::Str(i.to_string()),
                    other => {
                        let t = other.to_text();
                        if t.is_empty() { continue }
                        V::Str(t)
                    }
                },
                K::Kb => match kb(v) {
                    Some(n) => V::Int(n),
                    None => continue,
                },
                K::Str | K::Date => {
                    let t = v.to_text();
                    if t.is_empty() { continue }
                    V::Str(t)
                }
            };
            own.push(((*n).to_owned(), val));
        }
        // `RejectMessageEnhancedStatusCode` is shown unless it is the default with another text; the text only without a status
        // (`TransportRule.RejectMessageEnhancedStatusCode`/`RejectMessageReasonText`)
        let status = text(o, "RejectMessageEnhancedStatusCode");
        let reason = text(o, "RejectMessageReasonText");
        let hide_status = status == DEFAULT_STATUS && !reason.is_empty() && !reason.eq_ignore_ascii_case(DEFAULT_TEXT);
        own.retain(|(k, _)| k != "RejectMessageEnhancedStatusCode" && k != "RejectMessageReasonText");
        let shown_status = if hide_status || status.is_empty() { None } else { Some(status) };
        match shown_status {
            Some(s) => own.push(("RejectMessageEnhancedStatusCode".into(), V::Str(s))),
            None if !reason.is_empty() => own.push(("RejectMessageReasonText".into(), V::Str(reason))),
            None => {}
        }
        own.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        m.extend(own);
    }
    (if full { "TransportRule:ECP" } else { "RuleRow:ECP" }.to_owned(), id, m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule() -> Obj {
        let s = |n: &str, v: &str| (n.to_owned(), V::Str(v.to_owned()));
        vec![
            s("Name", "ZZ-t"),
            s("Guid", "d4e7568f-4f43-4fc9-b9ed-13a99bb76fbe"),
            ("Priority".into(), V::Int(2)),
            s("State", "Enabled"),
            s("Mode", "Enforce"),
            s("RuleErrorAction", "Ignore"),
            s("SenderAddressLocation", "Header"),
            s("RuleVersion", "15.0.3.0"),
            ("SubjectContainsWords".into(), V::List(vec![V::Str("a".into())])),
            ("ExceptIfSentToScope".into(), V::Str("InOrganization".into())),
            ("SentTo".into(), V::List(vec![V::Str("bob@example.test".into())])),
            s("PrependSubject", "[x]"),
            ("DeleteMessage".into(), V::Bool(true)),
            ("StopRuleProcessing".into(), V::Bool(false)),
            ("ModerateMessageByManager".into(), V::Bool(false)),
            s("RejectMessageEnhancedStatusCode", "5.7.1"),
            s("RejectMessageReasonText", "No way"),
            ("SCLOver".into(), V::Null),
            s("MessageSizeOver", "100 KB (102,400 bytes)"),
        ]
    }

    /// `DataContractJsonSerializer`: the base class's members first, then the class's own; each alphabetical (ordinal); the members of
    /// `EmitDefaultValue = false` only with a value; `RejectMessageEnhancedStatusCode` is hidden for the default code with another text, which shows the text.
    #[test]
    fn members_are_in_the_order_of_the_contract() {
        let (ty, _, m) = row(&rule(), true);
        assert_eq!(ty, "TransportRule:ECP");
        let names: Vec<&str> = m.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "CaptionText", "DlpPolicy", "Enabled", "Name", "Priority", "RuleMode", "RuleVersion", "Supported", "ActivationDate", "Comments", "DeleteMessage", "ExceptIfSenderIpRanges", "ExceptIfSentToScope",
                "ExpiryDate", "MessageSizeOver", "Mode", "PrependSubject", "RejectMessageReasonText", "RuleErrorAction", "SenderAddressLocation", "SenderIpRanges", "SentTo", "SubjectContainsWords"
            ]
        );
        let get = |n: &str| m.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("MessageSizeOver").to_text(), "100");
        let (ty, _, m) = row(&rule(), false);
        assert_eq!(ty, "RuleRow:ECP");
        assert_eq!(m.len(), 8);
    }

    #[test]
    fn request_members_become_cmdlet_parameters() {
        let j = serde_json::json!({"Name":"n","SubjectContainsWords":["a"],"SentTo":[{"SMTPAddress":"b@x.test"}],"DeleteMessage":true,"MessageSizeOver":10,
            "SetSCL":3,"RejectMessageReasonText":"","Bogus":1,"ApplyOME":null,"ActivationDate":"/Date(1700000000000)/","ExpiryDate":null});
        let p = parameters("NewObject", &j, true).unwrap();
        let get = |n: &str| p.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        assert!(matches!(get("SentTo"), Some(Value::List(l)) if l == ["b@x.test"]));
        assert!(matches!(get("MessageSizeOver"), Some(Value::Str(s)) if s == "10KB"));
        assert!(matches!(get("SetSCL"), Some(Value::Int(3))) && matches!(get("DeleteMessage"), Some(Value::Bool(true))));
        assert!(get("Bogus").is_none() && get("ApplyOME").is_none() && get("ExpiryDate").is_none(), "{p:?}");
        assert!(matches!(get("ActivationDate"), Some(Value::Str(s)) if s.starts_with("2023-11-14T22:13:20")));
        // an empty reason clears both reject members on `Set` (null clears), and is ignored on `New`
        let set = parameters("SetObject", &serde_json::json!({"RejectMessageReasonText":"","ExpiryDate":null}), false).unwrap();
        assert!(set.iter().any(|(k, v)| k == "RejectMessageEnhancedStatusCode" && matches!(v, Value::Null)) && set.iter().any(|(k, v)| k == "ExpiryDate" && matches!(v, Value::Null)));
        assert!(parameters("NewObject", &serde_json::json!({"Quarantine":true}), true).is_err());
                assert!(parameters("NewObject", &serde_json::json!({"Name":5}), true).is_err());
    }

    /// Every member of the contract is offered or refused: nothing is left out.
    #[test]
    fn the_contract_is_split_between_offered_and_refused() {
        let all = "/srv/exchange/analysis/raw/decompiled/Microsoft.Exchange.Management.ControlPanel/Microsoft.Exchange.Management.ControlPanel/TransportRuleParameters.cs";
        let Ok(t) = std::fs::read_to_string(all) else { return };
        let n = t.matches("[DataMember]").count();
        assert_eq!(OFFERED.len() + REFUSED.len(), n);
        assert!(OFFERED.iter().all(|(o, _)| !REFUSED.contains(o)));
    }
}
