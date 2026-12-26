//! `/ecp/RulesEditor/InboxRules.svc`: the logged-on user's own Inbox rules (user options, "Inbox rules" page).
//!
//! Every call runs the `*-InboxRule` cmdlets through the caller's runspace; a caller whose role is scoped to `Self` works on her own
//! mailbox only (the cmdlets refuse another one with the lab's out-of-scope text), whatever identity the request carries.
//! Trace: `analysis/112-ecp-options-trace.md` section 15.1.2.

use super::{Results, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::{ErrRec, Fault, Host};
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/ruleseditor/inboxrules.svc";
const GET: &str = "Get-InboxRule";
const MAX_IDENTITIES: usize = 500;

const GET_LIST_ROLE: &str = "Get-InboxRule@R:Self";
const GET_OBJECT_ROLE: &str = "Get-InboxRule?Identity@R:Self";
const REMOVE_ROLE: &str = "Remove-InboxRule?Identity@W:Self";
const NEW_ROLE: &str = "New-InboxRule?StopProcessingRules@W:Self";
const SET_ROLE: &str = "Get-InboxRule?Identity@R:Self+Set-InboxRule?Identity@W:Self";
const DISABLE_ROLE: &str = "Disable-InboxRule?Identity@W:Self";
const ENABLE_ROLE: &str = "Enable-InboxRule?Identity@W:Self";
const PRIORITY_ROLE: &str = "Get-InboxRule?Identity@R:Self+Set-InboxRule?Identity&Priority@W:Self";

/// `InboxRuleSchema.Name` maximum length (`Util.GetMaxLengthFromDefinition`).
const RULE_NAME_MAX: usize = 255;
/// `DescriptionTimeFormat` the control panel asks `Get-InboxRule` for, and the cmdlet's default.
const DESCRIPTION_TIME_FORMAT: &str = "ddd M/d/yyyy";
const DEFAULT_TIME_FORMAT: &str = "ddd, dd MMM yyyy HH':'mm' 'tt";

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    const METHODS: [&str; 10] = [
        "GetList",
        "GetObject",
        "GetObjectForList",
        "RemoveObjects",
        "NewObject",
        "SetObject",
        "DisableRule",
        "EnableRule",
        "IncreasePriority",
        "DecreasePriority",
    ];
    let Some(m) = METHODS.into_iter().find(|n| n.eq_ignore_ascii_case(method)) else {
        return Ok(None);
    };
    let args = parse_args(m, body)?;
    let role = match m {
        "GetList" => GET_LIST_ROLE,
        "GetObject" | "GetObjectForList" => GET_OBJECT_ROLE,
        "RemoveObjects" => REMOVE_ROLE,
        "NewObject" => NEW_ROLE,
        "SetObject" => SET_ROLE,
        "DisableRule" => DISABLE_ROLE,
        "EnableRule" => ENABLE_ROLE,
        _ => PRIORITY_ROLE,
    };
    if !host.is_in_role(role) {
        return Err(Fault::denied());
    }
    let json = match m {
        "GetList" => get_list(host, &args).await?,
        "GetObject" => get_object(host, &args, true).await?,
        "GetObjectForList" => get_object(host, &args, false).await?,
        "RemoveObjects" => remove_objects(host, &args).await?,
        "NewObject" => new_object(host, &args).await?,
        "SetObject" => set_object(host, &args).await?,
        "DisableRule" | "EnableRule" => enable_rule(host, &args, m == "EnableRule").await?,
        _ => change_priority(host, &args, if m == "IncreasePriority" { -1 } else { 1 }).await?,
    };
    Ok(Some(json))
}

type Obj = Vec<(String, V)>;

fn field<'a>(o: &'a Obj, n: &str) -> Option<&'a V> {
    o.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(n))
        .map(|(_, v)| v)
}

fn text(o: &Obj, n: &str) -> String {
    field(o, n).map(V::to_text).unwrap_or_default()
}

fn flag(o: &Obj, n: &str) -> bool {
    matches!(field(o, n), Some(V::Bool(true)))
}

/// `InboxRuleId.ToIdentity`: `<mailbox guid>\<rule id>`, the rule's name as the display name.
fn rule_identity(guid: &str, o: &Obj) -> V {
    V::Id {
        raw: format!("{guid}\\{}", text(o, "RuleIdentity")),
        display: text(o, "Name"),
    }
}

/// The members of `RuleRow`, alphabetical (`DataContractJsonSerializer`); the identity of the row comes first.
fn rule_row(guid: &str, o: &Obj) -> (V, Vec<(String, V)>) {
    let name = text(o, "Name");
    let members = vec![
        // `Strings.EditRuleCaption`: "{0}"
        ("CaptionText".to_owned(), V::Str(name.clone())),
        ("DlpPolicy".to_owned(), V::Null),
        ("Enabled".to_owned(), V::Bool(flag(o, "Enabled"))),
        ("Name".to_owned(), V::Str(name)),
        (
            "Priority".to_owned(),
            V::Int(match field(o, "Priority") {
                Some(V::Int(i)) => *i,
                _ => 0,
            }),
        ),
        ("RuleMode".to_owned(), V::Null),
        ("RuleVersion".to_owned(), V::Null),
        // `RuleRow(InboxRule)`: `Supported = rule.SupportedByTask`
        ("Supported".to_owned(), V::Bool(flag(o, "SupportedByTask"))),
    ];
    (rule_identity(guid, o), members)
}

/// The identity of a request: `Identity.RawIdentity` (`<mailbox>\<rule>`). Anything else is a null identity.
fn identity_of(v: &serde_json::Value) -> Option<String> {
    let s = match v {
        serde_json::Value::Object(o) => o
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("RawIdentity"))?
            .1
            .as_str()?
            .to_owned(),
        serde_json::Value::String(s) => s.clone(),
        _ => return None,
    };
    (!s.is_empty() && s.len() <= 1024).then_some(s)
}

fn identities(args: &super::Args, name: &str) -> Result<Vec<String>, Fault> {
    // `identities.FaultIfNullOrEmpty()`
    let a = args
        .get(name)
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| fault_if_null(name))?;
    Ok(a.iter()
        .take(MAX_IDENTITIES)
        .filter_map(identity_of)
        .collect())
}

/// `DataSourceService.GetList`: the rows in the order of the sort (`Priority` is numeric, the rest compares case-insensitively).
async fn get_list(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let sort = args.get("sort").filter(|s| s.is_object());
    let mut r = Results::new("RuleRow");
    let guid = host.executing_guid().await.unwrap_or_default();
    let Some(objs) = r.run(host, GET, Vec::new()).await else {
        return Ok(r.json());
    };
    let mut rows: Vec<(Obj, super::Row)> = objs
        .into_iter()
        .map(|o| {
            let (id, m) = rule_row(&guid, &o);
            (o, ("RuleRow:ECP".to_owned(), id, m))
        })
        .collect();
    if let Some(s) = sort {
        let prop = s
            .get("PropertyName")
            .and_then(|v| v.as_str())
            .unwrap_or("Priority")
            .to_owned();
        let desc = s.get("Direction").and_then(serde_json::Value::as_i64) == Some(1);
        let key = |row: &super::Row| -> (i64, String) {
            match row
                .2
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&prop))
                .map(|(_, v)| v)
            {
                Some(V::Int(i)) => (*i, String::new()),
                Some(v) => (0, v.to_text().to_lowercase()),
                None => (0, String::new()),
            }
        };
        rows.sort_by_key(|(_, row)| key(row));
        if desc {
            rows.reverse();
        }
    }
    r.output = rows.into_iter().map(|(_, row)| row).collect();
    Ok(r.json())
}

fn get_params(identity: &str) -> Vec<(String, Value)> {
    vec![("Identity".to_owned(), Value::Str(identity.to_owned()))]
}

/// `GetObject` (`InboxRule`, with the description parameters) and `GetObjectForList` (`RuleRow`).
async fn get_object(host: &LiveHost, args: &super::Args, full: bool) -> Result<String, Fault> {
    let mut r = Results::new(if full { "InboxRule" } else { "RuleRow" });
    let guid = host.executing_guid().await.unwrap_or_default();
    // `Identity.FaultIfNull`-like: no identity gives the cmdlet no rule to find
    let Some(id) = args.get("identity").and_then(identity_of) else {
        return Err(fault_if_null("identity"));
    };
    let mut params = get_params(&id);
    if full {
        params.push((
            "DescriptionTimeFormat".to_owned(),
            Value::Str(DESCRIPTION_TIME_FORMAT.to_owned()),
        ));
    }
    let Some(objs) = r.run(host, GET, params).await else {
        return Ok(r.json());
    };
    if let Some(o) = objs.into_iter().next() {
        let (rid, mut m) = rule_row(&guid, &o);
        if full {
            m.extend(rule_members(host, &o).await);
            m.sort_by(|a, b| a.0.cmp(&b.0));
            // the base members come first, then the object's own (`RuleRow` before `InboxRule`)
            let base = [
                "CaptionText",
                "DlpPolicy",
                "Enabled",
                "Name",
                "Priority",
                "RuleMode",
                "RuleVersion",
                "Supported",
            ];
            m.sort_by_key(|(k, _)| usize::from(!base.contains(&k.as_str())));
        }
        r.output.push((
            if full { "InboxRule:ECP" } else { "RuleRow:ECP" }.to_owned(),
            rid,
            m,
        ));
    }
    Ok(r.json())
}

/// What `RuleDetails.GetRuleObject` reads of the rule `ServiceUrl.GetObject(identity)` answers: the name, `Supported` and the three
/// description lists (`InboxRule.ConditionDescriptions`... are server side members, not data members). As JSON:
/// `{"Name":..,"Supported":..,"ConditionDescriptions":[..],"ActionDescriptions":[..],"ExceptionDescriptions":[..]}`; `None` for no rule.
pub async fn details(host: &LiveHost, identity: &str) -> Option<String> {
    if !host.is_in_role(GET_OBJECT_ROLE) || identity.len() > 1024 {
        return None;
    }
    let number: u64 = identity.rsplit('\\').next()?.parse().ok()?;
    let rules = host.inbox_rules()?.list(host.rbac.account, false).await.ok()?;
    let rule = rules.into_iter().find(|v| {
        v["Identity"]["RawIdentity"].as_str().and_then(|r| r.rsplit('\\').next()).and_then(|n| n.parse::<u64>().ok()) == Some(number)
    })?;
    // `Get-InboxRule -DescriptionTimeFormat "ddd M/d/yyyy"` (the format `InboxRules.GetObject` asks for): the dates of the received-between phrases
    // are written in that format instead of the default one
    let redate = |t: &str| -> String {
        let mut t = t.to_owned();
        for k in ["ReceivedAfterDate", "ReceivedBeforeDate"] {
            if let Some(d) = rule[k].as_str() {
                t = t.replace(&ex_owa::rule_date_text(d, DEFAULT_TIME_FORMAT), &ex_owa::rule_date_text(d, DESCRIPTION_TIME_FORMAT));
            }
        }
        t
    };
    let list = |key: &str| {
        let items: Vec<String> = rule["Description"][key].as_array().into_iter().flatten().filter_map(|i| i.as_str()).map(|i| crate::fault::js_string(&redate(i))).collect();
        format!("[{}]", items.join(","))
    };
    Some(format!(
        "{{\"Name\":{},\"Supported\":{},\"ConditionDescriptions\":{},\"ActionDescriptions\":{},\"ExceptionDescriptions\":{}}}",
        crate::fault::js_string(rule["Name"].as_str().unwrap_or("")),
        rule["SupportedByTask"] != serde_json::json!(false),
        list("ConditionDescriptions"),
        list("ActionDescriptions"),
        list("ExceptionDescriptions")
    ))
}

async fn rule_members(host: &LiveHost, o: &Obj) -> Vec<(String, V)> {
    super::inboxrule_members::members(host, o).await
}

/// `RemoveObjects`: `Remove-InboxRule` per identity; the rules of other mailboxes are refused by the cmdlet.
async fn remove_objects(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let ids = identities(args, "identities")?;
    let mut r = Results::new("");
    r.type_name = "PowerShellResults:ECP".to_owned();
    for id in &ids {
        let mut p = get_params(id);
        p.extend(change_parameters(args));
        let before = r.errors.len();
        r.run(host, "Remove-InboxRule", p).await;
        scope_target(&mut r.errors[before..]);
    }
    r.cmdlets.dedup();
    Ok(r.json())
}

/// `ChangeInboxRule.SuppressConfirmParameterName`: `AlwaysDeleteOutlookRulesBlob` when the client set `SuppressConfirm`.
fn change_parameters(args: &super::Args) -> Vec<(String, Value)> {
    let on = args
        .get("parameters")
        .and_then(|p| p.as_object())
        .and_then(|o| {
            o.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("SuppressConfirm"))
        })
        .and_then(|(_, v)| v.as_bool())
        .unwrap_or(false);
    if on {
        vec![("AlwaysDeleteOutlookRulesBlob".to_owned(), Value::Bool(true))]
    } else {
        Vec::new()
    }
}

/// `ErrorRecord.TargetObject` of the out-of-scope error: the mailbox the message names.
fn scope_target(errors: &mut [ErrRec]) {
    for e in errors {
        if e.message.contains("out of the current user's")
            && let Some(t) = e
                .message
                .split("The object '")
                .nth(1)
                .and_then(|r| r.split('\'').next())
        {
            e.target = Some(t.to_owned());
        }
    }
}

/// `EnableRule`/`DisableRule`: `InvokeAndGetObject<RuleRow>`: the cmdlet per identity, then the row again.
async fn enable_rule(host: &LiveHost, args: &super::Args, on: bool) -> Result<String, Fault> {
    let ids = identities(args, "identities")?;
    let mut r = Results::new("RuleRow");
    let guid = host.executing_guid().await.unwrap_or_default();
    let cmd = if on {
        "Enable-InboxRule"
    } else {
        "Disable-InboxRule"
    };
    for id in &ids {
        let mut p = get_params(id);
        p.extend(change_parameters(args));
        let before = r.errors.len();
        let ok = r.run(host, cmd, p).await.is_some();
        scope_target(&mut r.errors[before..]);
        if ok && let Some(objs) = r.run(host, GET, get_params(id)).await {
            for o in objs.into_iter().take(1) {
                let (rid, m) = rule_row(&guid, &o);
                r.output.push(("RuleRow:ECP".to_owned(), rid, m));
            }
        }
    }
    // the cmdlets are listed once each, the Get is not part of the report
    r.cmdlets.retain(|c| c != GET);
    r.cmdlets.dedup();
    Ok(r.json())
}

/// `RuleDataService.ChangePriority`: the rule's priority moved by `offset` (`Set-InboxRule -Priority`); a rule that would move before
/// the first one stays; the `InvalidPriorityException` of the cmdlet is not an error.
async fn change_priority(
    host: &LiveHost,
    args: &super::Args,
    offset: i64,
) -> Result<String, Fault> {
    let ids = identities(args, "identities")?;
    // `identities.FaultIfNotExactlyOne()`
    if ids.len() != 1 {
        return Err(Fault::Fault(
            "The request must contain exactly one identity.".to_owned(),
        ));
    }
    let mut probe = Results::new("InboxRule");
    let Some(objs) = probe.run(host, GET, get_params(&ids[0])).await else {
        // the failed `GetObject` is the answer
        probe.type_name = "PowerShellResults:ECP".to_owned();
        scope_target(&mut probe.errors);
        return Ok(probe.json());
    };
    let Some(cur) = objs.first() else {
        return Ok(Results::new("")
            .json()
            .replace("Results:ECP", "PowerShellResults:ECP"));
    };
    let prio = match field(cur, "Priority") {
        Some(V::Int(i)) => *i,
        _ => 0,
    };
    let mut r = Results::new("");
    r.type_name = "PowerShellResults:ECP".to_owned();
    let num = prio + offset;
    if num < 0 {
        return Ok(r.json());
    }
    let mut p = get_params(&ids[0]);
    p.push(("Priority".to_owned(), Value::Int(num)));
    p.extend(change_parameters(args));
    r.run(host, "Set-InboxRule", p).await;
    scope_target(&mut r.errors);
    Ok(r.json())
}

/// `RuleDataService.GetUniqueRuleName`.
fn unique_name(name: &str, existing: &[String]) -> String {
    let taken = |n: &str| existing.iter().any(|e| e == n);
    if name.is_empty() || (!taken(name) && name.chars().count() <= RULE_NAME_MAX) {
        return name.to_owned();
    }
    let (mut base, dots) = match name.strip_suffix("...") {
        Some(b) => (b.to_owned(), "..."),
        None => (name.to_owned(), ""),
    };
    let mut cur = name.to_owned();
    if name.chars().count() > RULE_NAME_MAX {
        let keep = RULE_NAME_MAX - dots.len();
        cur = format!("{}{dots}", base.chars().take(keep).collect::<String>())
            .trim_end()
            .to_owned();
    }
    let mut n = 2;
    while taken(&cur) {
        let suffix = n.to_string();
        // one blank between the name and the number
        if base.chars().count() + dots.len() + suffix.len() + 1 > RULE_NAME_MAX {
            base = base
                .chars()
                .take(RULE_NAME_MAX - dots.len() - suffix.len() - 1)
                .collect();
        }
        cur = format!("{base}{dots} {suffix}");
        n += 1;
        if n > 10_000 {
            break;
        }
    }
    cur
}

async fn existing_names(host: &LiveHost) -> Vec<String> {
    match host.run(GET, Vec::new()).await {
        Ok(o) => o.objects.iter().map(|r| text(r, "Name")).collect(),
        Err(_) => Vec::new(),
    }
}

async fn new_object(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let props = args
        .get("properties")
        .filter(|p| p.is_object())
        .ok_or_else(|| fault_if_null("properties"))?;
    let mut r = Results::new("RuleRow");
    let mut params = super::inboxrule_members::parameters(host, props, true).await;
    if let Some(i) = params.iter().position(|(n, _)| n == "Name") {
        let name = match &params[i].1 {
            Value::Str(s) => s.clone(),
            _ => String::new(),
        };
        params[i].1 = Value::Str(unique_name(&name, &existing_names(host).await));
    }
    params.extend(change_parameters_of(props));
    r.run(host, "New-InboxRule", params).await;
    // `powerShellResults.Output = null`
    Ok(r.json().replace("\"Output\":[]", "\"Output\":null"))
}

fn change_parameters_of(props: &serde_json::Value) -> Vec<(String, Value)> {
    let on = props
        .as_object()
        .and_then(|o| {
            o.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("SuppressConfirm"))
        })
        .and_then(|(_, v)| v.as_bool())
        .unwrap_or(false);
    if on {
        vec![("AlwaysDeleteOutlookRulesBlob".to_owned(), Value::Bool(true))]
    } else {
        Vec::new()
    }
}

async fn set_object(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let props = args
        .get("properties")
        .filter(|p| p.is_object())
        .ok_or_else(|| fault_if_null("properties"))?;
    let id = args
        .get("identity")
        .and_then(identity_of)
        .ok_or_else(|| fault_if_null("identity"))?;
    let mut r = Results::new("RuleRow");
    let guid = host.executing_guid().await.unwrap_or_default();
    let mut params = super::inboxrule_members::parameters(host, props, false).await;
    if let Some(i) = params.iter().position(|(n, _)| n == "Name") {
        let name = match &params[i].1 {
            Value::Str(s) => s.clone(),
            _ => String::new(),
        };
        params[i].1 = Value::Str(unique_name(&name, &existing_names(host).await));
    }
    let mut p = get_params(&id);
    p.extend(params);
    p.extend(change_parameters_of(props));
    let before = r.errors.len();
    if r.run(host, "Set-InboxRule", p).await.is_none() {
        scope_target(&mut r.errors[before..]);
        return Ok(r.json());
    }
    // `SetObject<InboxRule,SetInboxRule,RuleRow>`: the rule is read again; the name may have changed, the number is the rule's
    let number = id.rsplit('\\').next().unwrap_or_default().to_owned();
    let again = format!("{guid}\\{number}");
    if let Some(objs) = r.run(host, GET, get_params(&again)).await {
        for o in objs.into_iter().take(1) {
            let (rid, m) = rule_row(&guid, &o);
            r.output.push(("RuleRow:ECP".to_owned(), rid, m));
        }
    }
    Ok(r.json())
}
