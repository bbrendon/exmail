//! The workflow engine: activities run over the table, the cmdlets are called through [`Host`].
//!
//! Section 3 of `analysis/101-ecp-ddi-trace.md` has the branch list.
//! Default deny: a cmdlet whose RBAC string the caller does not satisfy is a fault (`CmdletAccessDeniedException`), never run.

#[path = "workflow/hooks.rs"]
pub mod hooks;
#[path = "workflow/delegation.rs"]
mod delegation;
mod mobile;
mod mobilepolicy;
#[path = "workflow/usage.rs"]
pub(crate) mod usage;
mod contact;
mod ddg;
mod resource;
mod mailuser;
mod bulkedit;
pub(crate) mod publicfolder;
mod password;
pub(crate) mod retention;
mod database;
#[path = "workflow/groups.rs"]
pub mod groups;
pub mod connectors;

use super::async_work::{Calculator, Progress};
use super::expr::{self, Compiled, ExprError, ExprHost, Scope};
use super::value::{Row, V};
use super::xaml::{self, Activity, CmdletActivity, ErrorBehavior, ParamType, Parameter, Service, ValueSpec, Variable, Verb, Workflow, WorkflowKind};
use ex_directory::shell::Value;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One output object of a cmdlet: its properties in the order the cmdlet gives them.
pub type Obj = Vec<(String, V)>;

#[derive(Debug, Default)]
pub struct CmdletOutput {
    pub objects: Vec<Obj>,
    pub warnings: Vec<String>,
    pub informations: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CmdletFailure {
    pub message: String,
    /// `ParameterBindingException.ParameterName` / `DataValidationException.PropertyName`.
    pub parameter: Option<String>,
    /// The object was not found (`ManagementObjectNotFoundException`): the error record has the help URL.
    pub not_found: bool,
    /// `ShouldContinueException`: the cmdlet asked a confirmation (`EcpHost.PromptForChoice`).
    pub prompt: bool,
    pub warnings: Vec<String>,
}

/// The cmdlet runner and the caller's role set.
pub trait Host: ExprHost + Sync {
    /// Runs a cmdlet as the caller (`invoke_as` with the caller's RBAC context in production).
    fn run<'a>(&'a self, cmdlet: &'a str, params: Vec<(String, Value)>) -> BoxFut<'a, Result<CmdletOutput, CmdletFailure>>;
    /// Settings of a cmdlet call the server does not carry out: dropped when they ask for what the server does anyway, an `Err` (the
    /// call is refused as a missing role is) when they ask for something else.
    fn adjust_params(&self, cmdlet: &str, params: &mut Vec<(String, Value)>) -> Result<(), ()> {
        connectors::refuse_unsupported(cmdlet, params)
    }
    /// The properties a new, empty object of the data type has (`NewDefaultObject`: the parameterless constructor of the type).
    fn default_object(&self, _type_name: &str) -> Obj {
        Vec::new()
    }
    /// The SID of the recipient with this GUID (`IADSecurityPrincipal.Sid`); `None` when it has none.
    fn recipient_sid<'a>(&'a self, _guid: &'a str) -> BoxFut<'a, Option<String>> {
        Box::pin(async { None })
    }
    /// The NetBIOS name of the logon domain (`CONTOSO`).
    fn netbios_domain(&self) -> String {
        String::new()
    }
    /// A UTC date text of the shell (`M/d/yyyy h:mm:ss tt`) in the user's time zone and date and time formats
    /// (`EcpDateTimeHelper.UtcToUserDateTimeString`).
    fn user_date_time(&self, _utc: String) -> BoxFut<'_, Option<String>> {
        Box::pin(async { None })
    }
}

/// An exception that ends the request as a JSON fault.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::enum_variant_names)]
pub enum Fault {
    /// `FaultException(message)`.
    Fault(String),
    /// Any other exception: plain WCF shape, `X-ECP-ERROR` is the exception type (or the mapped cause).
    Exception { ty: &'static str, message: String, cause: Option<&'static str> },
    /// The response cannot be serialized (a derived result type that is no known type of the contract): an empty 503.
    Unavailable,
}

impl Fault {
    pub fn denied() -> Fault {
        Fault::Exception { ty: "Microsoft.Exchange.Configuration.Authorization.CmdletAccessDeniedException", message: crate::fault::ACCESS_DENIED.to_owned(), cause: None }
    }
    pub fn expr(e: ExprError) -> Fault {
        if let ExprError::Fault(m) = e {
            return Fault::Fault(m);
        }
        Fault::Exception { ty: "Microsoft.Exchange.Management.ControlPanel.DDI.LambdaExpressionException", message: e.to_string(), cause: None }
    }
    pub fn unsupported(what: &str) -> Fault {
        Fault::Exception { ty: "System.NotSupportedException", message: format!("The DDI element '{what}' is not supported by this server."), cause: None }
    }
}

/// `ErrorRecord` of the answer.
#[derive(Debug, Clone, Default)]
pub struct ErrRec {
    pub message: String,
    pub property: Option<String>,
    pub help_url: Option<String>,
    pub should_continue: Option<Vec<String>>,
    pub last_output: Option<Vec<(String, V)>>,
    /// `ErrorRecord.TargetObject` (the typed services write it after the help URL).
    pub target: Option<String>,
}

/// The status report of one activity: `PowerShellResults` with the streams we merge.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub cmdlets: Vec<String>,
    pub errors: Vec<ErrRec>,
    pub warnings: Vec<String>,
    pub informations: Vec<String>,
}

struct Outcome {
    /// `RunResult.ErrorOccur`.
    error: bool,
    reports: Vec<Report>,
}

/// The object a cmdlet returned (`DataObjectStore`).
#[derive(Clone, Default)]
struct Data {
    value: Option<Obj>,
    list: Option<Vec<Obj>>,
}

pub struct Engine<'a> {
    pub svc: &'a Service,
    host: &'a dyn Host,
    /// Table columns in order (variables, `IsReadOnly`, `Foreach` items).
    pub columns: Vec<String>,
    pub input: Row,
    pub rows: Vec<Row>,
    /// `DataObjectStore.ModifiedColumns`.
    pub modified: Vec<String>,
    pub is_list: bool,
    pub is_get_for_new: bool,
    objects: HashMap<String, Data>,
    cache: HashMap<String, Arc<Compiled>>,
    /// `EacHttpContext.ShouldContinueContext.CmdletsPrompted`.
    prompted: Option<Vec<String>>,
    result_size: i64,
    /// Cmdlets that rejected the automatic `-ResultSize` (`GetListCmdlet.unsupportedCmdlets`).
    no_result_size: Vec<String>,
    started: usize,
    /// What the cmdlet of the running activity returned (`PowerShellResults.Output` of a `PostAction` that takes `results`).
    hook_objects: Vec<Obj>,
    /// The `ProgressRecord` of a workflow that runs in the background (`WSDataHandler.Execute`).
    pub progress: Option<Arc<std::sync::Mutex<Progress>>>,
}

/// Bound on activities run for one request (a malformed XAML must not loop; the original has no loops except `Foreach` over a bounded collection).
const MAX_STEPS: usize = 20_000;
const MAX_DEPTH: usize = 24;

impl<'a> Engine<'a> {
    pub fn new(svc: &'a Service, host: &'a dyn Host) -> Engine<'a> {
        let mut columns: Vec<String> = svc.variables.iter().map(|v| v.name.clone()).collect();
        if !columns.iter().any(|c| c.eq_ignore_ascii_case("IsReadOnly")) {
            columns.push("IsReadOnly".into());
        }
        for c in xaml::extended_columns(svc) {
            if !columns.iter().any(|x| x.eq_ignore_ascii_case(&c)) {
                columns.push(c);
            }
        }
        let mut e = Engine {
            svc,
            host,
            columns,
            input: Row::default(),
            rows: Vec::new(),
            modified: Vec::new(),
            is_list: false,
            is_get_for_new: false,
            objects: svc.data_objects.iter().map(|d| (d.name.clone(), Data::default())).collect(),
            cache: HashMap::new(),
            prompted: None,
            result_size: -1,
            no_result_size: Vec::new(),
            progress: None,
            started: 0,
            hook_objects: Vec::new(),
        };
        e.input = e.new_row();
        e
    }

    /// `Table.NewRow()`: the constant `Value` of a variable is the column default.
    fn new_row(&self) -> Row {
        let mut r = Row::default();
        for v in &self.svc.variables {
            if let Some(ValueSpec::Text(t)) = &v.value {
                r.set(&v.name, coerce(v, V::Str(t.clone())));
            }
        }
        r
    }

    pub fn has_column(&self, name: &str) -> bool {
        self.columns.iter().any(|c| c.eq_ignore_ascii_case(name))
    }

    fn variable_of(&self, col: &str) -> Option<&'a Variable> {
        self.svc.variable(col)
    }

    /// `WSDataHandler.InputValue` + `SetModifiedColumns`: only a column of the schema is taken, anything else is ignored.
    pub fn input_value(&mut self, col: &str, v: V) -> Result<bool, Fault> {
        let Some(real) = self.columns.iter().find(|c| c.eq_ignore_ascii_case(col)).cloned() else { return Ok(false) };
        if let Some(var) = self.variable_of(&real) {
            if let Some(c) = var.in_conv.as_deref().filter(|c| !hooks::converter_known(c)) {
                return Err(Fault::unsupported(&format!("converter {c} of variable {}", var.name)));
            }
            if let Some(c) = &var.other_conv {
                return Err(Fault::unsupported(&format!("converter {c} of variable {}", var.name)));
            }
        }
        // `DataColumn`: a text that is no `Boolean` cannot be stored, and the request ends there (lab text).
        if let Some(var) = self.variable_of(&real)
            && var.ty.as_deref() == Some("Boolean")
            && let V::Str(t) = &v
            && !t.is_empty()
            && !t.trim().eq_ignore_ascii_case("true")
            && !t.trim().eq_ignore_ascii_case("false")
        {
            return Err(Fault::Fault(format!("String was not recognized as a valid Boolean.Couldn't store <{t}> in {real} Column.  Expected type is Boolean.")));
        }
        let v = match self.variable_of(&real) {
            Some(var) => coerce(var, v),
            None => v,
        };
        self.input.set(&real, v);
        if !self.modified.contains(&real) {
            self.modified.push(real);
        }
        Ok(true)
    }

    /// `WSDataHandler.InputIdentity`: one identity is the value, several are an array; none leaves the cell empty. Not a modified column.
    pub fn input_identity(&mut self, ids: Vec<V>) {
        if !self.has_column("Identity") {
            return;
        }
        match ids.len() {
            0 => {}
            1 => self.input.set("Identity", ids.into_iter().next().unwrap_or(V::Null)),
            _ => self.input.set("Identity", V::List(ids)),
        }
    }

    /// The cmdlets that asked a confirmation before and the one of this run (`ShouldContinueContext.CmdletsPrompted`).
    pub fn prompted(&self) -> Vec<String> {
        self.prompted.clone().unwrap_or_default()
    }

    /// `ShouldContinue` and `LastErrorContext` of the input (`CmdletActivity.GetEffectiveParameters`).
    fn init_should_continue(&mut self) {
        if self.input.get("ShouldContinue").as_bool() == Some(true)
            && let V::Obj(o) = self.input.get("LastErrorContext")
            && let Some((_, V::List(l))) = o.iter().find(|(k, _)| k.eq_ignore_ascii_case("CmdletsPrompted"))
        {
            self.prompted = Some(l.iter().map(V::to_text).collect());
        }
    }

    fn compiled(&mut self, text: &str) -> Result<Arc<Compiled>, Fault> {
        if let Some(c) = self.cache.get(text) {
            return Ok(c.clone());
        }
        let c = Arc::new(expr::compile(text).map_err(Fault::expr)?);
        if self.cache.len() < 4096 {
            self.cache.insert(text.to_owned(), c.clone());
        }
        Ok(c)
    }

    /// `DDIHelper.GetLambdaExpressionDataRow`: the table row, when there is exactly one.
    fn lambda_row(&self) -> Option<&Row> {
        (self.rows.len() == 1).then(|| &self.rows[0])
    }

    fn eval_text(&mut self, text: &str) -> Result<V, Fault> {
        let c = self.compiled(text)?;
        c.eval(&Scope { row: self.lambda_row(), input: &self.input, host: self.host }).map_err(Fault::expr)
    }

    fn eval_row(&mut self, text: &str, row: &Row) -> Result<V, Fault> {
        let c = self.compiled(text)?;
        c.eval(&Scope { row: Some(row), input: &self.input, host: self.host }).map_err(Fault::expr)
    }

    /// `DDIHelper.GetVariableValue(modifiedColumns, name, input, table, isGetListWorkflow)`.
    fn variable_value(&self, name: &str) -> Result<V, Fault> {
        if self.modified.iter().any(|m| m.eq_ignore_ascii_case(name)) {
            let v = self.input.get(name);
            if v != V::Null || self.is_list {
                return Ok(v);
            }
        }
        match self.lambda_single() {
            Some(r) => Ok(r.get(name)),
            None => Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Operation is not valid due to the current state of the object.".into(), cause: None }),
        }
    }

    fn lambda_single(&self) -> Option<&Row> {
        (self.rows.len() == 1).then(|| &self.rows[0])
    }

    fn spec_value(&mut self, spec: &ValueSpec) -> Result<V, Fault> {
        match spec {
            ValueSpec::Text(t) => Ok(V::Str(t.clone())),
            ValueSpec::Expr(e) => self.eval_text(e),
            ValueSpec::VarRef { variable, use_input } => {
                if *use_input {
                    Ok(self.input.get(variable))
                } else {
                    match self.lambda_single() {
                        Some(r) => Ok(r.get(variable)),
                        None => Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Operation is not valid due to the current state of the object.".into(), cause: None }),
                    }
                }
            }
            ValueSpec::Unsupported(n) => Err(Fault::unsupported(n)),
        }
    }

    /// `Parameter.ConvertToParameterValue`.
    fn param_value(&mut self, p: &Parameter) -> Result<V, Fault> {
        match &p.value {
            None => self.variable_value(p.variable()),
            Some(spec) => self.spec_value(spec),
        }
    }

    /// `Parameter.IsRunnable`.
    fn param_runnable(&mut self, p: &Parameter) -> Result<bool, Fault> {
        if p.ty == ParamType::RunOnModified {
            match &p.value {
                Some(ValueSpec::VarRef { variable, .. }) => {
                    if !self.is_modified(variable) {
                        return Ok(false);
                    }
                }
                Some(ValueSpec::Expr(e)) => {
                    let c = self.compiled(e)?;
                    if !c.dependent.iter().any(|d| self.is_modified(d)) {
                        return Ok(false);
                    }
                }
                Some(_) => {}
                None => {
                    if !self.is_modified(p.variable()) {
                        return Ok(false);
                    }
                }
            }
        }
        if let Some(cond) = p.condition.as_deref().filter(|c| !c.is_empty()) {
            return match self.eval_text(cond)? {
                V::Bool(b) => Ok(b),
                _ => Err(Fault::Exception { ty: "System.InvalidCastException", message: "Specified cast is not valid.".into(), cause: None }),
            };
        }
        Ok(true)
    }

    fn is_modified(&self, name: &str) -> bool {
        self.modified.iter().any(|m| m.eq_ignore_ascii_case(name))
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Workflow

    /// `WSDataHandler.Execute` -> `ExecuteCore` -> `Workflow.Run`: the merged reports of the activities.
    pub async fn run_workflow(&mut self, w: &Workflow, list: bool) -> Result<Vec<Report>, Fault> {
        self.is_list = list;
        self.is_get_for_new = w.kind == WorkflowKind::GetObjectForNew;
        self.init_should_continue();
        if !list {
            // `Row.ItemArray = Input.ItemArray`.
            self.rows = vec![self.input.clone()];
        } else {
            self.rows.clear();
        }
        let mut reports = Vec::new();
        for a in &w.activities {
            if let Some(out) = self.run_activity(a, 0).await? {
                reports.extend(out.reports);
                if out.error && a.error_behavior() == ErrorBehavior::Stop {
                    break;
                }
            }
        }
        Ok(reports)
    }

    /// `GetListWorkflow.GetResultSizeInt32`: the workflow clone always carries the default size (`GetListWorkflow(GetListWorkflow)`
    /// resets `ResultSize` unless this is a CSV export), so the XAML attribute never counts.
    pub fn set_result_size(&mut self, n: i64) {
        self.result_size = n;
    }

    fn run_activity<'b>(&'b mut self, a: &'b Activity, depth: usize) -> BoxFut<'b, Result<Option<Outcome>, Fault>> {
        Box::pin(async move {
            self.started += 1;
            if self.started > MAX_STEPS || depth > MAX_DEPTH {
                return Err(Fault::Exception { ty: "System.InvalidOperationException", message: "The workflow is too large.".into(), cause: None });
            }
            match a {
                Activity::Unsupported { what } => Err(Fault::unsupported(what)),
                Activity::Cmdlet(c) => self.run_cmdlet(c).await,
                Activity::DatabaseDetails { command } => self.run_database_details(command).await,
                Activity::BackLink { command, link_property, output, identity_variable, error_behavior } => self.run_back_link(command, link_property, output, identity_variable, *error_behavior).await,
                Activity::Hooked { pre, inner } => {
                    self.run_hook(pre).await?;
                    self.run_activity(inner, depth + 1).await
                }
                Activity::Assign { variable, value } => {
                    if self.rows.is_empty() {
                        return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
                    }
                    let v = match value {
                        ValueSpec::Expr(e) => self.eval_text(e)?,
                        ValueSpec::Text(t) => V::Str(t.clone()),
                        other => self.spec_value(other)?,
                    };
                    self.set_cell(0, variable, v);
                    Ok(Some(Outcome { error: false, reports: Vec::new() }))
                }
                Activity::NewDefaultObject { data_objects, defaults, post_action } => {
                    // The dummy data objects: exmail has no .NET default constructors, so they start empty.
                    let names: Vec<String> = match data_objects {
                        Some(n) if !n.is_empty() => n.split(',').map(|s| s.trim().to_owned()).collect(),
                        _ => self.svc.data_objects.iter().map(|d| d.name.clone()).collect(),
                    };
                    for n in names {
                        let ty = self.svc.data_object(&n).map(|d| d.type_name.clone());
                        if let Some(ty) = ty
                            && let Some(d) = self.objects.get_mut(&n)
                        {
                            *d = Data { value: Some(self.host.default_object(&ty)), list: None };
                            self.update_table(&n, true);
                        }
                    }
                    if self.rows.is_empty() {
                        return Err(Fault::Exception { ty: "System.IndexOutOfRangeException", message: "There is no row at position 0.".into(), cause: None });
                    }
                    self.apply_defaults(0, defaults)?;
                    if let Some(h) = post_action.as_deref() {
                        self.run_hook(h).await?;
                    }
                    Ok(Some(Outcome { error: false, reports: Vec::new() }))
                }
                Activity::If { condition, then, otherwise, .. } => {
                    let cond = match self.eval_text(condition)? {
                        V::Bool(b) => b,
                        _ => return Err(Fault::Exception { ty: "System.InvalidCastException", message: "Specified cast is not valid.".into(), cause: None }),
                    };
                    self.run_branch(cond, then.as_deref(), otherwise.as_deref(), depth).await
                }
                Activity::IfInRole { role, then, otherwise, .. } => {
                    let cond = role.split(',').any(|r| self.host.is_in_role(r));
                    self.run_branch(cond, then.as_deref(), otherwise.as_deref(), depth).await
                }
                Activity::Sequence { body, error_behavior } => {
                    let mut reports = Vec::new();
                    let mut error = false;
                    for c in body {
                        if let Some(o) = self.run_activity(c, depth + 1).await? {
                            reports.extend(o.reports);
                            if o.error && *error_behavior == ErrorBehavior::Stop && c.error_behavior() == ErrorBehavior::Stop {
                                error = true;
                                break;
                            }
                        }
                    }
                    Ok(Some(Outcome { error, reports }))
                }
                Activity::Pipeline { get, set, .. } => self.run_pipeline(get, set).await,
                Activity::Foreach { collection, item, failed, body, error_behavior } => {
                    if self.rows.len() != 1 {
                        return Err(Fault::Exception { ty: "System.InvalidOperationException", message: "Operation is not valid due to the current state of the object.".into(), cause: None });
                    }
                    let items = match self.variable_value(collection)? {
                        V::List(l) => l,
                        _ => Vec::new(),
                    };
                    // `Foreach.IsRunnable`: an empty or missing collection is not run.
                    if items.is_empty() {
                        return Ok(None);
                    }
                    let mut reports = Vec::new();
                    let mut failures = Vec::new();
                    let mut error = false;
                    for it in items {
                        self.set_cell(0, item, it.clone());
                        if let Some(o) = self.run_activity(body, depth + 1).await? {
                            reports.extend(o.reports);
                            if o.error {
                                failures.push(it);
                                if *error_behavior == ErrorBehavior::Stop && body.error_behavior() == ErrorBehavior::Stop {
                                    error = true;
                                    break;
                                }
                            }
                        }
                    }
                    if let Some(f) = failed.as_deref().filter(|f| !f.is_empty()) {
                        self.set_cell(0, f, V::List(failures));
                    }
                    Ok(Some(Outcome { error, reports }))
                }
            }
        })
    }

    /// `BranchActivity.Run`, including its order of tests: a true condition whose `Then` is not runnable falls to `Else`.
    async fn run_branch(&mut self, cond: bool, then: Option<&Activity>, otherwise: Option<&Activity>, depth: usize) -> Result<Option<Outcome>, Fault> {
        if cond
            && let Some(t) = then
            && let Some(o) = self.run_activity(t, depth + 1).await?
        {
            return Ok(Some(o));
        }
        if let Some(e) = otherwise
            && let Some(o) = self.run_activity(e, depth + 1).await?
        {
            return Ok(Some(o));
        }
        Ok(Some(Outcome { error: false, reports: Vec::new() }))
    }

    fn set_cell(&mut self, row: usize, col: &str, v: V) {
        let name = self.columns.iter().find(|c| c.eq_ignore_ascii_case(col)).cloned().unwrap_or_else(|| col.to_owned());
        let v = match self.variable_of(&name) {
            Some(var) => coerce(var, v),
            None => v,
        };
        if let Some(r) = self.rows.get_mut(row) {
            r.set(&name, v);
        }
    }

    /// `NewDefaultObject.SetDefaultValues`.
    fn apply_defaults(&mut self, row: usize, defaults: &[xaml::Set]) -> Result<(), Fault> {
        for s in defaults {
            let v = match &s.value {
                ValueSpec::Expr(e) => {
                    let r = self.rows.get(row).cloned().unwrap_or_default();
                    let table_row = (self.rows.len() == 1).then_some(r);
                    let c = self.compiled(e)?;
                    c.eval(&Scope { row: table_row.as_ref(), input: &self.input, host: self.host }).map_err(Fault::expr)?
                }
                other => self.spec_value(other)?,
            };
            self.set_cell(row, &s.variable, v);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Cmdlets

    fn command_text(&self, c: &CmdletActivity) -> Result<String, Fault> {
        if let Some(t) = c.command_text.as_deref().filter(|t| !t.is_empty()) {
            return Ok(t.to_owned());
        }
        let name = c.data_object.as_deref().unwrap_or("");
        let d = self.svc.data_object(name).ok_or_else(|| Fault::Exception { ty: "System.Collections.Generic.KeyNotFoundException", message: "The given key was not present in the dictionary.".into(), cause: None })?;
        Ok(format!("{}{}", c.verb.prefix(), d.type_name))
    }

    /// `GetEffectiveParameters` of each activity type plus the implicit parameters of `DoPreRunCore`/`BuildParameters`.
    fn effective_params(&mut self, c: &CmdletActivity, cmd: &str) -> Vec<Parameter> {
        let mut ps: Vec<Parameter> = c.parameters.clone();
        let has = |ps: &Vec<Parameter>, n: &str| ps.iter().any(|p| p.name == n);
        match c.verb {
            Verb::Get => {
                if !c.singleton && !has(&ps, &c.identity_name) {
                    ps.push(xaml::identity_parameter(c));
                }
            }
            Verb::Set => {
                if !c.singleton && !has(&ps, &c.identity_name) {
                    ps.push(xaml::identity_parameter(c));
                }
                for prop in self.modified_properties(c.data_object.as_deref()) {
                    if !c.identity_name.eq_ignore_ascii_case(&prop) && !has(&ps, &prop) {
                        ps.push(Parameter { name: prop.clone(), reference: Some(prop), value: None, ty: ParamType::Mandatory, condition: None });
                    }
                }
            }
            Verb::Remove | Verb::Enable | Verb::Disable => {
                // `PipelineCmdlet.DoPreRunCore`: an `Identity[]` input is piped instead.
                let piped = matches!(self.input.get(&c.identity_variable), V::List(_));
                if !c.singleton && !piped && !has(&ps, &c.identity_name) {
                    ps.push(xaml::identity_parameter(c));
                }
            }
            Verb::GetList => {
                if self.result_size > 0 && !has(&ps, "ResultSize") && !self.no_result_size.iter().any(|n| n.eq_ignore_ascii_case(cmd)) {
                    let probe = format!("{cmd}?ResultSize");
                    if self.host.is_in_role(&probe) {
                        ps.push(Parameter { name: "ResultSize".into(), reference: None, value: Some(ValueSpec::Text(self.result_size.to_string())), ty: ParamType::Mandatory, condition: None });
                    }
                }
            }
            Verb::New | Verb::Add | Verb::Raw => {}
        }
        // `ShouldContinueContext`: the command asked before, the second request carries `Force`.
        if let Some(prompted) = &self.prompted
            && prompted.iter().any(|p| p == cmd)
            && !ps.iter().any(|p| p.name.eq_ignore_ascii_case(&c.should_continue_param))
        {
            ps.push(xaml::switch_parameter(&c.should_continue_param));
        }
        ps
    }

    /// `DataObjectStore.GetModifiedPropertiesBasedOnDataObject`.
    fn modified_properties(&self, data_object: Option<&str>) -> Vec<String> {
        let Some(d) = data_object else { return Vec::new() };
        self.modified
            .iter()
            .filter_map(|m| self.variable_of(m))
            .filter(|v| v.data_object.as_deref() == Some(d) && !v.ignore_change_tracking)
            .map(|v| v.mapping_property().to_owned())
            .collect()
    }

    async fn run_cmdlet(&mut self, c: &CmdletActivity) -> Result<Option<Outcome>, Fault> {
        // `CmdletActivity.RunCore`: the `PreAction` code-behind runs before the command is built.
        if let Some(h) = c.pre_action.as_deref() {
            self.run_hook(h).await?;
        }
        let cmd = self.command_text(c)?;
        let effective = self.effective_params(c, &cmd);
        // `GetParametersToInvoke`: the runnable parameters (and, for Set, the implicit ones are already part of the list).
        let mut to_invoke = Vec::new();
        for p in effective {
            if self.param_runnable(&p)? {
                to_invoke.push(p);
            }
        }
        // `SetCmdlet.IsToExecuteCmdlet`: a Set with nothing but the identity runs only when forced.
        if c.verb == Verb::Set && to_invoke.len() == 1 && to_invoke[0].name == c.identity_name && !c.force_execution {
            return Ok(None);
        }
        // `CmdletActivity.IsRunnable`: the RBAC string, without the `Force` parameter.
        let names: Vec<&str> = to_invoke.iter().map(|p| p.name.as_str()).filter(|n| !n.eq_ignore_ascii_case(&c.should_continue_param)).collect();
        let rbac = if names.is_empty() { cmd.clone() } else { format!("{cmd}?{}", names.join("&")) };
        if !self.host.is_in_role(&rbac) {
            return Err(Fault::denied());
        }
        // `BuildCommand`.
        let mut params: Vec<(String, Value)> = Vec::new();
        let mut identities: Option<Vec<V>> = None;
        for p in &to_invoke {
            match p.ty {
                ParamType::Switch => params.push((p.name.clone(), Value::Bool(true))),
                ParamType::Mandatory | ParamType::RunOnModified => {
                    let v = self.param_value(p)?;
                    params.push((p.name.clone(), v.to_param()));
                }
            }
        }
        // `PipelineCmdlet` (`SetCmdlet`, `RemoveCmdlet`, `EnableCmdlet`, `DisableCmdlet`): an array of identities is piped.
        let piped = matches!(c.verb, Verb::Set | Verb::Remove | Verb::Enable | Verb::Disable) && !c.singleton;
        if piped && let V::List(ids) = self.input.get(&c.identity_variable) {
            identities = Some(ids);
        }
        // `AsyncServiceManager.RegisterPowerShellToActivity` -> `ProgressCalculator.SetPipelineInput`.
        let progress = self.progress.clone().filter(|_| piped);
        if let Some(p) = &progress {
            let mut p = p.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // One identity is not piped, and the lab counts nothing for it.
            if p.calculator == Calculator::BulkEdit
                && let V::List(l) = self.input.get(&c.identity_variable)
                && l.len() > 1
            {
                p.max_count += l.len();
            }
        }
        if self.host.adjust_params(&cmd, &mut params).is_err() {
            return Err(Fault::denied());
        }
        let mut report = Report { cmdlets: vec![cmd.clone()], ..Default::default() };
        let mut last: Option<CmdletOutput> = None;
        let runs: Vec<Option<V>> = match identities {
            // `PipelineCmdlet.Run`: the identities are piped; an empty array is `InvalidOperationException` in Exchange only
            // after the pipeline is built, the lab shows the cmdlet run without an identity (`n-remove-empty`).
            Some(ids) if !ids.is_empty() => ids.into_iter().map(Some).collect(),
            Some(_) => {
                params.push((c.identity_name.clone(), Value::Null));
                vec![None]
            }
            None => vec![None],
        };
        let mut had_error = false;
        let mut retry_without_size = false;
        'runs: for id in runs {
            let mut p = params.clone();
            if let Some(id) = id {
                p.retain(|(n, _)| !n.eq_ignore_ascii_case(&c.identity_name));
                p.push((c.identity_name.clone(), id.to_param()));
            }
            loop {
                match self.host.run(&cmd, p.clone()).await {
                    Ok(out) => {
                        report.warnings.extend(out.warnings.iter().cloned());
                        report.informations.extend(out.informations.iter().cloned());
                        last = Some(out);
                        if let Some(p) = &progress {
                            let mut p = p.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            if p.reports(&cmd) {
                                p.event(None);
                            }
                        }
                        break;
                    }
                    Err(f) => {
                        // `GetListCmdlet`: the automatic `ResultSize` is dropped for a cmdlet that does not take it.
                        if c.verb == Verb::GetList
                            && f.parameter.as_deref().is_some_and(|x| x.eq_ignore_ascii_case("ResultSize"))
                            && p.iter().any(|(n, _)| n == "ResultSize")
                            && !c.parameters.iter().any(|x| x.name == "ResultSize")
                        {
                            p.retain(|(n, _)| n != "ResultSize");
                            retry_without_size = true;
                            continue;
                        }
                        report.warnings.extend(f.warnings.iter().cloned());
                        let record = error_record(&f, &cmd);
                        let mut drained = false;
                        if let Some(p) = &progress {
                            let mut p = p.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            drained = p.reports(&cmd);
                            if drained {
                                p.event(Some(record.clone()));
                            }
                        }
                        if !drained {
                            report.errors.push(record);
                        }
                        had_error = true;
                        if piped {
                            // Each identity is its own pipeline run; the others are still attempted.
                            continue 'runs;
                        }
                        break 'runs;
                    }
                }
            }
        }
        if retry_without_size {
            self.no_result_size.push(cmd.clone());
        }
        if !had_error {
            let last = last.unwrap_or_default();
            self.hook_objects = last.objects.clone();
            self.consume_output(c, last)?;
            if let Some(h) = c.post_action.as_deref() {
                self.run_hook(h).await?;
            }
        }
        // `ResourceMailbox.SetObjectPostAction` runs after the command whatever its outcome and reads its errors.
        if had_error && self.svc.class == "ResourceMailbox" && c.post_action.as_deref().is_some_and(|h| h.eq_ignore_ascii_case("SetObjectPostAction")) {
            self.resource_set_object_post_action(&mut report);
        }
        // `GetStatusReport`.
        match c.error_behavior {
            ErrorBehavior::SilentlyContinue => report.errors.clear(),
            ErrorBehavior::ErrorAsWarning if !report.errors.is_empty() => {
                let msgs: Vec<String> = report.errors.drain(..).map(|e| e.message).collect();
                report.warnings.extend(msgs);
            }
            _ => {}
        }
        Ok(Some(Outcome { error: had_error, reports: vec![report] }))
    }

    /// `Pipeline.Run`: each command is built from its declared parameters only (`CmdletActivity.BuildCommand` takes
    /// `GetEffectiveParameters`, so no identity, no modified properties and no RBAC question of the activity are added;
    /// the cmdlets check the caller themselves), and what the first returns is the second's `-Identity`, object by object.
    async fn run_pipeline(&mut self, get: &CmdletActivity, set: &CmdletActivity) -> Result<Option<Outcome>, Fault> {
        let mut built = Vec::new();
        for c in [get, set] {
            let cmd = self.command_text(c)?;
            let mut params: Vec<(String, Value)> = Vec::new();
            for p in &c.parameters {
                if !self.param_runnable(p)? {
                    continue;
                }
                match p.ty {
                    ParamType::Switch => params.push((p.name.clone(), Value::Bool(true))),
                    ParamType::Mandatory | ParamType::RunOnModified => {
                        let v = self.param_value(p)?;
                        params.push((p.name.clone(), v.to_param()));
                    }
                }
            }
            if self.host.adjust_params(&cmd, &mut params).is_err() {
                return Err(Fault::denied());
            }
            built.push((cmd, params));
        }
        let [(get_cmd, get_params), (set_cmd, set_params)] = <[_; 2]>::try_from(built).map_err(|_| Fault::denied())?;
        let mut report = Report { cmdlets: vec![get_cmd.clone(), set_cmd.clone()], ..Default::default() };
        let mut had_error = false;
        match self.host.run(&get_cmd, get_params).await {
            Ok(out) => {
                report.warnings.extend(out.warnings);
                report.informations.extend(out.informations);
                for obj in out.objects {
                    let Some(id) = object_value(&obj, "Identity") else { continue };
                    let mut p = set_params.clone();
                    p.push((set.identity_name.clone(), id.to_param()));
                    match self.host.run(&set_cmd, p).await {
                        Ok(o) => {
                            report.warnings.extend(o.warnings);
                            report.informations.extend(o.informations);
                        }
                        // A non-terminating error of one object: the others are still processed.
                        Err(f) => {
                            report.warnings.extend(f.warnings.iter().cloned());
                            report.errors.push(error_record(&f, &set_cmd));
                            had_error = true;
                        }
                    }
                }
            }
            Err(f) => {
                report.warnings.extend(f.warnings.iter().cloned());
                report.errors.push(error_record(&f, &get_cmd));
                had_error = true;
            }
        }
        match set.error_behavior {
            ErrorBehavior::SilentlyContinue => report.errors.clear(),
            ErrorBehavior::ErrorAsWarning if !report.errors.is_empty() => {
                let msgs: Vec<String> = report.errors.drain(..).map(|e| e.message).collect();
                report.warnings.extend(msgs);
            }
            _ => {}
        }
        Ok(Some(Outcome { error: had_error, reports: vec![report] }))
    }

    /// `OutputObjectCmdlet.Run` / `GetListCmdlet.Run`: what the cmdlet returned goes into the data object and the table.
    fn consume_output(&mut self, c: &CmdletActivity, out: CmdletOutput) -> Result<(), Fault> {
        match c.verb {
            Verb::GetList => {
                for obj in &out.objects {
                    let mut row = self.new_row();
                    for col in self.columns.clone() {
                        let Some(var) = self.variable_of(&col) else { continue };
                        if var.persist_whole_object {
                            row.set(&col, whole_object(obj));
                        } else if let Some(v) = object_value(obj, var.mapping_property()) {
                            row.set(&col, coerce(var, v));
                        }
                    }
                    self.rows.push(row);
                    let idx = self.rows.len() - 1;
                    self.apply_defaults(idx, &c.default_values)?;
                }
            }
            Verb::Raw => {
                if let Some(name) = c.data_object.as_deref().filter(|n| !n.is_empty()) {
                    self.objects.insert(name.to_owned(), Data { value: None, list: Some(out.objects) });
                }
            }
            Verb::Get | Verb::New => {
                let Some(name) = c.data_object.as_deref().filter(|n| !n.is_empty()) else { return Ok(()) };
                let is_object_type = self.svc.data_object(name).is_some_and(|d| d.type_name == "Object");
                let mut data = Data::default();
                if is_object_type {
                    data.list = Some(out.objects);
                } else if out.objects.len() == 1 {
                    data.value = out.objects.into_iter().next();
                }
                self.objects.insert(name.to_owned(), data);
                self.update_table(name, c.fill_all_columns);
            }
            _ => {}
        }
        Ok(())
    }

    /// `WSSingleObjectDataHandler.UpdateTable`.
    fn update_table(&mut self, target: &str, fill_all: bool) {
        let Some(data) = self.objects.get(target).cloned() else { return };
        if self.rows.is_empty() {
            return;
        }
        // A data object of type `Object` holds the objects the cmdlet returned: a variable that persists the whole object gets them all
        // (`MobileDeviceStatistics`: the devices of the mailbox, none is an empty list).
        if let (Some(list), None) = (&data.list, &data.value) {
            for col in self.columns.clone() {
                if let Some(var) = self.variable_of(&col)
                    && var.persist_whole_object
                    && var.data_object.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(target))
                {
                    self.rows[0].set(&col, V::List(list.iter().cloned().map(V::Obj).collect()));
                }
            }
            return;
        }
        let Some(obj) = data.value else { return };
        for col in self.columns.clone() {
            let Some(var) = self.variable_of(&col) else { continue };
            let Some(dn) = var.data_object.as_deref() else { continue };
            if !(fill_all || dn.eq_ignore_ascii_case(target)) {
                continue;
            }
            // The variable reads the data object it is mapped to (`DataObjectStore.GetValue(target, MappingProperty)`).
            let v = if var.persist_whole_object { whole_object(&obj) } else { object_value(&obj, var.mapping_property()).unwrap_or(V::Null) };
            if !self.is_get_for_new || !v.is_empty_value() {
                let v = coerce(var, v);
                self.rows[0].set(&col, v);
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Reading the table back

    /// `AutomatedDataHandlerBase.FillColumnsBasedOnLambdaExpression` + `DDIHelper.PrepareVariableForSerialization` for the columns asked.
    pub async fn extract_row(&mut self, idx: usize, cols: &[String]) -> Result<Vec<(String, V)>, Fault> {
        let mut out = Vec::new();
        for col in cols {
            let Some(var) = self.variable_of(col) else {
                // The `IsReadOnly` column every table carries (`DataTable` of `DDIHelper`): false unless a workflow set it.
                if col.eq_ignore_ascii_case("IsReadOnly") && idx < self.rows.len() {
                    let v = self.rows[idx].get(col);
                    out.push((col.clone(), if v == V::Null { V::Bool(false) } else { v }));
                }
                continue;
            };
            if let Some(ValueSpec::Expr(e)) = &var.value {
                let row = self.rows[idx].clone();
                let v = self.eval_row(e, &row)?;
                self.rows[idx].set(col, v);
            }
            let mut v = self.rows[idx].get(col);
            if let Some(c) = &var.other_conv {
                return Err(Fault::unsupported(&format!("converter {c} of variable {}", var.name)));
            }
            if let Some(c) = var.out_conv.as_deref() {
                v = self.convert_output(c, v).await?;
            }
            // An address list of a data object without a converter is an `EmailAddressList` on the wire (lab: MailContact.xaml).
            if var.out_conv.is_none() && var.data_object.is_some() && var.mapping_property() == "EmailAddresses"
                && let V::List(l) = &v
                && l.iter().all(|a| matches!(a, V::Str(s) if s.contains(':')))
            {
                v = V::List(hooks::email_address_items(l));
            }
            match var.ty.as_deref() {
                Some("Boolean") if v == V::Null => v = V::Bool(false),
                Some("String") if v == V::Null => v = V::Str(String::new()),
                // A `String` variable over a numeric property is sent as text (lab: ResourceMailboxService `BookingWindowInDays`).
                Some("String") if matches!(v, V::Int(_)) => v = V::Str(v.to_text()),
                // An untyped variable of a data object takes the column type of the property (lab: an unset text attribute of a
                // `User`/`Contact` is an empty string, `Manager` and `CountryOrRegion` stay null).
                None if v == V::Null && var.data_object.is_some() && is_text_attribute(var.mapping_property()) => v = V::Str(String::new()),
                // A data object the workflow never filled is a default instance of its type: a `bool` property is false (lab: the `Mailbox`
                // of SharedMailboxService `New` shows `UMEnabled` false, `ADUserSchema.UMEnabled` is a `bool`).
                None if v == V::Null && var.data_object.is_some() && var.mapping_property().eq_ignore_ascii_case("UMEnabled") => v = V::Bool(false),
                _ => {}
            }
            out.push((col.clone(), v));
        }
        Ok(out)
    }

    pub fn row_value(&self, idx: usize, col: &str) -> V {
        self.rows.get(idx).map(|r| r.get(col)).unwrap_or(V::Null)
    }

    /// The output columns: those of the output list (all when there is none).
    pub fn output_columns(&self, output: &Option<Vec<String>>) -> Vec<String> {
        self.columns.iter().filter(|c| output.as_ref().is_none_or(|o| o.iter().any(|x| x.eq_ignore_ascii_case(c)))).cloned().collect()
    }

    /// `Parameter` check used by the read-only computation: would a cmdlet activity with these parameter names be allowed?
    pub fn allowed(&self, cmd: &str, params: &[String]) -> bool {
        let q = if params.is_empty() { cmd.to_owned() } else { format!("{cmd}?{}", params.join("&")) };
        self.host.is_in_role(&q)
    }

    /// The command text of an activity (for the read-only check).
    pub fn command_of(&self, c: &CmdletActivity) -> Option<String> {
        self.command_text(c).ok()
    }
}

/// The attributes whose property type is `string` (the person ones, `ExchangeServer.Fqdn` of the connector pages: lab `GetObject ReceiveConnectors`).
fn is_text_attribute(prop: &str) -> bool {
    const TEXT: &[&str] = &["FirstName", "LastName", "Initials", "Department", "Company", "Office", "Title", "Phone", "MobilePhone", "Fax", "HomePhone", "City", "StateOrProvince", "PostalCode", "StreetAddress", "Notes", "WebPage", "MailTip", "Fqdn"];
    TEXT.iter().any(|t| t.eq_ignore_ascii_case(prop))
        || prop.to_ascii_lowercase().strip_prefix("customattribute").and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=15).contains(&n))
}

/// `DataColumn` typing: a typed column takes a value of its type (strings of a request are converted).
fn coerce(var: &Variable, v: V) -> V {
    match (var.ty.as_deref(), &v) {
        (Some("Boolean"), V::Str(s)) => V::Bool(s.eq_ignore_ascii_case("true")),
        (Some("Int32" | "Int64"), V::Str(s)) => s.trim().parse::<i64>().map(V::Int).unwrap_or(v),
        _ => v,
    }
}

/// The only property of an output object that is a plain value (a cmdlet that writes strings).
pub const SCALAR: &str = "$scalar";

/// The value a variable that persists the whole output object holds: the object, or the plain value of a scalar one.
fn whole_object(obj: &Obj) -> V {
    match obj.as_slice() {
        [(k, v)] if k == SCALAR => v.clone(),
        _ => V::Obj(obj.clone()),
    }
}

/// A property of an output object. `Identity` becomes the wire identity (`ADObjectId` -> `Identity`).
fn object_value(obj: &Obj, prop: &str) -> Option<V> {
    let find = |n: &str| obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
    let v = find(prop)?;
    if prop.eq_ignore_ascii_case("Identity")
        && let V::Str(id) = v
    {
        let raw = match find("Guid") {
            Some(V::Str(g)) if !g.is_empty() => g.clone(),
            _ => id.clone(),
        };
        let display = match find("Name") {
            Some(V::Str(n)) if !n.is_empty() => n.clone(),
            _ => id.rsplit('/').next().unwrap_or(id).to_owned(),
        };
        return Some(V::Id { raw, display });
    }
    // An `ADObjectId` property is an `Identity` on the wire; `DynamicDistributionGroup.RecipientContainer` is one (the container
    // object, shown by its name; its GUID is the container's object GUID, here derived from the path).
    if prop.eq_ignore_ascii_case("RecipientContainer")
        && let V::Str(path) = v
        && !path.is_empty()
    {
        let domain = path.split('/').next().unwrap_or(path);
        return Some(V::Id { raw: ex_directory::shell::container_guid_of(domain), display: path.rsplit('/').next().unwrap_or(path).to_owned() });
    }
    Some(v.clone())
}

/// `ErrorRecord(ErrorRecord)`: the message, the parameter (`Property`), the help URL of a not-found error.
/// `ErrorRecord.Exception` setter: of a `ParameterBindingException` the message is the one of the exception two levels down
/// (`Exception.InnerException.InnerException`, and the `PSInvalidCastException`'s own cause): the converter's or the property setter's text
/// without the binder's "Cannot process argument transformation on parameter..." / "Cannot bind parameter ... Exception setting" wrapper.
fn binding_message(m: &str) -> Option<String> {
    let rest = m.strip_prefix("Cannot process argument transformation on parameter '")?;
    let body = rest.split_once("'. ")?.1;
    // `Cannot convert value "x" to type "T". Error: "<message of the cause>"`
    let text = match body.split_once(". Error: \"") {
        Some((_, e)) => e.strip_suffix('"').unwrap_or(e),
        None => body,
    };
    Some(text.replace("\r\n", "\n").replace('\n', "\r\n"))
}

fn setter_message(m: &str) -> Option<String> {
    // `Cannot bind parameter 'X' to the target. Exception setting "X": "<message>"`
    let rest = m.strip_prefix("Cannot bind parameter '")?;
    let (_, tail) = rest.split_once("' to the target. Exception setting \"")?;
    let (_, msg) = tail.split_once("\": \"")?;
    Some(msg.strip_suffix('"').unwrap_or(msg).to_owned())
}

pub fn error_record(f: &CmdletFailure, cmd: &str) -> ErrRec {
    let message = if f.parameter.is_some() { binding_message(&f.message).or_else(|| setter_message(&f.message)) } else { None };
    ErrRec {
        message: message.unwrap_or_else(|| f.message.clone()),
        property: f.parameter.clone(),
        // `HelpProvider.TryGetErrorAssistanceUrl`; the code is per exception type, only the not-found code is known (lab).
        help_url: f
            .not_found
            .then(|| "http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.Ex6F9304&l=0".to_owned())
            // `Strings.ErrorInvalidResultSize` (lab: the pickers' `ResultSize` 0)
            // `Strings.ErrorOrganizationalUnitNotFound` (lab: `New-DistributionGroup -OrganizationalUnit` of an unknown unit)
            .or_else(|| (f.message.starts_with("Organizational unit \"") && f.message.ends_with("was not found. Please make sure you have typed it correctly.")).then(|| "http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.ExF75CBB&l=0".to_owned()))
            .or_else(|| (f.message == "The Result size must be greater than 0 or 'Unlimited'").then(|| "http://technet.microsoft.com/en-US/library/ms.exch.err.default(EXCHG.150).aspx?v=15.2.2562.57&e=ms.exch.err.Ex6FEEE0&l=0".to_owned())),
        should_continue: f.prompt.then(|| vec![cmd.to_owned()]),
        last_output: None,
        target: None,
    }
}
