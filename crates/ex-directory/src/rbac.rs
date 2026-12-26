//! Management role assignments and management scopes, as far as EWS `ExchangeImpersonation` needs them.
//!
//!
//! exmail knows one role, `ApplicationImpersonation`. Assignments and scopes live in `dir_meta` as JSON (the cmdlets run in
//! another process than the servers, so every consumer loads them per use). Everything the evaluator cannot read or
//! understand grants nothing.

use crate::opath::{self, Expr};
use crate::props::RecipientSchema;
use crate::snapshot::{RecipientView, Snapshot, Target, dn_under};
use ex_store::{Loaded, Shape};
use ex_store::{Member, Store};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const ASSIGNMENTS_KEY: &str = "rbac_role_assignments";
const SCOPES_KEY: &str = "rbac_management_scopes";

/// The management roles exmail has.
pub const ROLE_APPLICATION_IMPERSONATION: &str = "ApplicationImpersonation";
pub const ROLES: &[&str] = &[ROLE_APPLICATION_IMPERSONATION];

/// Bounds (the lists come from the cmdlets, an operator, but a damaged value must not grow without limit).
pub const MAX_ASSIGNMENTS: usize = 2000;
pub const MAX_SCOPES: usize = 500;
pub const MAX_NAME: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Assignee {
    User(i64),
    Group(i64),
}

/// `RoleAssignmentDelegationType`: only `Regular` assignments give the role's rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Delegation {
    Regular,
    Delegating,
    DelegatingOrgWide,
}

/// `RecipientWriteScopeType` of an assignment (the ones exmail evaluates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteScope {
    Organization,
    Self_,
    CustomRecipientScope,
    ExclusiveRecipientScope,
}

impl WriteScope {
    pub fn name(self) -> &'static str {
        match self {
            WriteScope::Organization => "Organization",
            WriteScope::Self_ => "Self",
            WriteScope::CustomRecipientScope => "CustomRecipientScope",
            WriteScope::ExclusiveRecipientScope => "ExclusiveRecipientScope",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleAssignment {
    pub name: String,
    pub role: String,
    pub assignee: Assignee,
    pub delegation: Delegation,
    pub enabled: bool,
    pub scope: WriteScope,
    /// The name of the management scope of a custom or exclusive recipient scope.
    pub custom_scope: Option<String>,
    pub guid: String,
    pub created: i64,
    pub changed: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagementScope {
    pub name: String,
    pub exclusive: bool,
    /// `RecipientFilter`, an OPATH filter.
    pub filter: String,
    /// `RecipientRoot`: a DN; recipients below it (by `distinguishedName`) are in the scope.
    pub root: Option<String>,
    pub guid: String,
    pub created: i64,
    pub changed: i64,
}

async fn load<T: for<'de> Deserialize<'de>>(store: &Store, key: &str) -> ex_store::Result<Vec<T>> {
    match store.dir_meta(key).await? {
        Some(json) => serde_json::from_str(&json).map_err(|e| ex_store::Error::Invalid(format!("{key}: {e}"))),
        None => Ok(Vec::new()),
    }
}

async fn save<T: Serialize + for<'de> Deserialize<'de>>(store: &Store, key: &str, all: &Loaded<Vec<T>>, most: usize, refusal: &str) -> ex_store::Result<()> {
    let shape = Shape::Objects { id: "guid", name: Some("name"), item: &Shape::Record(&[]) };
    let check = |current: Option<&Vec<T>>, merged: &mut Vec<T>| crate::within(current.map_or(0, Vec::len), merged.len(), most, || refusal.to_owned());
    store.save_dir_meta_checked(key, all, shape, None, check).await.map(drop)
}

pub async fn load_assignments(store: &Store) -> ex_store::Result<Vec<RoleAssignment>> {
    load(store, ASSIGNMENTS_KEY).await
}

/// The assignments, to be changed and given to [`save_assignments`].
pub async fn edit_assignments(store: &Store) -> ex_store::Result<Loaded<Vec<RoleAssignment>>> {
    Ok(Loaded::read(load_assignments(store).await?))
}

pub async fn save_assignments(store: &Store, all: &Loaded<Vec<RoleAssignment>>) -> ex_store::Result<()> {
    save(store, ASSIGNMENTS_KEY, all, MAX_ASSIGNMENTS, "The maximum number of management role assignments already exists.").await
}

pub async fn load_scopes(store: &Store) -> ex_store::Result<Vec<ManagementScope>> {
    load(store, SCOPES_KEY).await
}

/// The scopes, to be changed and given to [`save_scopes`].
pub async fn edit_scopes(store: &Store) -> ex_store::Result<Loaded<Vec<ManagementScope>>> {
    Ok(Loaded::read(load_scopes(store).await?))
}

pub async fn save_scopes(store: &Store, all: &Loaded<Vec<ManagementScope>>) -> ex_store::Result<()> {
    save(store, SCOPES_KEY, all, MAX_SCOPES, "The maximum number of management scopes already exists.").await
}

/// Is the account a member of the security group `group`, through static members and nested security groups? The token of
/// a user holds the security groups it is in, so distribution and dynamic groups give nothing (Exchange resolves the
/// assignee groups from the user's token).
fn in_security_group(snap: &Snapshot, account: i64, group: i64) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![group];
    while let Some(g) = stack.pop() {
        if !seen.insert(g) {
            continue;
        }
        let Some(data) = snap.group(g) else { continue };
        if !data.security {
            continue;
        }
        for m in snap.direct_members(g) {
            match *m {
                Member::Account(a) if a == account => return true,
                Member::Group(n) => stack.push(n),
                _ => {}
            }
        }
    }
    false
}

fn assignee_covers(snap: &Snapshot, a: Assignee, caller: i64) -> bool {
    match a {
        Assignee::User(u) => u == caller && snap.account(u).is_some(),
        Assignee::Group(g) => in_security_group(snap, caller, g),
    }
}

/// Is the mailbox `target` within the scope (`ADSession.IsWithinScope`: the filter, below the root)?
fn scope_contains(snap: &Snapshot, scope: &ManagementScope, target: i64) -> Option<bool> {
    let acct = snap.account(target)?;
    if let Some(root) = scope.root.as_deref().map(str::trim).filter(|r| !r.is_empty())
        && !acct.ad_dn.as_deref().is_some_and(|dn| dn_under(dn, root))
    {
        return Some(false);
    }
    let expr: Option<Expr> = opath::parse(&scope.filter, &RecipientSchema).ok()?;
    Some(expr.is_none_or(|e| {
        e.matches(&RecipientView {
            snap,
            target: Target::Account(target),
        })
    }))
}

/// May `caller` impersonate the mailbox `target`?
// ADSession.TryVerifyIsWithinScopes: when the target is in any exclusive scope of the organization, only
// assignments with an exclusive scope that holds it count; otherwise exclusive assignments are ignored; the target must be
// in the write scope of one assignment (Organization: everyone, Self: the caller, a custom scope: its filter and root).
// The read scope of the role is the organization.
pub fn impersonation_allowed(
    snap: &Snapshot,
    assignments: &[RoleAssignment],
    scopes: &[ManagementScope],
    caller: i64,
    target: i64,
) -> bool {
    if snap.account(caller).is_none() || snap.account(target).is_none() {
        return false;
    }
    let scope_named = |n: &str| scopes.iter().find(|s| s.name.eq_ignore_ascii_case(n));
    // An exclusive scope nobody can evaluate is taken to hold the target: that only narrows who may act.
    let in_exclusive = scopes
        .iter()
        .filter(|s| s.exclusive)
        .any(|s| scope_contains(snap, s, target).unwrap_or(true));
    assignments
        .iter()
        .filter(|a| {
            a.enabled
                && a.delegation == Delegation::Regular
                && a.role.eq_ignore_ascii_case(ROLE_APPLICATION_IMPERSONATION)
                && assignee_covers(snap, a.assignee, caller)
        })
        .any(|a| {
            let custom = || {
                a.custom_scope
                    .as_deref()
                    .and_then(scope_named)
                    .filter(|s| s.exclusive == (a.scope == WriteScope::ExclusiveRecipientScope))
                    .is_some_and(|s| scope_contains(snap, s, target) == Some(true))
            };
            match (in_exclusive, a.scope) {
                (false, WriteScope::ExclusiveRecipientScope) | (true, WriteScope::Organization | WriteScope::Self_ | WriteScope::CustomRecipientScope) => false,
                (_, WriteScope::Organization) => true,
                (_, WriteScope::Self_) => caller == target,
                (_, WriteScope::CustomRecipientScope | WriteScope::ExclusiveRecipientScope) => custom(),
            }
        })
}

/// The name `GenerateUniqueRoleAssignmentName` makes: `Role-Assignee[-Delegating]`, at most 64 characters, a clash is
/// resolved with `-N` on a 61 character prefix.
pub fn unique_assignment_name(role: &str, assignee: &str, delegation: Delegation, taken: &dyn Fn(&str) -> bool) -> String {
    let mut text = format!("{role}-{assignee}");
    if delegation != Delegation::Regular {
        text.push_str("-Delegating");
    }
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>().trim().to_owned();
    let mut text = text.trim().to_owned();
    if text.chars().count() > MAX_NAME {
        text = cut(&text, MAX_NAME);
    }
    let prefix = if text.chars().count() > 61 { cut(&text, 61) } else { text.clone() };
    let mut n = 1;
    while taken(&text) && n < 100 {
        text = format!("{prefix}-{n}");
        n += 1;
    }
    text
}
