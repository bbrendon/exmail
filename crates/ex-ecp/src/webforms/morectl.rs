//! Controls of single dialogs: `EnumDropDownList`, a server `<table>` (`HtmlTable`), `CustomAttributeEditor`.
//!

use super::ecp::{Desc, create, js_json};
use super::engine::{Ctl, K, Res, unsupported};
use super::render::{Ctx, render as render_ctl, uid_in};
use super::writer::encode_attr;

const TAGS: [&str; 3] = ["ecp:enumdropdownlist", "table", "ecp:customattributeeditor"];

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag)
}

/// `Microsoft.Exchange.MessagingPolicies.Rules.Tasks.ADAttribute`, in declaration order.
const AD_ATTRIBUTE: [&str; 41] = [
    "DisplayName", "FirstName", "Initials", "LastName", "Office", "PhoneNumber", "OtherPhoneNumber", "Email", "Street", "POBox", "City", "State",
    "ZipCode", "Country", "UserLogonName", "HomePhoneNumber", "OtherHomePhoneNumber", "PagerNumber", "MobileNumber", "FaxNumber",
    "OtherFaxNumber", "Notes", "Title", "Department", "Company", "Manager", "CustomAttribute1", "CustomAttribute2", "CustomAttribute3",
    "CustomAttribute4", "CustomAttribute5", "CustomAttribute6", "CustomAttribute7", "CustomAttribute8", "CustomAttribute9", "CustomAttribute10",
    "CustomAttribute11", "CustomAttribute12", "CustomAttribute13", "CustomAttribute14", "CustomAttribute15",
];

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:enumdropdownlist" => enum_drop_down_list(cx, c),
        "table" => html_table(cx, c),
        _ => custom_attribute_editor(cx, c),
    }
}

/// Without `EnumType` the items are the markup's `ListItem`s; with one, the enum's names (`LocalizedText="false"`).
fn enum_drop_down_list(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut items: Vec<(String, String)> = c
        .kids
        .iter()
        .filter(|k| matches!(&k.k, K::Ext(t) if t == "asp:listitem"))
        .map(|k| {
            let text = k.attr("Text").unwrap_or("");
            (k.attr("Value").unwrap_or(text).to_owned(), text.to_owned())
        })
        .collect();
    if let Some(t) = c.attr("EnumType").filter(|t| !t.is_empty()) {
        let ported = t.starts_with("Microsoft.Exchange.MessagingPolicies.Rules.Tasks.ADAttribute,") && c.attr("LocalizedText").is_some_and(|v| v.eq_ignore_ascii_case("false"));
        if !ported || c.attr("AvailabeValues").is_some() || c.attr("DefaultValue").is_some() {
            return unsupported("EnumDropDownList of another enum type");
        }
        items.extend(AD_ATTRIBUTE.iter().map(|n| ((*n).to_owned(), (*n).to_owned())));
    }
    // `AddAttributesToRender`: `role`, then `DropDownList`'s own (`name`, `disabled`, id, class), then the markup's
    cx.w.add_attr("role", "combobox");
    cx.w.add_attr("name", &uid_in(cx, c));
    if cx.disabled > 0 || c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        cx.w.add_attr("disabled", "disabled");
    }
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "enabled", "enumtype", "localizedtext", "databoundproperty", "width"]);
    // `WebControl.Width`: a style property, written for an uplevel browser only
    if cx.browser.uplevel
        && let Some(width) = c.attr("width").filter(|w| !w.is_empty())
    {
        cx.w.add_attr_raw("style", &format!("width:{};", encode_attr(width)));
    }
    cx.w.render_begin_tag("select");
    for (value, text) in items {
        cx.w.add_attr("value", &value);
        cx.w.render_begin_tag("option");
        cx.w.write(&super::engine::encode_text(&text));
        cx.w.render_end_tag();
        cx.w.write_line();
    }
    cx.w.render_end_tag();
    Ok(())
}

/// A tag of the literal markup of a table: its name (lower case, `/` for an end tag) and the attribute text as written.
fn tag_at(text: &str) -> Option<(String, &str, usize)> {
    let rest = text.strip_prefix('<')?;
    let end = rest.find('>')?;
    let inner = &rest[..end];
    let cut = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
    Some((inner[..cut].to_ascii_lowercase(), inner[cut..].trim_end(), end + 2))
}

/// `HtmlTable`: the rows and cells are controls too (the white space between them is dropped); `RenderChildren` of the table and of a
/// row break the line and indent, every cell, row and the table end their line; the content of a cell is rendered as written.
fn html_table(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut open = String::from("<table");
    if c.id.is_some() {
        open.push_str(&format!(" id=\"{}\"", encode_attr(&c.cid)));
    }
    for (k, v) in &c.attrs {
        if k.contains('\u{0}') || k.eq_ignore_ascii_case("id") || k.eq_ignore_ascii_case("runat") {
            continue;
        }
        open.push_str(&format!(" {k}=\"{}\"", encode_attr(v)));
    }
    open.push('>');
    cx.w.write(&open);
    cx.w.write_line();
    cx.w.indent(1);
    // 0: between rows, 1: between cells, 2: in a cell
    let mut depth = 0;
    for k in &c.kids {
        let K::Text(text) = &k.k else {
            if depth != 2 {
                return unsupported("a control between the cells of a server table");
            }
            render_ctl(cx, k)?;
            continue;
        };
        let mut rest = text.as_str();
        while !rest.is_empty() {
            if depth == 2 {
                // the cell content runs to its end tag
                let end = rest.to_ascii_lowercase().find("</td>");
                let content = &rest[..end.unwrap_or(rest.len())];
                if content.to_ascii_lowercase().contains("<table") {
                    return unsupported("a table inside a server table");
                }
                cx.w.write(content);
                let Some(end) = end else { break };
                cx.w.write("</td>");
                cx.w.write_line();
                depth = 1;
                rest = &rest[end + "</td>".len()..];
                continue;
            }
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            if let Some(after) = rest.strip_prefix("<!--") {
                let Some(i) = after.find("-->") else { return unsupported("an open comment in a server table") };
                rest = &after[i + 3..];
                continue;
            }
            let Some((name, attrs, len)) = tag_at(rest) else { return unsupported("text in a server table") };
            match (depth, name.as_str()) {
                (0, "tr") => {
                    cx.w.write(&format!("<tr{attrs}>"));
                    cx.w.write_line();
                    cx.w.indent(1);
                    depth = 1;
                }
                (1, "td") => {
                    cx.w.write(&format!("<td{attrs}>"));
                    depth = 2;
                }
                (1, "/tr") => {
                    cx.w.indent(-1);
                    cx.w.write("</tr>");
                    cx.w.write_line();
                    depth = 0;
                }
                _ => return unsupported(format!("<{name}> in a server table")),
            }
            rest = &rest[len..];
        }
    }
    if depth != 0 {
        return unsupported("an open row in a server table");
    }
    cx.w.indent(-1);
    cx.w.write("</table>");
    cx.w.write_line();
    Ok(())
}

/// `CustomAttributeEditor.allSupportedRules` as `RulePhrase[].ToJsonString()`: `StringParameter` over `FilterFieldTextShort`
/// (1 to 10, 1024 characters) and `FilterFieldTextLong` (11 to 15, 2048).
fn all_custom_attributes(cx: &Ctx) -> Res<String> {
    let s = |k: &str| cx.env.string("Strings", k);
    let title = js_json(&s("CustomAttributeDialogTitle")?);
    let none = js_json(&s("TransportRuleStringParameterNoSelectionText")?);
    let mut out = Vec::new();
    for i in 1..=15 {
        let text = js_json(&s(&format!("ConditionalCustomAttribute{i}Text"))?);
        let max = if i <= 10 { 1024 } else { 2048 };
        out.push(format!(
            "{{\"__type\":\"RulePhrase:ECP\",\"DisplayText\":{text},\"DisplayedInSimpleMode\":false,\"ExplanationText\":\"\",\"FlyOutText\":\"\",\"GroupText\":\"\",\"Name\":\"CustomAttribute{i}\",\"Parameters\":[{{\"__type\":\"StringParameter:ECP\",\"DialogLabel\":{title},\"DialogTitle\":{title},\"EditorType\":\"StringParameterEditor\",\"Name\":\"customattribute{i}\",\"NoSelectionText\":{none},\"RequiredField\":true,\"DefaultText\":\"\",\"MaxLength\":{max},\"MultiLine\":false,\"ValidatingExpression\":\"^.*$\"}}],\"StopProcessingRulesByDefault\":false}}"
        ));
    }
    Ok(format!("[{}]", out.join(",")))
}

/// `RecipientConditionEditorBase.CreateChildControls`: a hidden panel with the one formlet (`StringModalEditor`: a hidden
/// `SimpleEntryEditor` around a `StringEditControl` with a text box and the screen reader label), then the editor's descriptor.
fn custom_attribute_editor(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let default_item = c.attr("HasDefaultItem").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let conditions = all_custom_attributes(cx)?;
    let editor = format!("{}_ctl01", c.cid);
    let inner = format!("{editor}_ctl00");
    let text_box = format!("{inner}_txtBox");

    cx.w.add_attr("id", &c.cid);
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "runat", "hasdefaultitem"]);
    cx.w.render_begin_tag("div");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &editor);
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &inner);
    cx.w.add_attr("class", "SingleStringEditor");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &format!("{inner}_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
    cx.w.add_attr("name", &super::slab::cname(&text_box));
    cx.w.add_attr("type", "text");
    cx.w.add_attr("id", &text_box);
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    let mut d = Desc::default();
    d.raw("TextBox", format!("$get(\"{text_box}\")"));
    create(cx, "StringEditControl", &d, Some(&inner));
    let mut d = Desc::default();
    d.raw("EditControlID", js_json(&inner));
    d.str("TypeName", "StringModalEditor");
    d.raw("Width", "-1");
    create(cx, "SimpleEntryEditor", &d, None);
    let mut d = Desc::default();
    d.raw("AllConditions", conditions);
    d.bool("HasDefaultItem", default_item);
    create(cx, "RecipientConditionEditor", &d, Some(&c.cid));
    Ok(())
}
