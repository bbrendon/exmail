//! `Get-ManagementRole`, the role group cmdlets (`Get/New/Set/Remove-RoleGroup`, `Add/Remove-RoleGroupMember`,
//! `Get-RoleGroupMember`) and `Get/Set-RoleAssignmentPolicy`.
//!
//! The trace is in analysis/99-rbac-trace.md.
//! The offline shell runs as the local operator: the "manager of the group" check (`ValidateExecutingUserHasGroupManagementRights`)
//! has no executing user and is skipped, as with `-BypassSecurityGroupManagerCheck`.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::guard;
use super::lookup::{self, Scope};
use super::rbac::{name_matches, not_found, time};
use super::{Ctx, Error, Out};
use crate::rbac::Delegation;
use crate::rbac_model::{
    self as m, AssignRec, AssigneeRef, GroupRec, MemberRef, PolicyRec, Rbac, RoleGroupView, State, role_by_name,
};
use crate::snapshot::{Snapshot, Target};

// The default view of the lab titles the `Roles` column "AssignedRoles"; the table writer has no column titles, so ours says `Roles`.
const ROLE_GROUP_TABLE: &[&str] = &["Name", "Roles", "RoleAssignments", "ManagedBy"];
const ROLE_TABLE: &[&str] = &["Name", "RoleType"];
const MEMBER_TABLE: &[&str] = &["Name", "RecipientType"];

fn role_not_found(n: &str) -> Error {
    Error::new(format!("The \"{n}\" management role can't be found. Check the role entry name, and try again."))
}

fn container(ctx: &Ctx<'_>) -> String {
    format!("{}/Microsoft Exchange Security Groups", ctx.env.default_domain())
}

fn group_identity(ctx: &Ctx<'_>, name: &str) -> String {
    format!("{}/{name}", container(ctx))
}

fn dn_of_group(ctx: &Ctx<'_>, name: &str) -> String {
    let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
    format!("CN={name},OU=Microsoft Exchange Security Groups,{}", dc.join(","))
}

fn member_name(snap: &Snapshot, m: MemberRef) -> Option<String> {
    match m {
        MemberRef::Account(a) => snap.account(a).map(|x| x.name().to_owned()),
        MemberRef::Group(g) => snap.group(g).map(|x| x.name.clone()),
    }
}

fn member_identity(ctx: &Ctx<'_>, snap: &Snapshot, m: MemberRef) -> Option<String> {
    member_name(snap, m).map(|n| ctx.env.identity(&n))
}

/// Resolves a `SecurityPrincipalIdParameter` to an account or a security group.
fn principal(ctx: &Ctx<'_>, snap: &Snapshot, ident: &str) -> Result<MemberRef, Error> {
    let found: Vec<MemberRef> = lookup::find_all(ctx, snap, ident, Scope::Principal)
        .into_iter()
        .filter_map(|t| match t {
            Target::Account(a) => Some(MemberRef::Account(a)),
            Target::Group(g) => Some(MemberRef::Group(g)),
            _ => None,
        })
        .collect();
    match found.as_slice() {
        [] => Err(Error::new(format!("Couldn't find object \"{ident}\". Please make sure that it was spelled correctly or specify a different object."))),
        [x] => Ok(*x),
        _ => Err(Error::new(format!("There are multiple recipients matching the identity \"{ident}\". Please specify a unique value."))),
    }
}

fn role_group_obj(ctx: &Ctx<'_>, snap: &Snapshot, rbac: &Rbac, g: &RoleGroupView) -> Obj {
    let assigned: Vec<m::Assignment> = rbac.assignments().into_iter().filter(|a| matches!(&a.assignee, AssigneeRef::RoleGroup(n) if n.eq_ignore_ascii_case(&g.name))).collect();
    let mut roles: Vec<String> = Vec::new();
    for a in &assigned {
        if !roles.iter().any(|r| r == a.role.name) {
            roles.push(a.role.name.to_owned());
        }
    }
    let managed: Vec<String> = if g.managed_by.is_empty() {
        vec![group_identity(ctx, "Organization Management")]
    } else {
        g.managed_by.iter().filter_map(|a| member_identity(ctx, snap, MemberRef::Account(*a))).collect()
    };
    let members: Vec<String> = g.members.iter().filter_map(|x| member_identity(ctx, snap, *x)).collect();
    let id = group_identity(ctx, &g.name);
    Obj::new()
        .with("ManagedBy", Cell::Multi(managed))
        .with("RoleAssignments", Cell::Multi(assigned.iter().map(|a| a.name.clone()).collect()))
        .with("Roles", Cell::Multi(roles.clone()))
        .with("DisplayName", Cell::opt(g.display_name.as_deref()))
        .with("ExternalDirectoryObjectId", Cell::Empty)
        .with("Members", Cell::Multi(members))
        .with("SamAccountName", Cell::text(&g.name))
        .with("Description", Cell::text(&g.description))
        .with("RoleGroupType", Cell::text("Standard"))
        .with("LinkedGroup", Cell::Empty)
        .with("Capabilities", Cell::Multi(Vec::new()))
        .with("LinkedPartnerGroupId", Cell::Empty)
        .with("LinkedPartnerOrganizationId", Cell::Empty)
        .with("Identity", Cell::text(&id))
        .with("IsValid", Cell::Bool(true))
        .with("ExchangeVersion", Cell::text("0.10 (14.0.100.0)"))
        .with("Name", Cell::text(&g.name))
        .with("DistinguishedName", Cell::text(dn_of_group(ctx, &g.name)))
        .with("Guid", Cell::text(&g.guid))
        .with("ObjectCategory", Cell::text(format!("{}/Configuration/Schema/Group", ctx.env.default_domain())))
        .with("ObjectClass", Cell::multi(["top", "group"]))
        .with("WhenChanged", time(g.changed))
        .with("WhenCreated", time(g.created))
        .with("OrganizationId", Cell::Empty)
        .with("Id", Cell::text(&id))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// The record of a role group, created from the table entry when it is changed for the first time.
fn rec_mut<'a>(st: &'a mut State, g: &RoleGroupView) -> &'a mut GroupRec {
    let now = chrono::Utc::now().timestamp();
    st.groups.entry(g.name.to_ascii_lowercase()).or_insert_with(|| GroupRec {
        name: g.name.clone(),
        guid: g.guid.clone(),
        description: None,
        display_name: None,
        managed_by: g.managed_by.clone(),
        om_manages: g.om_manages,
        members: g.members.clone(),
        created: now,
        changed: now,
    })
}

fn find_group(ctx: &Ctx<'_>, rbac: &Rbac, ident: &str) -> Result<RoleGroupView, Error> {
    rbac.role_group(ident).ok_or_else(|| not_found(ctx, ident.trim()))
}

// ---- Get-ManagementRole

fn role_obj(ctx: &Ctx<'_>, r: &'static m::RoleDef) -> Obj {
    let s = r.scopes();
    let entries: Vec<String> = r
        .entries
        .iter()
        .map(|e| {
            let mut t = format!("(Microsoft.Exchange.Management.PowerShell.E2010) {}", e.cmdlet);
            for p in e.params.split(',').filter(|p| !p.is_empty()) {
                t.push_str(&format!(" -{p}"));
            }
            t
        })
        .collect();
    let id = r.name.to_owned();
    Obj::new()
        .with("RoleEntries", Cell::Multi(entries))
        .with("RoleType", Cell::text(r.role_type))
        .with("ImplicitRecipientReadScope", Cell::text(s.recipient_read.name()))
        .with("ImplicitRecipientWriteScope", Cell::text(s.recipient_write.name()))
        .with("ImplicitConfigReadScope", Cell::text(s.config_read.name()))
        .with("ImplicitConfigWriteScope", Cell::text(s.config_write.name()))
        .with("IsRootRole", Cell::Bool(r.is_root()))
        .with("IsEndUserRole", Cell::Bool(r.is_end_user()))
        .with("MailboxPlanIndex", Cell::Empty)
        .with("Description", Cell::Empty)
        .with("Parent", Cell::opt(r.parent))
        .with("IsDeprecated", Cell::Bool(false))
        .with("Name", Cell::text(&id))
        .with("Identity", Cell::text(&id))
        .with("IsValid", Cell::Bool(true))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("ObjectState", Cell::text("Unchanged"))
}

pub(crate) async fn get_management_role(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let recurse = b.switch("Recurse");
    let children = b.switch("GetChildren");
    let mut base: Option<&'static m::RoleDef> = None;
    if recurse || children {
        let ident = b.str("Identity").unwrap_or_default();
        base = Some(role_by_name(ident).ok_or_else(|| role_not_found(ident))?);
    } else if let Some(i) = b.str("Identity").filter(|i| !i.contains(['*', '?']))
        && role_by_name(i).is_none()
    {
        return Err(not_found(ctx, i.trim()));
    }
    let role_type = match b.str("RoleType") {
        Some(t) => Some(m::ROLE_TYPE_NAMES.iter().find(|n| n.eq_ignore_ascii_case(t)).copied().ok_or_else(|| Error::new(format!("Cannot process argument transformation on parameter 'RoleType'. Cannot convert value \"{t}\" to type \"Microsoft.Exchange.Data.RoleType\"")))?),
        None => None,
    };
    let cmdlet = b.str("Cmdlet").map(|c| c.split(',').next().unwrap_or_default().to_owned());
    let params = b.list("CmdletParameters");
    let mut out = Vec::new();
    for r in m::ROLES.iter() {
        if let Some(base) = base {
            let is_child = r.parent == Some(base.name);
            if !(is_child || (recurse && r.name == base.name)) {
                continue;
            }
        } else if let Some(i) = b.str("Identity")
            && !name_matches(i.trim(), r.name)
        {
            continue;
        }
        if role_type.is_some_and(|t| r.role_type != t) {
            continue;
        }
        // One entry must match the name and every parameter pattern.
        if cmdlet.is_some() || !params.is_empty() {
            let ok = r.entries.iter().any(|e| {
                cmdlet.as_deref().is_none_or(|c| name_matches(c, e.cmdlet))
                    && params.iter().all(|p| e.params.split(',').any(|x| name_matches(p, x)))
            });
            if !ok {
                continue;
            }
        }
        out.push(role_obj(ctx, r));
    }
    Ok(Out::table(out, ROLE_TABLE))
}

// ---- role groups

pub(crate) async fn get_role_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity");
    if let Some(i) = ident.filter(|i| !i.contains(['*', '?']))
        && rbac.role_group(i).is_none()
    {
        return Err(not_found(ctx, i.trim()));
    }
    let mut out: Vec<Obj> = rbac
        .role_groups()
        .iter()
        .filter(|g| ident.is_none_or(|i| name_matches(i.trim(), &g.name)))
        .map(|g| role_group_obj(ctx, &snap, &rbac, g))
        .collect();
    out.sort_by_key(|o| o.get("Name").map(Cell::render).unwrap_or_default().to_lowercase());
    if let Some(n) = b.int("ResultSize") {
        out.truncate(n.max(0) as usize);
    }
    Ok(Out::table(out, ROLE_GROUP_TABLE))
}

fn check_group_name(ctx: &Ctx<'_>, snap: &Snapshot, rbac: &Rbac, name: &str) -> Result<(), Error> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > m::MAX_NAME || n != name {
        return Err(Error::new(format!("The name \"{name}\" isn't valid. The name must contain 1 to {} characters, with no leading or trailing spaces.", m::MAX_NAME)));
    }
    let taken = rbac.role_group(n).is_some() || snap.group_by_name(n).is_some() || snap.accounts().any(|a| a.name().eq_ignore_ascii_case(n));
    if taken {
        return Err(Error::new(format!("Active Directory operation failed on {}. The object '{}' already exists.", ctx.env.hostname, dn_of_group(ctx, n))));
    }
    Ok(())
}

pub(crate) async fn new_role_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    if b.has("CustomRecipientWriteScope") && b.has("RecipientOrganizationalUnitScope") {
        return Err(Error::new("The arguments 'CustomRecipientWriteScope' and 'RecipientOrganizationalUnitScope' are mutually exclusive. Use one or the other."));
    }
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    check_group_name(ctx, &snap, &rbac, &name)?;
    if rbac.role_groups().len() >= m::MAX_GROUPS {
        return Err(Error::new("The maximum number of management role groups already exists."));
    }
    let mut managed_by = Vec::new();
    for i in b.list("ManagedBy") {
        match principal(ctx, &snap, &i)? {
            MemberRef::Account(a) => {
                if managed_by.contains(&a) {
                    return Err(Error::new(format!("Group \"{name}\" is already managed by recipient \"{i}\".")));
                }
                managed_by.push(a);
            }
            MemberRef::Group(_) => {
                return Err(Error::new(format!("The group \"{name}\" can't be managed by recipient \"{i}\". The owner of the group should have the following recipient type details: UserMailbox,LegacyMailbox,SharedMailbox,TeamMailbox,MailUser,LinkedMailbox,User,UniversalSecurityGroup,RoleGroup,MailUniversalSecurityGroup,LinkedUser")));
            }
        }
    }
    // Without -ManagedBy the owners are Organization Management and the executing user.
    let om_manages = !b.has("ManagedBy");
    if om_manages && let Some(c) = ctx.caller {
        managed_by.push(c.account);
    }
    let mut members: Vec<MemberRef> = Vec::new();
    for i in b.list("Members") {
        let mr = principal(ctx, &snap, &i)?;
        if members.contains(&mr) {
            return Err(Error::new(format!("The recipient \"{i}\" is already a member of the group \"{name}\".")));
        }
        members.push(mr);
    }
    let mut roles: Vec<&'static m::RoleDef> = Vec::new();
    for r in b.list("Roles") {
        roles.push(role_by_name(&r).ok_or_else(|| role_not_found(r.trim()))?);
    }
    let scopes = crate::rbac::load_scopes(ctx.store).await?;
    let custom = match b.str("CustomRecipientWriteScope") {
        Some(n) => {
            let s = scopes.iter().find(|s| s.name.eq_ignore_ascii_case(n.trim())).ok_or_else(|| Error::new(format!("The {n} management scope wasn't found. Make sure you typed it correctly.")))?;
            if s.exclusive {
                return Err(Error::new(format!("The management scope object {} is an exclusive scope, and it can't be specified as parameter CustomRecipientWriteScope.", s.name)));
            }
            Some(s.name.clone())
        }
        None => None,
    };
    for r in &roles {
        let implicit = r.scopes();
        let w = guard::Wanted {
            role: r,
            recipient_write: if custom.is_some() { m::ScopeType::CustomRecipientScope } else { implicit.recipient_write },
            config_write: implicit.config_write,
            custom: custom.as_deref(),
            delegation: Delegation::Regular,
        };
        guard::require_delegation(ctx, &rbac, &snap, &w, &format!("{}-{name}", r.name))?;
    }
    let mut st = rbac.state.clone();
    let now = chrono::Utc::now().timestamp();
    let guid = uuid::Uuid::new_v4().to_string();
    st.groups.insert(
        name.to_ascii_lowercase(),
        GroupRec {
            name: name.clone(),
            guid,
            description: b.str("Description").map(str::to_owned),
            display_name: b.str("DisplayName").map(str::to_owned),
            managed_by,
            om_manages,
            members,
            created: now,
            changed: now,
        },
    );
    // One assignment per role, `<Role>-<Group>`, Regular, the implicit scopes of the role.
    let mut check = Rbac { state: st.clone(), legacy: rbac.legacy.clone() };
    for r in &roles {
        let n = crate::rbac::unique_assignment_name(r.name, &name, Delegation::Regular, &|x| check.assignment_name_taken(x));
        let rec = AssignRec {
            name: n,
            role: r.name.to_owned(),
            assignee: AssigneeRef::RoleGroup(name.clone()),
            delegation: Delegation::Regular,
            enabled: true,
            recipient_write: custom.as_ref().map(|_| m::ScopeType::CustomRecipientScope),
            custom_scope: custom.clone(),
            guid: uuid::Uuid::new_v4().to_string(),
            created: now,
            changed: now,
        };
        check.state.assignments.push(rec.clone());
        st.assignments.push(rec);
    }
    if st.assignments.len() > m::MAX_ASSIGNMENTS {
        return Err(Error::new("The maximum number of management role assignments already exists."));
    }
    m::save_state(ctx.store, &st).await?;
    let rbac = Rbac { state: st, legacy: rbac.legacy };
    let view = rbac.role_group(&name).ok_or_else(|| not_found(ctx, &name))?;
    Ok(Out::table(vec![role_group_obj(ctx, &snap, &rbac, &view)], ROLE_GROUP_TABLE))
}

pub(crate) async fn set_role_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let g = find_group(ctx, &rbac, b.str("Identity").unwrap_or_default())?;
    guard::require_manager(ctx, &rbac, &snap, &g, b.switch("BypassSecurityGroupManagerCheck"))?;
    let mut st = rbac.state.clone();
    if b.has("ManagedBy") {
        let mut v = Vec::new();
        for i in b.list("ManagedBy") {
            match principal(ctx, &snap, &i)? {
                MemberRef::Account(a) if !v.contains(&a) => v.push(a),
                MemberRef::Account(_) => return Err(Error::new(format!("Group \"{}\" is already managed by recipient \"{i}\".", g.name))),
                MemberRef::Group(_) => return Err(Error::new(format!("The group \"{}\" can't be managed by recipient \"{i}\". The owner of the group should have the following recipient type details: UserMailbox,LegacyMailbox,SharedMailbox,TeamMailbox,MailUser,LinkedMailbox,User,UniversalSecurityGroup,RoleGroup,MailUniversalSecurityGroup,LinkedUser", g.name))),
            }
        }
        let r = rec_mut(&mut st, &g);
        r.managed_by = v;
        r.om_manages = false;
    }
    if let Some(d) = b.str("DisplayName") {
        if d.is_empty() || d.chars().count() > 256 || d.trim() != d {
            return Err(Error::new("The DisplayName property can't be empty, longer than 256 characters, or start or end with a space."));
        }
        rec_mut(&mut st, &g).display_name = Some(d.to_owned());
    }
    if b.has("Description") {
        let d = b.str("Description").unwrap_or_default();
        if d.chars().count() > 1024 {
            return Err(Error::new("The Description property can't be longer than 1024 characters."));
        }
        rec_mut(&mut st, &g).description = Some(d.to_owned());
    }
    if let Some(r) = st.groups.get_mut(&g.name.to_ascii_lowercase()) {
        r.changed = chrono::Utc::now().timestamp();
    }
    m::save_state(ctx.store, &st).await?;
    let rbac = Rbac { state: st, legacy: rbac.legacy };
    let view = find_group(ctx, &rbac, &g.name)?;
    Ok(Out::table(vec![role_group_obj(ctx, &snap, &rbac, &view)], ROLE_GROUP_TABLE))
}

pub(crate) async fn remove_role_group(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let g = find_group(ctx, &rbac, b.str("Identity").unwrap_or_default())?;
    guard::require_manager(ctx, &rbac, &snap, &g, b.switch("BypassSecurityGroupManagerCheck"))?;
    if g.built_in {
        return Err(Error::new(format!("The management role group \"{}\" can't be deleted because it's a built-in role group.", g.name)));
    }
    let mut st = rbac.state.clone();
    st.assignments.retain(|a| !matches!(&a.assignee, AssigneeRef::RoleGroup(n) if n.eq_ignore_ascii_case(&g.name)));
    st.groups.remove(&g.name.to_ascii_lowercase());
    m::save_state(ctx.store, &st).await?;
    Ok(Out::none())
}

pub(crate) async fn add_role_group_member(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let g = find_group(ctx, &rbac, b.str("Identity").unwrap_or_default())?;
    // The manager check comes before the member is looked at.
    guard::require_manager(ctx, &rbac, &snap, &g, b.switch("BypassSecurityGroupManagerCheck"))?;
    let ident = b.str("Member").unwrap_or_default();
    let mr = principal(ctx, &snap, ident)?;
    if g.members.contains(&mr) {
        return Err(Error::new(format!("The recipient \"{ident}\" is already a member of the group \"{}\".", group_identity(ctx, &g.name))));
    }
    if g.members.len() >= m::MAX_MEMBERS {
        return Err(Error::new("The role group has the maximum number of members."));
    }
    let mut st = rbac.state.clone();
    let r = rec_mut(&mut st, &g);
    r.members.push(mr);
    r.changed = chrono::Utc::now().timestamp();
    m::save_state(ctx.store, &st).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_role_group_member(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let g = find_group(ctx, &rbac, b.str("Identity").unwrap_or_default())?;
    guard::require_manager(ctx, &rbac, &snap, &g, b.switch("BypassSecurityGroupManagerCheck"))?;
    let ident = b.str("Member").unwrap_or_default();
    let mr = principal(ctx, &snap, ident)?;
    if !g.members.contains(&mr) {
        return Err(Error::new(format!("The recipient \"{ident}\" isn't a member of the group \"{}\".", group_identity(ctx, &g.name))));
    }
    if g.members.len() == 1 && g.name.eq_ignore_ascii_case("Organization Management") {
        return Err(Error::new(format!(
            "The member \"{ident}\" can't be removed from the \"{0}\" management role group. The \"{0}\" role group can't be empty, because it holds important Exchange permissions.",
            g.name
        )));
    }
    let mut st = rbac.state.clone();
    let r = rec_mut(&mut st, &g);
    r.members.retain(|x| *x != mr);
    r.changed = chrono::Utc::now().timestamp();
    m::save_state(ctx.store, &st).await?;
    Ok(Out::none())
}

pub(crate) async fn get_role_group_member(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let g = find_group(ctx, &rbac, b.str("Identity").unwrap_or_default())?;
    // The members, nested groups expanded (a deep search of memberOf).
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let mut stack: Vec<MemberRef> = g.members.iter().rev().copied().collect();
    while let Some(x) = stack.pop() {
        match x {
            MemberRef::Account(a) => {
                if seen.insert((0, a))
                    && let Some(acc) = snap.account(a)
                {
                    out.push(Obj::new().with("Name", Cell::text(acc.name())).with("RecipientType", Cell::text("UserMailbox")).with("Identity", Cell::text(ctx.env.identity(acc.name()))));
                }
            }
            MemberRef::Group(gid) => {
                if seen.insert((1, gid))
                    && let Some(gr) = snap.group(gid)
                {
                    out.push(Obj::new().with("Name", Cell::text(&gr.name)).with("RecipientType", Cell::text(if gr.security { "MailUniversalSecurityGroup" } else { "MailUniversalDistributionGroup" })).with("Identity", Cell::text(ctx.env.identity(&gr.name))));
                    for mm in snap.direct_members(gid).iter().rev() {
                        if let Some(r) = MemberRef::of(*mm) {
                            stack.push(r);
                        }
                    }
                }
            }
        }
    }
    if let Some(n) = b.int("ResultSize") {
        out.truncate(n.max(0) as usize);
    }
    Ok(Out::table(out, MEMBER_TABLE))
}

// ---- role assignment policies

fn policy_obj(ctx: &Ctx<'_>, rbac: &Rbac, p: &m::PolicyView) -> Obj {
    let assigned: Vec<m::Assignment> = rbac.assignments().into_iter().filter(|a| matches!(&a.assignee, AssigneeRef::Policy(n) if n.eq_ignore_ascii_case(&p.name))).collect();
    let mut roles: Vec<String> = Vec::new();
    for a in &assigned {
        if !roles.iter().any(|r| r == a.role.name) {
            roles.push(a.role.name.to_owned());
        }
    }
    Obj::new()
        .with("IsDefault", Cell::Bool(p.is_default))
        .with("Description", Cell::text(&p.description))
        .with("RoleAssignments", Cell::Multi(assigned.iter().map(|a| a.name.clone()).collect()))
        .with("AssignedRoles", Cell::Multi(roles))
        .with("Name", Cell::text(&p.name))
        .with("Identity", Cell::text(&p.name))
        .with("Guid", Cell::text(&p.guid))
        .with("IsValid", Cell::Bool(true))
        .with("WhenChanged", time(p.changed))
        .with("WhenCreated", time(p.created))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("ObjectState", Cell::text("Unchanged"))
}

pub(crate) async fn get_role_assignment_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let ident = b.str("Identity");
    if let Some(i) = ident.filter(|i| !i.contains(['*', '?']))
        && !rbac.policies().iter().any(|p| p.name.eq_ignore_ascii_case(i.trim()))
    {
        return Err(not_found(ctx, i.trim()));
    }
    let out = rbac.policies().iter().filter(|p| ident.is_none_or(|i| name_matches(i.trim(), &p.name))).map(|p| policy_obj(ctx, &rbac, p)).collect();
    Ok(Out::list(out))
}

pub(crate) async fn set_role_assignment_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let ident = b.str("Identity").unwrap_or_default();
    let p = rbac.policies().into_iter().find(|p| p.name.eq_ignore_ascii_case(ident.trim())).ok_or_else(|| not_found(ctx, ident.trim()))?;
    if b.bool("IsDefault") == Some(false) && p.is_default {
        return Err(Error::new("You can't set the 'IsDefault' parameter to $False. You need to set another 'RoleAssignmentPolicy' as the default if you no longer want this policy to be the default policy."));
    }
    let mut st = rbac.state.clone();
    let now = chrono::Utc::now().timestamp();
    let entry = |st: &mut State, v: &m::PolicyView| {
        st.policies
            .entry(v.name.to_ascii_lowercase())
            .or_insert_with(|| PolicyRec { name: v.name.clone(), guid: v.guid.clone(), description: None, is_default: None, created: v.created, changed: v.changed });
    };
    entry(&mut st, &p);
    if b.has("Description") {
        let d = b.str("Description").unwrap_or_default();
        if d.chars().count() > 1024 {
            return Err(Error::new("The Description property can't be longer than 1024 characters."));
        }
        if let Some(r) = st.policies.get_mut(&p.name.to_ascii_lowercase()) {
            r.description = Some(d.to_owned());
        }
    }
    if b.bool("IsDefault") == Some(true) {
        for r in st.policies.values_mut() {
            r.is_default = Some(r.name.eq_ignore_ascii_case(&p.name));
        }
        for v in rbac.policies() {
            entry(&mut st, &v);
        }
        for r in st.policies.values_mut() {
            r.is_default = Some(r.name.eq_ignore_ascii_case(&p.name));
        }
    }
    if let Some(r) = st.policies.get_mut(&p.name.to_ascii_lowercase()) {
        r.changed = now;
    }
    m::save_state(ctx.store, &st).await?;
    Ok(Out::none())
}

/// `Update-RoleGroupMember -Members <list>`: the member list becomes exactly the list.
pub(crate) async fn update_role_group_member(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let g = find_group(ctx, &rbac, b.str("Identity").unwrap_or_default())?;
    guard::require_manager(ctx, &rbac, &snap, &g, b.switch("BypassSecurityGroupManagerCheck"))?;
    if !b.has("Members") {
        return Ok(Out::none());
    }
    let mut members: Vec<MemberRef> = Vec::new();
    for i in b.list("Members") {
        let mr = principal(ctx, &snap, &i)?;
        if !members.contains(&mr) {
            members.push(mr);
        }
    }
    if members.len() > m::MAX_MEMBERS {
        return Err(Error::new("The role group has the maximum number of members."));
    }
    if members.is_empty() && g.name.eq_ignore_ascii_case("Organization Management") && !g.members.is_empty() {
        let removed: Vec<String> = g.members.iter().filter_map(|x| member_name(&snap, *x)).collect();
        return Err(Error::new(format!(
            "The member \"{1}\" can't be removed from the \"{0}\" management role group. The \"{0}\" role group can't be empty, because it holds important Exchange permissions.",
            g.name,
            removed.join(", ")
        )));
    }
    let mut st = rbac.state.clone();
    let r = rec_mut(&mut st, &g);
    r.members = members;
    r.changed = chrono::Utc::now().timestamp();
    // `-Members` gives the whole list.
    let key = g.name.to_ascii_lowercase().replace('~', "~0").replace('/', "~1");
    st.replaced(&format!("/groups/{key}/members"));
    m::save_state(ctx.store, &st).await?;
    Ok(Out::none())
}

/// `New-RoleAssignmentPolicy`: the policy and one Regular assignment per role.
pub(crate) async fn new_role_assignment_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    let rbac = Rbac::load(ctx.store).await?;
    let snap = ctx.snapshot().await?;
    let n = name.trim();
    if n.is_empty() || n.chars().count() > m::MAX_NAME || n != name {
        return Err(Error::new(format!("The name \"{name}\" isn't valid. The name must contain 1 to {} characters, with no leading or trailing spaces.", m::MAX_NAME)));
    }
    if rbac.policies().iter().any(|p| p.name.eq_ignore_ascii_case(n)) {
        let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
        return Err(Error::new(format!("Active Directory operation failed on {}. The object 'CN={n},CN=Policies,CN=RBAC,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}' already exists.", ctx.env.hostname, dc.join(","))));
    }
    let description = b.str("Description").map(str::to_owned);
    if description.as_ref().is_some_and(|d| d.chars().count() > 1024) {
        return Err(Error::new("The Description property can't be longer than 1024 characters."));
    }
    let mut roles: Vec<&'static m::RoleDef> = Vec::new();
    for r in b.list("Roles") {
        let def = role_by_name(&r).ok_or_else(|| role_not_found(r.trim()))?;
        if !roles.iter().any(|x| x.name == def.name) {
            roles.push(def);
        }
    }
    if roles.is_empty() && b.has("Roles") {
        return Err(Error::new("Cannot validate argument on parameter 'Roles'. The argument is null or empty. Provide an argument that is not null or empty, and then try the command again."));
    }
    for def in &roles {
        if !def.is_end_user() {
            return Err(Error::new(format!(
                "The management role \"{}\" can't be assigned to the role assignment policy because it isn't an end-user role. Only end-user roles can be assigned to assignment policies. To find out which management roles are end-user roles, use the Get-ManagementRole cmdlet and check the IsEndUserRole property of returned roles.",
                def.name
            )));
        }
    }
    for def in &roles {
        let implicit = def.scopes();
        let w = guard::Wanted { role: def, recipient_write: implicit.recipient_write, config_write: implicit.config_write, custom: None, delegation: Delegation::Regular };
        guard::require_delegation(ctx, &rbac, &snap, &w, &format!("{}-{n}", def.name))?;
    }
    if rbac.state.policies.len() + 1 >= m::MAX_GROUPS {
        return Err(Error::new("The maximum number of role assignment policies already exists."));
    }
    let mut st = rbac.state.clone();
    let now = chrono::Utc::now().timestamp();
    let make_default = b.switch("IsDefault");
    if make_default {
        for v in rbac.policies() {
            st.policies.entry(v.name.to_ascii_lowercase()).or_insert_with(|| PolicyRec { name: v.name.clone(), guid: v.guid.clone(), description: None, is_default: None, created: v.created, changed: v.changed });
        }
        for r in st.policies.values_mut() {
            r.is_default = Some(false);
        }
    }
    st.policies.insert(n.to_ascii_lowercase(), PolicyRec { name: n.to_owned(), guid: uuid::Uuid::new_v4().to_string(), description, is_default: Some(make_default), created: now, changed: now });
    let mut check = Rbac { state: st.clone(), legacy: rbac.legacy.clone() };
    // `PrepareRolesAndRoleAssignments`: the roles are looked at only when `-Roles` is given (lab: none, no warning).
    if b.has("Roles") && !roles.iter().any(|r| r.role_type == "MyBaseOptions") {
        ctx.warn("You haven't assigned a management role of type 'MyBaseOptions' to this management role assignment policy. This will prevent users who are assigned this policy from using the Exchange Administration Center and Outlook Web Access options.");
    }
    for r in &roles {
        let an = crate::rbac::unique_assignment_name(r.name, n, Delegation::Regular, &|x| check.assignment_name_taken(x));
        let rec = AssignRec {
            name: an,
            role: r.name.to_owned(),
            assignee: AssigneeRef::Policy(n.to_owned()),
            delegation: Delegation::Regular,
            enabled: true,
            recipient_write: None,
            custom_scope: None,
            guid: uuid::Uuid::new_v4().to_string(),
            created: now,
            changed: now,
        };
        check.state.assignments.push(rec.clone());
        st.assignments.push(rec);
    }
    if st.assignments.len() > m::MAX_ASSIGNMENTS {
        return Err(Error::new("The maximum number of management role assignments already exists."));
    }
    m::save_state(ctx.store, &st).await?;
    let rbac = Rbac { state: st, legacy: rbac.legacy };
    let v = rbac.policies().into_iter().find(|p| p.name.eq_ignore_ascii_case(n)).ok_or_else(|| not_found(ctx, n))?;
    Ok(Out::list(vec![policy_obj(ctx, &rbac, &v)]))
}

/// `Remove-RoleAssignmentPolicy`.
pub(crate) async fn remove_role_assignment_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = Rbac::load(ctx.store).await?;
    let ident = b.str("Identity").unwrap_or_default().trim().to_owned();
    let p = rbac.policies().into_iter().find(|p| p.name.eq_ignore_ascii_case(&ident)).ok_or_else(|| not_found(ctx, &ident))?;
    if p.is_default {
        return Err(Error::new(format!("The default role assignment policy, {}, can't be removed. You need to set another policy as the default to be able to remove this policy.", p.name)));
    }
    if rbac.assignments().iter().any(|a| matches!(&a.assignee, AssigneeRef::Policy(n) if n.eq_ignore_ascii_case(&p.name))) {
        return Err(Error::new(format!(
            "Couldn't remove the role assignment policy with the identity \"{}\". There is at least one role assignment for this assignment policy. You need to remove all the role assignments for this assignment policy before you remove it.",
            p.name
        )));
    }
    if rbac.state.user_policy.values().any(|n| n.eq_ignore_ascii_case(&p.name)) {
        return Err(Error::new(format!("Couldn't delete mailbox policy {} because it is associated with users.", p.name)));
    }
    let mut st = rbac.state.clone();
    st.policies.remove(&p.name.to_ascii_lowercase());
    m::save_state(ctx.store, &st).await?;
    Ok(Out::none())
}
