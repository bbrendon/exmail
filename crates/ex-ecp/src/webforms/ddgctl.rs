//! The controls of the dynamic distribution group dialogs (slice 8d): `WellKnownRecipientTypeControl` (a radio list and an
//! `EnumCheckBoxList`) and `RecipientConditionEditor` (the rule phrases of the conditions, the `StringArrayModalEditor` formlet).
//! Trace: `analysis/108-ecp-groups-contacts-trace.md`, section 8d.

use super::ecp::{Desc, create};
use super::engine::{Ctl, Res, unsupported};
use super::render::{Ctx, uid_in};

pub const TAGS: [&str; 2] = ["ecp:wellknownrecipienttypecontrol", "ecp:recipientconditioneditor"];

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag)
}

/// Both are `ScriptControlBase : INamingContainer`; their children take `ctlNN` ids.
pub fn is_container(tag: &str) -> bool {
    known(tag)
}

pub fn auto_id(tag: &str) -> bool {
    known(tag)
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:wellknownrecipienttypecontrol" => well_known(cx, c),
        _ => condition_editor(cx, c),
    }
}

/// `WellKnownRecipientTypeControl.CreateChildControls`: child 0 is the `EcpRadioButtonList` (all types or the given ones), child 1 a
/// `div.DependenceControl` with child 2, the `EnumCheckBoxList` of the five recipient type groups. The two are script components of the
/// control (`IncludeOnlySpecifiedRecipientTypesRadioButtonList`, `SpecifiedRecipientTypesCheckBoxList`).
fn well_known(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let all = cx.env.string("Strings", "IncludeAllRecipientTypes")?;
    let some = cx.env.string("Strings", "IncludeSpecifiedRecipientTypes")?;
    let kinds = [
        ("MailboxUsers", cx.env.string("Strings", "MailboxUsers")?),
        ("MailUsers", cx.env.string("Strings", "MailUsers")?),
        ("Resources", cx.env.string("Strings", "ResourceMailboxes")?),
        ("MailContacts", cx.env.string("Strings", "MailContacts")?),
        ("MailGroups", cx.env.string("Strings", "MailGroups")?),
    ];
    let radio_id = format!("{}_ctl00", c.cid);
    let boxes_id = format!("{}_ctl02", c.cid);
    let child = |id: &str| Ctl { id: Some(id.rsplit('_').next().unwrap_or(id).to_owned()), cid: id.to_owned(), ..c.clone() };
    let radio_name = uid_in(cx, &child(&radio_id));
    let boxes_name = uid_in(cx, &child(&boxes_id));

    cx.w.add_attr("id", &c.cid);
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "runat"]);
    cx.w.render_begin_tag("div");

    // EcpRadioButtonList (`RadioInputTable`, vertical, `false` selected)
    create(cx, "RadioButtonList", &Desc::default(), Some(&radio_id));
    cx.w.add_attr("id", &radio_id);
    cx.w.add_attr("class", "RadioInputTable");
    cx.w.add_attr("uid", "includeOnlySpecifiedRecipientTypesRadioButtonList");
    cx.w.add_attr("data-control", "RadioButtonList");
    super::uplevel::list_open(cx);
    for (i, (value, text)) in [("false", &all), ("true", &some)].into_iter().enumerate() {
        super::uplevel::item_open(cx, i);
        let iid = format!("{radio_id}_{i}");
        cx.w.add_attr("id", &iid);
        cx.w.add_attr("type", "radio");
        cx.w.add_attr("name", &radio_name);
        cx.w.add_attr("value", value);
        if i == 0 {
            cx.w.add_attr("checked", "checked");
        }
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
        cx.w.add_attr("for", &iid);
        cx.w.render_begin_tag("label");
        cx.w.write(&super::engine::encode_text(text));
        cx.w.render_end_tag();
        super::uplevel::item_close(cx);
    }
    cx.w.render_end_tag();

    // div.DependenceControl: the check boxes
    // an `HtmlGenericControl`: no line break
    cx.w.add_attr("class", "DependenceControl");
    cx.w.html_control_begin("div", true);
    create(cx, "EnumCheckBoxList", &Desc::default(), Some(&boxes_id));
    cx.w.add_attr("id", &boxes_id);
    cx.w.add_attr("class", "CheckboxInputTable");
    cx.w.add_attr("data-control", "EnumCheckBoxList");
    cx.w.add_attr("data-enabled", "{value, Mode=OneWay, ElementId=includeOnlySpecifiedRecipientTypesRadioButtonList, ConvertTo=ValueConverter.StringToBool}");
    // EnumCheckBoxList.OnPreRender
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("cellpadding", "0");
    super::uplevel::list_open(cx);
    for (i, (value, text)) in kinds.iter().enumerate() {
        super::uplevel::item_open(cx, i);
        let iid = format!("{boxes_id}_{i}");
        cx.w.add_attr("id", &iid);
        cx.w.add_attr("type", "checkbox");
        cx.w.add_attr("name", &format!("{boxes_name}${i}"));
        cx.w.add_attr("value", value);
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
        cx.w.add_attr("for", &iid);
        cx.w.render_begin_tag("label");
        cx.w.write(&super::engine::encode_text(text));
        cx.w.render_end_tag();
        super::uplevel::item_close(cx);
    }
    cx.w.render_end_tag();
    cx.w.write("</div>");
    cx.w.render_end_tag();

    let mut d = Desc::default();
    d.component("IncludeOnlySpecifiedRecipientTypesRadioButtonList", &radio_id);
    d.component("SpecifiedRecipientTypesCheckBoxList", &boxes_id);
    create(cx, "WellKnownRecipientTypeControl", &d, Some(&c.cid));
    Ok(())
}

/// A JSON string as `DataContractJsonSerializer` writes it (`/` escaped).
fn json(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '/' => o.push_str("\\/"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// `RecipientConditionEditor.allSupportedRules` (in the order of the array), as `RulePhrase[].ToJsonString()`. The base members of
/// `FormletParameter` come first (`DialogLabel`, `DialogTitle`, `EditorType`, `Name`, `NoSelectionText`, `RequiredField`), then the
/// members of the derived class.
fn all_conditions(cx: &Ctx, exclude_container: bool) -> Res<String> {
    let s = |k: &str| cx.env.string("Strings", k);
    let ou_title = s("SelectOrganizationalUnitDialogLabel")?;
    let sa_title = s("StringArrayDialogTitle")?;
    let sa_label = s("StringArrayDialogLabel")?;
    let sa_none = s("TransportRuleStringArrayParameterNoSelectionText")?;
    let mut names: Vec<(String, String, bool)> = Vec::new();
    if !exclude_container {
        names.push(("RecipientContainer".into(), s("RecipientContainerText")?, true));
    }
    for (n, k) in [("ConditionalStateOrProvince", "ConditionalStateOrProvinceText"), ("ConditionalCompany", "ConditionalCompanyText"), ("ConditionalDepartment", "ConditionalDepartmentText")] {
        names.push((n.into(), s(k)?, false));
    }
    for i in 1..=15 {
        names.push((format!("ConditionalCustomAttribute{i}"), s(&format!("ConditionalCustomAttribute{i}Text"))?, false));
    }
    let mut out = Vec::new();
    for (name, text, is_ou) in names {
        let param = if is_ou {
            format!(
                "{{\"__type\":\"OUPickerParameter:ECP\",\"DialogLabel\":{t},\"DialogTitle\":{t},\"EditorType\":\"OUPickerParameterEditor\",\"Name\":{n},\"NoSelectionText\":\"\",\"RequiredField\":true,\"ServiceUrl\":\"~/DDI/DDIService.svc?schema=OrganizationalUnitPicker\"}}",
                t = json(&ou_title),
                n = json(&name)
            )
            .replace("~/DDI/DDIService.svc", "~\\/DDI\\/DDIService.svc")
        } else {
            format!(
                "{{\"__type\":\"StringArrayParameter:ECP\",\"DialogLabel\":{l},\"DialogTitle\":{t},\"EditorType\":\"StringArrayParameterEditor\",\"Name\":{n},\"NoSelectionText\":{x},\"RequiredField\":true,\"DuplicateHandlingType\":0,\"InputWaterMarkText\":null,\"MaxLength\":255,\"ValidationErrorMessage\":null,\"ValidationExpression\":null}}",
                l = json(&sa_label),
                t = json(&sa_title),
                n = json(&name),
                x = json(&sa_none)
            )
        };
        out.push(format!(
            "{{\"__type\":\"RulePhrase:ECP\",\"DisplayText\":{d},\"DisplayedInSimpleMode\":false,\"ExplanationText\":\"\",\"FlyOutText\":\"\",\"GroupText\":\"\",\"Name\":{n},\"Parameters\":[{param}],\"StopProcessingRulesByDefault\":false}}",
            d = json(&text),
            n = json(&name)
        ));
    }
    Ok(format!("[{}]", out.join(",")))
}

/// `RecipientConditionEditorBase.CreateChildControls`: a hidden panel with the formlets the rules need (only `StringArrayModalEditor`:
/// `OUPickerParameter` has no formlet type), then the editor's own descriptor (`AllConditions`, `HasDefaultItem`).
fn condition_editor(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut exclude = false;
    let mut default_item = false;
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            // `RecipientConditionEditor.SupportedConditions`: an unknown feature set throws
            "featureset" => match v.as_str() {
                "All" => {}
                "ExcludeRecipientContainer" => exclude = true,
                _ => return unsupported("RecipientConditionEditor feature set"),
            },
            "hasdefaultitem" => default_item = v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    let conditions = all_conditions(cx, exclude)?;
    let editor_id = format!("{}_ctl01", c.cid);
    let inner_id = format!("{editor_id}_ctl00");
    let watermark = cx.env.string("Strings", "InlineEditorInputWaterMarkText")?;

    cx.w.add_attr("id", &c.cid);
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "runat", "featureset", "hasdefaultitem"]);
    cx.w.render_begin_tag("div");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    // StringArrayModalEditor: a hidden `SimpleEntryEditor` around an `InlineEditor` (class `inlineEditorFormlet`, with its label)
    cx.w.add_attr("id", &editor_id);
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    let mut inner = Ctl { id: Some("ctl00".into()), cid: inner_id.clone(), kids: Vec::new(), ..c.clone() };
    inner.attrs = vec![
        ("CssClass".into(), "inlineEditorFormlet".into()),
        ("InputWaterMarkText".into(), watermark),
        (super::options::LABEL_MARKER.into(), String::new()),
    ];
    super::options::inline_editor_control(cx, &inner)?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    let mut d = Desc::default();
    d.raw("EditControlID", super::ecp::js_json(&inner_id));
    d.str("TypeName", "StringArrayModalEditor");
    d.raw("Width", "-1");
    create(cx, "SimpleEntryEditor", &d, None);
    let mut d = Desc::default();
    d.raw("AllConditions", conditions);
    d.bool("HasDefaultItem", default_item);
    create(cx, "RecipientConditionEditor", &d, Some(&c.cid));
    Ok(())
}
