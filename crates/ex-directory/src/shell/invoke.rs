//! A structured way to run a cmdlet: typed parameters in, typed objects out (what ECP's `PowerShellService` and the other
//! front ends need), through the same `dispatch` the text shell uses, so there is one implementation of every cmdlet.
//!
//! A runspace of a user admits only
//! the cmdlets of the user's role entries (`ExchangeRunspaceConfiguration.IsCmdletAllowedInScope`); [`invoke`] is the trusted
//! (local operator) entry that does no such check, [`invoke_as`] is the authorized one.

use super::args::{Value, bind_values};
use super::fmt::Cell;
use super::{Ctx, Env, Error, dispatch, specs};
use crate::rbac_model::DEFAULT_SNAPIN;
use crate::rbac_query::{RbacContext, no_role_assignments_message};
use crate::snapshot::Target;
use ex_store::Store;

/// A property value of an output object.
#[derive(Debug, Clone, PartialEq)]
pub enum Typed {
    Null,
    Str(String),
    Bool(bool),
    Int(i64),
    List(Vec<String>),
}

impl Typed {
    fn of(c: &Cell) -> Typed {
        match c {
            Cell::Empty => Typed::Null,
            Cell::Text(s) => Typed::Str(s.clone()),
            Cell::Bool(b) => Typed::Bool(*b),
            Cell::Int(n) => Typed::Int(*n),
            Cell::Multi(v) => Typed::List(v.clone()),
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Typed::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Typed::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// One output object: its properties in the order the cmdlet produces them.
#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub props: Vec<(String, Typed)>,
}

impl Object {
    pub fn get(&self, name: &str) -> Option<&Typed> {
        self.props.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }
}

/// `ErrorCategory` of `ErrorRecord.CategoryInfo` (the ones this server produces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCategory {
    NotSpecified,
    InvalidArgument,
    ObjectNotFound,
    PermissionDenied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorRecord {
    pub message: String,
    /// The parameter the error is about (the binder and the cmdlets set it; it is never read out of the message).
    pub parameter: Option<String>,
    pub category: ErrorCategory,
}

/// A successful run: the objects and the other streams.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Invocation {
    pub objects: Vec<Object>,
    pub warnings: Vec<String>,
    pub informations: Vec<String>,
}

/// A failed run. Warnings written before the failure are kept, as the warning stream of a runspace is.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{}", .record.message)]
pub struct CmdletError {
    pub record: ErrorRecord,
    pub warnings: Vec<String>,
}

fn record(e: &Error, not_found_cmdlet: bool) -> ErrorRecord {
    ErrorRecord {
        message: e.0.clone(),
        parameter: e.1.map(str::to_owned),
        category: if not_found_cmdlet {
            ErrorCategory::ObjectNotFound
        } else if e.1.is_some() {
            ErrorCategory::InvalidArgument
        } else {
            ErrorCategory::NotSpecified
        },
    }
}

fn failure(e: &Error, warnings: Vec<String>) -> CmdletError {
    CmdletError { record: record(e, false), warnings }
}

fn denied(message: String) -> CmdletError {
    CmdletError { record: ErrorRecord { message, parameter: None, category: ErrorCategory::PermissionDenied }, warnings: Vec::new() }
}

/// The text of a runspace that does not have the cmdlet (a restricted runspace only holds the cmdlets of the user's roles).
fn not_recognized(name: &str) -> String {
    format!("The term '{name}' is not recognized as the name of a cmdlet, function, script file, or operable program. Check the spelling of the name, or if a path was included, verify that the path is correct and try again.")
}

/// Runs a cmdlet as the local operator: no RBAC check.
pub async fn invoke(store: &Store, env: &Env, cmdlet: &str, params: &[(&str, Value)]) -> Result<Invocation, CmdletError> {
    let params: Vec<(String, Value)> = params.iter().map(|(n, v)| ((*n).to_owned(), v.clone())).collect();
    run(store, env, None, cmdlet, params).await
}

async fn run(store: &Store, env: &Env, caller: Option<&RbacContext>, cmdlet: &str, params: Vec<(String, Value)>) -> Result<Invocation, CmdletError> {
    let Some((canonical, spec)) = specs::find(cmdlet) else {
        return Err(CmdletError { record: ErrorRecord { message: not_recognized(cmdlet), parameter: None, category: ErrorCategory::ObjectNotFound }, warnings: Vec::new() });
    };
    let bound = bind_values(spec, &params).map_err(|e| failure(&e, Vec::new()))?;
    let mut ctx = Ctx { store, env, warnings: Vec::new(), caller };
    let result = dispatch(&mut ctx, canonical, bound).await;
    let warnings = std::mem::take(&mut ctx.warnings);
    match result {
        Ok(out) => Ok(Invocation {
            objects: out.objs.iter().map(|o| Object { props: o.props.iter().map(|(n, c)| ((*n).to_owned(), Typed::of(c))).collect() }).collect(),
            warnings,
            informations: Vec::new(),
        }),
        Err(e) => Err(failure(&e, warnings)),
    }
}

/// Scopes that reach objects other than the caller's own or managed ones. `MyDistributionGroups`, `Self`, `MyDirectReports`,
/// `MyExecutive` and `MailboxICanDelegate` do not: each holds only particular objects.
pub(super) fn is_wide(t: crate::rbac_model::ScopeType) -> bool {
    use crate::rbac_model::ScopeType as S;
    !matches!(t, S::None | S::Self_ | S::MyDistributionGroups | S::MyDirectReports | S::MyExecutive | S::MailboxICanDelegate)
}

/// The write check of a cmdlet that reaches the groups a user manages (`MyDistributionGroups`): the group named by `-Identity`
/// must be inside one scope of every list (`RbacContext::parameter_scopes`).
// The `ADScope` check of the save (`ADScopeException`; lab `OwnedGroups.svc` `RemoveObjects` of a group the user does not
// manage, as the control panel words it).
async fn check_group_scope(
    store: &Store,
    env: &Env,
    rbac: &RbacContext,
    lists: &[Vec<crate::rbac_model::Scopes>],
    params: &[(String, Value)],
    kind: super::lookup::Scope,
) -> Result<(), CmdletError> {
    use crate::rbac_model::ScopeType as S;
    let refused = || failure(&Error::new(INSUFFICIENT_PERMISSIONS), Vec::new());
    // only one group named by a string is checked, so anything else is refused
    let Some(Value::Str(ident)) = params.iter().find(|(n, _)| n.eq_ignore_ascii_case("Identity")).map(|(_, v)| v) else { return Err(refused()) };
    let snap = crate::snapshot::Snapshot::build(store.directory_dump().await.map_err(|e| failure(&Error::from(e), Vec::new()))?);
    let ctx = Ctx { store, env, warnings: Vec::new(), caller: None };
    let id = match super::lookup::find_all(&ctx, &snap, ident, kind)[..] {
        // the identity names no group: the cmdlet reports that
        [] => return Ok(()),
        [Target::Group(id)] => id,
        _ => return Err(refused()),
    };
    let managed = snap.group_owners(id).iter().any(|t| matches!(t, ex_store::Trustee::Account(a) if *a == rbac.account));
    let holds = |t: S| is_wide(t) || (t == S::MyDistributionGroups && managed);
    if lists.iter().all(|l| l.iter().any(|s| holds(s.recipient_write))) {
        return Ok(());
    }
    Err(refused())
}

pub const INSUFFICIENT_PERMISSIONS: &str = "You have insufficient permissions. For assistance, contact your administrator.";

/// Runs a cmdlet for the user whose roles are `rbac`.
///
/// The cmdlet and the parameters given must be allowed by a role entry (`IsCmdletAllowedInScope`). When every entry that
/// allows it has a scope narrower than the organization (an end-user role: `Self`), the cmdlet works on the caller only:
/// an `Identity` that is not the caller is refused, and a missing one means the caller.
pub async fn invoke_as(store: &Store, env: &Env, rbac: &RbacContext, cmdlet: &str, params: &[(&str, Value)]) -> Result<Invocation, CmdletError> {
    if rbac.is_empty() {
        return Err(denied(no_role_assignments_message(&rbac.identity)));
    }
    let Some((canonical, spec)) = specs::find(cmdlet) else {
        return Err(denied(not_recognized(cmdlet)));
    };
    let names: Vec<String> = params
        .iter()
        .map(|(n, _)| spec.params.iter().find(|p| p.name.eq_ignore_ascii_case(n)).map_or_else(|| (*n).to_owned(), |p| p.name.to_owned()))
        .collect();
    let scopes = rbac.cmdlet_scopes(&format!("{DEFAULT_SNAPIN}\\{canonical}"), &names);
    if scopes.is_empty() {
        return Err(denied(not_recognized(canonical)));
    }
    let read = canonical.to_ascii_lowercase().starts_with("get-");
    let lists = rbac.parameter_scopes(&format!("{DEFAULT_SNAPIN}\\{canonical}"), &names);
    let unrestricted = if read {
        scopes.iter().any(|s| !matches!(s.recipient_read, crate::rbac_model::ScopeType::Self_ | crate::rbac_model::ScopeType::None | crate::rbac_model::ScopeType::NotApplicable))
    } else {
        lists.iter().all(|l| l.iter().any(|s| is_wide(s.recipient_write)))
    };
    let mut params: Vec<(String, Value)> = params.iter().map(|(n, v)| ((*n).to_owned(), v.clone())).collect();
    // cmdlets of the managed groups; without `-Identity` (`New-DistributionGroup`) there is no object to check yet
    let groups = !read && !unrestricted && lists.iter().flatten().any(|s| s.recipient_write == crate::rbac_model::ScopeType::MyDistributionGroups);
    if groups && spec.params.iter().any(|p| p.name == "Identity") {
        let kind = if canonical.ends_with("-DynamicDistributionGroup") { super::lookup::Scope::Ddg } else { super::lookup::Scope::Group };
        check_group_scope(store, env, rbac, &lists, &params, kind).await?;
    }
    let unrestricted = unrestricted || groups;
    let has_identity = spec.params.iter().any(|p| p.name == "Identity");
    // `Identity` of the retention tag cmdlets names a tag, not a mailbox. A user of an end-user role (`MyRetentionPolicies`,
    // scope Self) reads tags, and with `-Mailbox` reads and changes what his own mailbox is opted into.
    if !unrestricted && matches!(canonical, "Get-RetentionPolicyTag" | "Set-RetentionPolicyTag") {
        let mailbox = params.iter().find(|(n, _)| n.eq_ignore_ascii_case("Mailbox")).map(|(_, v)| v.clone());
        match mailbox {
            Some(Value::Str(m)) => {
                let snap = crate::snapshot::Snapshot::build(store.directory_dump().await.map_err(|e| failure(&Error::from(e), Vec::new()))?);
                let ctx = Ctx { store, env, warnings: Vec::new(), caller: None };
                let found = super::lookup::find_all(&ctx, &snap, &m, super::lookup::Scope::Recipient);
                if found.is_empty() || found.iter().any(|t| *t != Target::Account(rbac.account)) {
                    return Err(denied(not_recognized(canonical)));
                }
                if !read && names.iter().any(|n| !super::retention::MAILBOX_TASK_PARAMS.iter().any(|p| p.eq_ignore_ascii_case(n))) {
                    return Err(denied(not_recognized(canonical)));
                }
                return run(store, env, Some(rbac), cmdlet, params).await;
            }
            None if read => return run(store, env, Some(rbac), cmdlet, params).await,
            _ => return Err(denied(not_recognized(canonical))),
        }
    }
    // the `*-InboxRule` cmdlets take a rule identity (`<mailbox>\\<rule>`) and keep a `Self` caller to her mailbox themselves (`inboxrule::target`)
    if !unrestricted && has_identity && !canonical.ends_with("-InboxRule") && !canonical.ends_with("-MailboxFolder") && canonical != "Get-MessageCategory"
        // the delivery report cmdlets check the tracked mailbox themselves (`Utils.AccessCheck`; lab: a mailbox user who
        // names another mailbox gets that refusal). `Identity` of `Get-` is a report id.
        && !canonical.ends_with("-MessageTrackingReport")
    {
        let snap = crate::snapshot::Snapshot::build(store.directory_dump().await.map_err(|e| failure(&Error::from(e), Vec::new()))?);
        let caller = snap.account(rbac.account).map(|a| a.address.clone()).unwrap_or_default();
        // The mobile device cmdlets name their object by device identity or by `-Mailbox`: the scope is the mailbox the device
        // belongs to, and a device of another mailbox is as unknown as one that does not exist.
        if matches!(canonical, "Get-MobileDeviceStatistics" | "Clear-MobileDevice" | "Remove-MobileDevice" | "Get-ActiveSyncDeviceStatistics" | "Clear-ActiveSyncDevice" | "Remove-ActiveSyncDevice") {
            let ctx = Ctx { store, env, warnings: Vec::new(), caller: None };
            let find = |n: &str| params.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
            let own = |t: &[Target]| t.iter().all(|t| *t == Target::Account(rbac.account)) && !t.is_empty();
            match (find("Identity"), find("Mailbox")) {
                (None, None) => params.push((if canonical.ends_with("Statistics") { "Mailbox" } else { "Identity" }.into(), Value::Str(caller))),
                (None, Some(Value::Str(m))) if own(&super::lookup::find_all(&ctx, &snap, &m, super::lookup::Scope::Recipient)) => {}
                (Some(Value::Str(i)), None) => {
                    if super::mobile::device_owner(&ctx, &snap, &i).await != Some(rbac.account) {
                        return Err(failure(&Error::new(format!("The mobile device {i} cannot be found.")), Vec::new()));
                    }
                }
                _ => return Err(denied(not_recognized(canonical))),
            }
        } else {
        match params.iter().find(|(n, _)| n.eq_ignore_ascii_case("Identity")).map(|(_, v)| v.clone()) {
            None => params.push(("Identity".into(), Value::Str(caller))),
            Some(Value::Str(i)) => {
                let ctx = Ctx { store, env, warnings: Vec::new(), caller: None };
                let me = super::lookup::find_all(&ctx, &snap, &i, super::lookup::Scope::Recipient).into_iter().all(|t| t == Target::Account(rbac.account));
                let found = !super::lookup::find_all(&ctx, &snap, &i, super::lookup::Scope::Recipient).is_empty();
                if !(found && me) {
                    return Err(denied(not_recognized(canonical)));
                }
            }
            Some(_) => return Err(denied(not_recognized(canonical))),
        }
        }
    }
    run(store, env, Some(rbac), cmdlet, params).await
}
