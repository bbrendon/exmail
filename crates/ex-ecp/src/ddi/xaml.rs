//! The reader of the operator's `ecp/DDI/<schema>.xaml` files.
//!
//! This module builds the same
//! model from the XML: comments are dropped (the files carry a Microsoft copyright comment that must never be echoed), the
//! vocabulary is the closed set of `analysis/101-ecp-ddi-trace.md` section 3, anything else becomes [`Activity::Unsupported`] and
//! makes a workflow that reaches it answer a fault.
//!
//! The input is untrusted in the sense of size and shape (it is the operator's file, but a broken file must not take the server down):
//! the file size, the element count and the nesting are bounded.

use quick_xml::Reader;
use quick_xml::events::Event;

/// Largest DDI file read (the largest original is about 100 KB).
pub const MAX_FILE: usize = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 48;
const MAX_ELEMENTS: usize = 200_000;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum XamlError {
    #[error("DDI file too large or too deeply nested")]
    Limits,
    #[error("DDI file is not well-formed XML: {0}")]
    Xml(String),
    #[error("DDI file has no Service element")]
    NoService,
}

/// A parsed element: local name (prefix dropped), attributes in file order, child elements. Text is not used by DDI files.
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Node {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn flag(&self, name: &str) -> bool {
        self.attr(name).is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or("").to_owned()
}

/// Parses the XML into a tree. Comments, text, processing instructions are dropped; a DTD is refused (no entity expansion).
pub fn parse_tree(input: &[u8]) -> Result<Node, XamlError> {
    if input.len() > MAX_FILE {
        return Err(XamlError::Limits);
    }
    let mut reader = Reader::from_reader(input);
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    let mut count = 0usize;
    let mut buf = Vec::new();
    loop {
        let ev = reader.read_event_into(&mut buf).map_err(|e| XamlError::Xml(e.to_string()))?;
        match ev {
            Event::Start(ref s) | Event::Empty(ref s) => {
                count += 1;
                if stack.len() >= MAX_DEPTH || count > MAX_ELEMENTS {
                    return Err(XamlError::Limits);
                }
                let mut attrs = Vec::new();
                for a in s.attributes().with_checks(false).flatten() {
                    let key = local(a.key.as_ref());
                    if a.key.as_ref().starts_with("xmlns") {
                        continue;
                    }
                    let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| XamlError::Xml(e.to_string()))?.into_owned();
                    attrs.push((key, v));
                }
                let n = Node { name: local(s.name().as_ref()), attrs, children: Vec::new() };
                if matches!(ev, Event::Empty(_)) {
                    attach(&mut stack, &mut root, n)?;
                } else {
                    stack.push(n);
                }
            }
            Event::End(_) => {
                let n = stack.pop().ok_or_else(|| XamlError::Xml("unbalanced end tag".into()))?;
                attach(&mut stack, &mut root, n)?;
            }
            Event::DocType(_) => return Err(XamlError::Xml("DTDs are not allowed".into())),
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if !stack.is_empty() {
        return Err(XamlError::Xml("unexpected end of file".into()));
    }
    root.ok_or(XamlError::NoService)
}

fn attach(stack: &mut [Node], root: &mut Option<Node>, n: Node) -> Result<(), XamlError> {
    match stack.last_mut() {
        Some(p) => p.children.push(n),
        None => {
            if root.is_some() {
                return Err(XamlError::Xml("more than one root element".into()));
            }
            *root = Some(n);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// The model.

/// `ErrorBehavior` of an activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorBehavior {
    Stop,
    Continue,
    SilentlyContinue,
    ErrorAsWarning,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParamType {
    Switch,
    Mandatory,
    RunOnModified,
}

/// A value attribute: a plain string, or an expression (`Cols=>expr`), or `{VariableReference Name, UseInput}`.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueSpec {
    Text(String),
    Expr(String),
    VarRef { variable: String, use_input: bool },
    /// A markup extension the engine does not implement (`{Resolver ...}` and the like).
    Unsupported(String),
}

pub fn is_lambda(s: &str) -> bool {
    s.contains("=>")
}

fn value_spec(raw: &str) -> ValueSpec {
    let t = raw.trim_start();
    if let Some(inner) = t.strip_prefix('{').and_then(|r| r.trim_end().strip_suffix('}')) {
        let inner = inner.trim();
        let (head, rest) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
        if head == "VariableReference" {
            // `{VariableReference Name, true}` or `{VariableReference Variable=Name, UseInput=False}`.
            let args: Vec<&str> = rest.split(',').map(str::trim).collect();
            let mut variable = String::new();
            let mut use_input = true;
            for (i, a) in args.iter().enumerate() {
                if let Some((k, v)) = a.split_once('=') {
                    match k.trim() {
                        "Variable" => variable = v.trim().to_owned(),
                        "UseInput" => use_input = v.trim().eq_ignore_ascii_case("true"),
                        _ => {}
                    }
                } else if i == 0 {
                    variable = (*a).to_owned();
                } else if i == 1 {
                    use_input = a.eq_ignore_ascii_case("true");
                }
            }
            return ValueSpec::VarRef { variable, use_input };
        }
        return ValueSpec::Unsupported(head.to_owned());
    }
    if is_lambda(raw) { ValueSpec::Expr(raw.to_owned()) } else { ValueSpec::Text(raw.to_owned()) }
}

/// `{x:Type ns:Name}` -> `Name`.
fn type_name(raw: &str) -> Option<String> {
    let t = raw.trim().trim_start_matches('{').trim_end_matches('}').trim();
    let rest = t.strip_prefix("x:Type")?.trim();
    Some(rest.rsplit(':').next().unwrap_or(rest).trim().to_owned())
}

#[derive(Debug, Clone)]
pub struct Variable {
    pub name: String,
    pub data_object: Option<String>,
    mapping: Option<String>,
    /// `{x:Type s:String}` -> `String`; `None`: typeless.
    pub ty: Option<String>,
    pub value: Option<ValueSpec>,
    pub ignore_change_tracking: bool,
    pub persist_whole_object: bool,
    pub unicode_string: bool,
    #[allow(dead_code)] // parsed from the file, not used by the engine
    pub set_roles: Option<String>,
    #[allow(dead_code)] // parsed from the file, not used by the engine
    pub new_roles: Option<String>,
    /// `InputConverter` (`{WellKnownConverter PasswordInput}`), the text inside the braces.
    pub in_conv: Option<String>,
    /// `OutputConverter` (`{Resolver Recipient}`, `{TargetType ecp:EnumObject}`, `{WellKnownConverter ToString}`).
    pub out_conv: Option<String>,
    /// A converter child element (`<Variable.OutputConverter>`) the engine does not read.
    pub other_conv: Option<String>,
}

impl Variable {
    pub fn mapping_property(&self) -> &str {
        self.mapping.as_deref().filter(|m| !m.is_empty()).unwrap_or(&self.name)
    }
    fn plain(name: &str, ty: &str) -> Variable {
        Variable {
            name: name.to_owned(),
            data_object: None,
            mapping: None,
            ty: Some(ty.to_owned()),
            value: None,
            ignore_change_tracking: false,
            persist_whole_object: false,
            unicode_string: false,
            set_roles: None,
            new_roles: None,
            in_conv: None,
            out_conv: None,
            other_conv: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DataObject {
    pub name: String,
    /// The last name of the .NET type (`AcceptedDomain`); `Object` is the list-of-results object.
    pub type_name: String,
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub name: String,
    pub reference: Option<String>,
    pub value: Option<ValueSpec>,
    pub ty: ParamType,
    pub condition: Option<String>,
}

impl Parameter {
    fn switch(name: &str) -> Parameter {
        Parameter { name: name.to_owned(), reference: None, value: None, ty: ParamType::Switch, condition: None }
    }
    fn mandatory(name: &str, reference: &str) -> Parameter {
        Parameter { name: name.to_owned(), reference: Some(reference.to_owned()), value: None, ty: ParamType::Mandatory, condition: None }
    }
    /// `Reference ?? Name`: the variable the parameter reads.
    pub fn variable(&self) -> &str {
        self.reference.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Get,
    GetList,
    Set,
    New,
    Remove,
    Enable,
    Disable,
    Add,
    /// `RawCmdlet`: the output is not read into the table; the code-behind `RawResultAction` gets it.
    Raw,
}

impl Verb {
    pub fn prefix(self) -> &'static str {
        match self {
            Verb::Get | Verb::GetList => "Get-",
            Verb::Set => "Set-",
            Verb::New => "New-",
            Verb::Remove => "Remove-",
            Verb::Enable => "Enable-",
            Verb::Disable => "Disable-",
            Verb::Add => "Add-",
            Verb::Raw => "Get-",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Set {
    pub variable: String,
    pub value: ValueSpec,
}

#[derive(Debug, Clone)]
pub struct CmdletActivity {
    pub verb: Verb,
    pub data_object: Option<String>,
    pub command_text: Option<String>,
    pub parameters: Vec<Parameter>,
    pub identity_variable: String,
    pub identity_name: String,
    pub singleton: bool,
    pub force_execution: bool,
    pub fill_all_columns: bool,
    pub should_continue_param: String,
    pub default_values: Vec<Set>,
    pub error_behavior: ErrorBehavior,
    #[allow(dead_code)] // parsed from the file, not used by the engine
    pub allow_get: bool,
    #[allow(dead_code)] // parsed from the file, not used by the engine
    pub disable_logging: bool,
    /// `PreAction`: the code-behind method that runs before the cmdlet (`ddi/workflow/hooks.rs`).
    pub pre_action: Option<String>,
    /// `PostAction`: the code-behind method that runs after the cmdlet.
    pub post_action: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Activity {
    Cmdlet(CmdletActivity),
    If { condition: String, then: Option<Box<Activity>>, otherwise: Option<Box<Activity>>, error_behavior: ErrorBehavior },
    IfInRole { role: String, then: Option<Box<Activity>>, otherwise: Option<Box<Activity>>, error_behavior: ErrorBehavior },
    Sequence { body: Vec<Activity>, error_behavior: ErrorBehavior },
    /// What the first command returns is piped into the second.
    Pipeline { get: Box<CmdletActivity>, set: Box<CmdletActivity>, error_behavior: ErrorBehavior },
    Foreach { collection: String, item: String, failed: Option<String>, body: Box<Activity>, error_behavior: ErrorBehavior },
    Assign { variable: String, value: ValueSpec },
    NewDefaultObject { data_objects: Option<String>, defaults: Vec<Set>, post_action: Option<String> },
    /// A vocabulary the engine does not have (`Pipeline`, `FillData`, ...), or an activity with a code-behind method.
    Unsupported { what: String },
    /// `GetDatabaseDetailInfoCmdlet`: the status columns of the database list, loaded after it.
    DatabaseDetails { command: String },
    /// `BackLinkResolver`: the recipients whose `link_property` holds the object (`Get-Recipient -Filter "<link> -eq '<id>'"`).
    BackLink { command: String, link_property: String, output: String, identity_variable: String, error_behavior: ErrorBehavior },
    /// A non-cmdlet activity with a `PreAction` code-behind method that `workflow/hooks.rs` has ported.
    Hooked { pre: String, inner: Box<Activity> },
}

impl Activity {
    pub fn error_behavior(&self) -> ErrorBehavior {
        match self {
            Activity::Cmdlet(c) => c.error_behavior,
            Activity::If { error_behavior, .. } | Activity::IfInRole { error_behavior, .. } | Activity::Sequence { error_behavior, .. } | Activity::Foreach { error_behavior, .. } | Activity::Pipeline { error_behavior, .. } => *error_behavior,
            _ => ErrorBehavior::Stop,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowKind {
    GetList,
    GetObject,
    SetObject,
    NewObject,
    RemoveObjects,
    GetObjectForNew,
    GetSdo,
    GetObjectForList,
    Custom,
}

#[derive(Debug, Clone)]
pub struct Workflow {
    pub kind: WorkflowKind,
    pub name: String,
    pub output: Option<String>,
    pub output_on_error: Vec<String>,
    /// `GetListWorkflow.ResultSize`: a number or an expression.
    #[allow(dead_code)] // parsed from the file, not used by the engine
    pub result_size: Option<String>,
    pub activities: Vec<Activity>,
    /// Set when the workflow runs on a background thread, with what counts its progress (`Workflow.ProgressCalculator`).
    pub background: Option<super::async_work::Calculator>,
    /// `SetObjectWorkflow.IgnoreGetObject`: the Get workflow's activities are not appended (`Service.Initialize`).
    pub ignore_get_object: bool,
}

impl Workflow {
    /// `Workflow.GetOutputVariables`: `None` when no `Output` attribute is set.
    pub fn output_variables(&self) -> Option<Vec<String>> {
        let o = self.output.as_ref()?;
        Some(o.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect())
    }
}

#[derive(Debug, Clone)]
pub struct Service {
    #[allow(dead_code)] // the `Name` attribute of the file
    pub name: String,
    /// `Class="{x:Type DistributionGroupHelper}"`: the type whose static methods the `PreAction`/`PostAction` names resolve against.
    pub class: String,
    pub variables: Vec<Variable>,
    pub data_objects: Vec<DataObject>,
    pub workflows: Vec<Workflow>,
}

impl Service {
    pub fn variable(&self, name: &str) -> Option<&Variable> {
        self.variables.iter().find(|v| v.name.eq_ignore_ascii_case(name))
    }
    pub fn data_object(&self, name: &str) -> Option<&DataObject> {
        self.data_objects.iter().find(|d| d.name == name)
    }
    /// `WSDataHandler.GetWorkFlow`: the name is case sensitive and must match exactly one workflow.
    pub fn workflow(&self, name: &str) -> Option<&Workflow> {
        let mut it = self.workflows.iter().filter(|w| w.name == name);
        match (it.next(), it.next()) {
            (Some(w), None) => Some(w),
            _ => None,
        }
    }
}

thread_local! {
    /// The `Class` (code-behind type) of the service being parsed: the `PreAction`/`PostAction` methods resolve on it.
    static CURRENT_CLASS: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// The code-behind class of the service being loaded.
pub fn current_class() -> String {
    CURRENT_CLASS.with(|c| c.borrow().clone())
}

/// Builds the service from the file content (`XamlReader.Load` + `Service.Initialize`).
pub fn load(input: &[u8]) -> Result<Service, XamlError> {
    let root = parse_tree(input)?;
    if root.name != "Service" {
        return Err(XamlError::NoService);
    }
    let class = root.attr("Class").unwrap_or("").trim().trim_start_matches('{').trim_end_matches('}').trim().strip_prefix("x:Type").unwrap_or("").trim().to_owned();
    CURRENT_CLASS.with(|c| *c.borrow_mut() = class.clone());
    let mut svc = Service { name: root.attr("Name").unwrap_or("").to_owned(), class, variables: Vec::new(), data_objects: Vec::new(), workflows: Vec::new() };
    for c in &root.children {
        match c.name.as_str() {
            "Service.Variables" => svc.variables.extend(c.children.iter().filter(|v| v.name == "Variable").map(variable)),
            "Service.DataObjects" => svc.data_objects.extend(c.children.iter().filter(|d| d.name == "DataObject").map(|d| DataObject {
                name: d.attr("Name").unwrap_or("").to_owned(),
                type_name: d.attr("Type").and_then(type_name).unwrap_or_else(|| "Object".to_owned()),
            })),
            n if n.starts_with("Service.") => {}
            _ => svc.workflows.push(workflow(c)),
        }
    }
    CURRENT_CLASS.with(|c| c.borrow_mut().clear());
    initialize(&mut svc);
    Ok(svc)
}

/// `Service.Initialize`.
fn initialize(svc: &mut Service) {
    svc.variables.push(Variable::plain("ShouldContinue", "Boolean"));
    svc.variables.push(Variable::plain("LastErrorContext", "ErrorRecordContext"));
    let get_acts = {
        let for_list = svc.workflows.iter().find(|w| w.kind == WorkflowKind::GetObjectForList);
        let gets: Vec<&Workflow> = svc.workflows.iter().filter(|w| w.kind == WorkflowKind::GetObject).collect();
        match gets.first() {
            None => return,
            Some(first) => {
                if gets.len() > 1 { for_list.map(|w| w.activities.clone()) } else { Some(first.activities.clone()) }
            }
        }
    };
    if let Some(acts) = get_acts {
        for w in svc.workflows.iter_mut().filter(|w| w.kind == WorkflowKind::SetObject && !w.ignore_get_object) {
            w.activities.extend(acts.iter().cloned());
        }
    }
}

fn variable(n: &Node) -> Variable {
    Variable {
        name: n.attr("Name").unwrap_or("").to_owned(),
        data_object: n.attr("DataObjectName").map(str::to_owned),
        mapping: n.attr("MappingProperty").map(str::to_owned),
        ty: n.attr("Type").and_then(type_name),
        value: n.attr("Value").map(value_spec),
        ignore_change_tracking: n.flag("IgnoreChangeTracking"),
        persist_whole_object: n.flag("PersistWholeObject"),
        unicode_string: n.flag("UnicodeString"),
        set_roles: n.attr("SetRoles").map(str::to_owned),
        new_roles: n.attr("NewRoles").map(str::to_owned),
        in_conv: n.attr("InputConverter").map(conv_text),
        out_conv: n.attr("OutputConverter").map(conv_text),
        other_conv: n.children.iter().find(|c| c.name.starts_with("Variable.") && (c.name.ends_with("Converter") || c.name.ends_with("PropertySetter"))).map(|c| c.name.clone()),
    }
}

fn eb(n: &Node, default: ErrorBehavior) -> ErrorBehavior {
    match n.attr("ErrorBehavior") {
        Some("Continue") => ErrorBehavior::Continue,
        Some("SilentlyContinue") => ErrorBehavior::SilentlyContinue,
        Some("ErrorAsWarning") => ErrorBehavior::ErrorAsWarning,
        Some("Stop") => ErrorBehavior::Stop,
        _ => default,
    }
}

fn workflow(n: &Node) -> Workflow {
    use WorkflowKind::*;
    let (kind, default_name) = match n.name.as_str() {
        "GetListWorkflow" => (GetList, "GetList"),
        "GetObjectWorkflow" => (GetObject, "GetObject"),
        "SetObjectWorkflow" => (SetObject, "SetObject"),
        "NewObjectWorkflow" => (NewObject, "NewObject"),
        "RemoveObjectsWorkflow" => (RemoveObjects, "RemoveObjects"),
        "GetObjectForNewWorkflow" => (GetObjectForNew, "GetObjectForNew"),
        "GetSDOWorkflow" => (GetSdo, "GetForSDO"),
        "GetObjectForListWorkflow" => (GetObjectForList, "GetObjectForList"),
        _ => (Custom, ""),
    };
    let mut w = Workflow {
        kind,
        name: n.attr("Name").unwrap_or(default_name).to_owned(),
        // `RemoveObjectsWorkflow` sets `Output = ""`.
        output: n.attr("Output").map(|o| super::workflow::hooks::static_string(o).unwrap_or_else(|| o.to_owned())).or_else(|| (kind == RemoveObjects || matches!(n.name.as_str(), "BulkEditWorkflow" | "BulkCustomMaximumEventExpectedWorkflow")).then(String::new)),
        output_on_error: n.attr("OutputOnError").map(|s| s.split([',', ' ']).filter(|x| !x.is_empty()).map(str::to_owned).collect()).unwrap_or_default(),
        result_size: n.attr("ResultSize").map(str::to_owned),
        activities: Vec::new(),
        // `WSDataHandler.Execute`: `AsynchronousOnly` sets `AsyncRunning`; `BulkEditWorkflow` sets both in its constructor.
        background: match n.name.as_str() {
            "BulkEditWorkflow" => Some(super::async_work::Calculator::BulkEdit),
            "BulkCustomMaximumEventExpectedWorkflow" => Some(super::async_work::Calculator::MaximumCount),
            _ => (n.attr("AsyncMode") == Some("AsynchronousOnly") || n.flag("AsyncRunning")).then_some(super::async_work::Calculator::Single),
        },
        ignore_get_object: n.flag("IgnoreGetObject"),
    };
    if !matches!(n.name.as_str(), "GetListWorkflow" | "GetObjectWorkflow" | "SetObjectWorkflow" | "NewObjectWorkflow" | "RemoveObjectsWorkflow" | "GetObjectForNewWorkflow" | "GetSDOWorkflow" | "GetObjectForListWorkflow" | "Workflow" | "BulkEditWorkflow" | "BulkCustomMaximumEventExpectedWorkflow") {
        // Other custom workflows: custom workflows with code behind.
        w.activities.push(Activity::Unsupported { what: n.name.clone() });
        return w;
    }
    for c in &n.children {
        if c.name.contains('.') {
            for cc in &c.children {
                w.activities.push(activity(cc, 0));
            }
        } else {
            w.activities.push(activity(c, 0));
        }
    }
    w
}

fn is_cmdlet_name(n: &str) -> bool {
    matches!(n, "GetCmdlet" | "GetListCmdlet" | "SetCmdlet" | "NewCmdlet" | "RemoveCmdlet" | "EnableCmdlet" | "DisableCmdlet" | "AddCmdlet" | "RawCmdlet")
}

fn conv_text(c: &str) -> String {
    c.trim().trim_matches(|ch| ch == '{' || ch == '}').trim().to_owned()
}

fn sets(n: &Node) -> Vec<Set> {
    n.children
        .iter()
        .flat_map(|c| if c.name.contains('.') { c.children.iter().collect::<Vec<_>>() } else { vec![c] })
        .filter(|c| c.name == "Set")
        .map(|c| Set { variable: c.attr("Variable").unwrap_or("").to_owned(), value: c.attr("Value").map(value_spec).unwrap_or(ValueSpec::Text(String::new())) })
        .collect()
}

fn single_child(n: &Node, prop: &str, depth: usize) -> Option<Box<Activity>> {
    // `<If.Then>X</If.Then>`
    let wrapper = n.children.iter().find(|c| c.name.ends_with(prop) && c.name.contains('.'));
    wrapper.and_then(|w| w.children.first()).map(|c| Box::new(activity(c, depth + 1)))
}

fn activity(n: &Node, depth: usize) -> Activity {
    if depth > MAX_DEPTH {
        return Activity::Unsupported { what: "nesting".into() };
    }
    // `Sequence PreAction=...`: the code-behind runs, then the sequence.
    if !is_cmdlet_name(&n.name)
        && let Some(pre) = n.attr("PreAction")
        && n.attr("PostAction").is_none()
        && super::workflow::hooks::known_sequence_hook(pre)
    {
        let mut inner = n.clone();
        inner.attrs.retain(|(k, _)| k != "PreAction");
        return Activity::Hooked { pre: pre.to_owned(), inner: Box::new(activity(&inner, depth + 1)) };
    }
    // `Assign PostAction=...`: the activity, then the code-behind (`known_sequence_hook`).
    // `If PostAction=...` likewise (`Activity.DoPostRun` runs whatever branch was taken).
    if matches!(n.name.as_str(), "Assign" | "If")
        && n.attr("PreAction").is_none()
        && let Some(post) = n.attr("PostAction")
        && super::workflow::hooks::known_sequence_hook(post)
    {
        let mut inner = n.clone();
        inner.attrs.retain(|(k, _)| k != "PostAction");
        let hook = Activity::Hooked { pre: post.to_owned(), inner: Box::new(Activity::Sequence { body: Vec::new(), error_behavior: ErrorBehavior::Stop }) };
        return Activity::Sequence { body: vec![activity(&inner, depth + 1), hook], error_behavior: ErrorBehavior::Stop };
    }
    let hook_known = |a: Option<&str>| a.is_none_or(super::workflow::hooks::known);
    let is_cmdlet = is_cmdlet_name(&n.name);
    // `NewDefaultObject.PostAction` is a code-behind call too (`DefaultObject` activities of GetObjectForNew workflows).
    let hookable = is_cmdlet || (n.name == "NewDefaultObject" && n.attr("PreAction").is_none());
    // Such an activity loads as the
    // cmdlet; `run_hook` faults "not supported" when the cmdlet ran and exmail has not ported the method.
    let post_known = hook_known(n.attr("PostAction")) || is_cmdlet;
    if (n.attr("PreAction").is_some() || n.attr("PostAction").is_some() || n.attr("RawResultAction").is_some())
        && !(hookable && hook_known(n.attr("PreAction")) && post_known && hook_known(n.attr("RawResultAction")))
    {
        // A code-behind method of the original assembly that `workflow/hooks.rs` has not ported.
        return Activity::Unsupported { what: format!("{} (code-behind {})", n.name, n.attr("PreAction").or_else(|| n.attr("PostAction")).unwrap_or("")) };
    }
    let verb = match n.name.as_str() {
        "GetCmdlet" => Some(Verb::Get),
        "GetListCmdlet" => Some(Verb::GetList),
        "SetCmdlet" => Some(Verb::Set),
        "NewCmdlet" => Some(Verb::New),
        "RemoveCmdlet" => Some(Verb::Remove),
        "EnableCmdlet" => Some(Verb::Enable),
        "DisableCmdlet" => Some(Verb::Disable),
        "AddCmdlet" => Some(Verb::Add),
        "RawCmdlet" => Some(Verb::Raw),
        _ => None,
    };
    if let Some(verb) = verb {
        let singleton = n.flag("SingletonObject");
        // `CmdletActivity()` defaults `IdentityVariable` to "Identity"; `GetListCmdlet()` and `NewCmdlet()` set it to "";
        // `SingletonObject = true` clears it.
        let default_identity = if matches!(verb, Verb::GetList | Verb::New) { "" } else { "Identity" };
        let identity_variable = if singleton { String::new() } else { n.attr("IdentityVariable").unwrap_or(default_identity).to_owned() };
        return Activity::Cmdlet(CmdletActivity {
            verb,
            data_object: n.attr("DataObjectName").map(str::to_owned),
            command_text: n.attr("CommandText").map(str::to_owned),
            parameters: n
                .children
                .iter()
                .flat_map(|c| if c.name == "Parameters" { c.children.iter().collect::<Vec<_>>() } else { vec![c] })
                .filter(|c| c.name == "Parameter")
                .map(|p| Parameter {
                    name: p.attr("Name").unwrap_or("").to_owned(),
                    reference: p.attr("Reference").map(str::to_owned),
                    value: p.attr("Value").map(value_spec),
                    ty: match p.attr("Type") {
                        Some("Switch") => ParamType::Switch,
                        Some("RunOnModified") => ParamType::RunOnModified,
                        _ => ParamType::Mandatory,
                    },
                    condition: p.attr("Condition").map(str::to_owned),
                })
                .collect(),
            identity_variable,
            identity_name: n.attr("IdentityName").unwrap_or("Identity").to_owned(),
            singleton,
            force_execution: n.flag("ForceExecution"),
            fill_all_columns: n.flag("FillAllColumns"),
            should_continue_param: n.attr("ShouldContinueParam").unwrap_or("Force").to_owned(),
            default_values: n.children.iter().find(|c| c.name.ends_with(".DefaultValues")).map(sets).unwrap_or_default(),
            error_behavior: eb(n, ErrorBehavior::Stop),
            allow_get: matches!(verb, Verb::Get | Verb::GetList | Verb::Raw) || n.flag("AllowExceuteThruHttpGetRequest"),
            disable_logging: n.flag("DisableLogging"),
            pre_action: n.attr("PreAction").map(str::to_owned),
            post_action: n.attr("PostAction").or_else(|| n.attr("RawResultAction")).map(str::to_owned),
        });
    }
    let branch_then = |n: &Node| -> Option<Box<Activity>> {
        single_child(n, ".Then", depth).or_else(|| n.children.iter().find(|c| !c.name.contains('.')).map(|c| Box::new(activity(c, depth + 1))))
    };
    match n.name.as_str() {
        "If" => Activity::If { condition: n.attr("Condition").unwrap_or("").to_owned(), then: branch_then(n), otherwise: single_child(n, ".Else", depth), error_behavior: eb(n, ErrorBehavior::Stop) },
        "IfInRole" => Activity::IfInRole { role: n.attr("Role").unwrap_or("").to_owned(), then: branch_then(n), otherwise: single_child(n, ".Else", depth), error_behavior: eb(n, ErrorBehavior::Stop) },
        "Sequence" => Activity::Sequence {
            body: n.children.iter().flat_map(|c| if c.name == "Sequence.Body" { c.children.iter().collect::<Vec<_>>() } else { vec![c] }).filter(|c| !c.name.contains('.')).map(|c| activity(c, depth + 1)).collect(),
            error_behavior: eb(n, ErrorBehavior::Stop),
        },
        // `Pipeline`: the commands of its activities as one PowerShell pipeline. The shipped ones are a `Get-` piped into a `Set-`.
        "Pipeline" => match n.children.iter().filter(|c| !c.name.contains('.')).map(|c| activity(c, depth + 1)).collect::<Vec<_>>().as_slice() {
            [Activity::Cmdlet(get), Activity::Cmdlet(set)] if matches!(get.verb, Verb::Get | Verb::GetList) && set.verb == Verb::Set => {
                Activity::Pipeline { get: Box::new(get.clone()), set: Box::new(set.clone()), error_behavior: eb(n, ErrorBehavior::Stop) }
            }
            _ => Activity::Unsupported { what: "Pipeline".into() },
        },
        "Foreach" => match n.children.iter().find(|c| !c.name.contains('.')).or_else(|| n.children.iter().find(|c| c.name == "Foreach.Activity").and_then(|w| w.children.first())) {
            Some(b) => Activity::Foreach {
                collection: n.attr("Collection").unwrap_or("").to_owned(),
                item: n.attr("Item").unwrap_or("").to_owned(),
                failed: n.attr("FailedCollection").map(str::to_owned),
                body: Box::new(activity(b, depth + 1)),
                // `Foreach()` sets `ErrorBehavior = SilentlyContinue`.
                error_behavior: eb(n, ErrorBehavior::SilentlyContinue),
            },
            None => Activity::Unsupported { what: "Foreach without activity".into() },
        },
        "Assign" => Activity::Assign { variable: n.attr("Variable").unwrap_or("").to_owned(), value: n.attr("Value").map(value_spec).unwrap_or(ValueSpec::Text(String::new())) },
        "GetDatabaseDetailInfoCmdlet" => Activity::DatabaseDetails { command: n.attr("CommandText").unwrap_or("").to_owned() },
        "BackLinkResolver" => Activity::BackLink {
            command: n.attr("CommandText").unwrap_or("").to_owned(),
            link_property: n.attr("LinkProperty").unwrap_or("").to_owned(),
            output: n.attr("OutputVariable").unwrap_or("").to_owned(),
            identity_variable: n.attr("IdentityVariable").unwrap_or("Identity").to_owned(),
            error_behavior: eb(n, ErrorBehavior::Stop),
        },
        "NewDefaultObject" => Activity::NewDefaultObject { data_objects: n.attr("DataObjectNames").map(str::to_owned), defaults: sets(n), post_action: n.attr("PostAction").map(str::to_owned) },
        other => Activity::Unsupported { what: other.to_owned() },
    }
}

/// `Foreach` items need a column (`Activity.GetExtendedColumns`).
pub fn extended_columns(svc: &Service) -> Vec<String> {
    fn walk(a: &Activity, out: &mut Vec<String>) {
        match a {
            Activity::Foreach { item, body, .. } => {
                if !out.contains(item) {
                    out.push(item.clone());
                }
                walk(body, out);
            }
            Activity::If { then, otherwise, .. } | Activity::IfInRole { then, otherwise, .. } => {
                for b in [then, otherwise].into_iter().flatten() {
                    walk(b, out);
                }
            }
            Activity::Sequence { body, .. } => body.iter().for_each(|b| walk(b, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for w in &svc.workflows {
        for a in &w.activities {
            walk(a, &mut out);
        }
    }
    out
}

/// The implicit parameters the cmdlet activities add (`GetCmdlet.DoPreRunCore`, `SetCmdlet.BuildParameters`, `PipelineCmdlet.DoPreRunCore`).
pub fn identity_parameter(c: &CmdletActivity) -> Parameter {
    Parameter::mandatory(&c.identity_name, &c.identity_variable)
}

pub fn switch_parameter(name: &str) -> Parameter {
    Parameter::switch(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<!-- Copyright Contoso test file -->
<Service Name="Zz" xmlns="clr-namespace:X" xmlns:s="clr-namespace:System;assembly=mscorlib" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
  <Service.Variables>
    <Variable DataObjectName="Dom" Name="Identity" Type="{x:Type s:Object}" />
    <Variable DataObjectName="Dom" Name="Name" Type="{x:Type s:String}" UnicodeString="true" />
    <Variable Name="Flag" Type="{x:Type s:Boolean}" Value="=> !DDIUtil.IsInRole(&quot;Set-X&quot;)" />
  </Service.Variables>
  <Service.DataObjects><DataObject Name="Dom" Type="{x:Type data:RemoteDomain}" /></Service.DataObjects>
  <GetListWorkflow ResultSize="=>5" Output="Identity,Name">
    <GetListCmdlet DataObjectName="Dom" ErrorBehavior="SilentlyContinue">
      <Parameter Name="Identity" Value="Name=>String(@1[Name])" Condition="Name=>!DDIHelper.IsEmptyValue(@1[Name])" />
    </GetListCmdlet>
  </GetListWorkflow>
  <GetObjectWorkflow Output="Identity,Name"><GetCmdlet DataObjectName="Dom" /></GetObjectWorkflow>
  <SetObjectWorkflow><SetCmdlet DataObjectName="Dom"><Parameter Name="MakeDefault" Reference="Flag" Type="RunOnModified" /></SetCmdlet></SetObjectWorkflow>
  <Workflow Name="Odd"><If Condition="=>true"><If.Then><Pipeline /></If.Then></If></Workflow>
</Service>"#;

    #[test]
    fn reads_the_vocabulary_and_drops_comments() {
        let s = load(SAMPLE.as_bytes()).unwrap();
        assert_eq!(s.name, "Zz");
        assert_eq!(s.variables.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Identity", "Name", "Flag", "ShouldContinue", "LastErrorContext"]);
        assert_eq!(s.data_object("Dom").unwrap().type_name, "RemoteDomain");
        assert!(s.variable("Name").unwrap().unicode_string);
        assert_eq!(s.variable("Flag").unwrap().value, Some(ValueSpec::Expr("=> !DDIUtil.IsInRole(\"Set-X\")".into())));
        // Service.Initialize: the Get activities follow the Set ones.
        let set = s.workflow("SetObject").unwrap();
        assert_eq!(set.activities.len(), 2);
        assert!(matches!(&set.activities[1], Activity::Cmdlet(c) if c.verb == Verb::Get));
        let odd = s.workflow("Odd").unwrap();
        assert!(matches!(&odd.activities[0], Activity::If { then: Some(t), .. } if matches!(**t, Activity::Unsupported { .. })));
        assert_eq!(s.workflow("GetList").unwrap().output_variables().unwrap(), ["Identity", "Name"]);
        assert!(s.workflow("getlist").is_none(), "workflow names are case sensitive");
    }

    #[test]
    fn refuses_hostile_files() {
        assert_eq!(load(b"<!DOCTYPE x [<!ENTITY a 'b'>]><Service/>").unwrap_err().to_string(), "DDI file is not well-formed XML: DTDs are not allowed");
        assert!(matches!(load(b"<Service>"), Err(XamlError::Xml(_))));
        assert!(matches!(load(b"<Other/>"), Err(XamlError::NoService)));
        assert!(matches!(load(b""), Err(XamlError::NoService)));
        let deep = format!("<Service>{}{}</Service>", "<a>".repeat(100), "</a>".repeat(100));
        assert_eq!(load(deep.as_bytes()).unwrap_err(), XamlError::Limits);
        assert_eq!(load(&vec![b' '; MAX_FILE + 1]).unwrap_err(), XamlError::Limits);
        // A deeply nested If chain must not overflow the stack.
        let mut x = String::from("<Service><Workflow Name=\"W\">");
        for _ in 0..20 {
            x.push_str("<If Condition=\"=>true\"><If.Then>");
        }
        x.push_str("<Assign Variable=\"a\" Value=\"b\"/>");
        for _ in 0..20 {
            x.push_str("</If.Then></If>");
        }
        x.push_str("</Workflow></Service>");
        assert!(load(x.as_bytes()).is_ok());
    }

    #[test]
    fn markup_values() {
        assert_eq!(value_spec("{VariableReference Foo, false}"), ValueSpec::VarRef { variable: "Foo".into(), use_input: false });
        assert_eq!(value_spec("{VariableReference Variable=Foo}"), ValueSpec::VarRef { variable: "Foo".into(), use_input: true });
        assert_eq!(value_spec("{Resolver x}"), ValueSpec::Unsupported("Resolver".into()));
        assert_eq!(value_spec("plain"), ValueSpec::Text("plain".into()));
    }
}
