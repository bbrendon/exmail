//! `/ecp/MyGroups/OwnedGroups.svc`: `GetObject`, `GetObjectForList`, `SetObject` (the edit dialog of an owned group).
//! `GetList` and `RemoveObjects` are in `groups`.
//!
//! Which groups a caller may change is the cmdlets' decision (scope
//! `MyDistributionGroups`: the caller is in `ManagedBy`), as in Exchange.
//! Not ported: `SendAsPermissionsCloud`, `Get-ADPermission` (the send-as list of an administrator).

use super::allgroups::{base_members, distribution_group};
use super::groups::{field, group_type_text};
use super::{Args, Results, bad_request, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;
use serde_json::Value as Json;

const GET_FOR_LIST_ROLE: &str = "Get-Recipient?Identity@R:MyGAL";
const GET_ROLE: &str = "Get-DistributionGroup?Identity@R:MyGAL+Get-Group?Identity@R:MyGAL";
/// Any of the three lets the caller use `SetObject`.
const SET_ROLES: [&str; 3] = [
    "Get-DistributionGroup?Identity@R:MyGAL+Get-Group?Identity@R:MyGAL+Set-Group?Identity@W:MyDistributionGroups",
    "Get-DistributionGroup?Identity@R:MyGAL+Get-Group?Identity@R:MyGAL+Update-DistributionGroupMember?Identity@W:MyDistributionGroups",
    "Get-DistributionGroup?Identity@R:MyGAL+Get-Group?Identity@R:MyGAL+Set-DistributionGroup?Identity@W:MyDistributionGroups",
];
/// The most identities one list of the request may name.
const MAX_IDENTITIES: usize = 10_000;

/// `Ok(None)`: not one of the three methods.
pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let Some(m) = ["GetObject", "GetObjectForList", "SetObject"].into_iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    let args = parse_args(m, body)?;
    let allowed = match m {
        "GetObject" => host.is_in_role(GET_ROLE),
        "GetObjectForList" => host.is_in_role(GET_FOR_LIST_ROLE),
        _ => SET_ROLES.iter().any(|r| host.is_in_role(r)),
    };
    if !allowed {
        return Err(super::access_denied());
    }
    match m {
        "GetObject" => {
            let raw = identity(&args)?;
            let mut r = Results::new("DistributionGroup");
            get_object(host, &mut r, &raw).await;
            Ok(Some(r.json()))
        }
        "GetObjectForList" => {
            let raw = identity(&args)?;
            let mut r = Results::new("DistributionGroupRow");
            get_for_list(host, &mut r, &raw).await;
            Ok(Some(r.json()))
        }
        _ => set_object(host, &args).await.map(Some),
    }
}

/// `identity.FaultIfNull`.
fn identity(args: &Args) -> Result<String, Fault> {
    args.get("identity")
        .and_then(|v| v.get("RawIdentity"))
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| fault_if_null("identity"))
}

/// `GetDistributionGroup<DistributionGroup>`.
async fn get_object(host: &LiveHost, r: &mut Results, raw: &str) {
    if let Some(g) = distribution_group(host, r, raw).await {
        r.output.push(("DistributionGroup:ECP".to_owned(), V::Id { raw: g.guid, display: g.display }, g.members));
    }
}

/// `GetObjectForList<DistributionGroupRow>("Get-Recipient")`.
async fn get_for_list(host: &LiveHost, r: &mut Results, raw: &str) {
    let Some(objs) = r.run(host, "Get-Recipient", vec![("Identity".to_owned(), Value::Str(raw.to_owned()))]).await else { return };
    for o in objs.iter().take(1) {
        let name = field(o, "DisplayName").to_text();
        let ty = field(o, "RecipientTypeDetails").to_text();
        let mut m = base_members(host, &name, &ty, &field(o, "PrimarySmtpAddress").to_text());
        m.push(("GroupType".to_owned(), V::Str(group_type_text(host, &ty))));
        r.output.push(("DistributionGroupRow:ECP".to_owned(), V::Id { raw: field(o, "Guid").to_text(), display: name }, m));
    }
}

/// The parameters of one of the three contracts `SetMyDistributionGroup` is made of.
#[derive(Default)]
struct Parameters {
    group: Vec<(String, Value)>,
    members: Option<Value>,
    distribution_group: Vec<(String, Value)>,
    send_as_added: Vec<String>,
    send_as_removed: Vec<String>,
    return_type: u64,
}

impl Parameters {
    fn set(&mut self, name: &str, v: Value) {
        self.distribution_group.retain(|(n, _)| n != name);
        self.distribution_group.push((name.to_owned(), v));
    }
}

/// `Identity[]` (`null` stays null; `ToIdParameters` drops null entries).
fn identities(v: &Json) -> Option<Option<Vec<String>>> {
    match v {
        Json::Null => Some(None),
        Json::Array(a) if a.len() <= MAX_IDENTITIES => {
            let mut out = Vec::new();
            for i in a.iter().filter(|i| !i.is_null()) {
                out.push(i.get("RawIdentity")?.as_str()?.to_owned());
            }
            Some(Some(out))
        }
        _ => None,
    }
}

/// The deserialized `SetMyDistributionGroup`; the member names are case sensitive (`DataContractJsonSerializer`).
fn parameters(props: &serde_json::Map<String, Json>) -> Option<Parameters> {
    let mut p = Parameters::default();
    let text = |v: &Json| match v {
        Json::Null => Some(Value::Null),
        Json::String(s) => Some(Value::Str(s.clone())),
        _ => None,
    };
    let list = |v: &Json| identities(v).map(|l| l.map_or(Value::Null, Value::List));
    for (name, v) in props {
        match name.as_str() {
            "Notes" => p.group.push((name.clone(), text(v)?)),
            "Members" => p.members = identities(v)?.map(Value::List),
            "DisplayName" | "Alias" | "SendModerationNotifications" | "MemberJoinRestriction" | "MemberDepartRestriction" | "MailTip" => p.set(name, text(v)?),
            "AcceptMessagesOnlyFromSendersOrMembers" | "ManagedBy" | "GrantSendOnBehalfTo" | "ModeratedBy" | "BypassModerationFromSendersOrMembers" => p.set(name, list(v)?),
            "ModerationEnabled" | "RequireSenderAuthenticationEnabled" | "HiddenFromAddressListsEnabled" => p.set(name, Value::Bool(v.as_bool()?)),
            // the same setter as `MemberJoinRestriction`: of the two, the one read later wins
            "IsSecurityGroupMemberJoinApprovalRequired" => p.set("MemberJoinRestriction", Value::Str(if v.as_bool()? { "ApprovalRequired" } else { "Closed" }.to_owned())),
            // only a multi tenant organization builds `PrimarySmtpAddress` from these
            "PrimaryEAAlias" | "DomainName" | "HiddenPrimarySmtpAddress" => {
                text(v)?;
            }
            "SendAsPermissionsEnterprise" if !v.is_null() => {
                let o = v.as_object()?;
                for (k, out) in [("Added", &mut p.send_as_added), ("Removed", &mut p.send_as_removed)] {
                    if let Some(l) = o.get(k) {
                        *out = identities(l)?.unwrap_or_default();
                    }
                }
            }
            "ReturnObjectType" => p.return_type = v.as_u64().filter(|n| *n <= 2)?,
            _ => {}
        }
    }
    Some(p)
}

/// `OwnedGroups.SetObject`, `DistributionGroupServiceBase.SetDistributionGroup`: each step ends the call when it fails.
async fn set_object(host: &LiveHost, args: &Args) -> Result<String, Fault> {
    let raw = identity(args)?;
    let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
    let mut p = props.as_object().and_then(parameters).ok_or_else(|| bad_request("SetObject", "A member of properties has the wrong type."))?;
    let display_set = matches!(p.distribution_group.iter().find(|(n, _)| n == "DisplayName"), Some((_, Value::Str(_))));
    if display_set && host.is_in_role("Set-DistributionGroup?IgnoreNamingPolicy") {
        p.set("IgnoreNamingPolicy", Value::Bool(true));
    }
    let id = || ("Identity".to_owned(), Value::Str(raw.clone()));
    let mut r = Results::new("DistributionGroupRow");
    if !p.group.is_empty() {
        let mut params = vec![id()];
        params.extend(p.group);
        r.run(host, "Set-Group", params).await;
        if !r.errors.is_empty() {
            return Ok(r.json());
        }
    }
    if let Some(members) = p.members {
        r.run(host, "Update-DistributionGroupMember", vec![id(), ("Members".to_owned(), members)]).await;
        if !r.errors.is_empty() {
            return Ok(r.json());
        }
    }
    if host.is_in_role("Enterprise") {
        for (cmdlet, trustees) in [("Add-ADPermission", &p.send_as_added), ("Remove-ADPermission", &p.send_as_removed)] {
            for user in trustees {
                let mut params = vec![id(), ("User".to_owned(), Value::Str(user.clone())), ("ExtendedRights".to_owned(), Value::List(vec!["send as".to_owned()]))];
                if cmdlet == "Add-ADPermission" {
                    params.push(("AccessRights".to_owned(), Value::List(vec!["ExtendedRight".to_owned()])));
                }
                r.run(host, cmdlet, params).await;
                if !r.errors.is_empty() {
                    return Ok(r.json());
                }
            }
        }
    }
    if !p.distribution_group.is_empty() {
        let mut params = vec![id()];
        params.extend(p.distribution_group);
        r.run(host, "Set-DistributionGroup", params).await;
        if !r.errors.is_empty() {
            return Ok(r.json());
        }
    }
    match p.return_type {
        // `Full`: the output of `GetObject`; `MergeErrors` brings its errors, warnings and cmdlet list
        0 => {
            let mut read = Results::new("DistributionGroup");
            get_object(host, &mut read, &raw).await;
            r.output = read.output;
            r.errors.extend(read.errors);
            r.cmdlets.extend(read.cmdlets);
            r.warnings.extend(read.warnings);
            r.informations.extend(read.informations);
        }
        1 => get_for_list(host, &mut r, &raw).await,
        _ => {}
    }
    Ok(r.json())
}

