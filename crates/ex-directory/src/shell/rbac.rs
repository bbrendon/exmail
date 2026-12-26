//! `New-ManagementRoleAssignment`, `Get-ManagementRoleAssignment`, `Remove-ManagementRoleAssignment` and
//! `New-ManagementScope`, `Get-ManagementScope`, `Remove-ManagementScope`.
//!
//! Only the
//! `ApplicationImpersonation` role exists; see [`crate::rbac`].

use super::args::Bound;
use super::common::parse_filter;
use super::fmt::{Cell, Obj};
use super::guard;
use super::lookup::{self, Scope};
use super::{Ctx, Error, Out};
use crate::rbac_model::{self as m, AssigneeRef};
use crate::rbac::{self, Assignee, Delegation, ManagementScope, RoleAssignment, WriteScope};
use crate::snapshot::{Snapshot, Target};

const ASSIGNMENT_TABLE: &[&str] = &["Name", "Role", "RoleAssigneeName", "RoleAssigneeType", "AssignmentMethod", "EffectiveUserName"];
const SCOPE_TABLE: &[&str] = &["Name", "ScopeRestrictionType", "Exclusive", "RecipientRoot", "RecipientFilter"];

/// `ADIdParameter` on the object name: `*` and `?` wildcards, case-insensitive.
pub(super) fn name_matches(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            Some('?') => !n.is_empty() && go(&p[1..], &n[1..]),
            Some(c) => n.first().is_some_and(|x| x.eq_ignore_ascii_case(c)) && go(&p[1..], &n[1..]),
        }
    }
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    go(&p, &n)
}

pub(super) fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.", ctx.env.hostname))
}

fn exists(ctx: &Ctx<'_>, name: &str) -> Error {
    Error::new(format!("Active Directory operation failed on {}. The object '{name}' already exists.", ctx.env.hostname))
}

pub(super) fn time(secs: i64) -> Cell {
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(t) => Cell::text(t.format("%-m/%-d/%Y %-I:%M:%S %p").to_string()),
        None => Cell::Empty,
    }
}

fn exclusive_params(a: &str, b: &str) -> Error {
    Error::new(format!("The arguments '{a}' and '{b}' are mutually exclusive. Use one or the other."))
}

/// The name of the assignee and its `RoleAssigneeType`, or `None` when it no longer exists.
fn assignee_view(snap: &Snapshot, a: Assignee) -> Option<(String, &'static str)> {
    match a {
        Assignee::User(id) => snap.account(id).map(|x| (x.name().to_owned(), "User")),
        Assignee::Group(id) => snap.group(id).map(|g| (g.name.clone(), "SecurityGroup")),
    }
}

fn assignment_obj(ctx: &Ctx<'_>, snap: &Snapshot, a: &RoleAssignment) -> Obj {
    let (name, ty) = assignee_view(snap, a.assignee).unwrap_or_else(|| (String::new(), "User"));
    let custom = a.custom_scope.as_deref().filter(|_| matches!(a.scope, WriteScope::CustomRecipientScope));
    let exclusive = a.custom_scope.as_deref().filter(|_| matches!(a.scope, WriteScope::ExclusiveRecipientScope));
    Obj::new()
        .with("Name", Cell::text(&a.name))
        .with("Role", Cell::text(&a.role))
        .with("RoleAssignee", Cell::text(&name))
        .with("RoleAssigneeName", Cell::text(&name))
        .with("RoleAssigneeType", Cell::text(ty))
        .with("AssignmentMethod", Cell::text("Direct"))
        .with("EffectiveUserName", Cell::text(&name))
        .with("IsValid", Cell::Bool(true))
        .with("Enabled", Cell::Bool(a.enabled))
        .with("RoleAssignmentDelegationType", Cell::text(format!("{:?}", a.delegation)))
        .with("RecipientReadScope", Cell::text("Organization"))
        .with("ConfigReadScope", Cell::text("None"))
        .with("RecipientWriteScope", Cell::text(a.scope.name()))
        .with("ConfigWriteScope", Cell::text("None"))
        .with("CustomRecipientWriteScope", Cell::opt(custom.or(exclusive)))
        .with("CustomConfigWriteScope", Cell::Empty)
        .with("Guid", Cell::text(&a.guid))
        .with("Identity", Cell::text(&a.name))
        .with("WhenCreated", time(a.created))
        .with("WhenChanged", time(a.changed))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("ObjectState", Cell::text("Unchanged"))
}

fn scope_obj(ctx: &Ctx<'_>, s: &ManagementScope) -> Obj {
    Obj::new()
        .with("Name", Cell::text(&s.name))
        .with("ScopeRestrictionType", Cell::text("RecipientScope"))
        .with("Exclusive", Cell::Bool(s.exclusive))
        .with("RecipientRoot", Cell::opt(s.root.as_deref()))
        .with("RecipientFilter", Cell::text(&s.filter))
        .with("ServerFilter", Cell::Empty)
        .with("DatabaseFilter", Cell::Empty)
        .with("Identity", Cell::text(&s.name))
        .with("Guid", Cell::text(&s.guid))
        .with("WhenCreated", time(s.created))
        .with("WhenChanged", time(s.changed))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("IsValid", Cell::Bool(true))
        .with("ObjectState", Cell::text("Unchanged"))
}

fn find_scope<'a>(all: &'a [ManagementScope], name: &str) -> Option<&'a ManagementScope> {
    all.iter().find(|s| s.name.eq_ignore_ascii_case(name.trim()))
}

/// `-CustomRecipientWriteScope` / `-ExclusiveRecipientWriteScope`: the scope must exist and be of the right kind.
fn scope_param(all: &[ManagementScope], param: &str, name: &str, want_exclusive: bool) -> Result<String, Error> {
    let s = find_scope(all, name).ok_or_else(|| Error::new(format!("The {name} management scope wasn't found. Make sure you typed it correctly.")))?;
    match (s.exclusive, want_exclusive) {
        (true, false) => Err(Error::new(format!("The management scope object {} is an exclusive scope, and it can't be specified as parameter {param}.", s.name))),
        (false, true) => Err(Error::new(format!("The management scope object {} isn't an exclusive scope, and it can't be specified as parameter {param}.", s.name))),
        _ => Ok(s.name.clone()),
    }
}

/// The one account (or security group) an assignee parameter names.
fn find_assignee(ctx: &Ctx<'_>, snap: &Snapshot, b: &Bound) -> Result<(Assignee, String), Error> {
    if let Some(ident) = b.str("SecurityGroup") {
        let found: Vec<i64> = lookup::find_all(ctx, snap, ident, Scope::Group)
            .into_iter()
            .filter_map(|t| match t {
                Target::Group(g) => Some(g),
                _ => None,
            })
            .filter(|g| snap.group(*g).is_some_and(|x| x.security))
            .collect();
        return match found.as_slice() {
            [] => Err(Error::new(format!("Couldn't find a security group with this identity: \"{ident}\"."))),
            [g] => {
                let name = snap.group(*g).map(|x| x.name.clone()).unwrap_or_default();
                Ok((Assignee::Group(*g), name))
            }
            _ => Err(Error::new(format!("Multiple security groups match the identity \"{ident}\". Please specify a unique value."))),
        };
    }
    let ident = b.str("User").unwrap_or_default();
    let found: Vec<i64> = lookup::find_all(ctx, snap, ident, Scope::Mailbox)
        .into_iter()
        .filter_map(|t| match t {
            Target::Account(a) => Some(a),
            _ => None,
        })
        .collect();
    match found.as_slice() {
        [] => Err(Error::new(format!("Couldn't find a user with the identity \"{ident}\"."))),
        [a] => {
            let acc = snap.account(*a).ok_or_else(|| Error::new(format!("Couldn't find a user with the identity \"{ident}\".")))?;
            // Rooms and equipment cannot be assignees of New-.
            if matches!(acc.recipient_type_details(), "RoomMailbox" | "EquipmentMailbox") {
                return Err(Error::new(format!(
                    "Located recipient \"{}\", but the recipient type \"{}\" isn't an expected type. Only users or universal security groups can be assigned to the management role.",
                    acc.name(),
                    acc.recipient_type_details()
                )));
            }
            Ok((Assignee::User(*a), acc.name().to_owned()))
        }
        _ => Err(Error::new(format!("Multiple user objects match the identity \"{ident}\". Please specify a unique value."))),
    }
}

pub(crate) async fn new_assignment(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let scope_params: Vec<&str> = ["RecipientRelativeWriteScope", "CustomRecipientWriteScope", "ExclusiveRecipientWriteScope"].into_iter().filter(|p| b.has(p)).collect();
    if let [a, c, ..] = scope_params.as_slice() {
        return Err(exclusive_params(a, c));
    }
    if b.switch("Delegating") && b.has("ExclusiveRecipientWriteScope") {
        return Err(exclusive_params("Delegating", "ExclusiveRecipientWriteScope"));
    }
    let role_name = b.str("Role").unwrap_or_default().trim();
    let Some(def) = m::role_by_name(role_name) else {
        return Err(Error::new(format!("The \"{role_name}\" management role can't be found. Check the role entry name, and try again.")));
    };
    let rbac_all = m::Rbac::load(ctx.store).await?;
    let group_assignee = b.str("SecurityGroup").and_then(|g| rbac_all.role_group(g)).map(|g| g.name);
    if def.name != rbac::ROLE_APPLICATION_IMPERSONATION || group_assignee.is_some() || b.has("Policy") {
        return new_stored(ctx, b, def, rbac_all, group_assignee).await;
    }
    let role = &def.name;
    let snap = ctx.snapshot().await?;
    let (assignee, assignee_name) = find_assignee(ctx, &snap, &b)?;
    let scopes = rbac::load_scopes(ctx.store).await?;
    let (mut scope, mut custom) = (WriteScope::Organization, None);
    if let Some(v) = b.str("RecipientRelativeWriteScope") {
        scope = match v.to_ascii_lowercase().as_str() {
            "organization" => WriteScope::Organization,
            "self" => WriteScope::Self_,
            _ => return Err(Error::new(format!("The RecipientRelativeWriteScope value '{v}' isn't supported by this server. Use Organization, Self, CustomRecipientWriteScope or ExclusiveRecipientWriteScope."))),
        };
    } else if let Some(n) = b.str("CustomRecipientWriteScope") {
        custom = Some(scope_param(&scopes, "CustomRecipientWriteScope", n, false)?);
        scope = WriteScope::CustomRecipientScope;
    } else if let Some(n) = b.str("ExclusiveRecipientWriteScope") {
        custom = Some(scope_param(&scopes, "ExclusiveRecipientWriteScope", n, true)?);
        scope = WriteScope::ExclusiveRecipientScope;
    }
    // A Delegating assignment without a scope of its own is org-wide.
    let delegation = match (b.switch("Delegating"), b.has("RecipientRelativeWriteScope") || custom.is_some()) {
        (false, _) => Delegation::Regular,
        (true, true) => Delegation::Delegating,
        (true, false) => Delegation::DelegatingOrgWide,
    };
    let mut all = rbac::edit_assignments(ctx.store).await?;
    if all.len() >= rbac::MAX_ASSIGNMENTS {
        return Err(Error::new("The maximum number of management role assignments already exists."));
    }
    let name = match b.str("Name").map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) if n.chars().count() > rbac::MAX_NAME => {
            return Err(Error::new(format!("The name \"{n}\" is too long. The maximum length is {} characters.", rbac::MAX_NAME)));
        }
        Some(n) => {
            if all.iter().any(|a| a.name.eq_ignore_ascii_case(n)) {
                return Err(exists(ctx, n));
            }
            n.to_owned()
        }
        None => rbac::unique_assignment_name(role, &assignee_name, delegation, &|n| all.iter().any(|a| a.name.eq_ignore_ascii_case(n))),
    };
    {
        let implicit = def.scopes();
        let rw = match scope {
            WriteScope::Organization => m::ScopeType::Organization,
            WriteScope::Self_ => m::ScopeType::Self_,
            WriteScope::CustomRecipientScope => m::ScopeType::CustomRecipientScope,
            WriteScope::ExclusiveRecipientScope => m::ScopeType::ExclusiveRecipientScope,
        };
        let rbac_now = m::Rbac::load(ctx.store).await?;
        guard::require_delegation(ctx, &rbac_now, &snap, &guard::Wanted { role: def, recipient_write: rw, config_write: implicit.config_write, custom: custom.as_deref(), delegation }, &name)?;
    }
    let now = chrono::Utc::now().timestamp();
    let a = RoleAssignment {
        name,
        role: (*role).to_owned(),
        assignee,
        delegation,
        enabled: true,
        scope,
        custom_scope: custom,
        guid: uuid::Uuid::new_v4().to_string(),
        created: now,
        changed: now,
    };
    let out = assignment_obj(ctx, &snap, &a);
    all.push(a);
    rbac::save_assignments(ctx.store, &all).await?;
    Ok(Out::table(vec![out], ASSIGNMENT_TABLE))
}

/// The name and `RoleAssigneeType` of an assignee of any kind.
fn assignee_of(snap: &Snapshot, a: &AssigneeRef) -> (String, &'static str, &'static str) {
    match a {
        AssigneeRef::User(id) => (snap.account(*id).map(|x| x.name().to_owned()).unwrap_or_default(), "User", "Direct"),
        AssigneeRef::SecurityGroup(id) => (snap.group(*id).map(|g| g.name.clone()).unwrap_or_default(), "SecurityGroup", "Direct"),
        AssigneeRef::RoleGroup(n) => (n.clone(), "RoleGroup", "Direct"),
        AssigneeRef::Policy(n) => (n.clone(), "RoleAssignmentPolicy", "Direct"),
    }
}

fn full_obj(ctx: &Ctx<'_>, snap: &Snapshot, a: &m::Assignment) -> Obj {
    let (name, ty, method) = assignee_of(snap, &a.assignee);
    let effective = match ty {
        "RoleGroup" | "SecurityGroup" => "All Group Members".to_owned(),
        "RoleAssignmentPolicy" => "All Policy Assignees".to_owned(),
        _ => name.clone(),
    };
    let custom = a.custom_scope.as_deref();
    Obj::new()
        .with("Name", Cell::text(&a.name))
        .with("Role", Cell::text(a.role.name))
        .with("RoleAssignee", Cell::text(&name))
        .with("RoleAssigneeName", Cell::text(&name))
        .with("RoleAssigneeType", Cell::text(ty))
        .with("AssignmentMethod", Cell::text(method))
        .with("EffectiveUserName", Cell::text(&effective))
        .with("IsValid", Cell::Bool(true))
        .with("Enabled", Cell::Bool(a.enabled))
        .with("RoleAssignmentDelegationType", Cell::text(format!("{:?}", a.delegation)))
        .with("RecipientReadScope", Cell::text(a.scopes.recipient_read.name()))
        .with("ConfigReadScope", Cell::text(a.scopes.config_read.name()))
        .with("RecipientWriteScope", Cell::text(a.scopes.recipient_write.name()))
        .with("ConfigWriteScope", Cell::text(a.scopes.config_write.name()))
        .with("CustomRecipientWriteScope", Cell::opt(custom))
        .with("CustomConfigWriteScope", Cell::Empty)
        .with("Guid", Cell::text(&a.guid))
        .with("Identity", Cell::text(&a.name))
        .with("WhenCreated", time(a.created))
        .with("WhenChanged", time(a.changed))
        .with("OriginatingServer", Cell::text(ctx.env.hostname.clone()))
        .with("ObjectState", Cell::text("Unchanged"))
}

/// An assignment of a role other than `ApplicationImpersonation` to a user or security group, or of any role to a role group
/// or a role assignment policy.
async fn new_stored(ctx: &mut Ctx<'_>, b: Bound, def: &'static m::RoleDef, rbac_all: m::Rbac, group: Option<String>) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let (assignee, assignee_name) = if let Some(p) = b.str("Policy") {
        let pv = rbac_all.policies().into_iter().find(|x| x.name.eq_ignore_ascii_case(p.trim())).ok_or_else(|| not_found(ctx, p.trim()))?;
        // Only end-user roles go to a role assignment policy.
        if !def.is_end_user() {
            return Err(Error::new(format!("The management role \"{}\" can't be assigned to a role assignment policy because it isn't an end-user role.", def.name)));
        }
        (AssigneeRef::Policy(pv.name.clone()), pv.name)
    } else if let Some(g) = group {
        (AssigneeRef::RoleGroup(g.clone()), g)
    } else {
        let (a, n) = find_assignee(ctx, &snap, &b)?;
        match a {
            Assignee::User(u) => (AssigneeRef::User(u), n),
            Assignee::Group(g) => (AssigneeRef::SecurityGroup(g), n),
        }
    };
    let mut write = None;
    let mut custom = None;
    if let Some(v) = b.str("RecipientRelativeWriteScope") {
        let want = m::ScopeType::parse(v);
        if want.is_smaller_or_equal(def.scopes().recipient_write) {
            write = Some(want);
        } else {
            ctx.warn(format!("The  database management scope {v} won't be applied to the role assignment for the management role {} because this role has an implicit scope {} that's smaller than the specified scope.", def.name, def.scopes().recipient_write.name()));
        }
    } else if let Some(n) = b.str("CustomRecipientWriteScope").or(b.str("ExclusiveRecipientWriteScope")) {
        let excl = b.has("ExclusiveRecipientWriteScope");
        let scopes = rbac::load_scopes(ctx.store).await?;
        let pname = if excl { "ExclusiveRecipientWriteScope" } else { "CustomRecipientWriteScope" };
        custom = Some(scope_param(&scopes, pname, n, excl)?);
        write = Some(if excl { m::ScopeType::ExclusiveRecipientScope } else { m::ScopeType::CustomRecipientScope });
    }
    let delegation = match (b.switch("Delegating"), write.is_some()) {
        (false, _) => Delegation::Regular,
        (true, true) => Delegation::Delegating,
        (true, false) => Delegation::DelegatingOrgWide,
    };
    let mut st = rbac_all.state.clone();
    if st.assignments.len() >= m::MAX_ASSIGNMENTS {
        return Err(Error::new("The maximum number of management role assignments already exists."));
    }
    let name = match b.str("Name").map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) if n.chars().count() > m::MAX_NAME => return Err(Error::new(format!("The name \"{n}\" is too long. The maximum length is {} characters.", m::MAX_NAME))),
        Some(n) => {
            if rbac_all.assignment_name_taken(n) {
                return Err(exists(ctx, n));
            }
            n.to_owned()
        }
        None => rbac::unique_assignment_name(def.name, &assignee_name, delegation, &|n| rbac_all.assignment_name_taken(n)),
    };
    // Nothing is stored before this.
    let implicit = def.scopes();
    guard::require_delegation(
        ctx,
        &rbac_all,
        &snap,
        &guard::Wanted { role: def, recipient_write: write.unwrap_or(implicit.recipient_write), config_write: implicit.config_write, custom: custom.as_deref(), delegation },
        &name,
    )?;
    let now = chrono::Utc::now().timestamp();
    st.assignments.push(m::AssignRec { name: name.clone(), role: def.name.to_owned(), assignee, delegation, enabled: true, recipient_write: write, custom_scope: custom, guid: uuid::Uuid::new_v4().to_string(), created: now, changed: now });
    m::save_state(ctx.store, &st).await?;
    let rbac_new = m::Rbac { state: st, legacy: rbac_all.legacy };
    let a = rbac_new.assignment_by_name(&name).ok_or_else(|| not_found(ctx, &name))?;
    let mut o = full_obj(ctx, &snap, &a);
    o.props.iter_mut().for_each(|(k, v)| {
        if *k == "EffectiveUserName" {
            *v = Cell::Empty;
        }
    });
    Ok(Out::table(vec![o], ASSIGNMENT_TABLE))
}

pub(crate) async fn get_assignment(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let rbac = m::Rbac::load(ctx.store).await?;
    let all = rbac.assignments();
    let snap = ctx.snapshot().await?;
    let ident = b.str("Identity");
    if let Some(i) = ident.filter(|i| !i.contains(['*', '?']))
        && !all.iter().any(|a| a.name.eq_ignore_ascii_case(i.trim()))
    {
        return Err(Error::new(format!(
            "{} Verify the name of the management role assignment and try again. You can retrieve the name of the role assignment using the Get-ManagementRoleAssignment cmdlet.",
            not_found(ctx, i)
        )));
    }
    let assignee = b.str("RoleAssignee").map(|i| lookup::find_all(ctx, &snap, i, Scope::Principal));
    // A user as `RoleAssignee` stands for the SIDs of his token
    // (himself, his role groups and security groups) and his role assignment policy.
    let user = match assignee.as_deref() {
        Some([Target::Account(a)]) => Some(*a),
        _ => None,
    };
    let effective_users = b.bool("GetEffectiveUsers") == Some(true);
    // `UpdatePresentationObjectWithEffectiveUser`: the row of one member of a group that holds the assignment
    let effective_row = |ctx: &Ctx<'_>, snap: &Snapshot, a: &m::Assignment, method: &str, user: &str| {
        // `EffectiveUserObjectId.ToString`
        full_obj(ctx, snap, a)
            .replace("AssignmentMethod", Cell::text(method))
            .replace("EffectiveUserName", Cell::text(user))
            .replace("Identity", Cell::text(format!("{}\\{user}", a.name)))
    };
    let mut out = Vec::new();
    for a in &all {
        let (aname, aty, _) = assignee_of(&snap, &a.assignee);
        let keep = ident.is_none_or(|i| name_matches(i.trim(), &a.name))
            && b.str("Role").is_none_or(|r| name_matches(r.trim(), a.role.name))
            && b.bool("Enabled").is_none_or(|e| e == a.enabled)
            && b.bool("Delegating").is_none_or(|d| d == (a.delegation != Delegation::Regular))
            && b.bool("Exclusive").is_none_or(|e| e == (a.scopes.recipient_write == m::ScopeType::ExclusiveRecipientScope))
            && b.str("RoleAssigneeType").is_none_or(|t| aty.eq_ignore_ascii_case(t))
            && b.str("RecipientWriteScope").is_none_or(|s| a.scopes.recipient_write.name().eq_ignore_ascii_case(s))
            && b.str("CustomRecipientWriteScope").or(b.str("ExclusiveRecipientWriteScope")).is_none_or(|n| a.custom_scope.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(n.trim())))
            && b.str("RoleAssignee").is_none_or(|i| {
                aname.eq_ignore_ascii_case(i.trim())
                    || user.is_some_and(|u| rbac.covers(&snap, &a.assignee, u))
                    || assignee.as_ref().is_some_and(|ts| ts.iter().any(|t| matches!((*t, &a.assignee), (Target::Group(x), AssigneeRef::SecurityGroup(y)) if x == *y)))
            });
        if keep {
            let mut o = full_obj(ctx, &snap, a);
            // `ConvertDataObjectToPresentationObject` / `GetAssignmentMethod`: how the user got an assignment that is not his own
            let method = match a.assignee {
                AssigneeRef::User(_) => None,
                AssigneeRef::SecurityGroup(_) => Some("SecurityGroup"),
                AssigneeRef::RoleGroup(_) => Some("RoleGroup"),
                AssigneeRef::Policy(_) => Some("RoleAssignmentPolicy"),
            };
            if let (Some(u), Some(method)) = (user, method) {
                o = o.replace("AssignmentMethod", Cell::text(method));
                out.push(o);
                // `HandleEffectiveUsersWriteResult`: after a group's assignment, the same with the user as the effective one
                if effective_users && !matches!(a.assignee, AssigneeRef::Policy(_)) {
                    let name = snap.account(u).map(|x| x.name().to_owned()).unwrap_or_default();
                    out.push(effective_row(ctx, &snap, a, method, &name));
                }
            } else {
                out.push(o);
                // `GetEffectiveUsersForRoleAssignment` without a `RoleAssignee`: every member of the group
                if effective_users && assignee.is_none() && let Some(method @ ("RoleGroup" | "SecurityGroup")) = method {
                    for x in snap.accounts().filter(|x| rbac.covers(&snap, &a.assignee, x.id)) {
                        out.push(effective_row(ctx, &snap, a, method, x.name()));
                    }
                }
            }
        }
    }
    Ok(Out::table(out, ASSIGNMENT_TABLE))
}

pub(crate) async fn remove_assignment(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().trim().to_owned();
    let rbac = m::Rbac::load(ctx.store).await?;
    let Some(a) = rbac.assignment_by_name(&ident) else {
        return Err(Error::new(format!(
            "{} Verify the name of the management role assignment and try again. You can retrieve the name of the role assignment using the Get-ManagementRoleAssignment cmdlet.",
            not_found(ctx, &ident)
        )));
    };
    if let Some(c) = ctx.caller {
        let snap = ctx.snapshot().await?;
        let w = guard::Wanted { role: a.role, recipient_write: a.scopes.recipient_write, config_write: a.scopes.config_write, custom: a.custom_scope.as_deref(), delegation: a.delegation };
        if !guard::has_delegation(&rbac, &snap, c.account, &w, Some(&a.name)) {
            let own = matches!(a.delegation, Delegation::Delegating | Delegation::DelegatingOrgWide) && rbac.covers(&snap, &a.assignee, c.account);
            if own {
                ctx.warn(format!("Removing the \"{}\" management role assignment would prevent you from being able to assign the \"{}\" management role to yourself or others in the future.", a.name, a.role.name));
            } else {
                return Err(Error::new(guard::need_delegation_message(&a.name)));
            }
        }
    }
    match a.origin {
        m::Origin::Legacy => {
            let mut all = rbac::edit_assignments(ctx.store).await?;
            all.retain(|x| !x.name.eq_ignore_ascii_case(&a.name));
            rbac::save_assignments(ctx.store, &all).await?;
        }
        m::Origin::Stored => {
            let mut st = rbac.state.clone();
            st.assignments.retain(|x| !x.name.eq_ignore_ascii_case(&a.name));
            m::save_state(ctx.store, &st).await?;
        }
        m::Origin::BuiltIn => {
            // The last Regular assignment of the Role
            // Management role to a role group cannot go.
            if a.role.role_type == "RoleManagement" && a.delegation == Delegation::Regular {
                let others = rbac.assignments().into_iter().filter(|x| x.role.role_type == "RoleManagement" && x.delegation == Delegation::Regular && x.enabled && !x.name.eq_ignore_ascii_case(&a.name)).count();
                if others == 0 {
                    return Err(Error::new(format!(
                        "The management role assignment \"{}\" can't be removed. Removing this role assignment would prevent you from managing the \"{}\" role.",
                        a.name, a.role.name
                    )));
                }
            }
            let mut st = rbac.state.clone();
            st.removed.push(a.name.to_ascii_lowercase());
            m::save_state(ctx.store, &st).await?;
        }
    }
    Ok(Out::none())
}

/// `RbacRoleAssignmentCommon.AllowedRecipientRelativeWriteScope`, as the lab prints it (`VerifyValues` of the parameter).
const SET_RELATIVE_SCOPES: [&str; 5] = ["None", "Organization", "Self", "MyDistributionGroups", "MailboxICanDelegate"];

/// `RoleAssignmentsGlobalConstraints.IsSafeToRemoveDisableAssignmentFromGroup`: an assignment of a root role to a group that the
/// organization still needs (the org-wide delegating one of a role, the regular one of Role Management) may only change while
/// another enabled assignment with the role's implicit scopes and the same delegation type exists for a group (a non-empty one
/// for Role Management). Members of a security group are not counted: it is taken as non-empty.
fn safe_to_modify(rbac: &m::Rbac, a: &m::Assignment) -> bool {
    if !matches!(a.assignee, AssigneeRef::RoleGroup(_) | AssigneeRef::SecurityGroup(_)) {
        return true;
    }
    if matches!(a.scopes.recipient_write, m::ScopeType::ExclusiveRecipientScope | m::ScopeType::CustomRecipientScope) || !a.role.is_root() {
        return true;
    }
    let implicit = a.role.scopes();
    let (mut safe, mut verify_empty) = (true, false);
    if a.delegation == Delegation::DelegatingOrgWide && a.role.role_type != "UnScoped" {
        safe = false;
    }
    if a.delegation == Delegation::Regular && a.role.role_type == "RoleManagement" {
        safe = false;
        verify_empty = true;
    }
    if safe || implicit != a.scopes {
        return true;
    }
    rbac.assignments().iter().any(|x| {
        !x.name.eq_ignore_ascii_case(&a.name)
            && x.role.name == a.role.name
            && x.scopes.recipient_write == implicit.recipient_write
            && x.scopes.config_write == implicit.config_write
            && x.delegation == a.delegation
            && matches!(x.assignee, AssigneeRef::RoleGroup(_) | AssigneeRef::SecurityGroup(_))
            && x.enabled
            && x.scopes.recipient_read == implicit.recipient_read
            && x.scopes.config_read == implicit.config_read
            && (!verify_empty
                || match &x.assignee {
                    AssigneeRef::RoleGroup(n) => rbac.role_group(n).is_some_and(|g| !g.members.is_empty()),
                    _ => true,
                })
    })
}

/// `Set-ManagementRoleAssignment`: enable or disable an assignment and change its recipient write scope.
pub(crate) async fn set_assignment(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // Parameter sets: RelativeRecipientWriteScope, CustomRecipientWriteScope, RecipientOrganizationalUnitScope (all three may take
    // CustomConfigWriteScope), RecipientAdministrativeUnitScope, ExclusiveScope.
    let sets_of = |p: &str| -> &'static [u8] {
        match p {
            "RecipientRelativeWriteScope" => &[0],
            "CustomRecipientWriteScope" => &[1],
            "RecipientOrganizationalUnitScope" => &[2],
            "RecipientAdministrativeUnitScope" => &[3],
            "ExclusiveRecipientWriteScope" | "ExclusiveConfigWriteScope" => &[4],
            _ => &[0, 1, 2], // CustomConfigWriteScope
        }
    };
    let given: Vec<&str> =
        ["RecipientRelativeWriteScope", "CustomRecipientWriteScope", "RecipientOrganizationalUnitScope", "RecipientAdministrativeUnitScope", "CustomConfigWriteScope", "ExclusiveRecipientWriteScope", "ExclusiveConfigWriteScope"]
            .into_iter()
            .filter(|p| b.has(p))
            .collect();
    if !given.is_empty() && !(0..5u8).any(|set| given.iter().all(|p| sets_of(p).contains(&set))) {
        return Err(Error::new("Parameter set cannot be resolved using the specified named parameters."));
    }
    if let Some(v) = b.str("RecipientRelativeWriteScope")
        && !SET_RELATIVE_SCOPES.iter().any(|s| s.eq_ignore_ascii_case(v))
    {
        return Err(Error::new(format!(
            "The following specified values aren't supported by this cmdlet: '{v}'. The allowed values are: {}.",
            SET_RELATIVE_SCOPES.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ")
        )));
    }
    let ident = b.str("Identity").unwrap_or_default().trim().to_owned();
    let rbac = m::Rbac::load(ctx.store).await?;
    let Some(a) = rbac.assignment_by_name(&ident) else {
        return Err(Error::new(format!(
            "{} Verify the name of the management role assignment and try again. You can retrieve the name of the role assignment using the Get-ManagementRoleAssignment cmdlet.",
            not_found(ctx, &ident)
        )));
    };
    // InternalValidate: the Enabled warnings, then the global constraint of the canned role group assignments.
    let enabled = b.bool("Enabled");
    let mut disabling = false;
    if let Some(e) = enabled {
        if e && a.enabled {
            ctx.warn(format!("The \"{}\" management role assignment is already enabled.", a.name));
        } else if !e && !a.enabled {
            ctx.warn(format!("The \"{}\" management role assignment is already disabled.", a.name));
        } else if !e && a.enabled {
            disabling = true;
        }
    }
    if (disabling || !given.is_empty()) && !safe_to_modify(&rbac, &a) {
        return Err(Error::new(if disabling {
            format!(
                "The \"{}\" management role assignment can't be disabled or removed from the \"{}\" management role group because doing so would prevent the entire organization from managing the \"{}\" management role.",
                a.name,
                match &a.assignee {
                    AssigneeRef::RoleGroup(n) => n.clone(),
                    _ => String::new(),
                },
                a.role.name
            )
        } else {
            format!(
                "You can't change the management scope on the \"{0}\" management role assignment. This is because the role assignment is the last delegating role assignment to the \"{1}\" management role. Changing the scope on this role assignment could prevent you from managing the \"{1}\" role.",
                a.name, a.role.name
            )
        }));
    }
    // InternalProcessRecord: the new recipient write scope.
    let implicit = a.role.scopes();
    let (mut write, mut custom) = (a.scopes.recipient_write, a.custom_scope.clone());
    if let Some(v) = b.str("RecipientRelativeWriteScope") {
        write = m::ScopeType::parse(SET_RELATIVE_SCOPES.iter().find(|s| s.eq_ignore_ascii_case(v)).copied().unwrap_or(v));
        custom = None;
    } else if b.has("CustomRecipientWriteScope") {
        match b.str("CustomRecipientWriteScope") {
            None => {
                write = implicit.recipient_write;
                custom = None;
            }
            Some(n) => {
                let scopes = rbac::load_scopes(ctx.store).await?;
                custom = Some(scope_param(&scopes, "CustomRecipientWriteScope", n, false)?);
                write = m::ScopeType::CustomRecipientScope;
            }
        }
    } else if let Some(n) = b.str("ExclusiveRecipientWriteScope") {
        let scopes = rbac::load_scopes(ctx.store).await?;
        custom = Some(scope_param(&scopes, "ExclusiveRecipientWriteScope", n, true)?);
        write = m::ScopeType::ExclusiveRecipientScope;
    } else if let Some(p) = ["RecipientOrganizationalUnitScope", "RecipientAdministrativeUnitScope", "CustomConfigWriteScope", "ExclusiveConfigWriteScope"].into_iter().find(|p| b.has(p)) {
        return Err(Error::new(format!("The {p} parameter isn't supported by this server.")));
    }
    if a.role.role_type == "UnScoped" && !given.is_empty() {
        return Err(Error::new("You can't specify a scope with roles of type UnScoped."));
    }
    if implicit.recipient_write != write && !write.is_smaller(implicit.recipient_write) {
        ctx.warn(format!(
            "The  database management scope {} won't be applied to the role assignment for the management role {} because this role has an implicit scope {} that's smaller than the specified scope.",
            write.name(),
            a.role.name,
            implicit.recipient_write.name()
        ));
        write = implicit.recipient_write;
        custom = None;
    }
    // HierarchyRoleAssignmentChecking: the caller needs a delegating assignment (other than this one) covering the new scopes;
    // his own delegating assignment that this change would cut only warns, and only when -Enabled is not given as $true.
    if let Some(c) = ctx.caller {
        let snap = ctx.snapshot().await?;
        let w = guard::Wanted { role: a.role, recipient_write: write, config_write: a.scopes.config_write, custom: custom.as_deref(), delegation: a.delegation };
        if !guard::has_delegation(&rbac, &snap, c.account, &w, Some(&a.name)) {
            let own = matches!(a.delegation, Delegation::Delegating | Delegation::DelegatingOrgWide) && rbac.covers(&snap, &a.assignee, c.account);
            if !own {
                return Err(Error::new(guard::need_delegation_message(&a.name)));
            }
            if enabled != Some(true) {
                ctx.warn(format!("Removing the \"{}\" management role assignment would prevent you from being able to assign the \"{}\" management role to yourself or others in the future.", a.name, a.role.name));
            }
        }
    }
    let now = chrono::Utc::now().timestamp();
    let enabled = enabled.unwrap_or(a.enabled);
    let write_stored = if write == implicit.recipient_write { None } else { Some(write) };
    match a.origin {
        m::Origin::Legacy => {
            let ws = match write {
                m::ScopeType::Organization => WriteScope::Organization,
                m::ScopeType::Self_ => WriteScope::Self_,
                m::ScopeType::CustomRecipientScope => WriteScope::CustomRecipientScope,
                m::ScopeType::ExclusiveRecipientScope => WriteScope::ExclusiveRecipientScope,
                other => return Err(Error::new(format!("The recipient write scope {} isn't supported for the {} role by this server.", other.name(), a.role.name))),
            };
            let mut all = rbac::edit_assignments(ctx.store).await?;
            if let Some(x) = all.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&a.name)) {
                x.enabled = enabled;
                x.scope = ws;
                x.custom_scope = custom;
                x.changed = now;
            }
            rbac::save_assignments(ctx.store, &all).await?;
        }
        m::Origin::Stored | m::Origin::BuiltIn => {
            let mut st = rbac.state.clone();
            if a.origin == m::Origin::BuiltIn {
                // A built-in assignment is computed from the tables: the changed copy is stored under its name and the computed one hidden.
                st.removed.push(a.name.to_ascii_lowercase());
                st.assignments.push(m::AssignRec {
                    name: a.name.clone(),
                    role: a.role.name.to_owned(),
                    assignee: a.assignee.clone(),
                    delegation: a.delegation,
                    enabled: a.enabled,
                    recipient_write: None,
                    custom_scope: None,
                    guid: a.guid.clone(),
                    created: a.created,
                    changed: a.changed,
                });
            }
            if let Some(x) = st.assignments.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&a.name)) {
                x.enabled = enabled;
                x.recipient_write = write_stored;
                x.custom_scope = custom;
                x.changed = now;
            }
            m::save_state(ctx.store, &st).await?;
        }
    }
    Ok(Out::none())
}

pub(crate) async fn new_scope(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().trim().to_owned();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(Error::new("The name of a management scope must contain 1 to 64 characters."));
    }
    let Some(query) = b.str("RecipientRestrictionFilter").map(str::trim).filter(|q| !q.is_empty()) else {
        return Err(Error::new("The RecipientRestrictionFilter parameter is required to create a recipient management scope."));
    };
    parse_filter("RecipientRestrictionFilter", query)?;
    let root = b.str("RecipientRoot").map(str::trim).filter(|r| !r.is_empty()).map(str::to_owned);
    let exclusive = b.switch("Exclusive");
    let mut all = rbac::edit_scopes(ctx.store).await?;
    if all.len() >= rbac::MAX_SCOPES {
        return Err(Error::new("The maximum number of management scopes already exists."));
    }
    if all.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
        return Err(exists(ctx, &name));
    }
    if let Some(s) = all.iter().find(|s| s.exclusive == exclusive && s.filter == query && s.root.as_deref().map(str::to_ascii_lowercase) == root.as_deref().map(str::to_ascii_lowercase)) {
        return Err(Error::new(format!(
            "The {} management scope has the same RecipientRoot, RecipientFilter, ServerFilter, ScopeRestrictionType or Exclusive property values that you specified. Use the existing management scope instead of creating a new one.",
            s.name
        )));
    }
    let now = chrono::Utc::now().timestamp();
    let s = ManagementScope { name, exclusive, filter: query.to_owned(), root, guid: uuid::Uuid::new_v4().to_string(), created: now, changed: now };
    let out = scope_obj(ctx, &s);
    all.push(s);
    rbac::save_scopes(ctx.store, &all).await?;
    Ok(Out::table(vec![out], SCOPE_TABLE))
}

pub(crate) async fn get_scope(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = rbac::load_scopes(ctx.store).await?;
    let ident = b.str("Identity");
    if let Some(i) = ident.filter(|i| !i.contains(['*', '?']))
        && find_scope(&all, i).is_none()
    {
        return Err(not_found(ctx, i));
    }
    let objs = all
        .iter()
        .filter(|s| ident.is_none_or(|i| name_matches(i.trim(), &s.name)) && b.bool("Exclusive").is_none_or(|e| e == s.exclusive))
        .map(|s| scope_obj(ctx, s))
        .collect();
    Ok(Out::table(objs, SCOPE_TABLE))
}

pub(crate) async fn remove_scope(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().trim().to_owned();
    let mut all = rbac::edit_scopes(ctx.store).await?;
    let Some(pos) = all.iter().position(|s| s.name.eq_ignore_ascii_case(&ident)) else {
        return Err(not_found(ctx, &ident));
    };
    let assignments = rbac::load_assignments(ctx.store).await?;
    if assignments.iter().any(|a| a.custom_scope.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&all[pos].name))) {
        return Err(Error::new("The management scope object can't be removed. This scope is currently in use by one or more management role assignments."));
    }
    all.remove(pos);
    rbac::save_scopes(ctx.store, &all).await?;
    Ok(Out::none())
}
