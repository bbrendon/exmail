//! `/ecp/MyGroups/SearchAllGroups.svc`: the groups of the organization a user can look at and join (user options, "Groups" page).
//!
//! Not ported: `Get-ADPermission` for a caller with
//! `Enterprise+Get-ADPermission?Identity` (the page shows no send-as list).

use super::groups::{GROUP_TYPES, executing_recipient, field, group_type_text, search_filter, translate_self_member_error};
use super::{Results, Row, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::{ErrRec, Fault};
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/mygroups/searchallgroups.svc";
const GET_LIST_ROLE: &str = "Get-Recipient?ResultSize&Filter&RecipientTypeDetails&Properties@R:MyGAL";
const GET_OBJECT_ROLE: &str = "Get-DistributionGroup?Identity@R:MyGAL+Get-Group?Identity@R:MyGAL";
const JOIN_ROLE: &str = "Add-DistributionGroupMember?Identity@W:MyGAL|MyDistributionGroups";
const LEAVE_ROLE: &str = "Remove-DistributionGroupMember?Identity@W:MyGAL|MyDistributionGroups";
const ADD: &str = "Add-DistributionGroupMember";
const REMOVE: &str = "Remove-DistributionGroupMember";

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let Some((m, role)) = [("GetList", GET_LIST_ROLE), ("GetObject", GET_OBJECT_ROLE), ("JoinGroups", JOIN_ROLE), ("JoinGroup", JOIN_ROLE), ("LeaveGroup", LEAVE_ROLE)]
        .into_iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(method))
    else {
        return Ok(None);
    };
    let args = parse_args(m, body)?;
    if !host.is_in_role(role) {
        return Err(super::access_denied());
    }
    match m {
        "GetList" => get_list(host, &args).await,
        "GetObject" => get_object(host, &identity(args.get("identity"))?).await,
        "JoinGroups" => join_groups(host, &args).await,
        "JoinGroup" => join_or_leave(host, &identity(args.get("identity"))?, ADD).await,
        _ => join_or_leave(host, &identity(args.get("identity"))?, REMOVE).await,
    }
    .map(Some)
}

/// `Identity`: `RawIdentity` and the display name; `FaultIfNull`.
fn identity(v: Option<&serde_json::Value>) -> Result<(String, String), Fault> {
    let o = v.and_then(serde_json::Value::as_object).ok_or_else(|| fault_if_null("identity"))?;
    let get = |n: &str| o.get(n).and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
    let raw = get("RawIdentity");
    if raw.is_empty() {
        return Err(fault_if_null("identity"));
    }
    Ok((raw, get("DisplayName")))
}

async fn get_list(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let filter = args.get("filter").and_then(serde_json::Value::as_object);
    let text = filter.and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case("SearchText"))).and_then(|(_, v)| v.as_str()).unwrap_or("");
    let mut r = Results::new("GroupRecipientRow");
    let mut params = vec![("ResultSize".to_owned(), Value::Int(500))];
    if let Some(f) = search_filter(text) {
        params.push(("Filter".to_owned(), Value::Str(f)));
    }
    params.push(("RecipientTypeDetails".to_owned(), Value::List(GROUP_TYPES.iter().map(|s| (*s).to_owned()).collect())));
    let Some(objs) = r.run(host, "Get-Recipient", params).await else { return Ok(r.json()) };
    let sort = args.get("sort").and_then(serde_json::Value::as_object);
    let prop = sort.and_then(|s| s.get("PropertyName")).and_then(serde_json::Value::as_str).unwrap_or("DisplayName").to_owned();
    let desc = sort.and_then(|s| s.get("Direction")).and_then(serde_json::Value::as_i64) == Some(1);
    let mut rows: Vec<Row> = objs
        .iter()
        .map(|o| {
            let name = field(o, "DisplayName").to_text();
            let ty = field(o, "RecipientTypeDetails").to_text();
            let id = V::Id { raw: field(o, "Guid").to_text(), display: name.clone() };
            let mut m = base_members(host, &name, &ty, &field(o, "PrimarySmtpAddress").to_text());
            m.push(("DistinguishedName".to_owned(), V::Str(field(o, "DistinguishedName").to_text())));
            ("GroupRecipientRow:ECP".to_owned(), id, m)
        })
        .collect();
    rows.sort_by_key(|row| row.2.iter().find(|(k, _)| k.eq_ignore_ascii_case(&prop)).map(|(_, v)| v.to_text().to_lowercase()).unwrap_or_default());
    if desc {
        rows.reverse();
    }
    r.output = rows;
    Ok(r.json())
}

/// The members of `RecipientRow`.
pub(super) fn base_members(host: &LiveHost, name: &str, ty: &str, smtp: &str) -> Vec<(String, V)> {
    vec![
        ("DisplayName".to_owned(), V::Str(name.to_owned())),
        ("LocRecipientTypeDetails".to_owned(), V::Str(ExprHost::enum_text(host, ty))),
        ("PrimarySmtpAddress".to_owned(), V::Str(smtp.to_owned())),
        ("RecipientTypeDetails".to_owned(), V::Str(ty.to_owned())),
        ("SpriteId".to_owned(), V::Str("CommandSprite AA-CS".to_owned())),
    ]
}

/// The texts of a multi valued property.
fn texts(v: &V) -> Vec<String> {
    match v {
        V::List(l) => l.iter().map(V::to_text).filter(|t| !t.is_empty()).collect(),
        V::Null => Vec::new(),
        other => Some(other.to_text()).filter(|t| !t.is_empty()).into_iter().collect(),
    }
}

/// `OwaOptionStrings`.
fn option_text(host: &LiveHost, key: &str) -> V {
    V::Str(host.text_in("OwaOptionStrings", key).unwrap_or_default())
}

/// What `DistributionGroupServiceBase.GetDistributionGroup` reads: the members of the `DistributionGroup` contract.
pub(super) struct GroupData {
    pub guid: String,
    pub display: String,
    pub join: String,
    /// `WindowsGroup.Members`; `None` when `Get-Group` answered nothing.
    pub member_ids: Option<Vec<String>>,
    pub members: Vec<(String, V)>,
}

/// `DistributionGroupServiceBase.GetDistributionGroup<O>`: `Get-DistributionGroup`, `Get-Group`.
pub(super) async fn distribution_group(host: &LiveHost, r: &mut Results, raw: &str) -> Option<GroupData> {
    let id = || vec![("Identity".to_owned(), Value::Str(raw.to_owned()))];
    let group = r.run(host, "Get-DistributionGroup", id()).await.and_then(|o| o.into_iter().next())?;
    let windows = r.run(host, "Get-Group", id()).await.and_then(|o| o.into_iter().next());
    let s = |n: &str| field(&group, n).to_text();
    let text = |n: &str| V::Str(s(n));
    let flag = |n: &str| V::Bool(s(n).eq_ignore_ascii_case("true"));
    let display = s("DisplayName");
    let ty = s("RecipientTypeDetails");
    let smtp = s("PrimarySmtpAddress");
    let (local, domain) = smtp.rsplit_once('@').unwrap_or((smtp.as_str(), ""));
    let join = s("MemberJoinRestriction");
    let resolve = async |v: V| super::account::resolve(host, &texts(&v)).await;
    let mut m = base_members(host, &display, &ty, &smtp);
    let emails: Vec<V> = texts(&field(&group, "EmailAddresses"))
        .iter()
        .filter_map(|a| a.split_once(':').filter(|(p, _)| p.eq_ignore_ascii_case("smtp")).map(|(_, a)| a.to_owned()))
        .map(|a| V::Id { raw: a.clone(), display: a })
        .collect();
    // `Members` of the Windows group
    let member_ids = windows.as_ref().map(|w| texts(&field(w, "Members")));
    let managed_by = resolve(field(&group, "ManagedBy")).await;
    let members = match &member_ids {
        Some(ids) => V::List(super::account::resolve(host, ids).await),
        None => V::Null,
    };
    let list = async |n: &str| V::List(resolve(field(&group, n)).await);
    m.extend([
        ("GroupType".to_owned(), V::Str(group_type_text(host, &ty))),
        ("AcceptMessagesOnlyFromSendersOrMembers".to_owned(), list("AcceptMessagesOnlyFromSendersOrMembers").await),
        ("Alias".to_owned(), text("Alias")),
        ("BypassModerationFromSendersOrMembers".to_owned(), list("BypassModerationFromSendersOrMembers").await),
        ("Caption".to_owned(), V::Str(display.clone())),
        ("DomainName".to_owned(), V::Str(domain.to_owned())),
        ("EmailAddresses".to_owned(), V::List(emails)),
        ("GrantSendOnBehalfTo".to_owned(), list("GrantSendOnBehalfTo").await),
        ("HiddenFromAddressListsEnabled".to_owned(), flag("HiddenFromAddressListsEnabled")),
        ("HiddenPrimarySmtpAddress".to_owned(), V::Str(smtp.clone())),
        ("IsSecurityGroupMemberJoinApprovalRequired".to_owned(), V::Bool(join == "ApprovalRequired")),
        ("IsSecurityGroupType".to_owned(), V::Bool(s("GroupType").contains("SecurityEnabled"))),
        ("MailTip".to_owned(), text("MailTip")),
        ("ManagedBy".to_owned(), V::List(managed_by)),
        ("MemberDepartRestriction".to_owned(), text("MemberDepartRestriction")),
        ("MemberJoinRestriction".to_owned(), V::Str(join.clone())),
        ("Members".to_owned(), members),
        ("ModeratedBy".to_owned(), list("ModeratedBy").await),
        ("ModerationEnabled".to_owned(), flag("ModerationEnabled")),
        ("Name".to_owned(), text("Name")),
        ("Notes".to_owned(), windows.as_ref().map_or(V::Null, |w| V::Str(field(w, "Notes").to_text()))),
        ("OrganizationalUnit".to_owned(), text("OrganizationalUnit")),
        ("PrimaryEAAlias".to_owned(), V::Str(local.to_owned())),
        ("RequireSenderAuthenticationEnabled".to_owned(), V::Str(s("RequireSenderAuthenticationEnabled").to_lowercase())),
        ("SendAsPermissionsCloud".to_owned(), V::Null),
        ("SendAsPermissionsEnterprise".to_owned(), V::Null),
        ("SendModerationNotifications".to_owned(), text("SendModerationNotifications")),
    ]);
    let guid = s("Guid");
    Some(GroupData { guid, display, join, member_ids, members: m })
}

async fn get_object(host: &LiveHost, (raw, _): &(String, String)) -> Result<String, Fault> {
    let mut r = Results::new("ViewDistributionGroupData");
    let Some(g) = distribution_group(host, &mut r, raw).await else { return Ok(r.json()) };
    let (my_dn, _) = executing_recipient(host).await;
    let me = host.executing_guid().await.unwrap_or_default();
    // whether one of the members is the executing user
    let is_member = match &g.member_ids {
        Some(ids) => {
            let mut found = false;
            for i in ids.iter().take(super::account::MAX_RESOLVED) {
                found |= match host.resolve_recipient(i).await {
                    Some(o) => field(&o, "Guid").to_text().eq_ignore_ascii_case(&me) || (!my_dn.is_empty() && field(&o, "DistinguishedName").to_text().eq_ignore_ascii_case(&my_dn)),
                    None => false,
                };
            }
            Some(found)
        }
        None => None,
    };
    let GroupData { guid, display, join, member_ids, members: mut m } = g;
    let details = match join.as_str() {
        "Open" => "JoinRestrictionOpenDetails",
        "ApprovalRequired" => "JoinRestrictionApprovalRequiredDetails",
        _ => "JoinRestrictionClosedDetails",
    };
    let action = match is_member {
        Some(true) => "Depart",
        Some(false) => "Join",
        None => "OkButtonText",
    };
    let leaving = is_member == Some(true);
    m.extend([
        ("ActionShown".to_owned(), option_text(host, action)),
        ("CommitConfirmMessage".to_owned(), if leaving { option_text(host, "DepartGroupConfirmation") } else { V::Null }),
        ("CommitConfirmMessageTargetName".to_owned(), if leaving { V::Str(display.clone()) } else { V::Null }),
        ("CurrentUserIsMemberOfGroup".to_owned(), is_member.map_or(V::Null, V::Bool)),
        ("MemberJoinRestrictionDetails".to_owned(), option_text(host, details)),
        ("TotalMembers".to_owned(), V::Int(member_ids.as_ref().map_or(0, |i| i64::try_from(i.len()).unwrap_or(i64::MAX)))),
    ]);
    r.output = vec![("ViewDistributionGroupData:ECP".to_owned(), V::Id { raw: guid, display }, m)];
    Ok(r.json())
}

/// `SelfMemberAlreadyExistsException` -> `MemberAlreadyExistsExceptionTranslation` (the self-member texts keep their help URL).
fn translate(e: &mut ErrRec, who: &str) {
    if e.message.starts_with("You are already a member of the group \"") {
        e.message = "You are already a member of one or more of the groups you selected.".to_owned();
        e.help_url = Some("http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.ExBA234B&l=0".to_owned());
        e.target = Some(who.to_owned());
    } else {
        translate_self_member_error(e, who);
    }
}

async fn member_call(r: &mut Results, host: &LiveHost, cmdlet: &str, raw: &str, who: &str) -> bool {
    let before = r.errors.len();
    let warnings = r.warnings.len();
    r.run(host, cmdlet, vec![("Identity".to_owned(), Value::Str(raw.to_owned()))]).await;
    for e in &mut r.errors[before..] {
        translate(e, who);
    }
    r.errors.len() == before && r.warnings.len() == warnings
}

async fn join_or_leave(host: &LiveHost, (raw, _): &(String, String), cmdlet: &str) -> Result<String, Fault> {
    let (_, who) = executing_recipient(host).await;
    let mut r = Results::new("ViewDistributionGroupData");
    member_call(&mut r, host, cmdlet, raw, &who).await;
    Ok(r.json())
}

/// `JoinGroups`: one `Add-DistributionGroupMember` per group; the successes are summed up in one information text.
async fn join_groups(host: &LiveHost, args: &super::Args) -> Result<String, Fault> {
    let ids = args.get("identities").and_then(serde_json::Value::as_array).filter(|a| !a.is_empty()).ok_or_else(|| fault_if_null("identities"))?;
    let (_, who) = executing_recipient(host).await;
    let mut r = Results::new("");
    r.type_name = "PowerShellResults:ECP".to_owned();
    r.output_kind = 2;
    let (mut joined, mut first) = (0usize, String::new());
    for id in ids.iter().take(500) {
        let (raw, name) = identity(Some(id))?;
        if member_call(&mut r, host, ADD, &raw, &who).await {
            joined += 1;
            if joined == 1 {
                first = name;
            }
        }
    }
    if joined > 0 {
        let (key, arg) = match joined {
            1 => ("JoinDlSuccess", first),
            n if n == ids.len() => ("JoinDlsSuccess", n.to_string()),
            n => ("JoinOtherDlsSuccess", n.to_string()),
        };
        r.informations.push(host.text_in("OwaOptionStrings", key).unwrap_or_default().replace("{0}", &arg));
    }
    Ok(r.json())
}
