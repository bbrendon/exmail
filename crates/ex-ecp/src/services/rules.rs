//! `/ecp/RulesEditor/JournalRules.svc` and `/ecp/RulesEditor/JournalReportNdrTo.svc`: the journal rules list and editor, and the address
//! that receives undeliverable journal reports.
//!
//! Answers equal the lab's (2026-12-22,
//! `analysis/live/ecp/bodies/{getlist,getobject,...}.json`).

use super::{Results, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;

pub const RULES: &str = "/ecp/ruleseditor/journalrules.svc";
pub const NDR: &str = "/ecp/ruleseditor/journalreportndrto.svc";
/// `ADObjectSchema.Name` (`RuleNameMaxLength`).
const NAME_MAX: usize = 64;

pub fn is_path(path: &str) -> bool {
    path == RULES || path == NDR
}

pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    if path == NDR {
        return ndr(host, method, body).await;
    }
    let Some(m) = ["GetList", "GetObject", "GetObjectForList", "NewObject", "SetObject", "RemoveObjects", "DisableRule", "EnableRule"].into_iter().find(|n| n.eq_ignore_ascii_case(method)) else {
        return Ok(None);
    };
    let args = parse_args(m, body)?;
    // `PrincipalPermission` roles
    let role = match m {
        "GetList" => "Get-JournalRule@R:Organization",
        "GetObject" | "GetObjectForList" => "Get-JournalRule?Identity@R:Organization",
        "NewObject" => "New-JournalRule@W:Organization",
        "SetObject" => "Get-JournalRule?Identity@R:Organization+Set-JournalRule?Identity@W:Organization",
        "RemoveObjects" => "Remove-JournalRule?Identity@W:Organization",
        "DisableRule" => "Disable-JournalRule?Identity@W:Organization",
        _ => "Enable-JournalRule?Identity@W:Organization",
    };
    if !host.is_in_role(role) {
        return Err(Fault::denied());
    }
    match m {
        "GetList" => {
            let mut r = Results::new("JournalRuleRow");
            let rows = list(host, &mut r).await;
            r.output = rows.into_iter().map(|o| row(&o, false)).collect();
            Ok(Some(r.json()))
        }
        "GetObject" | "GetObjectForList" => {
            let id = identity(&args, "identity").ok_or_else(|| fault_if_null("identity"))?;
            let mut r = Results::new(if m == "GetObject" { "JournalRule" } else { "JournalRuleRow" });
            if let Some(o) = one(host, &mut r, &id).await {
                r.output.push(row(&o, m == "GetObject"));
            }
            Ok(Some(r.json()))
        }
        "NewObject" => {
            let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
            let mut r = Results::new("JournalRuleRow");
            let mut p = parameters(props, true);
            // `GetUniqueRuleName(properties.Name, GetList(null, null).Output)`
            let existing = list(host, &mut r).await;
            r.cmdlets.clear();
            if let Some(n) = props.get("Name").and_then(|n| n.as_str()) {
                replace(&mut p, "Name", Value::Str(unique_name(n, &names(&existing))));
            }
            p.push(("Enabled".to_owned(), Value::Bool(true)));
            let _ = r.run(host, "New-JournalRule", p).await;
            // `powerShellResults.Output = null`
            r.output_kind = 1;
            Ok(Some(r.json()))
        }
        "SetObject" => {
            let id = identity(&args, "identity").ok_or_else(|| fault_if_null("identity"))?;
            let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
            let mut r = Results::new("JournalRuleRow");
            let mut p = parameters(props, false);
            if let Some(n) = props.get("Name").and_then(|n| n.as_str()) {
                let existing = list(host, &mut r).await;
                r.cmdlets.clear();
                replace(&mut p, "Name", Value::Str(unique_name(n, &names(&existing))));
            }
            p.insert(0, ("Identity".to_owned(), Value::Str(id.clone())));
            if p.len() > 1 && r.run(host, "Set-JournalRule", p).await.is_none() {
                return Ok(Some(r.json()));
            }
            if let Some(o) = one(host, &mut r, &id).await {
                r.output.push(row(&o, true));
            }
            Ok(Some(r.json()))
        }
        "RemoveObjects" | "DisableRule" | "EnableRule" => {
            let ids = identities(&args);
            let cmd = match m {
                "RemoveObjects" => "Remove-JournalRule",
                "DisableRule" => "Disable-JournalRule",
                _ => "Enable-JournalRule",
            };
            let mut r = Results::new("JournalRuleRow");
            for id in &ids {
                let _ = r.run(host, cmd, vec![("Identity".to_owned(), Value::Str(id.clone()))]).await;
            }
            if m == "RemoveObjects" {
                // `PowerShellResults` without a row type
                r.type_name = "PowerShellResults:ECP".to_owned();
                r.output_kind = 2;
                return Ok(Some(r.json()));
            }
            // `InvokeAndGetObject<JournalRuleRow>`: the rows of the identities after the change
            if r.errors.is_empty() {
                for id in &ids {
                    if let Some(o) = one(host, &mut r, id).await {
                        r.output.push(row(&o, false));
                    }
                }
            }
            Ok(Some(r.json()))
        }
        _ => Ok(None),
    }
}

pub(super) type Obj = Vec<(String, V)>;

pub(super) fn field<'a>(o: &'a Obj, n: &str) -> Option<&'a V> {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v)
}

pub(super) fn text(o: &Obj, n: &str) -> String {
    match field(o, n) {
        Some(V::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

async fn list(host: &LiveHost, r: &mut Results) -> Vec<Obj> {
    r.run(host, "Get-JournalRule", Vec::new()).await.unwrap_or_default()
}

async fn one(host: &LiveHost, r: &mut Results, id: &str) -> Option<Obj> {
    r.run(host, "Get-JournalRule", vec![("Identity".to_owned(), Value::Str(id.to_owned()))]).await.and_then(|v| v.into_iter().next())
}

pub(super) fn names(rows: &[Obj]) -> Vec<String> {
    rows.iter().map(|o| text(o, "Name")).collect()
}

/// `Identity.RawIdentity` of a request member.
pub(super) fn identity(args: &super::Args, name: &str) -> Option<String> {
    let v = args.get(name)?;
    v.get("RawIdentity").and_then(|r| r.as_str()).map(str::to_owned)
}

pub(super) fn identities(args: &super::Args) -> Vec<String> {
    args.get("identities").and_then(|v| v.as_array()).map(|a| a.iter().take(256).filter_map(|v| v.get("RawIdentity").and_then(|r| r.as_str()).map(str::to_owned)).collect()).unwrap_or_default()
}

pub(super) fn replace(p: &mut Vec<(String, Value)>, name: &str, v: Value) {
    match p.iter_mut().find(|(k, _)| k == name) {
        Some(e) => e.1 = v,
        None => p.push((name.to_owned(), v)),
    }
}

/// The cmdlet parameters of the members of `NewJournalRule`/`SetJournalRule` the client sent (`SetObjectProperties`: only those).
/// `Global`, `Internal` and `External` set the `Scope` when true (`JournalRuleObjectProperties`).
fn parameters(props: &serde_json::Value, new: bool) -> Vec<(String, Value)> {
    let mut p: Vec<(String, Value)> = Vec::new();
    let Some(o) = props.as_object() else { return p };
    let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
    for n in ["Name", "JournalEmailAddress"] {
        if let Some(v) = get(n) {
            p.push((n.to_owned(), if v.is_null() { Value::Null } else { Value::Str(v.as_str().unwrap_or_default().to_owned()) }));
        }
    }
    if let Some(v) = get("Recipient") {
        // `value[0].SMTPAddress`, or null for an empty array
        let addr = v.as_array().and_then(|a| a.first()).and_then(|f| f.get("SMTPAddress")).and_then(|s| s.as_str());
        p.push(("Recipient".to_owned(), addr.map_or(Value::Null, |a| Value::Str(a.to_owned()))));
    }
    if let Some(s) = get("Scope").and_then(|s| s.as_str()) {
        p.push(("Scope".to_owned(), Value::Str(s.to_owned())));
    }
    for n in ["Global", "Internal", "External"] {
        if get(n).and_then(|v| v.as_bool()) == Some(true) {
            replace(&mut p, "Scope", Value::Str(n.to_owned()));
        }
    }
    let _ = new;
    p
}

/// `RuleDataService.GetUniqueRuleName`.
pub(super) fn unique_name(name: &str, existing: &[String]) -> String {
    if name.is_empty() {
        return name.to_owned();
    }
    let taken = |n: &str| existing.iter().any(|e| e == n);
    if !taken(name) && name.chars().count() <= NAME_MAX {
        return name.to_owned();
    }
    let (mut base, tail) = match name.strip_suffix("...") {
        Some(b) => (b.to_owned(), "..."),
        None => (name.to_owned(), ""),
    };
    let mut cur = name.to_owned();
    if name.chars().count() > NAME_MAX {
        let cut: String = base.chars().take(NAME_MAX - tail.chars().count()).collect();
        cur = format!("{cut}{tail}").trim_end().to_owned();
    }
    let mut n = 2usize;
    while taken(&cur) && n < 10_000 {
        let num = n.to_string();
        if base.chars().count() + tail.len() + num.len() + 1 > NAME_MAX {
            base = base.chars().take(NAME_MAX.saturating_sub(tail.len() + num.len() + 1)).collect();
        }
        cur = format!("{base}{tail} {num}");
        n += 1;
    }
    cur
}

/// `JournalRuleRow` (`full`: `JournalRule`, with `Recipient`). Members: the base classes' first, each alphabetical; `Global`/`Internal`/
/// `External` only when true (`EmitDefaultValue = false`).
fn row(o: &Obj, full: bool) -> super::Row {
    let name = text(o, "Name");
    let guid = text(o, "Guid");
    let scope = text(o, "Scope");
    let recipient = text(o, "Recipient");
    let id = V::Id { raw: if guid.is_empty() { name.clone() } else { guid }, display: name.clone() };
    let mut m: Vec<(String, V)> = vec![
        ("CaptionText".into(), V::Str(name.clone())), // Strings.EditRuleCaption(name) is the name
        ("DlpPolicy".into(), V::Null),
        ("Enabled".into(), V::Bool(matches!(field(o, "Enabled"), Some(V::Bool(true))))),
        ("Name".into(), V::Str(name.clone())),
        ("Priority".into(), V::Int(0)),
        ("RuleMode".into(), V::Null),
        ("RuleVersion".into(), V::Null),
        ("Supported".into(), V::Bool(true)),
    ];
    for s in ["Global", "Internal", "External"] {
        if scope == s {
            m.push((s.into(), V::Bool(true)));
        }
    }
    m.push(("JournalEmailAddress".into(), V::Str(text(o, "JournalEmailAddress"))));
    m.push(("RecipientString".into(), V::Str(recipient.clone())));
    m.push(("Scope".into(), V::Str(scope)));
    if full && !recipient.is_empty() {
        m.push((
            "Recipient".into(),
            V::List(vec![V::Obj(vec![
                ("__type".into(), V::Str("PeopleIdentity:ECP".into())),
                ("Address".into(), V::Str(recipient.clone())),
                ("AddressOrigin".into(), V::Int(3)),
                ("DisplayName".into(), V::Str(recipient.clone())),
                ("RecipientFlag".into(), V::Int(0)),
                ("RoutingType".into(), V::Str("SMTP".into())),
                ("SMTPAddress".into(), V::Str(recipient)),
            ])]),
        ));
    }
    (if full { "JournalRule:ECP" } else { "JournalRuleRow:ECP" }.to_owned(), id, m)
}

/// `JournalReportNdrToService`: `GetObject` runs `Get-TransportConfig`, `SetObject` `Set-TransportConfig` (an empty address is `<>`) and
/// then `GetObject`.
async fn ndr(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let Some(m) = ["GetObject", "SetObject"].into_iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    let args = parse_args(m, body)?;
    let role = if m == "GetObject" { "Get-TransportConfig@C:OrganizationConfig" } else { "Get-TransportConfig@C:OrganizationConfig+Set-TransportConfig@C:OrganizationConfig" };
    if !host.is_in_role(role) {
        return Err(Fault::denied());
    }
    let mut r = Results::new("JournalReportNdrTo");
    if m == "SetObject" {
        let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
        // `SetObjectProperties`: the member only when the client sent it (`IgnoreNullOrEmpty = false`)
        if let Some(v) = props.as_object().and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case("JournalingReportNdrTo"))).map(|(_, v)| v) {
            let a = v.as_str().filter(|s| !s.is_empty()).unwrap_or("<>").to_owned();
            if r.run(host, "Set-TransportConfig", vec![("JournalingReportNdrTo".to_owned(), Value::Str(a))]).await.is_none() {
                return Ok(Some(r.json()));
            }
        }
    }
    if let Some(objs) = r.run(host, "Get-TransportConfig", Vec::new()).await
        && let Some(o) = objs.into_iter().next()
    {
        // `NullReversePath` (`<>`) is the empty string
        let a = text(&o, "JournalingReportNdrTo");
        let a = if a == "<>" { String::new() } else { a };
        let shown = if a.is_empty() { "Select address".to_owned() } else { a.clone() };
        r.output.push((
            "JournalReportNdrTo:ECP".to_owned(),
            V::Null,
            vec![("JournalingReportNdrTo".to_owned(), V::Str(a)), ("JournalingReportNdrToOrSelectString".to_owned(), V::Str(shown))],
        ));
    }
    Ok(Some(r.json()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODIES: &str = "/srv/exchange/analysis/live/ecp/bodies";

    fn lab(file: &str) -> Option<String> {
        let t = std::fs::read_to_string(std::path::Path::new(BODIES).join(file)).ok()?;
        Some(t.trim().strip_prefix("{\"d\":")?.strip_suffix('}')?.to_owned())
    }

    fn obj(name: &str, scope: &str, recipient: &str, enabled: bool) -> Obj {
        vec![
            ("Name".into(), V::Str(name.into())),
            ("Guid".into(), V::Str("d4e7568f-4f43-4fc9-b9ed-13a99bb76fbe".into())),
            ("Scope".into(), V::Str(scope.into())),
            ("Recipient".into(), V::Str(recipient.into())),
            ("JournalEmailAddress".into(), V::Str("administrator@contoso.com".into())),
            ("Enabled".into(), V::Bool(enabled)),
        ]
    }

    /// The rows are written byte for byte as the lab's (`getlist.json`, `getobject.json`, `getforlist.json`).
    #[test]
    fn rows_equal_the_lab_answers() {
        for (file, ty, full) in [("getobject.json", "JournalRule", true), ("getforlist.json", "JournalRuleRow", false)] {
            let Some(want) = lab(file) else { return };
            let mut r = Results::new(ty);
            r.cmdlets.push("Get-JournalRule".into());
            r.output.push(row(&obj("ZZ-jr10b", "Global", "administrator@contoso.com", false), full));
            assert_eq!(r.json(), want, "{file}");
        }
    }

    #[test]
    fn plain_results_and_unique_names_equal_the_lab() {
        if let Some(want) = lab("remove.json") {
            let mut r = Results::new("JournalRuleRow");
            r.type_name = "PowerShellResults:ECP".into();
            r.cmdlets.push("Remove-JournalRule".into());
            r.output_kind = 2;
            assert_eq!(r.json(), want);
        }
        if let Some(want) = lab("new.json") {
            let mut r = Results::new("JournalRuleRow");
            r.cmdlets.push("New-JournalRule".into());
            r.output_kind = 1;
            assert_eq!(r.json(), want);
        }
        let taken = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // lab: `ZZ-jr10b` renamed to `ZZ-jr10b 2`, a new `ZZ-jr10b 2` became `ZZ-jr10b 2 2`
        assert_eq!(unique_name("ZZ-jr10b", &taken(&["ZZ-jr10b"])), "ZZ-jr10b 2");
        assert_eq!(unique_name("ZZ-jr10b 2", &taken(&["ZZ-jr10b 2"])), "ZZ-jr10b 2 2");
        assert_eq!(unique_name("a", &taken(&["b"])), "a");
        let long = "x".repeat(70);
        assert_eq!(unique_name(&long, &[]).chars().count(), NAME_MAX);
    }
}
