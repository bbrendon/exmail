//! Slice 10c (mail flow): the transport rule editor (`TransportRuleEditor : RuleEditor`) with its formlet controls and the code behind of
//! `NewTransportRule.aspx` (`NewTransportRulePage`). Ported from `Microsoft.Exchange.Management.ControlPanel` (`TransportRules`,
//! `TransportRuleEditor`, `RuleEditor`, `FormletParameter` and its subclasses) and `...WebControls` (`SimpleEntryEditor`, `EnumPicker`,
//! `StringEditControl`, `NumberEditControl`, `MultilineStringEditControl`, `InlineEditor`).
//!
//! exmail offers 26 conditions, 26 exceptions and 15 actions (the catalogue of slice 10a, `rules_tr_data.rs`, generated from
//! `TransportRules.supportedConditions`, `supportedActions`, `supportedExceptions`); the editor creates the formlets those phrases need.

use super::ecp::{Desc, create, js_json};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::{Ctx, render as render_ctl};
use super::rules::{Json, Param, Phrase, Service, dc_json};

pub use super::rules_tr_data::{ACTIONS, CONDITIONS, EXCEPTIONS};

/// One phrase of the catalogue (`RulePhrase`/`RuleCondition`); every text is a key of `Strings`.
pub struct PhraseDef {
    pub name: &'static str,
    pub display: &'static str,
    pub params: &'static [PDef],
    pub roles: &'static str,
    pub naming: &'static str,
    pub condition: bool,
    pub group: &'static str,
    pub fly: &'static str,
    pub expl: &'static str,
    pub simple: bool,
}

/// One parameter (`FormletParameter` subclasses).
pub enum PDef {
    People { name: &'static str, picker: &'static str, group: bool, and: bool },
    Enum { name: &'static str, title: &'static str, label: &'static str, ty: &'static str },
    NumEnum { name: &'static str, title: &'static str, label: &'static str, hi: i32, lo: i32, default: i32, bypass: Option<(i32, &'static str)> },
    StrArr { name: &'static str, title: &'static str, label: &'static str, no_sel: &'static str, ty: &'static str },
    Str { name: &'static str, title: &'static str, label: &'static str, ty: &'static str, multi: bool },
    Size { name: &'static str, title: &'static str, label: &'static str, min: i64, max: i64, default: i64 },
    Bool { name: &'static str },
    Hidden { name: &'static str, value: &'static str },
}

/// Where the `EnumValue`s of an `EnumParameter` come from.
#[derive(Clone, Copy)]
pub enum EnumSrc {
    /// The members of an enum type, `EnumValue(Enum)`.
    Type(&'static str),
    /// `NumberEnumParameter`: `lo..=hi` as `EnumValue(text, number)`, `bypass` the number with its own text.
    Numbers { lo: i32, hi: i32, default: i32, bypass: Option<(i32, &'static str)> },
}

/// The members of the enums the catalogue uses with the `LocDescription` id of each (`Enum.GetValues`, declaration order).
// Microsoft.Exchange.Data.Storage.Importance (`TransportRules.cs` uses `Microsoft.Exchange.Data.Storage`)
fn enum_members(ty: &str) -> Option<&'static [(&'static str, &'static str)]> {
    Some(match ty {
        "FromUserScope" => &[("InOrganization", "InternalUser"), ("NotInOrganization", "ExternalUser")],
        "ToUserScope" => &[("InOrganization", "InternalUser"), ("NotInOrganization", "ExternalUser"), ("ExternalPartner", "ExternalPartner"), ("ExternalNonPartner", "ExternalNonPartner")],
        "DisclaimerFallbackAction" => &[("Wrap", "FallbackWrap"), ("Ignore", "FallbackIgnore"), ("Reject", "FallbackReject")],
        "Importance" => &[("Low", "InboxRuleImportanceLow"), ("Normal", "InboxRuleImportanceNormal"), ("High", "InboxRuleImportanceHigh")],
        _ => return None,
    })
}

/// `LocalizedDescriptionAttribute.FromEnum`: the rule enums registered in the control panel (`FromUserScope`, `ToUserScope`,
/// `DisclaimerFallbackAction`) read `EnumStrings` under the id of the field's description; `Importance` (not registered) the description
/// itself (`ServerStrings`).
fn enum_text(cx: &Ctx, ty: &str, id: &str) -> Res<String> {
    cx.env.string(if ty == "Importance" { "Server" } else { "EnumStrings" }, id)
}

fn enum_value(text: &str, value: &str) -> String {
    format!("{{\"__type\":\"EnumValue:ECP\",\"DisplayText\":{},\"Value\":{}}}", dc_json(text), dc_json(value))
}

fn enum_list(cx: &Ctx, src: &EnumSrc) -> Res<Vec<(String, String)>> {
    match *src {
        EnumSrc::Type(ty) => {
            let Some(m) = enum_members(ty) else { return unsupported(format!("enum {ty}")) };
            m.iter().map(|(n, id)| Ok((enum_text(cx, ty, id)?, (*n).to_owned()))).collect()
        }
        EnumSrc::Numbers { lo, hi, bypass, .. } => (lo..=hi)
            .map(|n| {
                let text = match bypass {
                    Some((b, key)) if b == n => cx.env.string("Strings", key)?,
                    _ => n.to_string(),
                };
                Ok((text, n.to_string()))
            })
            .collect(),
    }
}

pub fn enum_values_json(cx: &Ctx, src: &EnumSrc) -> Res<String> {
    Ok(format!("[{}]", enum_list(cx, src)?.iter().map(|(t, v)| enum_value(t, v)).collect::<Vec<_>>().join(",")))
}

/// `EnumParameter.DefaultValue`: the given default, else the first value (not for flags).
pub fn enum_default_json(cx: &Ctx, src: &EnumSrc) -> Res<String> {
    Ok(match src {
        EnumSrc::Numbers { default, .. } => enum_value(&default.to_string(), &default.to_string()),
        EnumSrc::Type(_) => {
            let l = enum_list(cx, src)?;
            let Some((t, v)) = l.first() else { return unsupported("enum without values") };
            enum_value(t, v)
        }
    })
}

/// `MaxLength` and `ValidatingExpression` of the strong types (`StringParameter.GetMaxLength`, `GetValidatingExpression`).
// Microsoft.Exchange.MessagingPolicies.Rules.Tasks.RejectEnhancedStatus
fn type_limits(ty: &str) -> Option<(i64, &'static str)> {
    Some(match ty {
        "Word" => (128, "^.+$"),
        "HeaderName" => (64, "^[\\x21-\\x39\\x3b-\\x7e]+$"),
        "HeaderValue" => (128, "^.+$"),
        "SubjectPrefix" => (32, "^.+$"),
        "DisclaimerText" => (5120, "^(.|[^.])+$"),
        "RejectEnhancedStatus" => (7, "^(5\\.7\\.1|5\\.7\\.9[0-9][0-9])$"),
        _ => return None,
    })
}

fn param(d: &'static PDef) -> Param {
    // `FormletParameter(name, title, label)`: `TaskParameterNames` is the parameter name
    let base = |class: &'static str, name: &'static str, title: &'static str, label: &'static str, no_sel: &'static str, formlet: &'static str, extra: Vec<(&'static str, Json)>| Param {
        class,
        name,
        task: std::slice::from_ref(Box::leak(Box::new(name))),
        exact: false,
        no_selection: Some(no_sel),
        title,
        label,
        formlet,
        editor: None,
        extra,
    };
    match d {
        // `PeopleParameter`: `ObjectArrayParameter.UseAndDelimiter`, then its own members
        PDef::People { name, picker, group, and } => {
            let mut extra = Vec::new();
            if *and {
                extra.push(("UseAndDelimiter", Json::Bool(true)));
            }
            extra.push(("GroupPicker", Json::Bool(*group)));
            extra.push(("PickerType", Json::Str(picker)));
            base("PeopleParameter", name, "", "", "TransportRulePeopleParameterNoSelectionText", "PeoplePicker", extra)
        }
        PDef::Enum { name, title, label, ty } => base("EnumParameter", name, title, label, "", "EnumComboBoxModalEditor", vec![("DefaultValue", Json::EnumDefault(EnumSrc::Type(ty))), ("IsFlags", Json::Bool(false)), ("Values", Json::EnumValues(EnumSrc::Type(ty)))]),
        PDef::NumEnum { name, title, label, hi, lo, default, bypass } => {
            let src = EnumSrc::Numbers { lo: *lo, hi: *hi, default: *default, bypass: *bypass };
            base("NumberEnumParameter", name, title, label, "", "EnumComboBoxModalEditor", vec![("DefaultValue", Json::EnumDefault(src)), ("IsFlags", Json::Bool(false)), ("Values", Json::EnumValues(src))])
        }
        PDef::StrArr { name, title, label, no_sel, ty } => {
            // `StringArrayParameter(name, title, label[, noSelection], type)`: `MaxLength` of the element type, 255 without one
            let max = if ty.is_empty() { 255 } else { type_limits(ty).map_or(255, |l| l.0) };
            let no_sel = if no_sel.is_empty() { "TransportRuleStringArrayParameterNoSelectionText" } else { no_sel };
            base(
                "StringArrayParameter",
                name,
                title,
                label,
                no_sel,
                "StringArrayModalEditor",
                vec![("DuplicateHandlingType", Json::Int(0)), ("InputWaterMarkText", Json::Null), ("MaxLength", Json::Int(max)), ("ValidationErrorMessage", Json::Null), ("ValidationExpression", Json::Null)],
            )
        }
        PDef::Str { name, title, label, ty, multi } => {
            let (max, expr) = type_limits(ty).unwrap_or((0, ""));
            base(
                "StringParameter",
                name,
                title,
                label,
                "TransportRuleStringParameterNoSelectionText",
                if *multi { "MultilineStringModalEditor" } else { "StringModalEditor" },
                vec![("DefaultText", Json::Str("")), ("MaxLength", Json::Int(max)), ("MultiLine", Json::Bool(*multi)), ("ValidatingExpression", Json::Str(expr))],
            )
        }
        PDef::Size { name, title, label, min, max, default } => base(
            "ByteQuantifiedSizeParameter",
            name,
            title,
            label,
            "TransportRuleStringParameterNoSelectionText",
            "NumberModalEditor",
            vec![("DefaultValue", Json::Int(*default)), ("MaxValue", Json::Int(*max)), ("MinValue", Json::Int(*min)), ("Unit", Json::Units)],
        ),
        // `BooleanParameter : HiddenParameter(name, true)`, `EditorType` `HiddenParameterEditor`
        PDef::Bool { name } => {
            let mut p = base("BooleanParameter", name, "", "", "", "", vec![("Value", Json::Bool(true))]);
            p.exact = true;
            p.editor = Some("HiddenParameter");
            p
        }
        PDef::Hidden { name, value } => {
            let mut p = base("HiddenParameter", name, "", "", "", "", vec![("Value", Json::Str(value))]);
            p.exact = true;
            p
        }
    }
}

fn phrase(d: &'static PhraseDef) -> Phrase {
    Phrase {
        name: d.name,
        display: d.display,
        group: d.group,
        fly_out: d.fly,
        params: d.params.iter().map(param).collect(),
        simple: d.simple,
        naming: d.condition.then_some(d.naming),
        expl: d.expl,
        roles: d.roles,
    }
}

fn conditions() -> Vec<Phrase> {
    CONDITIONS.iter().map(phrase).collect()
}
fn actions() -> Vec<Phrase> {
    ACTIONS.iter().map(phrase).collect()
}
fn exceptions() -> Vec<Phrase> {
    EXCEPTIONS.iter().map(phrase).collect()
}

/// `TransportRules : RuleDataService` (`TaskNoun` `TransportRule`, `RuleNameMaxLength` of `ADObjectSchema.Name`).
pub static TRANSPORT: Service = Service { noun: "TransportRule", name_max: 64, conditions, actions, exceptions, transport: true };

/// What `TransportRuleEditor.NonWritablePhraseNameList` adds: the settings the user has no write role for, and the ones exmail does not
/// honour (`SetAuditSeverity`: no such parameter on exmail's `New-TransportRule`/`Set-TransportRule`; `DlpPolicy`: no DLP policies).
pub fn non_writable_names(cx: &Ctx, verb: &str, noun: &str, scope: &str) -> Vec<&'static str> {
    const NAMES: [&str; 11] = ["ActivationDate", "ExpiryDate", "StopRuleProcessing", "Mode", "SetAuditSeverity", "SenderAddressLocation", "RuleErrorAction", "UseLegacyRegex", "Comments", "DlpPolicy", "Priority"];
    const NOT_HONOURED: [&str; 2] = ["SetAuditSeverity", "DlpPolicy"];
    NAMES.into_iter().filter(|f| NOT_HONOURED.contains(f) || !cx.env.roles.is_in_role(&format!("{verb}{noun}?{f}{scope}"))).collect()
}

// ---- formlet controls ---------------------------------------------------------------------------------------------------------

/// The `name` of a child of a naming container.
fn name_in(cx: &Ctx, container: &str, child: &str) -> String {
    format!("{}{}${child}", cx.name_prefix, container.replace('_', "$"))
}

/// `SimpleEntryEditor<T>`: a hidden `div` (the formlet, id `ctlNN`) with the edit control as its child `ctl00` and the hidden label first.
/// `edit` renders the edit control's own children (after the label) and returns its descriptor work.
fn simple_entry_editor(cx: &mut Ctx, fid: &str, ty: &str, edit_class: Option<&str>, edit: &dyn Fn(&mut Ctx, &str) -> Res<()>) -> Res<()> {
    let ec = format!("{fid}_ctl00");
    cx.w.add_attr("id", fid);
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &ec);
    if let Some(cl) = edit_class {
        cx.w.add_attr("class", cl);
    }
    cx.w.render_begin_tag("div");
    // `EncodingLabel` `label` (`CssClass` `HiddenForScreenReader`) is the first child of the edit control
    cx.w.add_attr("id", &format!("{ec}_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
    edit(cx, &ec)?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.str("EditControlID", &ec);
    d.str("TypeName", ty);
    d.raw("Width", "-1");
    create(cx, "SimpleEntryEditor", &d, None);
    Ok(())
}

/// One formlet control of the editor's hidden panel (`RuleEditor.CreateChildControls`: `Activator.CreateInstance(type)`).
pub fn formlet(cx: &mut Ctx, kind: &str, fid: &str) -> Res<()> {
    match kind {
        "EnumComboBoxModalEditor" => {
            simple_entry_editor(cx, fid, "EnumComboBoxModalEditor", Some("EnumPicker"), &|cx, ec| {
                // `EnumPicker.CreateChildControls`
                let hidden = format!("{ec}_bugfix_dropdownhiddenlist");
                cx.w.add_attr("name", &name_in(cx, ec, "bugfix_dropdownhiddenlist"));
                cx.w.add_attr("id", &hidden);
                cx.w.add_attr("aria-label", "none");
                cx.w.add_style("display", "none");
                cx.w.render_begin_tag("select");
                cx.w.add_attr("value", "hidden item");
                cx.w.render_begin_tag("option");
                cx.w.write("hidden item");
                cx.w.render_end_tag();
                cx.w.write_line();
                cx.w.render_end_tag();
                cx.w.add_attr("id", &format!("{ec}_dropDownList_Description_label"));
                cx.w.add_attr("class", "EnumPickerDescription");
                cx.w.render_begin_tag("span");
                cx.w.render_end_tag();
                cx.w.add_attr("name", &name_in(cx, ec, "dropDownList"));
                cx.w.add_attr("id", &format!("{ec}_dropDownList"));
                cx.w.add_attr("class", "EnumPickerSelect");
                cx.w.render_begin_tag("select");
                cx.w.render_end_tag();
                let mut d = Desc::default();
                d.raw("DescriptionLabel", format!("$get({})", js_json(&format!("{ec}_dropDownList_Description_label"))));
                d.raw("DropDownList", format!("$get({})", js_json(&format!("{ec}_dropDownList"))));
                create(cx, "EnumPicker", &d, Some(ec));
                Ok(())
            })
        }
        "StringArrayModalEditor" => {
            let ec = format!("{fid}_ctl00");
            let wm = cx.env.string("Strings", "InlineEditorInputWaterMarkText")?;
            cx.w.add_attr("id", fid);
            cx.w.add_style("display", "none");
            cx.w.render_begin_tag("div");
            let label = Ctl { k: K::Label, id: Some("label".into()), cid: format!("{ec}_label"), attrs: vec![("CssClass".into(), "HiddenForScreenReader".into())], kids: Vec::new(), visible: true };
            let editor = Ctl {
                k: K::Ext("ecp:inlineeditor".into()),
                id: Some("ctl00".into()),
                cid: ec.clone(),
                attrs: vec![("CssClass".into(), "inlineEditorFormlet".into()), ("InputWaterMarkText".into(), wm)],
                kids: vec![label],
                visible: true,
            };
            render_ctl(cx, &editor)?;
            cx.w.render_end_tag();
            let mut d = Desc::default();
            d.str("EditControlID", &ec);
            d.str("TypeName", "StringArrayModalEditor");
            d.raw("Width", "-1");
            create(cx, "SimpleEntryEditor", &d, None);
            Ok(())
        }
        "StringModalEditor" | "NumberModalEditor" => {
            let number = kind == "NumberModalEditor";
            simple_entry_editor(cx, fid, kind, Some("SingleStringEditor"), &|cx, ec| {
                let tb = format!("{ec}_txtBox");
                cx.w.add_attr("name", &name_in(cx, ec, "txtBox"));
                cx.w.add_attr("type", "text");
                cx.w.add_attr("id", &tb);
                cx.w.render_begin_tag("input");
                cx.w.render_end_tag();
                if number {
                    let mut d = Desc::default();
                    d.str("id", &format!("{ec}_ctl00"));
                    create(cx, "NumericInputBehavior", &d, Some(&tb));
                }
                let mut d = Desc::default();
                d.raw("TextBox", format!("$get({})", js_json(&tb)));
                create(cx, if number { "NumberEditControl" } else { "StringEditControl" }, &d, Some(ec));
                Ok(())
            })
        }
        "MultilineStringModalEditor" => simple_entry_editor(cx, fid, kind, Some("SingleStringEditor"), &|cx, ec| {
            let ta = format!("{ec}_txtArea");
            cx.w.add_attr("name", &name_in(cx, ec, "txtArea"));
            cx.w.add_attr("rows", "8");
            cx.w.add_attr("cols", "20");
            cx.w.add_attr("id", &ta);
            // `TextArea`
            cx.text_area_handlers();
            cx.w.add_attr("maxLength", "1");
            cx.w.render_begin_tag("textarea");
            cx.w.render_end_tag();
            let mut d = Desc::default();
            d.raw("TextArea", format!("$get({})", js_json(&ta)));
            create(cx, "MultilineStringEditControl", &d, Some(ec));
            Ok(())
        }),
        other => unsupported(format!("formlet {other}")),
    }
}

// ---- the static options of the editor ---------------------------------------------------------------------------------------

fn label(cx: &mut Ctx, id: &str, text: &str) {
    cx.w.add_attr("id", id);
    cx.w.render_begin_tag("span");
    cx.w.write(&encode_text(text));
    cx.w.render_end_tag();
}

fn date_row(cx: &mut Ctx, id: &str, name: &str, text_key: &str) -> Res<()> {
    let text = cx.env.string("Strings", text_key)?;
    let cb = Ctl {
        k: K::CheckBox,
        id: Some(format!("{name}_label")),
        cid: format!("{id}_{name}_label"),
        attrs: vec![("CssClass".into(), "RuleStopProcessingCheckBox".into()), ("Text".into(), text)],
        kids: Vec::new(),
        visible: true,
    };
    render_ctl(cx, &cb)?;
    let dp = Ctl { k: K::Ext("ecp:datetimepicker".into()), id: Some(name.to_owned()), cid: format!("{id}_{name}"), attrs: vec![("HasTimePicker".into(), "true".into())], kids: Vec::new(), visible: true };
    render_ctl(cx, &dp)
}

/// `TransportRuleEditor.CreateChildControls`: the priority panel and the rule mode panel (children of `staticOptionsPanel`).
pub fn static_options(cx: &mut Ctx, id: &str, formlets: usize) -> Res<()> {
    // rulePriorityPanel: label, `<br />`, the text box, the `NumericInputExtender`
    cx.w.add_attr("id", &format!("{id}_rulePriorityPanel"));
    cx.w.render_begin_tag("div");
    let text = cx.env.string("Strings", "TransportRulePriority")?;
    label(cx, &format!("{id}_priority_label"), &text);
    cx.w.write("<br />");
    cx.w.add_attr("name", &name_in(cx, id, "priority"));
    cx.w.add_attr("type", "text");
    cx.w.add_attr("maxlength", "3");
    cx.w.add_attr("size", "4");
    cx.w.add_attr("id", &format!("{id}_priority"));
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // the extender's automatic id follows the formlets' (ASP.NET names the controls of the naming container in the order they join it)
    let mut d = Desc::default();
    d.str("id", &format!("{id}_ctl{:02}", formlets + 1));
    create(cx, "NumericInputBehavior", &d, Some(&format!("{id}_priority")));
    // ruleModePanel: label and the list of `RuleMode` values (`Enforce`, `TestRuleEnabled` = AuditAndNotify, `TestRuleDisabled` = Audit)
    cx.w.add_attr("id", &format!("{id}_ruleModePanel"));
    cx.w.render_begin_tag("div");
    let text = cx.env.string("Strings", "RuleModeDescription")?;
    label(cx, &format!("{id}_ruleMode_label"), &text);
    let items = [("EnforceRule", "Enforce"), ("TestRuleEnabled", "AuditAndNotify"), ("TestRuleDisabled", "Audit")];
    let mut kids = Vec::new();
    for (key, value) in items {
        kids.push(Ctl { k: K::Ext("asp:listitem".into()), id: None, cid: String::new(), attrs: vec![("Value".into(), value.into()), ("Text".into(), cx.env.string("Strings", key)?)], kids: Vec::new(), visible: true });
    }
    let list = Ctl { k: K::Ext("asp:radiobuttonlist".into()), id: Some("ruleMode".into()), cid: format!("{id}_ruleMode"), attrs: vec![("SelectedValue".into(), "Enforce".into()), ("CellPadding".into(), "0".into())], kids, visible: true };
    render_ctl(cx, &list)?;
    cx.w.render_end_tag();
    Ok(())
}

/// The children of `evenMoreOptionsPanel`: the activation and expiry dates and the comments.
pub fn more_options(cx: &mut Ctx, id: &str) -> Res<()> {
    cx.w.add_attr("id", &format!("{id}_activationExpiryPanel"));
    cx.w.render_begin_tag("div");
    date_row(cx, id, "enableDate", "TransportRuleActivationDate")?;
    date_row(cx, id, "expiryDate", "TransportRuleExpiryDate")?;
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{id}_ruleCommentsPanel"));
    cx.w.render_begin_tag("div");
    let text = cx.env.string("Strings", "RuleComments")?;
    label(cx, &format!("{id}_rulecomments_label"), &text);
    cx.w.write("<br />");
    cx.w.add_attr("name", &name_in(cx, id, "rulecomments"));
    cx.w.add_attr("rows", "3");
    cx.w.add_attr("cols", "60");
    cx.w.add_attr("id", &format!("{id}_rulecomments"));
    cx.w.render_begin_tag("textarea");
    cx.w.write("&#13;&#10;");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}

/// `EnumValue` as `JavaScriptSerializer` writes it for `AddProperty(name, EnumValue[])` (the `BaseRow` members follow).
fn enum_values_js(items: &[(String, String)]) -> String {
    format!("[{}]", items.iter().map(|(t, v)| format!("{{\"DisplayText\":{},\"Value\":{},\"ConfigurationObject\":null,\"Identity\":null}}", js_json(t), js_json(v))).collect::<Vec<_>>().join(","))
}

/// `TransportRuleEditor.BuildScriptDescriptor`.
pub fn editor_descriptor(cx: &mut Ctx, d: &mut Desc, id: &str, _c: &Ctl) -> Res<()> {
    for (k, v) in [
        ("AuditLevelPropertyName", "SetAuditSeverity"),
        ("SenderAddressLocationPropertyName", "SenderAddressLocation"),
        ("ActivationDatePropertyName", "ActivationDate"),
        ("ExpiryDatePropertyName", "ExpiryDate"),
        ("UseLegecyRegExParameterName", "UseLegacyRegex"),
        ("DLPPolicyParameterName", "DlpPolicy"),
        ("ModePropertyName", "Mode"),
        ("StopProcessingRuleParameterName", "StopRuleProcessing"),
        ("CommentsPropertyName", "Comments"),
        ("TransportRuleAgentErrorActionName", "RuleErrorAction"),
        ("PriorityParameterName", "Priority"),
        ("NotifySenderActionName", "NotifySender"),
        ("RejectMessageActionName", "RejectMessage"),
        ("RejectMessageStatusCodeActionName", "RejectMessageEnhancedStatusCode"),
    ] {
        d.str(k, v);
    }
    let el = |n: &str| format!("$get({})", js_json(&format!("{id}_{n}")));
    d.raw("ActivationExpiryContainer", el("activationExpiryPanel"));
    d.component("ActivationDatePicker", &format!("{id}_enableDate"));
    d.component("ExpiryDatePicker", &format!("{id}_expiryDate"));
    d.raw("ActivationDateCheckbox", el("enableDate_label"));
    d.raw("ExpiryDateCheckbox", el("expiryDate_label"));
    d.raw("RuleModeContainer", el("ruleModePanel"));
    d.component("RuleModeList", &format!("{id}_ruleMode"));
    d.raw("RuleCommentsContainer", el("ruleCommentsPanel"));
    d.raw("CommentsField", el("rulecomments"));
    let level = |key: &str, value: &str| -> Res<(String, String)> { Ok((cx.env.string("Strings", key)?, value.to_owned())) };
    let audit = [level("ReportSeverityLevelLow", "Low")?, level("ReportSeverityLevelMedium", "Medium")?, level("ReportSeverityLevelHigh", "High")?, level("ReportSeverityLevelAuditNone", "")?];
    d.raw("AuditLevelValues", enum_values_js(&audit));
    // `QueryDLPPolicies`: exmail has no DLP policies
    d.raw("PolicyGroupMembershipValues", "[]");
    // `LocalizedDescriptionAttribute.FromEnum(SenderAddressLocation, value)`: the description of the field (`TransportRulesStrings`)
    let mut loc = Vec::new();
    for (name, key) in [("Header", "SenderAddressLocationHeader"), ("Envelope", "SenderAddressLocationEnvelope"), ("HeaderOrEnvelope", "SenderAddressLocationHeaderOrEnvelope")] {
        loc.push((cx.env.string("TransportRules", key)?, name.to_owned()));
    }
    d.raw("SenderAddressLocationValues", enum_values_js(&loc));
    d.raw("RulePriorityContainer", el("rulePriorityPanel"));
    d.raw("PriorityTextbox", el("priority"));
    Ok(())
}

// ---- NewTransportRulePage ---------------------------------------------------------------------------------------------------

fn find_ext<'a>(c: &'a mut Ctl, tag: &str) -> Option<&'a mut Ctl> {
    if matches!(&c.k, K::Ext(t) if t == tag) {
        return Some(c);
    }
    c.kids.iter_mut().find_map(|k| find_ext(k, tag))
}

fn set_attr(c: &mut Ctl, name: &str, value: &str) {
    match c.attrs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
        Some(a) => a.1 = value.to_owned(),
        None => c.attrs.push((name.to_owned(), value.to_owned())),
    }
}

/// `NewTransportRulePage.OnLoad` (`CheckIfCopyMode`, then the preset of `configId`) applied to the control tree before it renders.
pub fn new_rule_page_load(env: &super::engine::Env, tree: &mut [Ctl], title: &mut String) -> Res<()> {
    let mut editor_attrs: Vec<(&str, String)> = Vec::new();
    if env.query_value("mode").as_deref() == Some("copy") {
        // `Properties.UseSetObject = false; GetObjectForNew = true; CaptionTextField = null`; `IsCopyMode = true`
        *title = env.string("Strings", "CopyTransportRule")?;
        for t in tree.iter_mut() {
            if let Some(p) = find_ext(t, "ecp:properties") {
                set_attr(p, "UseSetObject", "false");
                set_attr(p, "GetObjectForNew", "true");
                set_attr(p, "CaptionTextField", "");
            }
        }
        editor_attrs.push(("IsCopyMode", "true".to_owned()));
    }
    // `int.TryParse(Request.QueryString["configId"])`
    if let Some(n) = env.query_value("configId").and_then(|v| v.trim().parse::<i32>().ok()) {
        let list = |l: &[&str]| l.join(",");
        match n {
            3 => editor_attrs.push(("DefaultActions", "AppendHtmlDisclaimer".to_owned())),
            4 => editor_attrs.push(("DefaultConditions", "MessageSizeOver".to_owned())),
            6 => editor_attrs.push(("SimpleModeActions", list(&["PrependSubject", "RedirectMessage", "RemoveHeader", "ApplyRightsProtectionTemplate", "SetHeaderName", "SetSCL", "RejectMessage"]))),
            7 => editor_attrs.push(("SimpleModeConditions", list(&["SenderManagementRelationship", "ManagerForEvaluatedUser"]))),
            8 => {
                editor_attrs.push((
                    "SimpleModeConditions",
                    list(&[
                        "AnyOfCcHeader", "AnyOfCcHeaderMemberOf", "RecipientAddressContains", "RecipientAddressMatchesPatterns", "AnyOfToCcHeader", "AnyOfToCcHeaderMemberOf", "AnyOfToHeader", "AnyOfToCcHeaderMemberOf", "BetweenMemberOf", "From",
                        "FromAddressContains", "FromAddressMatchesPatterns", "FromMemberOf", "FromScope", "HeaderMatches", "SenderManagementRelationship", "MessageTypeMatches", "RecipientAddressContains", "RecipientAddressMatchesPatterns", "RecipientADAttributeContainsWords",
                        "RecipientADAttributeMatchesPatterns", "SenderADAttributeContainsWords", "SenderADAttributeMatchesPatterns", "SentTo", "SentToMemberOf", "SentToScope",
                    ]),
                ));
                editor_attrs.push(("SimpleModeActions", list(&["DeleteMessage", "ModerateMessageByManager", "ModerateMessageByUser", "Quarantine", "RedirectMessage", "RejectMessage", "RejectMessageEnhancedStatusCode"])));
            }
            9 => editor_attrs.push(("SimpleModeActions", list(&["ModerateMessageByManager", "ModerateMessageByUser"]))),
            10 => editor_attrs.push(("SimpleModeActions", list(&["AddManagerAsRecipientType", "AddToRecipient", "BlindCopyTo", "CopyTo", "ModerateMessageByManager", "ModerateMessageByUser", "PrependSubject"]))),
            11 => {
                editor_attrs.push(("DefaultActions", "SetSCL".to_owned()));
                editor_attrs.push(("DefaultValues", "SetSCL=-1".to_owned()));
            }
            // `ApplyClassification`, `ApplyRightsProtectionTemplate` and the data classifications: not in exmail's catalogue
            1 | 2 | 5 => return unsupported(format!("NewTransportRule.aspx?configId={n}: the preset needs a phrase exmail does not offer")),
            _ => {}
        }
    }
    if !editor_attrs.is_empty() {
        let mut done = false;
        for t in tree.iter_mut() {
            if let Some(e) = find_ext(t, "ecp:transportruleeditor") {
                for (k, v) in &editor_attrs {
                    set_attr(e, k, v);
                }
                done = true;
            }
        }
        if !done {
            return unsupported("NewTransportRulePage without a TransportRuleEditor");
        }
    }
    Ok(())
}
