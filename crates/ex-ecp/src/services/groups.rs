//! `/ecp/MyGroups/MemberOfGroups.svc` and `/ecp/MyGroups/OwnedGroups.svc`: the groups the logged-on user is a member of or owns
//! (user options, "Groups" page).
//!
//! The user is always the executing one: the filter takes the DN of the logged-on user, a client filter cannot name another.

use super::{Results, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::{ErrRec, Fault, Host};
use ex_directory::shell::Value;

const MEMBER_OF: &str = "/ecp/mygroups/memberofgroups.svc";
const OWNED: &str = "/ecp/mygroups/ownedgroups.svc";
const GET_LIST_ROLE: &str = "Get-Recipient?ResultSize&Filter&RecipientTypeDetails&Properties@R:MyGAL";
const REMOVE_MEMBER_ROLE: &str = "Remove-DistributionGroupMember?Identity@W:MyGAL";
const REMOVE_GROUP_ROLE: &str = "Remove-DistributionGroup?Identity@W:MyDistributionGroups";
/// `GroupFilter.RecipientTypeDetailsParam`
pub(super) const GROUP_TYPES: [&str; 3] = ["MailNonUniversalGroup", "MailUniversalDistributionGroup", "MailUniversalSecurityGroup"];
/// The string ids of the exceptions (`LocalizedString.StringId`: the help URL of the error record)
const SELF_MEMBER_NOT_FOUND: &str = "ExC5F8C4";

pub fn is_path(path: &str) -> bool {
    path == MEMBER_OF || path == OWNED
}

pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    if path == OWNED
        && let Some(answer) = super::ownedgroups::call(host, method, body).await?
    {
        return Ok(Some(answer));
    }
    let Some(m) = ["GetList", "RemoveObjects"].into_iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    let owned = path == OWNED;
    let args = parse_args(m, body)?;
    if m == "GetList" {
        if !host.is_in_role(GET_LIST_ROLE) {
            return Err(super::access_denied());
        }
        return get_list(host, owned, &args).await.map(Some);
    }
    if !host.is_in_role(if owned { REMOVE_GROUP_ROLE } else { REMOVE_MEMBER_ROLE }) {
        return Err(super::access_denied());
    }
    remove_objects(host, owned, &args).await.map(Some)
}

/// `SearchTextFilter.TranslateBasicFilter` of a `RecipientFilter` (`StartsWith` on `DisplayName, Alias, FirstName, LastName`) and
/// `RecipientFilter.TranslateToAnr` (the first/last name pairs of a text with a blank).
pub(super) fn search_filter(text: &str) -> Option<String> {
    let mut t = text.replace('\'', "''");
    t = t.trim_end_matches('*').to_owned();
    if t.is_empty() {
        return None;
    }
    let basic = ["DisplayName", "Alias", "FirstName", "LastName"].iter().map(|p| format!("{p} -like '{t}*'")).collect::<Vec<_>>().join(" -or ");
    let s = text.trim();
    let Some(i) = s.find(' ').filter(|i| *i > 0) else { return Some(basic) };
    let (a, b) = (s[..i].replace('\'', "''"), s[i + 1..].replace('\'', "''"));
    // `TextFilter(.., MatchOptions.Prefix)` pairs, in the infix text `GenerateInfixString` writes
    Some(format!("{basic} -or (((FirstName -like '{a}*') -and (LastName -like '{b}*')) -or ((FirstName -like '{b}*') -and (LastName -like '{a}*')))"))
}

/// `GroupFilter.UpdateFilterProperty`: `(<search>) -and <Members|ManagedBy> -eq '<DN>'`; null when the client sent no filter.
fn list_filter(owned: bool, filter: &serde_json::Value, dn: &str) -> Option<String> {
    let o = filter.as_object()?;
    let text = o.iter().find(|(k, _)| k.eq_ignore_ascii_case("SearchText")).and_then(|(_, v)| v.as_str()).unwrap_or("");
    let extra = format!("{} -eq '{}'", if owned { "ManagedBy" } else { "Members" }, dn.replace('\'', "''"));
    Some(match search_filter(text) {
        Some(s) => format!("({s}) -and {extra}"),
        None => extra,
    })
}

pub(super) fn field(o: &[(String, V)], n: &str) -> V {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null)
}

/// The DN (`RbacPrincipal.ExecutingUserId.DistinguishedName`) and the identity text of the executing user.
pub(super) async fn executing_recipient(host: &LiveHost) -> (String, String) {
    let guid = host.executing_guid().await.unwrap_or_default();
    match host.run("Get-Recipient", vec![("Identity".to_owned(), Value::Str(guid))]).await {
        Ok(o) => o.objects.first().map(|r| (field(r, "DistinguishedName").to_text(), field(r, "Identity").to_text())).unwrap_or_default(),
        Err(_) => (String::new(), String::new()),
    }
}

async fn get_list(host: &LiveHost, owned: bool, args: &super::Args) -> Result<String, Fault> {
    let filter = args.get("filter").cloned().unwrap_or(serde_json::Value::Null);
    let sort = args.get("sort").filter(|s| s.is_object());
    let mut r = Results::new(if owned { "DistributionGroupRow" } else { "RecipientRow" });
    // `DataSourceService.GetList`: no sort options is the ascending sort of `DisplayName`
    let (prop, desc) = match sort {
        Some(s) => (
            s.get("PropertyName").and_then(|v| v.as_str()).unwrap_or("DisplayName").to_owned(),
            s.get("Direction").and_then(serde_json::Value::as_i64) == Some(1),
        ),
        None => ("DisplayName".to_owned(), false),
    };
    let (dn, _) = executing_recipient(host).await;
    let mut params = vec![("ResultSize".to_owned(), Value::Int(500))];
    if let Some(f) = list_filter(owned, &filter, &dn) {
        params.push(("Filter".to_owned(), Value::Str(f)));
    }
    params.push(("RecipientTypeDetails".to_owned(), Value::List(GROUP_TYPES.iter().map(|s| (*s).to_owned()).collect())));
    let Some(objs) = r.run(host, "Get-Recipient", params).await else { return Ok(r.json()) };
    let mut rows: Vec<super::Row> = objs
        .iter()
        .map(|o| {
            let name = field(o, "DisplayName").to_text();
            let ty = field(o, "RecipientTypeDetails").to_text();
            let id = V::Id { raw: field(o, "Guid").to_text(), display: name.clone() };
            // `RecipientRow`: alphabetical; `DistributionGroupRow` adds `GroupType` (`DistributionGroupHelper.GenerateGroupTypeText`)
            let mut m = vec![
                ("DisplayName".to_owned(), V::Str(name)),
                ("LocRecipientTypeDetails".to_owned(), V::Str(ExprHost::enum_text(host, &ty))),
                ("PrimarySmtpAddress".to_owned(), V::Str(field(o, "PrimarySmtpAddress").to_text())),
                ("RecipientTypeDetails".to_owned(), V::Str(ty.clone())),
                // `Icons.FromEnum`: the group types
                ("SpriteId".to_owned(), V::Str("CommandSprite AA-CS".to_owned())),
            ];
            if owned {
                m.push(("GroupType".to_owned(), V::Str(group_type_text(host, &ty))));
            }
            (if owned { "DistributionGroupRow:ECP" } else { "RecipientRow:ECP" }.to_owned(), id, m)
        })
        .collect();
    // `SortOptions.GetSortFunction`: by the property, case-insensitive; the identity's display name stands for `Identity`
    let key = |row: &super::Row| -> String {
        if prop.eq_ignore_ascii_case("Identity") {
            return match &row.1 {
                V::Id { display, .. } => display.to_lowercase(),
                _ => String::new(),
            };
        }
        row.2.iter().find(|(k, _)| k.eq_ignore_ascii_case(&prop)).map(|(_, v)| v.to_text().to_lowercase()).unwrap_or_default()
    };
    rows.sort_by_key(&key);
    if desc {
        rows.reverse();
    }
    r.output = rows;
    Ok(r.json())
}

/// `DistributionGroupHelper.GenerateGroupTypeText`
pub(super) fn group_type_text(host: &LiveHost, ty: &str) -> String {
    let k = match ty {
        "MailUniversalDistributionGroup" | "MailNonUniversalGroup" => "DistributionGroupText",
        "MailUniversalSecurityGroup" => "SecurityGroupText",
        "DynamicDistributionGroup" => "DynamicDistributionGroupText",
        _ => return String::new(),
    };
    ExprHost::string(host, k).unwrap_or_else(|| ty.to_owned())
}

/// `MemberOfGroups.RemoveObjects` (`Remove-DistributionGroupMember -Identity <group>`: the executing user leaves) and
/// `OwnedGroups.RemoveObjects` (`Remove-DistributionGroup -Identity <group>`), one cmdlet call per identity, the errors merged.
async fn remove_objects(host: &LiveHost, owned: bool, args: &super::Args) -> Result<String, Fault> {
    // `identities.FaultIfNullOrEmpty()`
    let ids = args.get("identities").and_then(|v| v.as_array()).filter(|a| !a.is_empty()).ok_or_else(|| fault_if_null("identities"))?;
    let (_, who) = executing_recipient(host).await;
    let mut r = Results::new("");
    r.type_name = "PowerShellResults:ECP".to_owned();
    r.output_kind = 2;
    for id in ids.iter().take(500) {
        let raw = id.get("RawIdentity").and_then(|v| v.as_str()).unwrap_or_default();
        let cmd = if owned { "Remove-DistributionGroup" } else { "Remove-DistributionGroupMember" };
        let mut params = vec![("Identity".to_owned(), Value::Str(raw.to_owned()))];
        if owned {
            params.push(("Confirm".to_owned(), Value::Bool(false)));
        }
        // the identity is a group the caller names: whether she may change it is the cmdlet's decision (scope `MyGAL`/`MyDistributionGroups`)
        let before = r.errors.len();
        r.run(host, cmd, params).await;
        for e in &mut r.errors[before..] {
            translate_self_member_error(e, &who);
        }
    }
    // a cmdlet is listed once
    r.cmdlets.dedup();
    Ok(r.json())
}

/// `PowerShellMessageTranslator`: `SelfMemberNotFoundException` -> `MemberNotFoundExceptionTranslation`; the error record keeps the help
/// URL code of the original exception and the target (the executing user).
pub(super) fn translate_self_member_error(e: &mut ErrRec, who: &str) {
    if e.message == "You have insufficient permissions. For assistance, contact your administrator." {
        e.help_url = Some("http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.ExE5C228&l=0".to_owned());
    } else if e.message.starts_with("You aren't a member of the group \"") {
        e.message = "You're not a member of one or more of the groups you selected.".to_owned();
        e.help_url = Some(format!("http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.{SELF_MEMBER_NOT_FOUND}&l=0"));
        e.target = Some(who.to_owned());
    } else if e.message.ends_with("is closed to membership departures.") {
        e.help_url = Some("http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.ExBB24B5&l=0".to_owned());
        if let Some(g) = e.message.strip_prefix("The group \"").and_then(|m| m.strip_suffix("\" is closed to membership departures.")) {
            e.target = Some(g.to_owned());
        }
    }
}
