//! Slice 10b (mail flow): the controls of the rule pages. `PopupLauncher`, `CommandColumnHeader` (read by the list view), the rule editor
//! (`RuleEditor`, `JournalRuleEditor`) and `CALWarningLabel`. Ported from `Microsoft.Exchange.Management.ControlPanel`(`.WebControls`).

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, unsupported};
use super::render::render as render_ctl;
use super::render::Ctx;

pub const TAGS: [&str; 3] = ["ecp:journalruleeditor", "ecp:transportruleeditor", "ecp:calwarninglabel"];

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag)
}

/// Controls that take an automatic `ctlNN` id when the page gives none.
pub fn no_auto_id(tag: &str) -> bool {
    tag != "ecp:calwarninglabel"
}

/// `RuleEditor`: `ClientScriptResource` `Rules.js`.
pub fn prepare(cx: &mut Ctx, tree: &[Ctl]) {
    fn any(c: &Ctl) -> bool {
        matches!(&c.k, K::Ext(t) if t == "ecp:journalruleeditor" || t == "ecp:transportruleeditor") || c.kids.iter().any(any)
    }
    if tree.iter().any(any) && !cx.extra_scripts.contains(&"rules.js") {
        cx.extra_scripts.push("rules.js");
    }
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:journalruleeditor" => rule_editor(cx, c, "JournalRuleEditor", &JOURNAL),
        "ecp:transportruleeditor" => rule_editor(cx, c, "TransportRuleEditor", &super::rules_tr::TRANSPORT),
        "ecp:calwarninglabel" => cal_warning(cx, c),
        _ => unsupported(format!("{tag} is not a rules control")),
    }
}

/// The client id scope of a control (the naming container's prefix).
fn scope_of(c: &Ctl) -> String {
    match &c.id {
        Some(id) => c.cid.strip_suffix(id.as_str()).unwrap_or("").to_owned(),
        None => c.cid.rsplit_once('_').map(|(a, _)| format!("{a}_")).unwrap_or_default(),
    }
}

/// The client id of the control an extender names by `ID` (`Control.FindControl`): in the naming container of the launcher, which is
/// the content container of a `Properties` pane; the pane itself (a sibling of that container's content) is found one level up.
pub(super) fn owner_id(c: &Ctl, id: &str) -> String {
    let scope = scope_of(c);
    match scope.strip_suffix("contentContainer_") {
        Some(up) => format!("{up}{id}"),
        None => format!("{scope}{id}"),
    }
}

// ---- the rule editor ---------------------------------------------------------------------------------------------------

/// One parameter of a rule phrase (`FormletParameter` and its subclasses). `class` is the data contract (`PeopleParameter`), `extra` its own members
/// (JSON, sorted by name, written after the base members).
pub struct Param {
    pub class: &'static str,
    pub name: &'static str,
    /// `TaskParameterNames`: the cmdlet parameters the user needs the write role for.
    pub task: &'static [&'static str],
    pub exact: bool,
    pub no_selection: Option<&'static str>,
    /// `DialogTitle` and `DialogLabel`: keys of `Strings`.
    pub title: &'static str,
    pub label: &'static str,
    /// `FormletType`: the control of the editor's hidden panel that edits the parameter (`""`: none).
    pub formlet: &'static str,
    /// `EditorType` (without the `Editor` suffix) when it is not the class (`BooleanParameter`: `HiddenParameter`).
    pub editor: Option<&'static str>,
    pub extra: Vec<(&'static str, Json)>,
}

/// A value of a data contract member.
pub enum Json {
    Bool(bool),
    Str(&'static str),
    Int(i64),
    Null,
    /// `EnumValue[] Values` and `EnumValue DefaultValue` of an `EnumParameter`.
    EnumValues(super::rules_tr::EnumSrc),
    EnumDefault(super::rules_tr::EnumSrc),
    /// `ByteQuantifiedSizeParameter.Unit`.
    Units,
}

/// A condition, action or exception (`RulePhrase`, `RuleCondition`). `naming` is the `NamingFormat` of a condition.
pub struct Phrase {
    pub name: &'static str,
    pub display: &'static str,
    pub group: &'static str,
    pub fly_out: &'static str,
    pub params: Vec<Param>,
    pub simple: bool,
    pub naming: Option<&'static str>,
    /// `ExplanationText` (key of `Strings`) and `AdditionalRoles`.
    pub expl: &'static str,
    pub roles: &'static str,
}

/// What a rule service tells its editor (`RuleDataService`): the task noun, the name limit and the phrases.
pub struct Service {
    pub noun: &'static str,
    pub name_max: usize,
    pub conditions: fn() -> Vec<Phrase>,
    pub actions: fn() -> Vec<Phrase>,
    pub exceptions: fn() -> Vec<Phrase>,
    /// `TransportRuleEditor`: the static options (priority, mode, activation dates, comments) and their descriptor members.
    pub transport: bool,
}

fn journal_conditions() -> Vec<Phrase> {
    vec![Phrase {
        name: "Recipient",
        display: "JournalRecipientParameterLabel",
        group: "TransportRuleSenderGroupText",
        fly_out: "TransportRuleFromFlyOutText",
        params: vec![Param { class: "PeopleParameter", name: "Recipient", task: &["Recipient"], exact: false, no_selection: Some("TransportRulePeopleParameterNoSelectionText"), title: "", label: "", formlet: "PeoplePicker", editor: None, extra: vec![("GroupPicker", Json::Bool(false)), ("PickerType", Json::Str("PickSelectMailbox"))] }],
        simple: true,
        naming: Some("JournalRuleAutoNameFormatString"),
        expl: "",
        roles: "",
    }]
}

fn journal_actions() -> Vec<Phrase> {
    [("JournalRuleAllMessagesLabel", "Global"), ("JournalRuleInternalMessagesLabel", "Internal"), ("JournalRuleExternalMessagesLabel", "External")]
        .into_iter()
        .map(|(label, scope)| Phrase {
            name: "JournalRuleScope",
            display: label,
            group: "",
            fly_out: "",
            params: vec![Param { class: "JournalRuleScopeParameter", name: scope, task: &["Scope"], exact: true, no_selection: None, title: "", label: "", formlet: "", editor: None, extra: vec![("Value", Json::Bool(true)), ("DefaultText", Json::Str(scope))] }],
            simple: true,
            naming: None,
            expl: "",
            roles: "",
        })
        .collect()
}

fn none() -> Vec<Phrase> {
    Vec::new()
}

pub static JOURNAL: Service = Service { noun: "JournalRule", name_max: 64, conditions: journal_conditions, actions: journal_actions, exceptions: none, transport: false };

fn json_str(s: &str) -> String {
    super::ecp::js_json(s)
}

/// `DataContractJsonSerializer` string: `"` `\` `/` and control characters escaped, nothing else.
pub(super) fn dc_json(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '/' => o.push_str("\\/"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            // `JsonExtension.ToJsonString`: `unsafeCharactersRegex` replaced with `\u` and upper case hex digits (UTF-16 units)
            '\u{7f}'..='\u{9f}' | '\u{ad}' | '\u{600}'..='\u{604}' | '\u{70f}' | '\u{17b4}' | '\u{17b5}' | '\u{200c}'..='\u{200f}' | '\u{2028}'..='\u{202f}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff0}'..='\u{ffff}' => o.push_str(&format!("\\u{:04X}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn member(cx: &Ctx, j: &Json) -> Res<String> {
    Ok(match j {
        Json::Bool(b) => b.to_string(),
        Json::Str(s) => dc_json(s),
        Json::Int(i) => i.to_string(),
        Json::Null => "null".to_owned(),
        Json::EnumValues(src) => super::rules_tr::enum_values_json(cx, src)?,
        Json::EnumDefault(src) => super::rules_tr::enum_default_json(cx, src)?,
        Json::Units => {
            let u: Res<Vec<String>> = ["MailboxUsageUnitKB", "MailboxUsageUnitMB", "MailboxUsageUnitGB", "MailboxUsageUnitTB"].iter().map(|k| Ok(dc_json(&res(cx, k)?))).collect();
            format!("[{}]", u?.join(","))
        }
    })
}

fn res(cx: &Ctx, key: &str) -> Res<String> {
    if key.is_empty() { Ok(String::new()) } else { cx.env.string("Strings", key) }
}

/// `DataContractJsonSerializer` of a `RulePhrase[]`: the members of the base class first, each class's alphabetically.
fn phrases_json(cx: &Ctx, list: &[Phrase]) -> Res<String> {
    let mut out = Vec::new();
    for p in list {
        let mut o = format!("{{\"__type\":{}", dc_json(if p.naming.is_some() { "RuleCondition:ECP" } else { "RulePhrase:ECP" }));
        o.push_str(&format!(",\"DisplayText\":{},\"DisplayedInSimpleMode\":{},\"ExplanationText\":{},\"FlyOutText\":{},\"GroupText\":{},\"Name\":{},\"Parameters\":[", dc_json(&res(cx, p.display)?), p.simple, dc_json(&res(cx, p.expl)?), dc_json(&res(cx, p.fly_out)?), dc_json(&res(cx, p.group)?), dc_json(p.name)));
        for (i, q) in p.params.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str(&format!("{{\"__type\":{},\"DialogLabel\":{},\"DialogTitle\":{},\"EditorType\":{}", dc_json(&format!("{}:ECP", q.class)), dc_json(&res(cx, q.label)?), dc_json(&res(cx, q.title)?), dc_json(&format!("{}Editor", q.editor.unwrap_or(q.class)))));
            if q.exact {
                o.push_str(",\"ExactMatch\":true");
            }
            o.push_str(&format!(",\"Name\":{},\"NoSelectionText\":{},\"RequiredField\":true", dc_json(q.name), dc_json(&res(cx, q.no_selection.unwrap_or(""))?)));
            // the own members of the subclasses: base class first, each class's alphabetical (the order of the list)
            for (k, v) in &q.extra {
                o.push_str(&format!(",{}:{}", dc_json(k), member(cx, v)?));
            }
            o.push('}');
        }
        o.push_str("],\"StopProcessingRulesByDefault\":false");
        if let Some(n) = p.naming {
            o.push_str(&format!(",\"NamingFormat\":{},\"PreCannedText\":\"\"", dc_json(&res(cx, n)?)));
        }
        o.push('}');
        out.push(o);
    }
    Ok(format!("[{}]", out.join(",")))
}

/// `PeoplePicker` (a `FormletControlBase` with no markup of its own): an empty `div` and the picker component.
fn people_picker(cx: &mut Ctx, c: &Ctl, fid: &str) {
    cx.w.add_attr("id", fid);
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.bool("AllowTyping", truthy(c, "AllowTypingInPicker", true));
    d.str("DisplayProperty", "DisplayName");
    // `PickerFormUrl` `~/Pickers/MemberPicker.aspx` resolved against the page
    d.str("PickerFormUrl", &super::inputs::resolve_client_url(cx, "~/Pickers/MemberPicker.aspx"));
    d.str("ValueProperty", "PrimarySmtpAddress");
    create(cx, "PeoplePicker", &d, Some(fid));
}

pub(super) fn truthy(c: &Ctl, name: &str, default: bool) -> bool {
    c.attr(name).map_or(default, |v| v.eq_ignore_ascii_case("true"))
}

/// `RuleEditor.CreateChildControls` and `BuildScriptDescriptor`.
/// The editor is a `div` of class `RuleEditor`: the parameters panel, the hidden panel with the formlets the phrases need, the static options panel,
/// the "more options" link and its panel.
pub(super) fn rule_editor(cx: &mut Ctx, c: &Ctl, ty: &str, svc: &Service) -> Res<()> {
    for (k, _) in &c.attrs {
        let k = k.to_ascii_lowercase();
        if !["runat", "writescope", "databoundproperty", "actionlabel", "conditionlabel", "exceptionlabel", "advmodedialogminsize", "supportadvancedmode", "preferowapicker", "allowtypinginpicker", "caption", "stopprocessingruleshelpid", "uselegacyregexhelpid", "defaultactions", "defaultconditions", "iscopymode", "simplemodeactions", "simplemodeconditions", "defaultvalues"].contains(&k.as_str()) {
            return unsupported(format!("{ty} attribute {k}"));
        }
    }
    let use_set = USE_SET_OBJECT.with(std::cell::Cell::get);
    let write_scope = c.attr("WriteScope").unwrap_or("");
    let (mut conditions, mut actions, exceptions) = ((svc.conditions)(), (svc.actions)(), (svc.exceptions)());
    // `TransportRuleEditor.FilterConditions/FilterActions`: the simple mode lists of the page (`NewTransportRulePage`, `configId`)
    for (attr, list) in [("SimpleModeConditions", &mut conditions), ("SimpleModeActions", &mut actions)] {
        if svc.transport && let Some(names) = c.attr(attr) {
            let names: Vec<&str> = names.split(',').map(str::trim).collect();
            for p in list.iter_mut() {
                p.simple = names.contains(&p.name);
            }
        }
    }
    let id = c.cid.clone();
    let verb = if use_set { "Set-" } else { "New-" };
    // `HasPermissionsOnPhrase`: the write role of the cmdlet parameters of each parameter of the phrase (with the phrase's additional roles)
    let allowed = |ph: &Phrase| {
        ph.params.iter().all(|q| {
            if q.task.is_empty() {
                return true;
            }
            let extra = if ph.roles.is_empty() { String::new() } else { format!("{}+", ph.roles) };
            cx.env.roles.is_in_role(&format!("{extra}{verb}{}?{}{write_scope}", svc.noun, q.task.join("&")))
        })
    };
    let mut non_writable: Vec<&str> = conditions.iter().chain(&actions).chain(&exceptions).filter(|p| !allowed(p)).map(|p| p.name).collect();
    if !cx.env.roles.is_in_role(&format!("{verb}{}?Name{write_scope}", svc.noun)) {
        non_writable.push("Name");
    }
    if svc.transport {
        non_writable.extend(super::rules_tr::non_writable_names(cx, verb, svc.noun, write_scope));
    }
    // the formlet controls the phrases need (one per control type, in the order the phrases first need them: `RuleEditor.GetRequiredFormlets`)
    let mut formlets: Vec<&'static str> = Vec::new();
    for p in conditions.iter().chain(&actions).chain(&exceptions) {
        for q in &p.params {
            if !q.formlet.is_empty() && !formlets.contains(&q.formlet) {
                formlets.push(q.formlet);
            }
        }
    }
    let prefer_owa = truthy(c, "PreferOwaPicker", true);
    if prefer_owa && formlets.contains(&"PeoplePicker") {
        // `OwaPickerUtil.CanUseOwaPicker` needs the OWA picker of Exchange Online
        return unsupported("PeoplePicker with the OWA picker");
    }
    cx.w.add_attr("id", &id);
    cx.w.add_attr("class", "RuleEditor");
    cx.w.add_attr("mode", "simple");
    cx.w.render_begin_tag("div");
    let panel = |cx: &mut Ctx, name: &str, class: Option<&str>, body: &dyn Fn(&mut Ctx) -> Res<()>| -> Res<()> {
        cx.w.add_attr("id", &format!("{id}_{name}"));
        if let Some(cl) = class {
            cx.w.add_attr("class", cl);
        }
        cx.w.render_begin_tag("div");
        body(cx)?;
        cx.w.render_end_tag();
        Ok(())
    };
    panel(cx, "parametersPanel", None, &|_| Ok(()))?;
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    for (i, f) in formlets.iter().enumerate() {
        let fid = format!("{id}_ctl{:02}", i + 1);
        match *f {
            "PeoplePicker" => people_picker(cx, c, &fid),
            other => super::rules_tr::formlet(cx, other, &fid)?,
        }
    }
    cx.w.render_end_tag();
    panel(cx, "staticOptionsPanel", None, &|cx| if svc.transport { super::rules_tr::static_options(cx, &id, formlets.len()) } else { Ok(()) })?;
    cx.w.add_attr("class", "MoreOptionDiv");
    cx.w.render_begin_tag("div");
    let more = cx.env.string("Strings", "RuleMoreOptions")?;
    cx.w.add_attr_raw("href", "javascript:void(0);");
    cx.w.add_attr("id", &format!("{id}_btnMoreOption"));
    cx.w.add_attr("class", "MoreOptionLnk");
    cx.w.render_begin_tag("a");
    cx.w.write(&super::engine::encode_text(&more));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    panel(cx, "evenMoreOptionsPanel", Some("hidden"), &|cx| if svc.transport { super::rules_tr::more_options(cx, &id) } else { Ok(()) })?;
    cx.w.render_end_tag();
    let mut d = Desc::default();
    for (attr, prop) in [("ActionLabel", "ActionLabel"), ("ConditionLabel", "ConditionLabel"), ("ExceptionLabel", "ExceptionLabel"), ("Caption", "Caption")] {
        if let Some(v) = c.attr(attr).filter(|v| !v.is_empty()) {
            d.str(prop, v);
        }
    }
    let (w, h) = c
        .attr("AdvModeDialogMinSize")
        .and_then(|v| v.split_once(','))
        .and_then(|(w, h)| Some((w.trim().parse::<i64>().ok()?, h.trim().parse::<i64>().ok()?)))
        .unwrap_or((700, 450));
    d.str("AdvModeDialogMinHeight", &h.to_string());
    d.str("AdvModeDialogMinWidth", &w.to_string());
    d.str("RuleNameMaxLength", &svc.name_max.to_string());
    d.raw("MoreOptionButton", format!("$get({})", json_str(&format!("{id}_btnMoreOption"))));
    d.raw("StaticOptionsPanel", format!("$get({})", json_str(&format!("{id}_staticOptionsPanel"))));
    d.raw("MoreOptionsPanel", format!("$get({})", json_str(&format!("{id}_evenMoreOptionsPanel"))));
    d.raw("ParametersPanel", format!("$get({})", json_str(&format!("{id}_parametersPanel"))));
    if !use_set {
        d.bool("UseSetObject", false);
    }
    d.bool("SupportAdvancedMode", truthy(c, "SupportAdvancedMode", true));
    d.raw("NonWritablePhraseNames", format!("[{}]", non_writable.iter().map(|n| json_str(n)).collect::<Vec<_>>().join(",")));
    d.raw("AllConditions", phrases_json(cx, &conditions)?);
    d.raw("AllActions", phrases_json(cx, &actions)?);
    d.raw("AllExceptions", phrases_json(cx, &exceptions)?);
    // `RuleEditor.DefaultConditions/DefaultActions/DefaultValues` (set by `NewTransportRulePage.OnLoad`)
    for (attr, prop) in [("DefaultConditions", "DefaultConditions"), ("DefaultActions", "DefaultActions")] {
        if let Some(v) = c.attr(attr) {
            d.raw(prop, format!("[{}]", v.split(',').map(|n| dc_json(n.trim())).collect::<Vec<_>>().join(",")));
        }
    }
    if let Some(v) = c.attr("DefaultValues") {
        // `new JsonDictionary<string>(defaultValues).ToJsonString()`: `name=value` pairs
        // (`JsonDictionary<string>` is a data contract with a `__type` and one member per entry)
        let pairs: String = v.split(',').filter_map(|kv| kv.split_once('=')).map(|(k, v)| format!(",{}:{}", dc_json(k), dc_json(v))).collect();
        d.raw("DefaultValues", format!("{{\"__type\":\"JsonDictionaryOfstring:#Microsoft.Exchange.Management.ControlPanel\"{pairs}}}"));
    }
    if svc.transport {
        super::rules_tr::editor_descriptor(cx, &mut d, &id, c)?;
    }
    d.bool("IsCopyMode", truthy(c, "IsCopyMode", false));
    create(cx, ty, &d, Some(&id));
    Ok(())
}

thread_local! {
    /// `Properties.UseSetObject` of the pane the editor is in (`RuleEditor.UseSetObject`): set by the pane before it renders its content.
    pub(super) static USE_SET_OBJECT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// `CALWarningLabel`: a table row with the information sprite and the help link (the text of the role: `Enterprise`, or `LiveID` for the
/// data center). Without a text the control is not visible.
fn cal_warning(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let text = if cx.env.roles.is_in_role("Enterprise") { c.attr("EnterpriseText") } else if cx.env.roles.is_in_role("LiveID") { c.attr("DatacenterText") } else { None };
    let Some(text) = text else { return Ok(()) };
    cx.w.render_begin_tag("table");
    cx.w.add_attr("valign", "top");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    let clear = cx.theme("clear1x1.gif");
    cx.w.add_attr("class", " CommonSprite Information");
    cx.w.add_attr("title", "");
    cx.w.add_attr("src", &clear);
    cx.w.add_attr("alt", "");
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_begin_tag("td");
    // the help link is the next control of the container (`ctlNN` after the label's own)
    // lab (`NewJournalRule.aspx`, `EditJournalRule.aspx`): the literal runs before the editor and before the label take `ctl00` and `ctl01` of the
    // content container, so the label is `ctl02` and its help link `ctl03` (the engine does not count literal runs)
    let hid = match c.cid.rsplit_once("_ctl").and_then(|(a, n)| n.parse::<u32>().ok().map(|n| format!("{a}_ctl{:02}", n + 3))) {
        Some(h) => h,
        None => return unsupported("CALWarningLabel without an automatic id"),
    };
    let link = Ctl {
        k: K::Ext("ecp:helplink".to_owned()),
        id: None,
        cid: hid,
        attrs: vec![("HelpId".to_owned(), "LearnMoreCAL".to_owned()), ("Text".to_owned(), text.to_owned()), ("TextIsFormatString".to_owned(), "true".to_owned())],
        kids: Vec::new(),
        visible: true,
    };
    render_ctl(cx, &link)?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}
