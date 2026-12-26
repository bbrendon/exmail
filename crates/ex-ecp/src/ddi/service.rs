//! `DDIService.svc`: the 11 methods of `IDDIService` and the `PowerShellResults` JSON envelope.
//!
//! The trace is `analysis/101-ecp-ddi-trace.md`.

use super::async_work::{self, Calculator, Progress};
use super::expr::culture_cmp;
use super::validators;
use super::value::{self, V, write_json};
use super::workflow::{Engine, ErrRec, Fault, Host, Report};
use super::xaml::{self, Activity, ParamType, Service, Verb, Workflow, WorkflowKind};
use crate::fault::js_string;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// `MaximumIdentities` of `ecp/Web.config`.
pub const MAX_IDENTITIES: usize = 500;
/// `DDIHelper.GetListDefaultResultSize` (`GetListDefaultResultSize` app setting).
pub const LIST_SIZE: i64 = 500;
/// `Strings.WarningMoreResultsAvailable` is rewritten to `ClientStrings.ListViewMoreResultsWarning` (`DDIServiceHelper.GetListCommon`).
const MORE_RESULTS: &str = "There are more results available than are currently displayed.";
const ROW_TYPE: &str = "JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel";
const VALIDATORS_TYPE: &str = "JsonDictionaryOfArrayOfValidatorInfoQ5wmCri2:#Microsoft.Exchange.Management.ControlPanel";

/// What the engine needs from the surroundings.
pub struct Ddi<'a> {
    /// The `ecp` directory of the client files (`DDI/*.xaml` below it).
    pub client_dir: &'a Path,
    pub host: &'a dyn Host,
}

fn exception(ty: &'static str, message: String) -> Fault {
    Fault::Exception { ty, message, cause: None }
}

fn fault_exc(message: impl Into<String>) -> Fault {
    Fault::Fault(message.into())
}

fn deserialize_fault(method: &str, detail: &str) -> Fault {
    exception(
        "System.ServiceModel.Dispatcher.NetDispatcherFaultException",
        format!("The formatter threw an exception while trying to deserialize the message: Error in deserializing body of request message for operation '{method}'. {detail}"),
    )
}

fn not_null(name: &str) -> Fault {
    fault_exc(format!("Value cannot be null.\r\nParameter name: {name}"))
}

// ---------------------------------------------------------------------------------------------------------------------
// Schemas

type Cache = Mutex<HashMap<PathBuf, (std::time::SystemTime, u64, Arc<Service>)>>;

fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A directory entry by name, ignoring case (the operator's copy comes from Windows).
async fn find_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    let want = name.to_lowercase();
    let mut rd = tokio::fs::read_dir(dir).await.ok()?;
    while let Ok(Some(e)) = rd.next_entry().await {
        if e.file_name().to_string_lossy().to_lowercase() == want {
            return Some(e.path());
        }
    }
    None
}

pub fn schema_missing() -> Fault {
    Fault::Exception {
        ty: "Microsoft.Exchange.Management.DDIService.SchemaNotExistException",
        message: "Exception of type 'Microsoft.Exchange.Management.DDIService.SchemaNotExistException' was thrown.".into(),
        cause: Some("servicenotexist"),
    }
}

fn workflow_missing() -> Fault {
    Fault::Exception {
        ty: "Microsoft.Exchange.Management.DDIService.WorkflowNotExistException",
        message: "Exception of type 'Microsoft.Exchange.Management.DDIService.WorkflowNotExistException' was thrown.".into(),
        cause: Some("servicenotexist"),
    }
}

/// `ServiceManager.GetService`: the lower-cased schema name is looked up in the listing of the `DDI` directory; nothing is built from it.
async fn load_service(d: &Ddi<'_>, schema: &str) -> Result<Arc<Service>, Fault> {
    let want = format!("{}.xaml", schema.to_lowercase());
    let ddi_dir = find_ci(d.client_dir, "DDI").await.ok_or_else(schema_missing)?;
    let path = find_ci(&ddi_dir, &want).await.ok_or_else(schema_missing)?;
    let meta = tokio::fs::metadata(&path).await.map_err(|_| schema_missing())?;
    let stamp = (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len());
    if let Some((m, l, s)) = cache().lock().ok().and_then(|c| c.get(&path).cloned())
        && (m, l) == stamp
    {
        return Ok(s);
    }
    if meta.len() > xaml::MAX_FILE as u64 {
        return Err(exception("System.Windows.Markup.XamlParseException", "The schema file is too large.".into()));
    }
    let bytes = tokio::fs::read(&path).await.map_err(|_| schema_missing())?;
    let svc = Arc::new(xaml::load(&bytes).map_err(|e| exception("System.Windows.Markup.XamlParseException", e.to_string()))?);
    if let Ok(mut c) = cache().lock() {
        if c.len() >= 256 {
            c.clear();
        }
        c.insert(path, (stamp.0, stamp.1, svc.clone()));
    }
    Ok(svc)
}

// ---------------------------------------------------------------------------------------------------------------------
// Request

#[derive(Default)]
struct Params {
    map: Vec<(String, V)>,
}

fn parse_params(method: &str, j: Option<&serde_json::Value>) -> Result<Option<Params>, Fault> {
    let Some(j) = j.filter(|j| !j.is_null()) else { return Ok(None) };
    let serde_json::Value::Object(o) = j else { return Err(deserialize_fault(method, "The DDIParameters must be an object.")) };
    let mut p = Params::default();
    if let Some(serde_json::Value::Object(m)) = o.get("Parameters") {
        for (k, v) in m {
            if k == "__type" {
                continue;
            }
            p.map.push((k.clone(), V::from_json(v).map_err(|e| deserialize_fault(method, &e))?));
        }
    }
    Ok(Some(p))
}

fn parse_identity(method: &str, j: Option<&serde_json::Value>) -> Result<Option<V>, Fault> {
    let Some(j) = j.filter(|j| !j.is_null()) else { return Ok(None) };
    if !j.is_object() {
        return Err(deserialize_fault(method, "The identity must be an object."));
    }
    let raw = value::identity_raw(j).map_err(fault_exc)?;
    let display = j.get("DisplayName").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&raw).to_owned();
    Ok(Some(V::Id { raw, display }))
}

fn parse_identities(method: &str, j: Option<&serde_json::Value>) -> Result<Option<Vec<V>>, Fault> {
    let Some(j) = j.filter(|j| !j.is_null()) else { return Ok(None) };
    let serde_json::Value::Array(a) = j else { return Err(deserialize_fault(method, "The identities must be an array.")) };
    // `ValidateIdentities` runs on the deserialized array; the count is checked before the elements are read, so a huge array is cut early.
    if a.len() > MAX_IDENTITIES {
        return Err(fault_exc("Specified argument was out of the range of valid values.\r\nParameter name: identities"));
    }
    let mut out = Vec::with_capacity(a.len());
    for x in a {
        match parse_identity(method, Some(x))? {
            Some(i) => out.push(i),
            None => return Err(deserialize_fault(method, "An identity must not be null.")),
        }
    }
    Ok(Some(out))
}

fn query_value(query: &str, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.into_owned())
}

/// The methods of `IDDIService`.
pub fn is_method(name: &str) -> bool {
    METHODS.iter().any(|m| m.eq_ignore_ascii_case(name))
}

const METHODS: [&str; 11] = ["GetList", "GetObject", "GetObjectOnDemand", "GetObjectForNew", "SetObject", "NewObject", "RemoveObjects", "MultiObjectExecute", "SingleObjectExecute", "GetProgress", "Cancel"];

/// Runs one call and returns the JSON text of the result (the `d` member).
pub async fn call(d: &Ddi<'_>, method: &str, query: &str, body: &[u8]) -> Result<String, Fault> {
    let method = METHODS.iter().find(|m| m.eq_ignore_ascii_case(method)).copied().unwrap_or(method);
    let args: serde_json::Value = if body.iter().all(u8::is_ascii_whitespace) {
        serde_json::Value::Object(Default::default())
    } else {
        serde_json::from_slice(body).map_err(|e| deserialize_fault(method, &e.to_string()))?
    };
    let args = match args {
        serde_json::Value::Object(o) => o,
        serde_json::Value::Null => Default::default(),
        _ => return Err(deserialize_fault(method, "The request body must be an object.")),
    };
    // `DDIService.GetSchemaAndWorkflowFromRequest`.
    let schema = query_value(query, "schema").filter(|s| !s.is_empty()).ok_or_else(|| not_null("schema"))?;
    let url_workflow = query_value(query, "workflow").filter(|s| !s.is_empty());
    let arg = |n: &str| args.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
    let svc = load_service(d, &schema).await?;
    let run = Run { d, svc: &svc };
    match method {
        "GetList" => {
            let filter = parse_params(method, arg("filter"))?;
            let sort = arg("sort").filter(|s| !s.is_null()).map(|s| Sort {
                property: s.get("PropertyName").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
                descending: s.get("Direction").and_then(serde_json::Value::as_i64) == Some(1),
            });
            run.list(url_workflow.as_deref().unwrap_or("GetList"), filter, sort).await
        }
        "GetObject" => {
            let id = parse_identity(method, arg("identity"))?;
            run.get(url_workflow.as_deref().unwrap_or("GetObject"), id).await
        }
        "GetObjectOnDemand" => {
            let id = parse_identity(method, arg("identity"))?;
            let wf = arg("workflowName").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned).or(url_workflow);
            run.get(wf.as_deref().unwrap_or("GetObject"), id).await
        }
        "GetObjectForNew" => {
            let id = parse_identity(method, arg("identity"))?;
            run.get(url_workflow.as_deref().unwrap_or("GetObjectForNew"), id).await
        }
        "SetObject" => {
            let id = parse_identity(method, arg("identity"))?;
            let props = parse_params(method, arg("properties"))?.ok_or_else(|| not_null("properties"))?;
            run.execute(url_workflow.as_deref().unwrap_or("SetObject"), id.into_iter().collect(), Some(props), false).await
        }
        "NewObject" => {
            let props = parse_params(method, arg("properties"))?;
            run.execute(url_workflow.as_deref().unwrap_or("NewObject"), Vec::new(), props, false).await
        }
        "RemoveObjects" => {
            let ids = parse_identities(method, arg("identities"))?.ok_or_else(|| fault_exc("Value cannot be null.\r\nParameter name: identities"))?;
            let params = parse_params(method, arg("parameters"))?;
            run.execute(url_workflow.as_deref().unwrap_or("RemoveObjects"), ids, params, true).await
        }
        "MultiObjectExecute" => {
            let ids = parse_identities(method, arg("identities"))?.unwrap_or_default();
            let params = parse_params(method, arg("parameters"))?;
            run.execute(url_workflow.as_deref().unwrap_or(""), ids, params, false).await
        }
        "SingleObjectExecute" => {
            let id = parse_identity(method, arg("identity"))?;
            let props = parse_params(method, arg("properties"))?;
            run.execute(url_workflow.as_deref().unwrap_or(""), id.into_iter().collect(), props, false).await
        }
        "GetProgress" | "Cancel" => {
            let progress = arg("progressId").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let wf = url_workflow.unwrap_or_else(|| method.to_owned());
            // `DDIServiceHelper.GetProgress/Cancel`: a workflow of that name in the schema runs; else the async list manager,
            // which exmail does not have (no list is ever async): an empty result.
            if svc.workflows.iter().any(|w| w.name.eq_ignore_ascii_case(&wf)) {
                let params = Params { map: vec![("ProgressId".to_owned(), V::Str(progress))] };
                return run.execute(&wf, Vec::new(), Some(params), method == "Cancel").await;
            }
            if method == "GetProgress" && let Some(done) = async_work::take(&d.host.executing_user().0, &progress) {
                return Ok(done);
            }
            let reports: Vec<Report> = Vec::new();
            Ok(if method == "Cancel" { envelope("PowerShellResults:ECP", &merge(&reports), None) } else { envelope("JsonDictionaryOfanyTypeResults:ECP", &merge(&reports), Some(Tail::list(Vec::new()))) })
        }
        _ => Err(workflow_missing()),
    }
}

struct Sort {
    property: String,
    descending: bool,
}

struct Run<'a, 'b> {
    d: &'a Ddi<'b>,
    svc: &'a Service,
}

impl Run<'_, '_> {
    fn workflow(&self, name: &str) -> Result<&Workflow, Fault> {
        self.svc.workflow(name).ok_or_else(workflow_missing)
    }

    /// `WSDataHandler.GetOutputVariables(referWorkflowName)`.
    fn output_of(&self, w: &Workflow, refer: &str) -> Option<Vec<String>> {
        w.output_variables().or_else(|| self.svc.workflows.iter().find(|x| x.name == refer).and_then(Workflow::output_variables))
    }

    fn engine(&self) -> Engine<'_> {
        Engine::new(self.svc, self.d.host)
    }

    /// `DDIServiceHelper.GetListCommon` + `WSListDataHandler.ExecuteCore`.
    async fn list(&self, name: &str, filter: Option<Params>, sort: Option<Sort>) -> Result<String, Fault> {
        let w = self.workflow(name)?;
        let mut eng = self.engine();
        // `SetWorkflowOutput`: the filter can replace the output list of the workflow.
        let mut output = w.output_variables();
        if let Some(f) = &filter {
            let find = |k: &str| f.map.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_text());
            if let Some(t) = find("workflowOutput").or_else(|| find("AdditionalCustomOutputs").map(|a| format!("{},{a}", w.output.clone().unwrap_or_default()))).filter(|t| !t.trim().is_empty()) {
                output = Some(t.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect());
            }
        }
        let mut output_list = output.or_else(|| self.output_of(w, "GetList"));
        if let Some(f) = filter {
            for (k, v) in f.map {
                eng.input_value(&k, v)?;
            }
        }
        // `GetListWorkflow.GetResultSizeInt32`: the clone resets the size to the default.
        eng.set_result_size(LIST_SIZE);
        let reports = eng.run_workflow(w, true).await?;
        let mut m = merge(&reports);
        let mut rows: Vec<Vec<(String, V)>> = Vec::new();
        if m.errors.is_empty() {
            let cols = eng.output_columns(&output_list);
            for i in 0..eng.rows.len() {
                rows.push(eng.extract_row(i, &cols).await?);
            }
            // `AddSortDataToResult`: `<col>_s` ranks for the unicode columns.
            let unicode: Vec<String> = cols.iter().filter(|c| self.svc.variable(c).is_some_and(|v| v.unicode_string)).cloned().collect();
            for col in &unicode {
                let text = |r: &Vec<(String, V)>| r.iter().find(|(k, _)| k == col).map(|(_, v)| v.to_text()).unwrap_or_default();
                let mut order: Vec<usize> = (0..rows.len()).collect();
                order.sort_by(|a, b| ci_cmp(&text(&rows[*a]), &text(&rows[*b])));
                let mut rank = -1i64;
                let mut prev: Option<String> = None;
                let mut ranks = vec![0i64; rows.len()];
                for i in order {
                    let t = text(&rows[i]);
                    if prev.as_ref().is_none_or(|p| !p.to_lowercase().eq(&t.to_lowercase())) {
                        rank += 1;
                    }
                    ranks[i] = rank;
                    prev = Some(t);
                }
                for (i, r) in rows.iter_mut().enumerate() {
                    r.push((format!("{col}_s"), V::Int(ranks[i])));
                }
            }
            // `SortOptions.GetDDISortFunction`, only when the property is an output column.
            if let Some(s) = &sort
                && !s.property.is_empty()
                && output_list.get_or_insert_with(|| eng.columns.clone()).iter().any(|c| c == &s.property)
            {
                let key = |r: &Vec<(String, V)>| r.iter().find(|(k, _)| k == &s.property).map(|(_, v)| v.clone()).unwrap_or(V::Null);
                rows.sort_by(|a, b| {
                    let o = cmp_v(&key(a), &key(b));
                    if s.descending { o.reverse() } else { o }
                });
            }
            // `GetResultSizeInt32` cut and the warning.
            if (rows.len() as i64) > LIST_SIZE {
                rows.truncate(LIST_SIZE as usize);
                if !m.warnings.iter().any(|x| x == MORE_RESULTS) {
                    m.warnings.push(MORE_RESULTS.to_owned());
                }
            }
        }
        // `DDIServiceHelper.GetListCommon`: the cmdlet's own warning has the same effect.
        for x in &mut m.warnings {
            if x.starts_with("There are more results available than are currently displayed.") {
                *x = MORE_RESULTS.to_owned();
            }
        }
        Ok(envelope("JsonDictionaryOfanyTypeResults:ECP", &m, Some(Tail::list(rows))))
    }

    /// `DDIServiceHelper.Get`.
    async fn get(&self, name: &str, id: Option<V>) -> Result<String, Fault> {
        let w = self.workflow(name)?;
        let mut eng = self.engine();
        if let Some(i) = id {
            eng.input_identity(vec![i]);
        }
        self.single(w, eng, name, false).await
    }

    /// `DDIServiceHelper.Execute`.
    async fn execute(&self, name: &str, ids: Vec<V>, props: Option<Params>, no_output: bool) -> Result<String, Fault> {
        let w = self.workflow(name)?;
        let mut eng = self.engine();
        eng.input_identity(ids);
        if let Some(p) = props {
            for (k, v) in p.map {
                eng.input_value(&k, v)?;
            }
        }
        match w.background {
            Some(calculator) => self.background(w, eng, calculator, no_output).await,
            None => self.single(w, eng, "GetList", no_output).await,
        }
    }

    /// `WSDataHandler.Execute` of an `AsyncRunning` workflow: the client gets a `ProgressId`; what the workflow answered (or the
    /// exception it ended with) is read by `GetProgress` with the `ProgressRecord` (`AsyncServiceManager.InvokeAsyncCore`).
    async fn background(&self, w: &Workflow, mut eng: Engine<'_>, calculator: Calculator, no_output: bool) -> Result<String, Fault> {
        let user = self.d.host.executing_user().0;
        let progress = Arc::new(Mutex::new(Progress::new(calculator)));
        if calculator == Calculator::MaximumCount {
            let max = eng.expected_delegation_events();
            progress.lock().unwrap_or_else(PoisonError::into_inner).max_count = max;
        }
        eng.progress = Some(progress.clone());
        let done = match self.single(w, eng, "GetList", no_output).await {
            Ok(done) => done,
            Err(Fault::Unavailable) => return Err(Fault::Unavailable),
            Err(f) => {
                let message = match f {
                    Fault::Fault(m) | Fault::Exception { message: m, .. } => m,
                    Fault::Unavailable => String::new(),
                };
                let m = Merged { errors: vec![ErrRec { message, ..Default::default() }], ..Default::default() };
                envelope("JsonDictionaryOfanyTypeResults:ECP", &m, Some(Tail::list(Vec::new())))
            }
        };
        let record = progress.lock().unwrap_or_else(PoisonError::into_inner).json();
        let id = async_work::register(&user, async_work::with_member(&done, "ProgressRecord", &record));
        let started = envelope("JsonDictionaryOfanyTypeResults:ECP", &Merged::default(), Some(Tail::list(Vec::new())));
        Ok(async_work::with_member(&started, "ProgressId", &crate::fault::js_string(&id)))
    }

    /// `WSSingleObjectDataHandler.ExecuteCore`.
    async fn single(&self, w: &Workflow, mut eng: Engine<'_>, refer: &str, no_output: bool) -> Result<String, Fault> {
        let reports = eng.run_workflow(w, false).await?;
        let mut m = merge(&reports);
        if no_output {
            return Ok(envelope("PowerShellResults:ECP", &m, None));
        }
        if !m.errors.is_empty() {
            // The first `ShouldContinueException` gets the context; `OutputOnError` columns go to `LastOuput`.
            let prompted = m.errors.first().is_some_and(|e| e.should_continue.is_some());
            let last_output = if w.output_on_error.is_empty() {
                None
            } else {
                let cols: Vec<String> = eng.columns.iter().filter(|c| w.output_on_error.iter().any(|o| o == *c)).cloned().collect();
                Some(eng.extract_row(0, &cols).await?)
            };
            if let Some(e) = m.errors.first_mut() {
                if prompted {
                    let mut all = eng.prompted();
                    for c in e.should_continue.take().unwrap_or_default() {
                        if !all.contains(&c) {
                            all.push(c);
                        }
                    }
                    e.should_continue = Some(all);
                }
                e.last_output = last_output;
            }
            return Ok(envelope("JsonDictionaryOfanyTypeResults:ECP", &m, Some(Tail::list(Vec::new()))));
        }
        let output = self.output_of(w, refer);
        let is_new = w.kind == WorkflowKind::GetObjectForNew;
        let is_get = w.kind == WorkflowKind::GetObject;
        let cols: Vec<String> = eng
            .columns
            .iter()
            .filter(|c| match &output {
                None => true,
                Some(o) => {
                    let named = o.iter().any(|x| x.eq_ignore_ascii_case(c));
                    if is_new { named && eng.row_value(0, c) != V::Null } else { named || (is_get && c.eq_ignore_ascii_case("IsReadOnly")) }
                }
            })
            .cloned()
            .collect();
        let (read_only, _) = if is_get { self.read_only_properties(&eng, &eng.columns.clone()) } else { (Vec::new(), Vec::new()) };
        // `MetaDataIncludeWorkflow.LoadMetaData`: validators and no-access properties for the output variables of these workflows.
        // `GetSDOWorkflow` has no validators; `GetObjectForListWorkflow` has neither validators nor no-access properties.
        // The columns are those of the output list, also the empty ones of a new object (`LoadMetaData` walks the table columns).
        let meta_cols = eng.output_columns(&output);
        let validators = if matches!(w.kind, WorkflowKind::GetObject | WorkflowKind::GetObjectForNew) { self.validators_of(&meta_cols, is_new) } else { Vec::new() };
        let no_access = if matches!(w.kind, WorkflowKind::GetObject | WorkflowKind::GetObjectForNew | WorkflowKind::GetSdo) { self.no_access_properties(w, &eng, &meta_cols) } else { Vec::new() };
        if is_get && !read_only.is_empty() {
            // `Variable` forced read-only: `IsReadOnly` stays what the workflow made of it.
        }
        let row = eng.extract_row(0, &cols).await?;
        Ok(envelope(
            "JsonDictionaryOfanyTypeResults:ECP",
            &m,
            Some(Tail { rows: vec![row], single: Some(SingleTail { read_only, no_access, validators }) }),
        ))
    }

    /// `ValidatorHelper.ValidatorsFromPropertyDefinition` for each output column of a data object whose type has constraints.
    fn validators_of(&self, cols: &[String], is_new: bool) -> Vec<(String, Vec<validators::Validator>)> {
        let mut out = Vec::new();
        for col in cols {
            let Some(v) = self.svc.variable(col) else { continue };
            let Some(dn) = v.data_object.as_deref().and_then(|d| self.svc.data_object(d)) else { continue };
            let list = validators::for_property(&dn.type_name, v.mapping_property());
            // lab `GetObjectForNew SendConnectors`: the dummy `SmtpSendConnectorConfig` carries the `Comment` constraint only once it is read
            if is_new && dn.type_name == "SmtpSendConnectorConfig" && v.mapping_property().eq_ignore_ascii_case("Comment") {
                continue;
            }
            if !list.is_empty() {
                out.push((col.clone(), list));
            }
        }
        out
    }

    /// `MetaDataIncludeWorkflow.IsVariableAccessible`: an output variable of a data object is not accessible when the workflow's
    /// Get cmdlets of that data object are all refused to the caller (`GetCmdlet.HasPermission`: the cmdlet with its parameters and `Identity`).
    /// `If`/`IfInRole` branches are all considered (the original evaluates the cached condition; a refused branch of a taken condition
    /// is the only visible difference).
    fn no_access_properties(&self, w: &Workflow, eng: &Engine<'_>, cols: &[String]) -> Vec<String> {
        fn gets<'x>(a: &'x Activity, out: &mut Vec<&'x xaml::CmdletActivity>) {
            match a {
                Activity::Cmdlet(c) if c.verb == Verb::Get => out.push(c),
                Activity::If { then, otherwise, .. } | Activity::IfInRole { then, otherwise, .. } => {
                    for b in [then, otherwise].into_iter().flatten() {
                        gets(b, out);
                    }
                }
                Activity::Sequence { body, .. } => body.iter().for_each(|b| gets(b, out)),
                Activity::Foreach { body, .. } => gets(body, out),
                Activity::Pipeline { get, .. } if get.verb == Verb::Get => out.push(get),
                _ => {}
            }
        }
        let mut found = Vec::new();
        w.activities.iter().for_each(|a| gets(a, &mut found));
        let mut out = Vec::new();
        for col in cols {
            let Some(v) = self.svc.variable(col) else { continue };
            let Some(dn) = v.data_object.as_deref() else { continue };
            let mut verdict: Option<bool> = None;
            for c in found.iter().filter(|c| c.data_object.as_deref() == Some(dn)) {
                let Some(cmd) = eng.command_of(c) else { continue };
                let mut names: Vec<String> = c.parameters.iter().map(|p| p.name.clone()).filter(|n| *n != c.should_continue_param).collect();
                if !c.singleton && !names.iter().any(|n| n.eq_ignore_ascii_case(&c.identity_name)) {
                    names.push(c.identity_name.clone());
                }
                let ok = eng.allowed(&cmd, &names);
                verdict = Some(verdict.unwrap_or(false) || ok);
            }
            if verdict == Some(false) {
                out.push(v.name.clone());
            }
        }
        out
    }

    /// `Workflow.LoadMetaData` for a Get: the output variables of a data object the Set cmdlet cannot set for this caller are read only.
    fn read_only_properties(&self, eng: &Engine<'_>, cols: &[String]) -> (Vec<String>, Vec<String>) {
        let mut read_only = Vec::new();
        fn sets<'x>(a: &'x Activity, out: &mut Vec<&'x xaml::CmdletActivity>) {
            match a {
                Activity::Cmdlet(c) if c.verb == Verb::Set => out.push(c),
                Activity::If { then, otherwise, .. } | Activity::IfInRole { then, otherwise, .. } => {
                    for b in [then, otherwise].into_iter().flatten() {
                        sets(b, out);
                    }
                }
                Activity::Sequence { body, .. } => body.iter().for_each(|b| sets(b, out)),
                Activity::Foreach { body, .. } => sets(body, out),
                Activity::Pipeline { set, .. } => out.push(set),
                _ => {}
            }
        }
        let mut found = Vec::new();
        for w in self.svc.workflows.iter().filter(|w| w.kind == WorkflowKind::SetObject) {
            w.activities.iter().for_each(|a| sets(a, &mut found));
        }
        // `MetaDataIncludeWorkflow.IsVariableSettable`: a variable with `SetRoles` is settable when the caller is in the role (`NA` always).
        for col in cols {
            if let Some(v) = self.svc.variable(col)
                && let Some(r) = v.set_roles.as_deref()
                && !r.eq_ignore_ascii_case("NA")
                && !eng.allowed(r, &[])
                && !read_only.contains(&v.name)
            {
                read_only.push(v.name.clone());
            }
        }
        for c in found {
            let Some(cmd) = eng.command_of(c) else { continue };
            let Some(dn) = c.data_object.as_deref() else { continue };
            for col in cols {
                let Some(v) = self.svc.variable(col) else { continue };
                if v.set_roles.is_some() {
                    continue;
                }
                if v.data_object.as_deref() != Some(dn) || v.ignore_change_tracking || v.persist_whole_object {
                    continue;
                }
                let prop = v.mapping_property();
                if prop.eq_ignore_ascii_case(&c.identity_name) {
                    continue;
                }
                if !eng.allowed(&cmd, &[prop.to_owned()]) && !read_only.contains(&v.name) {
                    read_only.push(v.name.clone());
                }
            }
        }
        // `CheckRbacForReadOnlyPermission` for a variable without a data object or with `IgnoreChangeTracking`: every cmdlet activity of the
        // first Set workflow is asked whether the caller may run it with the parameters that are not `RunOnModified` or that read the variable;
        // the variable is read only when there are such activities and none is permitted.
        if let Some(first) = self.svc.workflows.iter().find(|w| w.kind == WorkflowKind::SetObject) {
            fn cmds<'x>(a: &'x Activity, out: &mut Vec<&'x xaml::CmdletActivity>) {
                match a {
                    Activity::Cmdlet(c) => out.push(c),
                    Activity::If { then, otherwise, .. } | Activity::IfInRole { then, otherwise, .. } => {
                        for b in [then, otherwise].into_iter().flatten() {
                            cmds(b, out);
                        }
                    }
                    Activity::Sequence { body, .. } => body.iter().for_each(|b| cmds(b, out)),
                    Activity::Foreach { body, .. } => cmds(body, out),
                    Activity::Pipeline { get, set, .. } => out.extend([&**get, &**set]),
                    _ => {}
                }
            }
            let mut all = Vec::new();
            first.activities.iter().for_each(|a| cmds(a, &mut all));
            for col in cols {
                let Some(v) = self.svc.variable(col) else { continue };
                if v.set_roles.is_some() || v.persist_whole_object || !(v.data_object.is_none() || v.ignore_change_tracking) || read_only.contains(&v.name) {
                    continue;
                }
                let prop = v.mapping_property();
                let mut verdict: Option<bool> = None;
                for c in &all {
                    // `CmdletActivity.FindAndCheckPermission`: a Set/New/Add/Remove activity counts when one of its parameters reads the variable
                    // (`Parameter.IsAccessingVariable`).
                    let accesses = |p: &xaml::Parameter| match &p.value {
                        None => p.variable().eq_ignore_ascii_case(&v.name),
                        Some(xaml::ValueSpec::VarRef { variable, .. }) => variable.eq_ignore_ascii_case(&v.name),
                        Some(xaml::ValueSpec::Expr(e)) => e.split_once("=>").is_some_and(|(cols, _)| cols.split(',').any(|c| c.trim().eq_ignore_ascii_case(&v.name))),
                        _ => false,
                    };
                    if !c.parameters.iter().any(accesses) {
                        continue;
                    }
                    let Some(cmd) = eng.command_of(c) else { continue };
                    let params: Vec<String> = c.parameters.iter().filter(|p| p.ty != ParamType::RunOnModified || p.variable().eq_ignore_ascii_case(prop)).map(|p| p.name.clone()).collect();
                    verdict = Some(verdict.unwrap_or(false) || eng.allowed(&cmd, &params));
                }
                // Lab (UniversalGroups `OrganizationalUnit`, `IgnoreChangeTracking`, read by no Set activity): read only. The decompiled
                // check yields no verdict then; the answer of the lab is what exmail repeats.
                if verdict == Some(false) || (verdict.is_none() && v.ignore_change_tracking && v.data_object.is_some()) {
                    read_only.push(v.name.clone());
                }
            }
        }
        // The table's column order (`DataTable.Columns`), not the order the checks found them.
        read_only.sort_by_key(|n| cols.iter().position(|c| c.eq_ignore_ascii_case(n)).unwrap_or(usize::MAX));
        // `ParamType` is only used by the activities themselves; keep the import honest.
        let _ = ParamType::Mandatory;
        (read_only, Vec::new())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Result

#[derive(Default)]
struct Merged {
    cmdlets: Vec<String>,
    errors: Vec<ErrRec>,
    warnings: Vec<String>,
    informations: Vec<String>,
}

fn merge(reports: &[Report]) -> Merged {
    let mut m = Merged::default();
    for r in reports {
        m.cmdlets.extend(r.cmdlets.iter().cloned());
        m.errors.extend(r.errors.iter().cloned());
        for w in &r.warnings {
            if !m.warnings.contains(w) {
                m.warnings.push(w.clone());
            }
        }
        m.informations.extend(r.informations.iter().cloned());
    }
    m
}

struct SingleTail {
    read_only: Vec<String>,
    no_access: Vec<String>,
    validators: Vec<(String, Vec<validators::Validator>)>,
}

/// The members after the base ones (`PowerShellResults<JsonDictionary<object>>`).
struct Tail {
    rows: Vec<Vec<(String, V)>>,
    single: Option<SingleTail>,
}

impl Tail {
    fn list(rows: Vec<Vec<(String, V)>>) -> Tail {
        Tail { rows, single: None }
    }
}

fn strings(out: &mut String, l: &[String]) {
    out.push('[');
    for (i, s) in l.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&js_string(s));
    }
    out.push(']');
}

pub(super) fn error_record(out: &mut String, e: &ErrRec) {
    out.push_str("{\"__type\":\"ErrorRecord:ECP\"");
    if e.should_continue.is_some() {
        out.push_str(",\"Details\":{\"__type\":\"ShouldContinueExceptionDetails:ECP\",\"SuppressConfirmParameterName\":null}");
    }
    out.push_str(",\"Message\":");
    out.push_str(&js_string(&e.message));
    // Derived members, alphabetical: Context, HelpUrl, Property, RecommendedAction, TargetObject, Type.
    if e.should_continue.is_some() || e.last_output.is_some() {
        out.push_str(",\"Context\":{");
        let mut first = true;
        if e.should_continue.is_some() {
            out.push_str("\"__type\":\"ShouldContinueContext:ECP\"");
            first = false;
        }
        if let Some(lo) = &e.last_output {
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str("\"LastOuput\":");
            row(out, lo);
        }
        if let Some(c) = &e.should_continue {
            if !first {
                out.push(',');
            }
            out.push_str("\"CmdletsPrompted\":");
            strings(out, c);
        }
        out.push('}');
    }
    if let Some(h) = &e.help_url {
        out.push_str(",\"HelpUrl\":");
        out.push_str(&js_string(h));
    }
    if let Some(p) = &e.property {
        out.push_str(",\"Property\":");
        out.push_str(&js_string(p));
    }
    if e.should_continue.is_some() {
        out.push_str(",\"Type\":\"Microsoft.Exchange.Management.ControlPanel.ShouldContinueException\"");
    }
    out.push('}');
}

fn row(out: &mut String, cells: &[(String, V)]) {
    out.push_str("{\"__type\":");
    out.push_str(&js_string(ROW_TYPE));
    for (k, v) in cells {
        out.push(',');
        out.push_str(&js_string(k));
        out.push(':');
        write_json(out, v);
    }
    out.push('}');
}

/// `PowerShellResults` as `DataContractJsonSerializer` writes it: `__type`, base members alphabetical, derived members alphabetical.
fn envelope(ty: &str, m: &Merged, tail: Option<Tail>) -> String {
    let mut o = String::with_capacity(1024);
    o.push_str("{\"__type\":");
    o.push_str(&js_string(ty));
    o.push_str(",\"Cmdlets\":");
    strings(&mut o, &m.cmdlets);
    o.push_str(",\"ErrorRecords\":[");
    for (i, e) in m.errors.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        error_record(&mut o, e);
    }
    o.push_str("],\"Informations\":");
    strings(&mut o, &m.informations);
    o.push_str(",\"IsDDIEnabled\":false,\"Warnings\":");
    strings(&mut o, &m.warnings);
    if let Some(t) = tail {
        if let Some(s) = &t.single {
            o.push_str(",\"NoAccessProperties\":");
            strings(&mut o, &s.no_access);
        }
        o.push_str(",\"Output\":[");
        for (i, r) in t.rows.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            row(&mut o, r);
        }
        o.push(']');
        if let Some(s) = &t.single {
            o.push_str(",\"ReadOnlyProperties\":");
            strings(&mut o, &s.read_only);
            o.push_str(&format!(",\"Validators\":{{\"__type\":\"{VALIDATORS_TYPE}\""));
            for (col, list) in &s.validators {
                o.push_str(&format!(",{}:[{}]", js_string(col), list.iter().map(validators::Validator::json).collect::<Vec<_>>().join(",")));
            }
            o.push('}');
        }
    }
    o.push('}');
    o
}

/// `string.Compare(a, b, ignoreCase: true, culture)`.
fn ci_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// `OrderBy` over boxed objects (`Comparer<object>.Default`): null first; strings culture-aware; numbers and booleans by value.
fn cmp_v(a: &V, b: &V) -> std::cmp::Ordering {
    use std::cmp::Ordering::{Equal, Greater, Less};
    match (a, b) {
        (V::Null, V::Null) => Equal,
        (V::Null, _) => Less,
        (_, V::Null) => Greater,
        (V::Int(x), V::Int(y)) => x.cmp(y),
        (V::Bool(x), V::Bool(y)) => x.cmp(y),
        (V::Str(x), V::Str(y)) => culture_cmp(x, y),
        _ => culture_cmp(&a.to_text(), &b.to_text()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddi::expr::ExprHost;
    use crate::ddi::workflow::{BoxFut, CmdletFailure, CmdletOutput, Obj};
    use ex_directory::shell::Value;

    type Call = (String, Vec<(String, Value)>);
    type Handler = Box<dyn Fn(&str, &[(String, Value)]) -> Result<CmdletOutput, CmdletFailure> + Send + Sync>;

    /// A runner with scripted cmdlets and a role set that denies the queries listed.
    struct Mock {
        calls: Mutex<Vec<Call>>,
        handler: Handler,
        deny: Vec<&'static str>,
    }

    impl Mock {
        fn new(deny: &[&'static str], handler: impl Fn(&str, &[(String, Value)]) -> Result<CmdletOutput, CmdletFailure> + Send + Sync + 'static) -> Mock {
            Mock { calls: Mutex::new(Vec::new()), handler: Box::new(handler), deny: deny.to_vec() }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(|(c, p)| format!("{c}({})", p.iter().map(|(n, v)| format!("{n}={v:?}")).collect::<Vec<_>>().join(","))).collect()
        }
    }

    impl ExprHost for Mock {
        fn is_in_role(&self, role: &str) -> bool {
            // A denied `Cmdlet?Param` also denies every query of the cmdlet that names the parameter.
            !self.deny.iter().any(|d| {
                *d == role
                    || d.split_once('?').is_some_and(|(c, p)| role.split_once('?').is_some_and(|(rc, rp)| rc == c && rp.split('&').any(|x| x == p)))
            })
        }
        fn string(&self, name: &str) -> Option<String> {
            (name == "DefaultAcceptedDomainFormat").then(|| "{0} (default domain)".to_owned())
        }
        fn enum_text(&self, v: &str) -> String {
            match v {
                "InternalRelay" => "Internal relay".into(),
                "Authoritative" => "Authoritative".into(),
                o => o.to_owned(),
            }
        }
        fn executing_user(&self) -> (String, String) {
            ("g".into(), "Admin".into())
        }
    }

    impl Host for Mock {
        fn default_object(&self, t: &str) -> Obj {
            if t == "AcceptedDomain" { obj(&[("DomainType", V::str("Authoritative"))]) } else { Vec::new() }
        }
        fn run<'a>(&'a self, cmdlet: &'a str, params: Vec<(String, Value)>) -> BoxFut<'a, Result<CmdletOutput, CmdletFailure>> {
            Box::pin(async move {
                let r = (self.handler)(cmdlet, &params);
                self.calls.lock().unwrap().push((cmdlet.to_owned(), params));
                r
            })
        }
    }

    fn obj(p: &[(&str, V)]) -> Obj {
        p.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()
    }

    fn out(objs: Vec<Obj>) -> Result<CmdletOutput, CmdletFailure> {
        Ok(CmdletOutput { objects: objs, ..Default::default() })
    }

    fn domain(name: &str, guid: &str, default: bool) -> Obj {
        let kind = if default { "Authoritative" } else { "InternalRelay" };
        obj(&[
            ("Identity", V::str(name)),
            ("Guid", V::str(guid)),
            ("Name", V::str(name)),
            ("DomainName", V::str(name)),
            ("DomainType", V::str(kind)),
            ("Default", V::Bool(default)),
            ("MatchSubDomains", V::Bool(false)),
        ])
    }

    const ZZ: &str = "2081a9d9-f2f9-418c-95c0-394c8e670962";
    const OPERATOR_XAML: &str = "/srv/exchange/exchange-install/V15/ClientAccess/ecp/DDI/AcceptedDomains.xaml";

    fn lab(name: &str) -> String {
        let t = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../analysis/live/ecp/bodies/{name}.json"))).unwrap();
        let t = t.trim_end().to_owned();
        // `{"d":<v>}`
        t.strip_prefix("{\"d\":").and_then(|s| s.strip_suffix('}')).unwrap().to_owned()
    }


    fn site(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("ddi")).unwrap();
        for (n, c) in files {
            std::fs::write(d.path().join("ddi").join(n), c).unwrap();
        }
        d
    }

    async fn call(dir: &Path, host: &Mock, method: &str, schema: &str, body: &str) -> Result<String, Fault> {
        super::call(&Ddi { client_dir: dir, host }, method, &format!("schema={schema}"), body.as_bytes()).await
    }

    fn fault_text(f: &Fault) -> String {
        match f {
            Fault::Fault(m) => m.clone(),
            Fault::Exception { ty, message, .. } => format!("{ty}: {message}"),
            Fault::Unavailable => "503".to_owned(),
        }
    }

    fn operator_dir() -> Option<tempfile::TempDir> {
        let x = std::fs::read(OPERATOR_XAML).ok()?;
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("DDI")).unwrap();
        std::fs::write(d.path().join("DDI/AcceptedDomains.xaml"), x).unwrap();
        Some(d)
    }

    /// The engine on the operator's `AcceptedDomains.xaml` with scripted cmdlets answers what the lab answered
    /// (`analysis/live/ecp/bodies/n-*.json`, captured 2026-12-22). Skipped when the operator's copy is not on this machine.
    #[tokio::test]
    async fn the_operators_accepted_domains_schema_answers_as_the_lab_did() {
        let Some(d) = operator_dir() else { return };
        let dir = d.path();
        let id = format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":\"zz-ecp-ddi.test\",\"RawIdentity\":\"{ZZ}\"}}");
        let h = Mock::new(&["Set-AcceptedDomain?DomainName"], |c, p| match c {
            "Get-AcceptedDomain" => match p.iter().find(|(n, _)| n == "Identity").map(|(_, v)| v.clone()) {
                Some(Value::Str(s)) if s == "*zz-ecp*" => out(vec![domain("zz-ecp-ddi.test", ZZ, false)]),
                Some(Value::Str(s)) if s == ZZ => out(vec![domain("zz-ecp-ddi.test", ZZ, false)]),
                Some(_) => Err(CmdletFailure { message: "not found".into(), parameter: None, not_found: true, ..Default::default() }),
                None => out(vec![domain("zz-ecp-ddi.test", ZZ, false), domain("contoso.com", "d7b79be0-0d06-422f-8b31-26e92a13325a", true)]),
            },
            "Set-AcceptedDomain" | "Remove-AcceptedDomain" => out(vec![]),
            "New-AcceptedDomain" => out(vec![domain("zz-ecp-ddi.test", ZZ, false)]),
            _ => Err(CmdletFailure { message: format!("unexpected {c}"), ..Default::default() }),
        });
        // GetList with a search text; sort by Name.
        let r = call(dir, &h, "GetList", "AcceptedDomains", r#"{"filter":{"Parameters":{"__type":"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel","SearchText":"zz-ecp"}},"sort":{"Direction":1,"PropertyName":"Name"}}"#).await.unwrap();
        assert_eq!(r, lab("n-list-search"));
        assert!(h.calls()[0].starts_with("Get-AcceptedDomain(Identity=Str(\"*zz-ecp*\"),ResultSize=Str(\"500\")"), "{:?}", h.calls());
        // Descending by Name: the lab's two domains in its order.
        let r = call(dir, &h, "GetList", "AcceptedDomains", r#"{"filter":{"Parameters":{}},"sort":{"Direction":1,"PropertyName":"Name"}}"#).await.unwrap();
        assert_eq!(r, lab("n-list-all-desc"));
        // A column that is not one is ignored; no sort.
        let r = call(dir, &h, "GetList", "AcceptedDomains", r#"{"filter":{"Parameters":{"NoSuchColumn":"x","SearchText":"zz-ecp"}},"sort":null}"#).await.unwrap();
        assert_eq!(r, lab("n-list-unknown-col"));
        // GetObject and the other single-object reads.
        let r = call(dir, &h, "GetObject", "AcceptedDomains", &format!("{{\"identity\":{id}}}")).await.unwrap();
        assert_eq!(r, lab("n-get"));
        assert!(r.contains("\"ReadOnlyProperties\":[\"DomainName\"]"));
        let r = super::call(&Ddi { client_dir: dir, host: &h }, "GetObject", "schema=AcceptedDomains&workflow=GetForSDO", format!("{{\"identity\":{id}}}").as_bytes()).await.unwrap();
        assert_eq!(r, lab("n-get-sdo"));
        let r = super::call(&Ddi { client_dir: dir, host: &h }, "MultiObjectExecute", "schema=AcceptedDomains&workflow=GetForSDO", format!("{{\"identities\":[{id}],\"parameters\":null}}").as_bytes()).await.unwrap();
        assert!(r.starts_with("{\"__type\":\"JsonDictionaryOfanyTypeResults:ECP\"") && r.contains("\"Name\":\"zz-ecp-ddi.test\""), "{r}");
        let r = call(dir, &h, "GetObjectForNew", "AcceptedDomains", r#"{"identity":null}"#).await.unwrap();
        assert_eq!(r, lab("n-getnew"));
        // The progress methods: no async lists, empty results.
        assert_eq!(call(dir, &h, "GetProgress", "AcceptedDomains", r#"{"progressId":"nosuch"}"#).await.unwrap(), lab("n-progress"));
        assert_eq!(call(dir, &h, "Cancel", "AcceptedDomains", r#"{"progressId":"nosuch"}"#).await.unwrap(), lab("n-cancel"));
        // New: the parameters, then the GetList columns of the object.
        let r = call(dir, &h, "NewObject", "AcceptedDomains", r#"{"properties":{"Parameters":{"Name":"zz-ecp-ddi.test","DomainName":"zz-ecp-ddi.test","DomainType":"InternalRelay"}}}"#).await.unwrap();
        assert_eq!(r, lab("n-new"));
        assert!(h.calls().last().unwrap().starts_with("New-AcceptedDomain(Name=Str(\"zz-ecp-ddi.test\"),DomainName=Str(\"zz-ecp-ddi.test\"),DomainType=Str(\"InternalRelay\"))"), "{:?}", h.calls());
        // Set: only the modified column becomes a parameter (Default is IgnoreChangeTracking); the Get follows.
        let before = h.calls().len();
        let r = call(dir, &h, "SetObject", "AcceptedDomains", &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"MatchSubDomains\":true}}}}}}")).await.unwrap();
        assert_eq!(r, lab("n-set-msd"));
        let c = h.calls();
        assert_eq!(c.len() - before, 2, "{c:?}");
        assert!(c[before].starts_with("Set-AcceptedDomain(") && c[before].contains("MatchSubDomains=Bool(true)") && c[before].contains(&format!("Identity=Str(\"{ZZ}\")")) && !c[before].contains("Default"), "{c:?}");
        // Nothing modified: the Set is not run, only the Get.
        let before = h.calls().len();
        let r = call(dir, &h, "SetObject", "AcceptedDomains", &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{}}}}}}")).await.unwrap();
        assert_eq!(r, lab("n-set-same"));
        assert_eq!(h.calls().len() - before, 1);
        // `DomainName` is not settable for the caller: the access-denied fault, the cmdlet is not run.
        let before = h.calls().len();
        let e = call(dir, &h, "SetObject", "AcceptedDomains", &format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"DomainName\":\"x\",\"MatchSubDomains\":false}}}}}}")).await.unwrap_err();
        assert!(fault_text(&e).contains("CmdletAccessDeniedException") && fault_text(&e).contains("You don't have permission to open this page."), "{e:?}");
        assert_eq!(h.calls().len(), before);
        let e = call(dir, &h, "SetObject", "AcceptedDomains", &format!("{{\"identity\":{id},\"properties\":null}}")).await.unwrap_err();
        assert_eq!(e, Fault::Fault("Value cannot be null.\r\nParameter name: properties".into()));
        // Remove: PowerShellResults, no Output; `[]` runs the cmdlet without identity and the binder's error comes back.
        let r = call(dir, &h, "RemoveObjects", "AcceptedDomains", &format!("{{\"identities\":[{id}],\"parameters\":null}}")).await.unwrap();
        assert_eq!(r, lab("n-remove"));
        let e = call(dir, &h, "RemoveObjects", "AcceptedDomains", r#"{"identities":null,"parameters":null}"#).await.unwrap_err();
        assert_eq!(e, Fault::Fault("Value cannot be null.\r\nParameter name: identities".into()));
        let many = (1..=501).map(|i| format!("{{\"RawIdentity\":\"x{i}\"}}")).collect::<Vec<_>>().join(",");
        let e = call(dir, &h, "RemoveObjects", "AcceptedDomains", &format!("{{\"identities\":[{many}],\"parameters\":null}}")).await.unwrap_err();
        assert_eq!(e, Fault::Fault("Specified argument was out of the range of valid values.\r\nParameter name: identities".into()));
        // Unknown workflow, unknown schema.
        let e = super::call(&Ddi { client_dir: dir, host: &h }, "SingleObjectExecute", "schema=AcceptedDomains", format!("{{\"identity\":{id},\"properties\":null}}").as_bytes()).await.unwrap_err();
        assert!(fault_text(&e).contains("WorkflowNotExistException"), "{e:?}");
        let e = call(dir, &h, "GetList", "Accepted-Domains", "{}").await.unwrap_err();
        assert!(matches!(e, Fault::Exception { cause: Some("servicenotexist"), .. }), "{e:?}");
    }

    const SYNTH: &str = r#"<Service Name="Zz" xmlns="clr-namespace:Microsoft.Exchange.Management.DDIService;assembly=Microsoft.Exchange.Management.ControlPanel" xmlns:data="clr-namespace:X" xmlns:s="clr-namespace:System;assembly=mscorlib" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
  <Service.Variables>
    <Variable DataObjectName="Item" Name="Identity" Type="{x:Type s:Object}" />
    <Variable DataObjectName="Item" Name="Name" Type="{x:Type s:String}" UnicodeString="true" />
    <Variable DataObjectName="Item" Name="Size" Type="{x:Type s:Int32}" />
    <Variable DataObjectName="Item" Name="Note" Type="{x:Type s:String}" IgnoreChangeTracking="true" />
    <Variable Name="Shout" Type="{x:Type s:String}" Value="Name=>String(@0[Name]) + &quot;!&quot;" />
    <Variable Name="Hidden" Type="{x:Type s:String}" />
  </Service.Variables>
  <Service.DataObjects><DataObject Name="Item" Type="{x:Type data:Thing}" /></Service.DataObjects>
  <GetListWorkflow Output="Identity,Name,Size,Shout"><GetListCmdlet DataObjectName="Item" /></GetListWorkflow>
  <GetObjectWorkflow Output="Identity,Name,Size"><GetCmdlet DataObjectName="Item" /></GetObjectWorkflow>
  <SetObjectWorkflow><SetCmdlet DataObjectName="Item"><Parameter Name="Hide" Reference="Hidden" Type="RunOnModified" /></SetCmdlet></SetObjectWorkflow>
  <Workflow Name="Odd"><Pipeline /></Workflow>
  <Workflow Name="Branch" Output="Name">
    <IfInRole Role="Get-Thing"><IfInRole.Then><GetCmdlet DataObjectName="Item" /></IfInRole.Then></IfInRole>
  </Workflow>
  <Workflow Name="Quiet"><GetCmdlet DataObjectName="Item" ErrorBehavior="SilentlyContinue" /></Workflow>
  <Workflow Name="Warn"><GetCmdlet DataObjectName="Item" ErrorBehavior="ErrorAsWarning" /></Workflow>
</Service>"#;

    fn things(n: usize) -> Vec<Obj> {
        (0..n).map(|i| obj(&[("Identity", V::str(format!("t{i}"))), ("Name", V::str(format!("{}{}", if i % 2 == 0 { "b" } else { "B" }, i / 2))), ("Size", V::Int((i % 7) as i64))])).collect()
    }

    #[tokio::test]
    async fn lists_are_sorted_ranked_and_paged() {
        let d = site(&[("Zz.xaml", SYNTH)]);
        let h = Mock::new(&[], |_, _| out(things(501)));
        let r = call(d.path(), &h, "GetList", "zz", r#"{"filter":null,"sort":null}"#).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        // 501 rows are cut to 500 and the warning is the list view text.
        assert_eq!(v["Output"].as_array().unwrap().len(), 500);
        assert_eq!(v["Warnings"], serde_json::json!([MORE_RESULTS]));
        // The columns of the output list, in table order; the computed one from the row; `Name_s` for the unicode column.
        assert!(r.contains("\"Name\":\"b0\",\"Size\":0,\"Shout\":\"b0!\",\"Name_s\":0}"), "{}", &r[..600]);
        assert_eq!(v["Output"][1]["Shout"], "B0!");
        // b0 < B0 (lower case first, ties of the ranks are by ignoring case): same rank for the equal names.
        assert_eq!(v["Output"][0]["Name_s"], v["Output"][1]["Name_s"]);
        // The cmdlet got the default result size.
        assert!(h.calls()[0].contains("ResultSize=Str(\"500\")"), "{:?}", h.calls());
        // Sorting by an output column, descending; by a column that is not in the output: unsorted.
        let h = Mock::new(&[], |_, _| out(things(5)));
        let r = call(d.path(), &h, "GetList", "zz", r#"{"filter":null,"sort":{"Direction":1,"PropertyName":"Size"}}"#).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        let sizes: Vec<i64> = v["Output"].as_array().unwrap().iter().map(|r| r["Size"].as_i64().unwrap()).collect();
        assert_eq!(sizes, [4, 3, 2, 1, 0]);
        let r = call(d.path(), &h, "GetList", "zz", r#"{"filter":null,"sort":{"Direction":1,"PropertyName":"Hidden"}}"#).await.unwrap();
        assert!(r.contains("\"RawIdentity\":\"t0\""));
        // `workflowOutput` replaces the output list.
        let r = call(d.path(), &h, "GetList", "zz", r#"{"filter":{"Parameters":{"workflowOutput":"Name"}},"sort":null}"#).await.unwrap();
        assert!(r.contains("\"Output\":[{\"__type\":\"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel\",\"Name\":\"b0\",\"Name_s\":0}"), "{}", &r[..400]);
    }

    #[tokio::test]
    async fn error_behaviours_roles_and_unsupported_activities() {
        let d = site(&[("Zz.xaml", SYNTH)]);
        let failing = Mock::new(&[], |_, _| Err(CmdletFailure { message: "boom".into(), parameter: Some("Identity".into()), ..Default::default() }));
        // Stop (default): an error record with the property, no output.
        let r = super::call(&Ddi { client_dir: d.path(), host: &failing }, "SingleObjectExecute", "schema=Zz&workflow=Branch", b"{\"identity\":{\"RawIdentity\":\"a\"}}").await.unwrap();
        assert!(r.contains("\"ErrorRecords\":[{\"__type\":\"ErrorRecord:ECP\",\"Message\":\"boom\",\"Property\":\"Identity\"}]") && r.ends_with("\"Output\":[]}"), "{r}");
        // SilentlyContinue clears the error; ErrorAsWarning turns it into a warning.
        let r = super::call(&Ddi { client_dir: d.path(), host: &failing }, "SingleObjectExecute", "schema=Zz&workflow=Quiet", b"{}").await.unwrap();
        assert!(r.contains("\"ErrorRecords\":[]") && r.contains("\"Warnings\":[]"), "{r}");
        let r = super::call(&Ddi { client_dir: d.path(), host: &failing }, "SingleObjectExecute", "schema=Zz&workflow=Warn", b"{}").await.unwrap();
        assert!(r.contains("\"ErrorRecords\":[]") && r.contains("\"Warnings\":[\"boom\"]"), "{r}");
        // IfInRole: without the role the branch is skipped and the cmdlet is not run.
        let denied = Mock::new(&["Get-Thing"], |_, _| out(things(1)));
        let r = super::call(&Ddi { client_dir: d.path(), host: &denied }, "SingleObjectExecute", "schema=Zz&workflow=Branch", b"{}").await.unwrap();
        assert!(r.contains("\"Cmdlets\":[]"), "{r}");
        assert!(denied.calls().is_empty());
        // A cmdlet the role set does not allow at all is the access-denied fault (default deny), not a run.
        let none = Mock::new(&["Get-Thing?Identity"], |_, _| out(things(1)));
        let e = call(d.path(), &none, "GetObject", "Zz", r#"{"identity":{"RawIdentity":"a"}}"#).await.unwrap_err();
        assert_eq!(e, Fault::denied());
        assert!(none.calls().is_empty());
        // An activity outside the closed set is a fault when reached.
        let h = Mock::new(&[], |_, _| out(things(1)));
        let e = super::call(&Ddi { client_dir: d.path(), host: &h }, "SingleObjectExecute", "schema=Zz&workflow=Odd", b"{}").await.unwrap_err();
        assert!(fault_text(&e).contains("not supported"), "{e:?}");
        // Identity must carry a RawIdentity.
        let e = call(d.path(), &h, "GetObject", "Zz", r#"{"identity":{"DisplayName":"x"}}"#).await.unwrap_err();
        assert_eq!(e, Fault::Fault("RawIdentity cannot be null.".into()));
        let e = call(d.path(), &h, "GetObject", "Zz", "{bad").await.unwrap_err();
        assert!(fault_text(&e).starts_with("System.ServiceModel.Dispatcher.NetDispatcherFaultException: The formatter threw an exception"), "{e:?}");
        // No schema in the query.
        let e = super::call(&Ddi { client_dir: d.path(), host: &h }, "GetList", "", b"{}").await.unwrap_err();
        assert_eq!(e, Fault::Fault("Value cannot be null.\r\nParameter name: schema".into()));
    }

    #[tokio::test]
    async fn set_tracks_changes_and_asks_for_confirmation_once() {
        let d = site(&[("Zz.xaml", SYNTH)]);
        let h = Mock::new(&[], |c, p| {
            if c == "Set-Thing" && !p.iter().any(|(n, _)| n == "Force") {
                return Err(CmdletFailure { message: "Are you sure?".into(), prompt: true, ..Default::default() });
            }
            out(things(1))
        });
        let id = r#"{"RawIdentity":"t0"}"#;
        // Name and Size are modified columns of the data object; Note is IgnoreChangeTracking; Hidden goes through its own parameter.
        let body = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"Name\":\"n\",\"Size\":3,\"Note\":\"x\",\"Hidden\":\"h\"}}}}}}");
        let r = call(d.path(), &h, "SetObject", "Zz", &body).await.unwrap();
        // The first run asks: the error record names the cmdlet in the context; nothing after it ran.
        assert!(r.contains("\"Context\":{\"__type\":\"ShouldContinueContext:ECP\",\"CmdletsPrompted\":[\"Set-Thing\"]}"), "{r}");
        assert_eq!(h.calls().len(), 1);
        let first = &h.calls()[0];
        for p in ["Identity=Str(\"t0\")", "Name=Str(\"n\")", "Size=Int(3)", "Hide=Str(\"h\")"] {
            assert!(first.contains(p), "{first}");
        }
        assert!(!first.contains("Note") && !first.contains("Hidden"), "{first}");
        // The second request confirms: ShouldContinue plus the context add `Force`.
        let body = format!("{{\"identity\":{id},\"properties\":{{\"Parameters\":{{\"Name\":\"n\",\"ShouldContinue\":true,\"LastErrorContext\":{{\"CmdletsPrompted\":[\"Set-Thing\"]}}}}}}}}");
        let r = call(d.path(), &h, "SetObject", "Zz", &body).await.unwrap();
        assert!(r.contains("\"Cmdlets\":[\"Set-Thing\",\"Get-Thing\"]") && r.contains("\"ErrorRecords\":[]"), "{r}");
        assert!(h.calls()[1].contains("Force=Bool(true)"), "{:?}", h.calls());
    }

    #[tokio::test]
    async fn remove_runs_once_per_identity_and_keeps_going() {
        let d = site(&[("Zz.xaml", &SYNTH.replace("<Workflow Name=\"Odd\"><Pipeline /></Workflow>", "<RemoveObjectsWorkflow><RemoveCmdlet DataObjectName=\"Item\" /></RemoveObjectsWorkflow>"))]);
        let h = Mock::new(&[], |_, p| match p.iter().find(|(n, _)| n == "Identity") {
            Some((_, Value::Str(s))) if s == "b" => Err(CmdletFailure { message: "gone".into(), not_found: true, ..Default::default() }),
            _ => out(vec![]),
        });
        let r = call(d.path(), &h, "RemoveObjects", "Zz", r#"{"identities":[{"RawIdentity":"a"},{"RawIdentity":"b"},{"RawIdentity":"c"}],"parameters":null}"#).await.unwrap();
        assert!(r.starts_with("{\"__type\":\"PowerShellResults:ECP\",\"Cmdlets\":[\"Remove-Thing\"]"), "{r}");
        assert!(r.contains("\"Message\":\"gone\",\"HelpUrl\":\"http:\\/\\/technet.microsoft.com"), "{r}");
        assert_eq!(h.calls().len(), 3, "{:?}", h.calls());
    }

    const META: &str = r#"<Service Name="Zm" xmlns="clr-namespace:Microsoft.Exchange.Management.DDIService;assembly=Microsoft.Exchange.Management.ControlPanel" xmlns:data="clr-namespace:X" xmlns:s="clr-namespace:System;assembly=mscorlib" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
  <Service.Variables>
    <Variable DataObjectName="Item" Name="Identity" Type="{x:Type s:Object}" />
    <Variable DataObjectName="Item" Name="Name" Type="{x:Type s:String}" />
    <Variable DataObjectName="Other" Name="Secret" Type="{x:Type s:String}" />
  </Service.Variables>
  <Service.DataObjects><DataObject Name="Item" Type="{x:Type data:AcceptedDomain}" /><DataObject Name="Other" Type="{x:Type data:Other}" /></Service.DataObjects>
  <GetObjectWorkflow Output="Identity,Name,Secret">
    <GetCmdlet DataObjectName="Item" />
    <If Condition="=&gt;false"><If.Then><GetCmdlet DataObjectName="Other" /></If.Then></If>
  </GetObjectWorkflow>
  <GetObjectForListWorkflow Output="Name"><GetCmdlet DataObjectName="Item" /></GetObjectForListWorkflow>
</Service>"#;

    /// `LoadMetaData`: a variable whose Get cmdlet the caller may not run is a no-access property; validators come from the data type;
    /// `GetObjectForList` has neither (lab: `GetSDOWorkflow`/`GetObjectForListWorkflow` set `IncludeValidator` false).
    #[tokio::test]
    async fn no_access_properties_and_validators_follow_the_workflow_kind() {
        let d = site(&[("Zm.xaml", META)]);
        let h = Mock::new(&["Get-Other?Identity"], |_, _| out(vec![obj(&[("Identity", V::str("a")), ("Name", V::str("n"))])]));
        let r = call(d.path(), &h, "GetObject", "zm", r#"{"identity":{"RawIdentity":"a"}}"#).await.unwrap();
        assert!(r.contains("\"NoAccessProperties\":[\"Secret\"]"), "{r}");
        assert!(r.contains("\"Validators\":{\"__type\":\"JsonDictionaryOfArrayOfValidatorInfoQ5wmCri2:#Microsoft.Exchange.Management.ControlPanel\",\"Name\":[{"), "{r}");
        let r = super::call(&Ddi { client_dir: d.path(), host: &h }, "GetObject", "schema=zm&workflow=GetObjectForList", br#"{"identity":{"RawIdentity":"a"}}"#).await.unwrap();
        assert!(r.contains("\"NoAccessProperties\":[]") && r.ends_with("ControlPanel\"}}"), "{r}");
        // Everything allowed: nothing is no-access.
        let h = Mock::new(&[], |_, _| out(vec![obj(&[("Identity", V::str("a")), ("Name", V::str("n"))])]));
        let r = call(d.path(), &h, "GetObject", "zm", r#"{"identity":{"RawIdentity":"a"}}"#).await.unwrap();
        assert!(r.contains("\"NoAccessProperties\":[]"), "{r}");
    }
}
