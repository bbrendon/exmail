//! The Inbox rules editor and the rule details (slice 12d): `RuleEditor`/`InboxRuleEditor` with its formlets and `RuleDetails`, and the
//! `ScriptManagerProxy` references of `InboxRules.ascx` (`Rules.js`).
//! Ported from `Microsoft.Exchange.Management.ControlPanel` (`InboxRules`, `RuleEditor`, `InboxRuleEditor`, `RulePhrase`, `RuleCondition`,
//! `FormletParameter` and its subclasses, `RuleDetails`) and `.WebControls` (`EnumPicker`, `EnhancedEnumPicker`, `NumberRangeControl`,
//! `DateRangeControl`, `SimpleEntryEditor<T>`, `OwaPickerUtil`, `InlineEditor`). The catalogue of phrases (`inboxrules_catalog.rs`) holds
//! the keys of the resource strings only; the texts come from the operator's files at run time.
//! Trace: `analysis/112-ecp-options-trace.md` section 15.

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::inboxrules_catalog::PHRASES;
use super::render::Ctx;
use crate::fault::js_string as js;
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Condition,
    Action,
    Exception,
}

/// The parameter class of a phrase (`FormletParameter` subclass) with the keys of its strings.
pub enum P {
    People { picker: &'static str },
    Enhanced { title: &'static str, label: &'static str, service: &'static str, warning: &'static str },
    Strings { title: &'static str, label: &'static str },
    Bool,
    Enum { title: &'static str, label: &'static str, values: &'static str, localized_value: bool },
    NumberRange { tasks: &'static [&'static str], title: &'static str, at_most: &'static str, at_least_at_most: &'static str },
    DateRange { tasks: &'static [&'static str], title: &'static str, before: &'static str, after: &'static str },
    Folder { title: &'static str, label: &'static str },
    Phone,
}

/// One `RulePhrase` / `RuleCondition` of `InboxRules.SupportedConditions/Actions/Exceptions`.
pub struct Ph {
    pub kind: Kind,
    pub name: &'static str,
    /// The `Name` of its `FormletParameter` (the cmdlet parameter).
    pub pname: &'static str,
    pub display: &'static str,
    pub param: P,
    pub and_delimiter: bool,
    /// `RulePhrase.AdditionalRoles`.
    pub roles: &'static str,
    pub naming: &'static str,
    pub pre_canned: &'static str,
    pub group: &'static str,
    pub fly_out: &'static str,
    pub simple: bool,
    pub stop: bool,
}

/// The phrases the engine of this server does not run (`analysis/112-ecp-options-trace.md` section 16): `Set-InboxRule` accepts them, but
/// `ex-ews` answers `MessageClassificationNotFound`, `ConnectedAccountNotFound` or `UnsupportedRule` for them, so the editor does not offer them.
const NOT_OFFERED: [&str; 5] = ["FromSubscription", "HasClassification", "SendTextMessageNotificationTo", "ExceptIfFromSubscription", "ExceptIfHasClassification"];

thread_local! {
    /// The golden tests render the catalogue of the lab (`true`); the server offers what the engine implements.
    static FULL: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with the full catalogue of `InboxRules` (the lab's), for the tests that compare with its captures.
#[cfg(test)]
pub fn with_full_catalog<T>(f: impl FnOnce() -> T) -> T {
    FULL.with(|c| c.set(true));
    let r = f();
    FULL.with(|c| c.set(false));
    r
}

/// The phrases of a kind in `InboxRules` order, without those the engine does not implement.
pub fn phrases(kind: Kind) -> Vec<&'static Ph> {
    let full = FULL.with(Cell::get);
    PHRASES.iter().filter(|p| p.kind == kind && (full || !NOT_OFFERED.contains(&p.name))).collect()
}

/// The phrases removed from the offer.
#[cfg(test)]
pub fn not_offered() -> &'static [&'static str] {
    &NOT_OFFERED
}

// ---- strings ------------------------------------------------------------------------------------------------------------------

fn owa(cx: &Ctx, key: &str) -> Res<String> {
    cx.env.string("OwaOptionStrings", key)
}

fn strings(cx: &Ctx, key: &str) -> Res<String> {
    cx.env.string("Strings", key)
}

/// `LocalizedDescriptionAttribute.FromEnum`: the texts of the enums of the storage library.
fn enum_values(cx: &Ctx, ty: &str, localized_value: bool) -> Res<Vec<(String, String)>> {
    // (enum name, resource of the storage library, from the client strings)
    let (client, items): (bool, &[&str]) = match ty {
        "Importance" => (false, &["Low", "Normal", "High"]),
        "Sensitivity" => (false, &["Normal", "Personal", "Private", "CompanyConfidential"]),
        "InboxRuleMessageType" => (
            false,
            &[
                "AutomaticReply",
                "AutomaticForward",
                "Encrypted",
                "Calendaring",
                "CalendaringResponse",
                "PermissionControlled",
                "Voicemail",
                "Signed",
                "ApprovalRequest",
                "ReadReceipt",
                "NonDeliveryReport",
            ],
        ),
        "RequestedAction" => (true, &["Any", "Call", "DoNotForward", "FollowUp", "ForYourInformation", "Forward", "NoResponseNecessary", "Read", "Reply", "ReplyToAll", "Review"]),
        _ => return unsupported(format!("rule enum {ty}")),
    };
    let mut out = Vec::new();
    for item in items {
        let key = if client { format!("{ty}{item}") } else { format!("InboxRule{}{item}", if ty == "InboxRuleMessageType" { "MessageType" } else { ty }) };
        let key = key.replace("InboxRuleInboxRule", "InboxRule");
        let text = if client { ex_core::managed_resources::storage_client_string(cx.env.client_dir, cx.env.culture, &key) } else { ex_core::managed_resources::storage_string(cx.env.client_dir, cx.env.culture, &key) };
        let Some(text) = text else { return unsupported(format!("storage string {key} not available")) };
        out.push((if localized_value { text.clone() } else { (*item).to_owned() }, text));
    }
    Ok(out)
}

// ---- the JSON of the phrases (`RuleDataService.SupportedConditions.ToJsonString()`) -------------------------------------------

fn enum_value_json(v: &(String, String)) -> String {
    format!("{{\"__type\":\"EnumValue:ECP\",\"DisplayText\":{},\"Value\":{}}}", js(&v.1), js(&v.0))
}

fn parameter_json(cx: &Ctx, ph: &Ph) -> Res<String> {
    let (ty, title, label, no_selection) = match &ph.param {
        P::People { .. } => ("PeopleParameter", String::new(), String::new(), strings(cx, "TransportRulePeopleParameterNoSelectionText")?),
        P::Enhanced { title, label, .. } => ("EnhancedEnumParameter", owa(cx, title)?, owa(cx, label)?, String::new()),
        P::Strings { title, label } => ("StringArrayParameter", owa(cx, title)?, owa(cx, label)?, strings(cx, "TransportRuleStringArrayParameterNoSelectionText")?),
        P::Bool => ("BooleanParameter", String::new(), String::new(), String::new()),
        P::Enum { title, label, .. } => ("EnumParameter", owa(cx, title)?, owa(cx, label)?, String::new()),
        P::NumberRange { title, .. } => ("NumberRangeParameter", owa(cx, title)?, String::new(), String::new()),
        P::DateRange { title, .. } => ("DateRangeParameter", owa(cx, title)?, String::new(), String::new()),
        P::Folder { title, label } => ("FolderParameter", owa(cx, title)?, owa(cx, label)?, String::new()),
        P::Phone => ("NotificationPhoneNumberParameter", String::new(), String::new(), String::new()),
    };
    let editor = if matches!(ph.param, P::Bool) { "HiddenParameterEditor".to_owned() } else { format!("{ty}Editor") };
    // DataContract order: the members of the base class by name, then the subclass's (`FormletParameter`, `HiddenParameter`...)
    let mut s = format!("{{\"__type\":\"{ty}:ECP\",\"DialogLabel\":{},\"DialogTitle\":{},\"EditorType\":{},", js(&label), js(&title), js(&editor));
    if matches!(ph.param, P::Bool) {
        s.push_str("\"ExactMatch\":true,");
    }
    s.push_str(&format!("\"Name\":{},\"NoSelectionText\":{},\"RequiredField\":true", js(ph.pname), js(&no_selection)));
    match &ph.param {
        P::People { picker } => {
            if ph.and_delimiter {
                s.push_str(",\"UseAndDelimiter\":true");
            }
            s.push_str(&format!(",\"GroupPicker\":false,\"PickerType\":{}", js(picker)));
        }
        P::Enhanced { service, warning, .. } => {
            s.push_str(&format!(",\"DefaultValue\":null,\"IsFlags\":false,\"Values\":null,\"NoSelectionWarningText\":{},\"ServicePath\":{}", js(&owa(cx, warning)?), js(service)));
        }
        P::Strings { .. } => s.push_str(",\"DuplicateHandlingType\":0,\"InputWaterMarkText\":null,\"MaxLength\":255,\"ValidationErrorMessage\":null,\"ValidationExpression\":null"),
        P::Bool => s.push_str(",\"Value\":true"),
        P::Enum { values, localized_value, .. } => {
            let v = enum_values(cx, values, *localized_value)?;
            let first = v.first().map_or("null".to_owned(), enum_value_json);
            s.push_str(&format!(",\"DefaultValue\":{first},\"IsFlags\":false,\"Values\":[{}]", v.iter().map(enum_value_json).collect::<Vec<_>>().join(",")));
        }
        P::NumberRange { at_most, at_least_at_most, .. } => {
            s.push_str(&format!(",\"AtLeastAtMostDisplayTemplate\":{},\"AtMostOnlyDisplayTemplate\":{},\"MaxValue\":999999,\"MinValue\":0", js(&owa(cx, at_least_at_most)?), js(&owa(cx, at_most)?)));
        }
        P::DateRange { before, after, .. } => {
            s.push_str(&format!(",\"AfterDateDisplayTemplate\":{},\"BeforeDateDisplayTemplate\":{}", js(&owa(cx, after)?), js(&owa(cx, before)?)));
        }
        P::Folder { .. } | P::Phone => {}
    }
    s.push('}');
    Ok(s)
}

fn text_or_empty(cx: &Ctx, key: &str) -> Res<String> {
    if key.is_empty() { Ok(String::new()) } else { owa(cx, key) }
}

fn phrase_json(cx: &Ctx, ph: &Ph) -> Res<String> {
    let cond = ph.kind == Kind::Condition;
    let mut s = format!(
        "{{\"__type\":\"{}:ECP\",\"DisplayText\":{},\"DisplayedInSimpleMode\":{},\"ExplanationText\":\"\",\"FlyOutText\":{},\"GroupText\":{},\"Name\":{},\"Parameters\":[{}],\"StopProcessingRulesByDefault\":{}",
        if cond { "RuleCondition" } else { "RulePhrase" },
        js(&owa(cx, ph.display)?),
        ph.simple,
        js(&text_or_empty(cx, ph.fly_out)?),
        js(&text_or_empty(cx, ph.group)?),
        js(ph.name),
        parameter_json(cx, ph)?,
        ph.stop
    );
    if cond {
        s.push_str(&format!(",\"NamingFormat\":{},\"PreCannedText\":{}", js(&text_or_empty(cx, ph.naming)?), js(&text_or_empty(cx, ph.pre_canned)?)));
    }
    s.push('}');
    Ok(s)
}

/// `RuleDataService.SupportedConditions.ToJsonString()` (and the actions, exceptions).
pub fn catalogue_json(cx: &Ctx, kind: Kind) -> Res<String> {
    let mut v = Vec::new();
    for p in phrases(kind) {
        v.push(phrase_json(cx, p)?);
    }
    Ok(format!("[{}]", v.join(",")))
}

// ---- formlets -----------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Formlet {
    People,
    EnhancedEnum,
    StringArray,
    Enum,
    NumberRange,
    DateRange,
}

fn formlet_of(p: &P) -> Option<Formlet> {
    Some(match p {
        P::People { .. } => Formlet::People,
        P::Enhanced { .. } => Formlet::EnhancedEnum,
        P::Strings { .. } => Formlet::StringArray,
        P::Enum { .. } => Formlet::Enum,
        P::NumberRange { .. } => Formlet::NumberRange,
        P::DateRange { .. } => Formlet::DateRange,
        P::Bool | P::Folder { .. } | P::Phone => return None,
    })
}

/// `RuleEditor.GetRequiredFormlets`: the formlet types in the order of their first use over the conditions, actions and exceptions.
fn required_formlets() -> Vec<Formlet> {
    let mut v = Vec::new();
    for kind in [Kind::Condition, Kind::Action, Kind::Exception] {
        for p in phrases(kind) {
            if let Some(f) = formlet_of(&p.param)
                && !v.contains(&f)
            {
                v.push(f);
            }
        }
    }
    v
}

fn name_of(cx: &Ctx, id: &str) -> String {
    super::options::unique_id(cx, id)
}

/// The `EnumPicker` control (`EnumPicker.CreateChildControls`) inside its `SimpleEntryEditor`.
fn enum_picker(cx: &mut Ctx, id: &str, script: &str) {
    cx.w.add_attr("id", id);
    cx.w.add_attr("class", "EnumPicker");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &format!("{id}_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
    cx.w.add_attr("name", &format!("{}$bugfix_dropdownhiddenlist", name_of(cx, id)));
    cx.w.add_attr("id", &format!("{id}_bugfix_dropdownhiddenlist"));
    cx.w.add_attr("aria-label", "none");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("select");
    cx.w.add_attr("value", "hidden item");
    cx.w.render_begin_tag("option");
    cx.w.write("hidden item");
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{id}_dropDownList_Description_label"));
    cx.w.add_attr("class", "EnumPickerDescription");
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
    cx.w.add_attr("name", &name_of(cx, &format!("{id}_dropDownList")));
    cx.w.add_attr("id", &format!("{id}_dropDownList"));
    cx.w.add_attr("class", "EnumPickerSelect");
    cx.w.render_begin_tag("select");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.raw("DescriptionLabel", format!("$get(\"{id}_dropDownList_Description_label\")"));
    d.raw("DropDownList", format!("$get(\"{id}_dropDownList\")"));
    create(cx, script, &d, Some(id));
}

fn label_span(cx: &mut Ctx, id: &str) {
    cx.w.add_attr("id", &format!("{id}_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
}

fn simple_entry_editor(cx: &mut Ctx, edit_id: &str, type_name: &str) {
    let mut d = Desc::default();
    d.str("EditControlID", edit_id);
    d.str("TypeName", type_name);
    d.raw("Width", "-1");
    create(cx, "SimpleEntryEditor", &d, None);
}

fn text_cell_label(cx: &mut Ctx, id: &str, text: &str) {
    cx.w.add_attr("class", "labelCell");
    cx.w.render_begin_tag("td");
    // `HtmlGenericControl("div")` writes its tags without line breaks
    cx.w.write(&format!("<div><span id=\"{id}_label\">{}</span></div>", encode_text(text)));
    cx.w.render_end_tag();
}

fn number_range(cx: &mut Ctx, id: &str) -> Res<()> {
    let (at_least, at_most) = (strings(cx, "AtLeast")?, strings(cx, "AtMost")?);
    cx.w.add_attr("id", id);
    cx.w.add_attr("class", "valueRangePicker");
    cx.w.render_begin_tag("div");
    label_span(cx, id);
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    for (box_id, text) in [("tbxAtLeast", &at_least), ("tbxAtMost", &at_most)] {
        cx.w.render_begin_tag("tr");
        text_cell_label(cx, &format!("{id}_{box_id}"), text);
        cx.w.write_line();
        cx.w.add_attr("class", "inputCell");
        cx.w.render_begin_tag("td");
        cx.w.add_attr("name", &name_of(cx, &format!("{id}_{box_id}")));
        cx.w.add_attr("type", "text");
        cx.w.add_attr("id", &format!("{id}_{box_id}"));
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        if box_id == "tbxAtLeast" {
            cx.w.write_line();
        }
    }
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_end_tag();
    // the two `NumericInputExtender`s (ids by their position in the control)
    for (ext, target) in [("ctl09", "tbxAtLeast"), ("ctl10", "tbxAtMost")] {
        let mut d = Desc::default();
        d.str("id", &format!("{id}_{ext}"));
        create(cx, "NumericInputBehavior", &d, Some(&format!("{id}_{target}")));
    }
    let mut d = Desc::default();
    d.raw("AtLeastTextbox", format!("$get(\"{id}_tbxAtLeast\")"));
    d.raw("AtMostTextbox", format!("$get(\"{id}_tbxAtMost\")"));
    create(cx, "NumberRangeControl", &d, Some(id));
    Ok(())
}

fn date_range(cx: &mut Ctx, id: &str) -> Res<()> {
    let (after, before) = (strings(cx, "After")?, strings(cx, "Before")?);
    cx.w.add_attr("id", id);
    cx.w.add_attr("class", "valueRangePicker");
    cx.w.render_begin_tag("div");
    label_span(cx, id);
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    // (check box, picker) per row, by their automatic ids in the control
    for (cb, picker, text) in [("ctl04", "ctl06", &after), ("ctl10", "ctl12", &before)] {
        cx.w.render_begin_tag("tr");
        cx.w.add_attr("class", "checkBoxCell");
        cx.w.render_begin_tag("td");
        let cbid = format!("{id}_{cb}");
        cx.w.write(&format!("<div><input id=\"{cbid}\" type=\"checkbox\" name=\"{}\" /><label for=\"{cbid}\">{}</label></div>", name_of(cx, &cbid), encode_text(text)));
        cx.w.render_end_tag();
        cx.w.write_line();
        cx.w.add_attr("class", "dateCell");
        cx.w.render_begin_tag("td");
        let mut p = Ctl { k: K::Ext("ecp:datetimepicker".to_owned()), id: None, cid: format!("{id}_{picker}"), attrs: vec![("HasTimePicker".to_owned(), "false".to_owned())], kids: Vec::new(), visible: true };
        p.id = Some(picker.to_owned());
        super::options_controls::render(cx, &p, "ecp:datetimepicker")?;
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        if cb == "ctl04" {
            cx.w.write_line();
        }
    }
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.raw("AfterDateCheckBox", format!("$get(\"{id}_ctl04\")"));
    d.raw("BeforeDateCheckBox", format!("$get(\"{id}_ctl10\")"));
    d.component("AfterDatePicker", &format!("{id}_ctl06"));
    d.component("BeforeDatePicker", &format!("{id}_ctl12"));
    create(cx, "DateRangeControl", &d, Some(id));
    Ok(())
}

/// The OWA picker's helper of a picker control, when the user can use it.
pub(super) fn owa_picker_util(cx: &mut Ctx, id: &str) -> bool {
    let owa_util = cx.env.roles.is_in_role("LogonUserMailbox+OWA+MailboxFullAccess+!DelegatedAdmin");
    if owa_util {
        let util = format!("{id}_owaUtil");
        cx.w.add_attr("id", &util);
        cx.w.add_attr("class", "OwaUtilDiv");
        cx.w.render_begin_tag("div");
        let src = if cx.browser.is_ie() { format!(" src=\"{}\"", super::uplevel::blank_htm(cx)) } else { String::new() };
        cx.w.write(&format!("<Iframe id=\"{util}_iframe\" style=\"display:none;width:0px;height:0px;\" tabindex=\"-1\" class=\"HiddenForScreenReader\"{src}></Iframe>"));
        cx.w.render_end_tag();
        let mut d = Desc::default();
        d.raw("IframeElement", format!("$get(\"{util}_iframe\")"));
        d.str("NameSpace", "OwaPeoplePickerUtil");
        create(cx, "OwaPickerUtil", &d, Some(&util));
    }
    owa_util
}

fn people_picker(cx: &mut Ctx, id: &str) {
    cx.w.add_attr("id", id);
    cx.w.render_begin_tag("div");
    // `PeoplePicker.CreateChildControls`
    let owa_util = owa_picker_util(cx, id);
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.bool("AllowTyping", true);
    d.str("DisplayProperty", "DisplayName");
    d.str("PickerFormUrl", "../Pickers/MemberPicker.aspx");
    d.str("ValueProperty", "PrimarySmtpAddress");
    if owa_util {
        d.component("OwaPickerUtil", &format!("{id}_owaUtil"));
    }
    create(cx, "PeoplePicker", &d, Some(id));
}

fn formlet(cx: &mut Ctx, editor: &str, n: usize, f: Formlet) -> Res<()> {
    let id = format!("{editor}_ctl{n:02}");
    if f == Formlet::People {
        people_picker(cx, &id);
        return Ok(());
    }
    // `SimpleEntryEditor<T>`: a hidden panel with the edit control inside (its automatic id `ctl00`)
    let inner = format!("{id}_ctl00");
    cx.w.add_attr("id", &id);
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    match f {
        Formlet::EnhancedEnum => {
            enum_picker(cx, &inner, "EnhancedEnumPicker");
            simple_entry_editor(cx, &inner, "EnhancedEnumComboBoxModalEditor");
        }
        Formlet::Enum => {
            enum_picker(cx, &inner, "EnumPicker");
            simple_entry_editor(cx, &inner, "EnumComboBoxModalEditor");
        }
        Formlet::StringArray => {
            // `StringArrayModalEditor`: an `InlineEditor` with the watermark text and the class `inlineEditorFormlet`
            let wm = strings(cx, "InlineEditorInputWaterMarkText")?;
            let c = Ctl {
                k: K::Ext("ecp:inlineeditor".to_owned()),
                id: Some("ctl00".to_owned()),
                cid: inner.clone(),
                attrs: vec![("CssClass".to_owned(), "inlineEditorFormlet".to_owned()), ("InputWaterMarkText".to_owned(), wm), (super::options::LABEL_MARKER.to_owned(), String::new())],
                kids: Vec::new(),
                visible: true,
            };
            super::options::inline_editor(cx, &c)?;
            simple_entry_editor(cx, &inner, "StringArrayModalEditor");
        }
        Formlet::NumberRange => {
            number_range(cx, &inner)?;
            simple_entry_editor(cx, &inner, "NumberRangeModalEditor");
        }
        Formlet::DateRange => {
            date_range(cx, &inner)?;
            simple_entry_editor(cx, &inner, "DateRangeModalEditor");
        }
        Formlet::People => {}
    }
    cx.w.render_end_tag();
    Ok(())
}

// ---- RuleEditor ---------------------------------------------------------------------------------------------------------------

/// `RuleEditor.NonWritablePhraseNameList` (`HasPermissionsOnPhrase`): the phrases whose cmdlet parameters the user may not write.
fn non_writable(cx: &Ctx, use_set: bool, scope: &str) -> Vec<&'static str> {
    let verb = if use_set { "Set-" } else { "New-" };
    let mut out = Vec::new();
    for kind in [Kind::Condition, Kind::Action, Kind::Exception] {
        for p in phrases(kind) {
            let names: Vec<&str> = match &p.param {
                P::NumberRange { tasks, .. } | P::DateRange { tasks, .. } => tasks.to_vec(),
                _ => vec![p.pname],
            };
            let add = if p.roles.is_empty() { String::new() } else { format!("{}+", p.roles) };
            if !cx.env.roles.is_in_role(&format!("{add}{verb}InboxRule?{}{scope}", names.join("&"))) {
                out.push(p.name);
            }
        }
    }
    // `RuleEditor.NonWritablePhraseNameList`: the rule's name too, when the user may not write it
    if !cx.env.roles.is_in_role(&format!("{verb}InboxRule?Name{scope}")) {
        out.push("Name");
    }
    out
}

thread_local! {
    /// The `Properties` pane the editor is in reads an object (`UseSetObject`).
    static USE_SET: Cell<bool> = const { Cell::new(true) };
}

pub fn set_use_set(v: bool) {
    USE_SET.with(|c| c.set(v));
}

/// `InboxRuleEditor` (`RuleEditor.CreateChildControls`, `BuildScriptDescriptor`).
pub fn editor(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let use_set = USE_SET.with(Cell::get);
    let mut scope = String::new();
    let (mut min_w, mut min_h) = ("720".to_owned(), "565".to_owned());
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" | "id" | "databoundproperty" => {}
            "writescope" => scope = v.clone(),
            "advmodedialogminsize" => {
                let Some((w, h)) = v.split_once(',') else { return unsupported("AdvModeDialogMinSize") };
                (min_w, min_h) = (w.trim().parse::<u32>().map_err(|_| super::engine::Unsupported("AdvModeDialogMinSize".into()))?.to_string(), h.trim().parse::<u32>().map_err(|_| super::engine::Unsupported("AdvModeDialogMinSize".into()))?.to_string());
            }
            k if super::options::is_meta(k) => {}
            other => return unsupported(format!("InboxRuleEditor attribute {other}")),
        }
    }
    // `InboxRuleEditor.OnPreRender`: a message (`id`, `ewsid`) or template names (`tplNames`) pre-fill the New page
    if !use_set && ["id", "ewsid", "tplnames"].iter().any(|q| cx.env.query_value(q).is_some_and(|v| !v.is_empty())) {
        return unsupported("InboxRuleEditor in contextual or template mode");
    }
    let e = c.cid.clone();
    cx.w.add_attr("id", &e);
    cx.w.add_attr("class", "RuleEditor");
    cx.w.add_attr("mode", "simple");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &format!("{e}_parametersPanel"));
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    for (i, f) in required_formlets().into_iter().enumerate() {
        formlet(cx, &e, i + 1, f)?;
    }
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{e}_staticOptionsPanel"));
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.add_attr("class", "MoreOptionDiv");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("href", "javascript:void(0);");
    cx.w.add_attr("id", &format!("{e}_btnMoreOption"));
    cx.w.add_attr("class", "MoreOptionLnk");
    cx.w.render_begin_tag("a");
    cx.w.write(&encode_text(&strings(cx, "RuleMoreOptions")?));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{e}_evenMoreOptionsPanel"));
    cx.w.add_attr("class", "hidden");
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    let mut d = Desc::default();
    d.str("AdvModeDialogMinHeight", &min_h);
    d.str("AdvModeDialogMinWidth", &min_w);
    d.raw("AllActions", catalogue_json(cx, Kind::Action)?);
    d.raw("AllConditions", catalogue_json(cx, Kind::Condition)?);
    d.raw("AllExceptions", catalogue_json(cx, Kind::Exception)?);
    d.str("HrefForStopProcessingRules", &super::slab::help_href(cx, if use_set { "EditInboxRule" } else { "NewInboxRule" }));
    d.bool("IsCopyMode", false);
    d.raw("MoreOptionButton", format!("$get(\"{e}_btnMoreOption\")"));
    d.raw("MoreOptionsPanel", format!("$get(\"{e}_evenMoreOptionsPanel\")"));
    let nw = non_writable(cx, use_set, &scope);
    d.raw("NonWritablePhraseNames", format!("[{}]", nw.iter().map(|n| js(n)).collect::<Vec<_>>().join(",")));
    d.raw("ParametersPanel", format!("$get(\"{e}_parametersPanel\")"));
    d.str("RuleNameMaxLength", "512");
    d.raw("StaticOptionsPanel", format!("$get(\"{e}_staticOptionsPanel\")"));
    d.bool("SupportAdvancedMode", true);
    if !use_set {
        d.bool("UseSetObject", false);
    }
    create(cx, "InboxRuleEditor", &d, Some(&e));
    Ok(())
}

// ---- RuleDetails --------------------------------------------------------------------------------------------------------------

/// `RuleDetails` (`ViewInboxRuleDetails.aspx`): the name of the rule and its conditions, actions and exceptions as text.
pub fn rule_details(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut class = String::new();
    let (mut header, mut unsupported_text) = (String::new(), String::new());
    let mut service = String::new();
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" | "id" => {}
            "cssclass" => class = v.clone(),
            "conditionheaderstring" => header = v.clone(),
            "unsupportedruledescription" => unsupported_text = v.clone(),
            "serviceurl" => service = v.clone(),
            k if super::options::is_meta(k) => {}
            other => return unsupported(format!("RuleDetails attribute {other}")),
        }
    }
    if service.is_empty() {
        return unsupported("RuleDetails without a ServiceUrl");
    }
    // `new RuleDetails()`: `ObjectIdentity` from the query's `id`; `GetRuleObject` without it is a `BadQueryParameterException("id")`
    let Some(id) = cx.env.query_value("id").filter(|v| !v.is_empty()) else { return unsupported("RuleDetails needs an id in the query") };
    // `ServiceUrl.GetObject(ObjectIdentity)`: the service the page names, `InboxRules.svc` or `TransportRules.svc`
    let transport = service.to_ascii_lowercase().ends_with("transportrules.svc");
    let kind = if transport { "TransportRuleDetails" } else { "InboxRuleDetails" };
    let Some(json) = (cx.env.preload)(kind, "", "", &id) else { return unsupported("the rule could not be read") };
    let mut v: serde_json::Value = serde_json::from_str(&json).map_err(|_| super::engine::Unsupported("rule details".into()))?;
    if transport {
        super::rule_description::describe(cx, &mut v)?;
    }
    let list = |k: &str| -> Vec<String> { v[k].as_array().into_iter().flatten().filter_map(|i| i.as_str()).map(str::to_owned).collect() };
    let enc = super::writer::html_encode;
    let ctl = c.cid.clone();
    let mut o = format!("<div id=\"{}\" class=\"{}\">", enc(&ctl), enc(&class));
    if v["Supported"] == serde_json::json!(false) && !unsupported_text.trim().is_empty() {
        o.push_str(&format!("<span id=\"{ctl}_lblTitle\" class=\"RuleDetailsPanel_SectionHeader\">{}</span></div>", unsupported_text));
        cx.w.write(&o);
        return Ok(());
    }
    o.push_str(&format!("<span id=\"{ctl}_lblTitle\" class=\"RuleDetailsPanel_RuleName\">{}</span>", enc(v["Name"].as_str().unwrap_or(""))));
    let and = strings(cx, "RuleDescriptionAndDelimiter")?;
    let pane = |id: &str, head: &str, items: &[String], delim: &str| -> String {
        let text = items.iter().enumerate().map(|(i, t)| if i == 0 { enc(t) } else { format!("<br />{delim} {}", enc(t)) }).collect::<String>();
        format!("<div id=\"{ctl}_{id}\"><span id=\"{ctl}_{id}_header\" class=\"RuleDetailsPanel_SectionHeader\">{head}</span><Div id=\"{ctl}_{id}_description\" class=\"RuleDetailsPanel_Description\">{text}</Div></div>")
    };
    let cond = list("ConditionDescriptions");
    let cond = if cond.is_empty() { vec![strings(cx, "RuleDescriptionApplyToAll")?] } else { cond };
    o.push_str(&pane("divCondition", &header, &cond, &and));
    let act = list("ActionDescriptions");
    if !act.is_empty() {
        o.push_str(&pane("divAction", &strings(cx, "RuleActionSectionHeader")?, &act, &and));
    }
    let exc = list("ExceptionDescriptions");
    if !exc.is_empty() {
        o.push_str(&pane("divException", &strings(cx, "RuleExceptionSectionHeader")?, &exc, &strings(cx, "RuleDescriptionOrDelimiter")?));
    }
    if transport {
        o.push_str(&super::rule_description::transport_sections(cx, &ctl, &v)?);
    }
    o.push_str("</div>");
    cx.w.write(&o);
    Ok(())
}

// ---- scripts ------------------------------------------------------------------------------------------------------------------

/// The script a `ScriptReference Name` of the client assembly names (`Microsoft.Exchange.Management.ControlPanel.Client.Rules.js`).
fn script_file(name: &str) -> Option<&'static str> {
    let l = name.to_ascii_lowercase();
    ["rules.js", "wizardproperties.js", "list.js", "common.js"].into_iter().find(|f| l.ends_with(&format!(".client.{f}")))
}

fn add_scripts(cx: &mut Ctx, rules: bool) {
    // `InboxRuleEditor`/`InlineEditor` use `ClientScriptResource` Rules.js; `Properties` WizardProperties.js
    for f in ["wizardproperties.js", "rules.js"] {
        if rules && !cx.extra_scripts.contains(&f) {
            cx.extra_scripts.push(f);
        }
    }
}

// WizardProperties.js before Rules.js.
pub fn prepare(cx: &mut Ctx, tree: &[Ctl]) {
    fn walk(cx: &mut Ctx, c: &Ctl) {
        if matches!(&c.k, K::Ext(t) if t == "asp:scriptreference")
            && let Some(f) = c.attr("Name").and_then(script_file)
        {
            if f == "rules.js" && !cx.extra_scripts.contains(&"wizardproperties.js") {
                cx.extra_scripts.push("wizardproperties.js");
            }
            if !cx.extra_scripts.contains(&f) {
                cx.extra_scripts.push(f);
            }
            if !cx.extra_scripts.contains(&"toolkit-first") {
                cx.extra_scripts.push("toolkit-first");
            }
        }
        if matches!(&c.k, K::Ext(t) if t == "ecp:inboxruleeditor") {
            add_scripts(cx, true);
        }
        // a details page has no list view (lab: `ViewInboxRuleDetails.aspx` loads no list.js)
        if matches!(&c.k, K::Ext(t) if t == "ecp:ruledetails") && !cx.extra_scripts.contains(&"no-list") {
            cx.extra_scripts.push("no-list");
        }
        for k in &c.kids {
            walk(cx, k);
        }
    }
    for c in tree {
        walk(cx, c);
    }
}

pub fn known(tag: &str) -> bool {
    matches!(tag, "ecp:inboxruleeditor" | "ecp:ruledetails")
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:inboxruleeditor" => editor(cx, c),
        "ecp:ruledetails" => rule_details(cx, c),
        _ => Ok(()),
    }
}
