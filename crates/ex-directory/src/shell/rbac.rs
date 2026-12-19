//! `New-ManagementRoleAssignment`, `Get-ManagementRoleAssignment`, `Remove-ManagementRoleAssignment` and
//! `New-ManagementScope`, `Get-ManagementScope`, `Remove-ManagementScope`.
//!
//! Only the
//! `ApplicationImpersonation` role exists; see [`crate::rbac`].

use super::args::Bound;
use super::common::parse_filter;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Scope};
use super::{Ctx, Error, Out};
use crate::rbac::{self, Assignee, Delegation, ManagementScope, RoleAssignment, WriteScope};
use crate::snapshot::{Snapshot, Target};

const ASSIGNMENT_TABLE: &[&str] = &["Name", "Role", "RoleAssigneeName", "RoleAssigneeType", "AssignmentMethod"];
const SCOPE_TABLE: &[&str] = &["Name", "ScopeRestrictionType", "Exclusive", "RecipientRoot", "RecipientFilter"];

/// `ADIdParameter` on the object name: `*` and `?` wildcards, case-insensitive.
fn name_matches(pattern: &str, name: &str) -> bool {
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

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!("The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.", ctx.env.hostname))
}

fn exists(ctx: &Ctx<'_>, name: &str) -> Error {
    Error::new(format!("Active Directory operation failed on {}. The object '{name}' already exists.", ctx.env.hostname))
}

fn time(secs: i64) -> Cell {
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
    let Some(role) = rbac::ROLES.iter().find(|r| r.eq_ignore_ascii_case(role_name)) else {
        return Err(Error::new(format!("The \"{role_name}\" management role can't be found. Check the role entry name, and try again.")));
    };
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
    let mut all = rbac::load_assignments(ctx.store).await?;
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

pub(crate) async fn get_assignment(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = rbac::load_assignments(ctx.store).await?;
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
    let assignee = match b.str("RoleAssignee") {
        Some(i) => {
            let t = lookup::find_all(ctx, &snap, i, Scope::Principal);
            Some(t)
        }
        None => None,
    };
    let mut out = Vec::new();
    for a in &all {
        let keep = ident.is_none_or(|i| name_matches(i.trim(), &a.name))
            && b.str("Role").is_none_or(|r| name_matches(r.trim(), &a.role))
            && b.bool("Enabled").is_none_or(|e| e == a.enabled)
            && b.bool("Delegating").is_none_or(|d| d == (a.delegation != Delegation::Regular))
            && b.bool("Exclusive").is_none_or(|e| e == (a.scope == WriteScope::ExclusiveRecipientScope))
            && b.str("RoleAssigneeType").is_none_or(|t| assignee_view(&snap, a.assignee).is_some_and(|(_, ty)| ty.eq_ignore_ascii_case(t)))
            && b.str("RecipientWriteScope").is_none_or(|s| a.scope.name().eq_ignore_ascii_case(s) || (s.eq_ignore_ascii_case("Self") && a.scope == WriteScope::Self_))
            && b.str("CustomRecipientWriteScope").or(b.str("ExclusiveRecipientWriteScope")).is_none_or(|n| a.custom_scope.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(n.trim())))
            && assignee.as_ref().is_none_or(|ts| {
                ts.iter().any(|t| match (*t, a.assignee) {
                    (Target::Account(x), Assignee::User(y)) => x == y,
                    (Target::Group(x), Assignee::Group(y)) => x == y,
                    _ => false,
                })
            });
        if keep {
            out.push(assignment_obj(ctx, &snap, a));
        }
    }
    Ok(Out::table(out, ASSIGNMENT_TABLE))
}

pub(crate) async fn remove_assignment(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().trim().to_owned();
    let mut all = rbac::load_assignments(ctx.store).await?;
    let Some(pos) = all.iter().position(|a| a.name.eq_ignore_ascii_case(&ident)) else {
        return Err(Error::new(format!(
            "{} Verify the name of the management role assignment and try again. You can retrieve the name of the role assignment using the Get-ManagementRoleAssignment cmdlet.",
            not_found(ctx, &ident)
        )));
    };
    all.remove(pos);
    rbac::save_assignments(ctx.store, &all).await?;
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
    let mut all = rbac::load_scopes(ctx.store).await?;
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
    let mut all = rbac::load_scopes(ctx.store).await?;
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
