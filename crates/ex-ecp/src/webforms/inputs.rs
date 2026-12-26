//! The form controls the property pages add to the engine's `asp:` set: `LinkButton`, the culture ordered `CulturedName` and
//! `CulturedAddress`. Ported from `Microsoft.Exchange.Management.ControlPanel.WebControls` (`CulturedName`, `CulturedAddress`,
//! `CulturedHelper`); `LinkButton` is ASP.NET (`System.Web.UI.WebControls.LinkButton`, rendering taken from the lab capture of
//! `EditMailbox.aspx`).

use super::authz::Config;
use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, encode_text, text_of};
use super::render::{Ctx, render as render_ctl};
use super::writer::encode_attr;

const TAGS: [&str; 28] = [
    "input",
    "ecp:ecpnoleadingortrailingspacesvalidator",
    "asp:dropdownlist",
    "ecp:ecprequiredfieldvalidator",
    "ecp:ecprangevalidator",
    "asp:radiobutton",
    "ecp:watermarkedtextarea",
    "ecp:adhocvalues",
    "ecp:ecpsingleselect",
    "ecp:textarea",
    "div",
    "a",
    "span",
    "ecp:helplink",
    "ecp:statisticsbar",
    "asp:radiobuttonlist",
    "asp:listitem",
    "ecp:controlassociationextender",
    "asp:linkbutton",
    "ecp:culturedname",
    "firstnametemplate",
    "initialtemplate",
    "lastnametemplate",
    "ecp:culturedaddress",
    "ecp:countryinfoselector",
    "ecp:numericinputextender",
    "ajaxtoolkit:textboxwatermarkextender",
    "ecp:ecpaliasvalidator",
];

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag)
}

pub fn is_container(tag: &str) -> bool {
    matches!(
        tag,
        "ecp:culturedname" | "ecp:culturedaddress" | "ecp:ecpsingleselect"
    )
}

/// Takes a `ctlNN` id when it has no `ID`.
pub fn auto_id(tag: &str) -> bool {
    matches!(
        tag,
        "ecp:controlassociationextender"
            | "asp:linkbutton"
            // no `ID`: `ClientID` and the value need the generated one (`Control.EnsureID`)
            | "asp:radiobutton"
            | "ecp:culturedname"
            | "ecp:culturedaddress"
            | "ecp:countryinfoselector"
            | "ecp:numericinputextender"
            | "ajaxtoolkit:textboxwatermarkextender"
            | "ecp:ecpaliasvalidator"
            | "ecp:textarea"
            | "ecp:watermarkedtextarea"
            | "ecp:ecpsingleselect"
            | "ecp:adhocvalues"
            | "div"
            | "input"
            | "a"
            | "span"
            | "ecp:helplink"
            | "ecp:statisticsbar"
            | "asp:radiobuttonlist"
    )
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        // `EcpRequiredFieldValidator`, `EcpRangeValidator`: the control panel's validators draw nothing (`BaseValidatorAdapter`: the
        // checks run in the client, from the data binding); the lab page shows only the whitespace around them.
        "ecp:ecprequiredfieldvalidator" | "ecp:ecprangevalidator" | "ecp:ecpnoleadingortrailingspacesvalidator" | "ecp:ecpaliasvalidator" => {
            super::uplevel::validator(cx, c, tag)
        }
        "asp:dropdownlist" => drop_down_list(cx, c),
        "asp:linkbutton" => link_button(cx, c),
        "ecp:controlassociationextender" => control_association(cx, c),
        "ecp:numericinputextender" => numeric_input(cx, c),
        "ajaxtoolkit:textboxwatermarkextender" => watermark_extender(cx, c),
        // lab (`EditRoomMailbox.aspx`): the validator writes nothing (`BaseValidatorAdapter` sets `Display` to `None`); the client side
        // validator comes from the `data-text` bindings
        "ecp:culturedaddress" => cultured(
            cx,
            c,
            1,
            "Street,City,StateProvince,ZipPostal,Country",
            &[
                ("Street", "streettemplate"),
                ("City", "citytemplate"),
                ("StateProvince", "stateprovincetemplate"),
                ("ZipPostal", "zippostaltemplate"),
                ("Country", "countrytemplate"),
            ],
        ),
        "ecp:countryinfoselector" => country_info_selector(cx, c),
        "asp:radiobutton" => radio_button(cx, c),
        "ecp:textarea" => text_area(cx, c, false),
        "ecp:watermarkedtextarea" => text_area(cx, c, true),
        "ecp:adhocvalues" => adhoc_values(cx, c),
        "ecp:ecpsingleselect" => single_select(cx, c),
        "div" => html_el(cx, c, "div"),
        "input" => html_input(cx, c),
        "a" => html_el(cx, c, "a"),
        "span" => html_el(cx, c, "span"),
        "ecp:helplink" => help_link(cx, c),
        "ecp:statisticsbar" => statistics_bar(cx, c),
        "asp:radiobuttonlist" => radio_button_list(cx, c),
        "ecp:culturedname" => cultured(
            cx,
            c,
            0,
            "FirstName,Initials,LastName",
            &[
                ("FirstName", "firstnametemplate"),
                ("Initials", "initialtemplate"),
                ("LastName", "lastnametemplate"),
            ],
        ),
        _ => Ok(()),
    }
}

/// `CulturedName`/`CulturedAddress`: a `span` (class `divEncapsulation`) with the templates in the order of the culture
/// (`CulturedHelper.CreateChildControls`: the `GlobalInfos` section of `Web.config`, by culture name, then by language, else the default).
fn cultured(cx: &mut Ctx, c: &Ctl, index: usize, default: &str, templates: &[(&str, &str)]) -> Res<()> {
    let pattern = global_info(cx, index).unwrap_or_else(|| default.to_owned());
    cx.w.add_attr("class", "divEncapsulation");
    cx.w.render_begin_tag("span");
    for part in pattern.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((_, tag)) = templates.iter().find(|(n, _)| *n == part)
            && let Some(t) = c.kids.iter().find(|k| matches!(&k.k, K::Ext(x) if x == tag))
        {
            for k in &t.kids {
                render_ctl(cx, k)?;
            }
        }
    }
    cx.w.render_end_tag();
    Ok(())
}

/// `ConfigurationManager.GetSection("GlobalInfos")` (`GlobalInfoHandler`): the `lang` attribute lists the cultures of an entry.
fn global_info(cx: &Ctx, index: usize) -> Option<String> {
    let cfg = Config::new(cx.env.client_dir);
    let root = cfg.web_config()?;
    let infos = root.path("GlobalInfos")?;
    let find = |lang: &str| {
        infos.children.iter().filter(|g| g.name.eq_ignore_ascii_case("GlobalInfo")).find_map(|g| {
            let langs = g.attr("lang")?;
            if !langs.split(',').any(|l| l.trim().eq_ignore_ascii_case(lang)) {
                return None;
            }
            let v = g.attr(if index == 0 { "name" } else { "address" })?;
            (!v.is_empty()).then(|| v.to_owned())
        })
    };
    find(cx.env.culture).or_else(|| find(cx.env.culture.split('-').next().unwrap_or("")))
}

/// `System.Web.UI.WebControls.LinkButton`: an anchor whose `href` posts back (`__doPostBack(<unique id>,'')`); other markup
/// attributes follow the id.
fn link_button(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("id", &c.cid);
    // `WebControl.AddAttributesToRender`: the id, then the style class (lab `bulkeditmailbox.aspx`: `class="BulkEditMoreOption"`)
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "uid_"]);
    let name = super::render::uid_in(cx, c);
    // An enabled button registers the postback script, and `WebForms.js` when it
    // causes validation and the page has validators
    if c.attr("Enabled").is_none_or(|v| !v.eq_ignore_ascii_case("false")) {
        cx.post_back = true;
        cx.web_forms |= cx.has_validators;
    }
    if cx.has_validators {
        // Exchange (ASP.NET `LinkButton.GetPostBackOptions`): `CausesValidation` with validators on the page
        cx.w.add_attr_raw("href", &format!("javascript:WebForm_DoPostBackWithOptions(new&#32;WebForm_PostBackOptions(&quot;{name}&quot;,&#32;&quot;&quot;,&#32;true,&#32;&quot;&quot;,&#32;&quot;&quot;,&#32;false,&#32;true))"));
    } else {
        cx.w.add_attr("href", &format!("javascript:__doPostBack('{name}','')"));
    }
    cx.w.render_begin_tag("a");
    cx.w.write(&encode_text(&super::engine::text_of(c)));
    cx.w.render_end_tag();
    Ok(())
}

/// `ControlAssociationExtender`: no markup; the behavior on the target control invokes a client method on another control.
fn control_association(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let scope = scope_of(c);
    let Some(target) = c.attr("TargetControlID") else {
        return super::engine::unsupported("ControlAssociationExtender without target control");
    };
    // With a `SectionID` and no `AssociatedControlId` the section (a sibling of the section
    // that holds the extender) is the associated control
    let section_assoc;
    let assoc = match (c.attr("AssociatedControlId"), c.attr("SectionID").filter(|s| !s.trim().is_empty())) {
        (Some(a), None) if !a.trim().is_empty() => a,
        // with both, the control of that name in the section (lab `EditDistributionGroup.aspx`: `reminderDiv` of the ownership section)
        (inner, Some(sec)) => {
            let Some(i) = c.cid.find("_contentContainer_") else {
                return super::engine::unsupported("ControlAssociationExtender with a SectionID outside a section");
            };
            let Some(j) = c.cid[..i].rfind('_') else {
                return super::engine::unsupported("ControlAssociationExtender with a SectionID outside a section");
            };
            section_assoc = match inner.filter(|a| !a.trim().is_empty()) {
                Some(a) => format!("{}{sec}_contentContainer_{a}", &c.cid[..=j]),
                None => format!("{}{}", &c.cid[..=j], sec),
            };
            let mut d = Desc::default();
            if c.attr("InvokeOnInit").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                d.bool("InvokeOnInit", true);
            }
            if c.attr("BindToControl").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                d.bool("BindToControl", true);
            }
            let trigger = c.attr("Trigger").unwrap_or("click");
            if trigger != "click" {
                d.str("Trigger", trigger);
            }
            d.raw("AssociatedControl", format!("$get(\"{section_assoc}\")"));
            d.raw("InvokedMethod", c.attr("InvokedMethod").unwrap_or(""));
            d.str("id", &c.cid);
            create(cx, "ControlAssociationBehavior", &d, Some(&format!("{scope}{target}")));
            return Ok(());
        }
        _ => return super::engine::unsupported("ControlAssociationExtender without an associated control"),
    };
    let mut d = Desc::default();
    if c.attr("InvokeOnInit").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        d.bool("InvokeOnInit", true);
    }
    if c.attr("BindToControl").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        d.bool("BindToControl", true);
    }
    let trigger = c.attr("Trigger").unwrap_or("click");
    if trigger != "click" {
        d.str("Trigger", trigger);
    }
    if c.attr("IsRadioBtnList").is_some() {
        d.bool("IsRadioBtnList", true);
    }
    match assoc.strip_prefix(super::options::LITERAL_ID) {
        Some(plain) => d.raw("AssociatedControl", format!("$get(\"{plain}\")")),
        None => d.raw("AssociatedControl", format!("$get(\"{scope}{assoc}\")")),
    }
    d.raw("InvokedMethod", c.attr("InvokedMethod").unwrap_or(""));
    d.str("id", &c.cid);
    create(cx, "ControlAssociationBehavior", &d, Some(&format!("{scope}{target}")));
    Ok(())
}

/// The client id prefix of the naming container of a control (`ctl01` of an unnamed control, or its `ID`, stripped).
fn scope_of(c: &Ctl) -> String {
    match &c.id {
        Some(id) => c.cid.strip_suffix(id.as_str()).unwrap_or("").to_owned(),
        None => c.cid.rsplit_once('_').map(|(a, _)| format!("{a}_")).unwrap_or_default(),
    }
}

/// `NumericInputExtender : ExtenderControlBase` (behavior `NumericInputBehavior`): no markup, a script component on the target text box.
fn numeric_input(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let scope = scope_of(c);
    let Some(target) = c.attr("TargetControlID") else {
        return super::engine::unsupported("NumericInputExtender without a target control");
    };
    let mut d = Desc::default();
    d.str("id", &c.cid);
    create(cx, "NumericInputBehavior", &d, Some(&format!("{scope}{target}")));
    Ok(())
}

/// `AjaxControlToolkit.TextBoxWatermarkExtender` (behavior `AjaxControlToolkit.TextBoxWatermarkBehavior`): `WatermarkText` and
/// `WatermarkCssClass` as script properties.
fn watermark_extender(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let scope = scope_of(c);
    let Some(target) = c.attr("TargetControlID") else {
        return super::engine::unsupported("TextBoxWatermarkExtender without a target control");
    };
    let mut d = Desc::default();
    d.str_nonempty("WatermarkCssClass", c.attr("WatermarkCssClass").unwrap_or(""));
    d.str_nonempty("WatermarkText", c.attr("WatermarkText").unwrap_or(""));
    d.str("id", &c.cid);
    create(cx, "AjaxControlToolkit.TextBoxWatermarkBehavior", &d, Some(&format!("{scope}{target}")));
    cx.watermark_submit(true, c.id.as_deref().unwrap_or(&c.cid), &c.cid);
    Ok(())
}

/// `HtmlGenericControl` (`<div runat="server">`): `HtmlContainerControl.Render` writes the begin tag directly (no line breaks), the `id`
/// of a control that has an `ID`, then the markup attributes as written (`HtmlControl.RenderAttributes`).
fn html_el(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    let mut open = format!("<{tag}");
    // `HtmlAnchor.RenderAttributes` writes `href` (`PreProcessRelativeReferenceAttribute`) before the id (lab: `ViewAccount.ascx`)
    let href_first = tag == "a" && c.id.is_some();
    if href_first && let Some((k, v)) = c.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("href")) {
        open.push_str(&format!(" {k}=\"{}\"", encode_attr(v)));
    }
    if c.id.is_some() {
        open.push_str(&format!(" id=\"{}\"", encode_attr(&c.cid)));
    }
    for (k, v) in &c.attrs {
        if k.contains('\u{0}') || k.eq_ignore_ascii_case("id") || (href_first && k.eq_ignore_ascii_case("href")) {
            continue;
        }
        open.push_str(&format!(" {k}=\"{}\"", encode_attr(v)));
    }
    open.push('>');
    cx.w.write(&open);
    for k in &c.kids {
        render_ctl(cx, k)?;
    }
    cx.w.write(&format!("</{tag}>"));
    Ok(())
}

/// `HtmlInputButton` (`<input type="button" runat="server">`): `HtmlInputControl.RenderAttributes` writes `name` (the unique id), `type`, then
/// the id and the markup attributes as written (lab: `CalendarWorkflow.ascx`).
fn html_input(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let ty = c.attr("type").unwrap_or("text");
    // `HtmlInputCheckBox` writes the same (lab: `NewPublicFolderPermission.aspx`)
    if !ty.eq_ignore_ascii_case("button") && !ty.eq_ignore_ascii_case("checkbox") {
        return super::engine::unsupported(format!("input of type {ty}"));
    }
    let mut open = format!("<input name=\"{}\" type=\"{}\"", encode_attr(&super::render::uid_in(cx, c)), encode_attr(ty));
    if c.id.is_some() {
        open.push_str(&format!(" id=\"{}\"", encode_attr(&c.cid)));
    }
    for (k, v) in &c.attrs {
        if k.contains('\u{0}') || k.eq_ignore_ascii_case("id") || k.eq_ignore_ascii_case("type") || k.eq_ignore_ascii_case("runat") {
            continue;
        }
        open.push_str(&format!(" {k}=\"{}\"", encode_attr(v)));
    }
    open.push_str(" />");
    cx.w.write(&open);
    Ok(())
}

/// `string.Format(text, arg0)` for a text with `{0}` (and the escapes `{{`, `}}`); other items are left as written.
fn format_one(text: &str, arg: &str) -> String {
    let mut o = String::with_capacity(text.len() + arg.len());
    let mut it = text.chars().peekable();
    while let Some(ch) = it.next() {
        match ch {
            '{' if it.peek() == Some(&'{') => {
                it.next();
                o.push('{');
            }
            '}' if it.peek() == Some(&'}') => {
                it.next();
                o.push('}');
            }
            '{' => {
                let mut item = String::new();
                for n in it.by_ref() {
                    if n == '}' {
                        break;
                    }
                    item.push(n);
                }
                if item == "0" {
                    o.push_str(arg);
                } else {
                    o.push_str(&format!("{{{item}}}"));
                }
            }
            ch => o.push(ch),
        }
    }
    o
}

/// `HelpLink : ScriptControlBase` (span): with `TextIsFormatString` the text with the encoded help URL in place of `{0}`, else a
/// `HyperLink` with the pop-up script.
fn help_link(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let help_id = c.attr("HelpId").unwrap_or("Default");
    let href = super::slab::help_href(cx, help_id);
    let text = c.attr("Text").unwrap_or("");
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "helpid", "textisformatstring"]);
    cx.w.render_begin_tag("span");
    if c.attr("TextIsFormatString")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        cx.w.write(&format_one(text, &super::writer::html_encode(&href)));
    } else {
        cx.w.add_attr(
            "onclick",
            "PopupWindowManager.showHelpClient(this.href); return false;",
        );
        // lab (`ViewMobileDevicePolicyDetails.aspx`): the `&` of the help URL is written as `&amp;`
        cx.w.add_attr("href", &href);
        cx.w.render_begin_tag("a");
        cx.w.write(&encode_text(text));
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    create(cx, "HelpLink", &Desc::default(), Some(&c.cid));
    Ok(())
}

/// `StatisticsBar : ScriptControlBase` (div); `BarWidth`/`BarHeight` are descriptor properties (`Unit`), the value is bound by the client.
fn statistics_bar(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "barwidth", "barheight"]);
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    let mut d = Desc::default();
    for (attr, prop) in [("BarWidth", "BarWidth"), ("BarHeight", "BarHeight")] {
        if let Some(v) = c
            .attr(attr)
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() < 16)
        {
            d.str(prop, v);
        }
    }
    create(cx, "StatisticsBar", &d, Some(&c.cid));
    Ok(())
}

/// `EcpRadioButtonList` (`asp:RadioButtonList` through the tag mapping): flow layout, one `input` + `label` per item, `br` between
/// items.
fn radio_button_list(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    create(cx, "RadioButtonList", &Desc::default(), Some(&c.cid));
    let items: Vec<&Ctl> = c
        .kids
        .iter()
        .filter(|k| matches!(&k.k, K::Ext(t) if t == "asp:listitem"))
        .take(1000)
        .collect();
    if items.is_empty() {
        return Ok(());
    }
    cx.w.add_attr("id", &c.cid);
    let disabled = c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false"));
    match (c.attr("CssClass"), disabled) {
        (Some(cl), true) => cx.w.add_attr("class", &format!("aspNetDisabled {cl}")),
        (Some(cl), false) => cx.w.add_attr("class", cl),
        (None, true) => cx.w.add_attr("class", "aspNetDisabled"),
        (None, false) => {}
    }
    super::engine::add_markup_attrs(
        &mut cx.w,
        c,
        &["id", "enabled", "selectedvalue", "repeatdirection", "repeatlayout", "cellpadding"],
    );
    if cx.browser.uplevel && let Some(p) = c.attr("CellPadding") {
        cx.w.add_attr("cellpadding", p);
    }
    super::uplevel::list_open(cx);
    let name = super::render::uid_in(cx, c);
    let selected = c.attr("SelectedValue");
    for (i, it) in items.iter().enumerate() {
        super::uplevel::item_open(cx, i);
        let value = it.attr("Value").map_or_else(|| text_of(it), str::to_owned);
        let iid = format!("{}_{i}", c.cid);
        // ASP.NET `RadioButtonList.RenderItem`: the `ListItem`'s own attributes are on a `span` around the item
        let span = it.attrs.iter().any(|(k, _)| !["runat", "text", "value", "selected", "enabled"].iter().any(|a| k.eq_ignore_ascii_case(a)));
        let span = span || disabled;
        if span {
            if disabled {
                cx.w.add_attr("class", "aspNetDisabled");
            }
            super::engine::add_markup_attrs(&mut cx.w, it, &["text", "value", "selected", "enabled"]);
            cx.w.render_begin_tag("span");
        }
        cx.w.add_attr("id", &iid);
        cx.w.add_attr("type", "radio");
        cx.w.add_attr("name", &name);
        cx.w.add_attr("value", &value);
        if it
            .attr("Selected")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            || selected == Some(value.as_str())
        {
            cx.w.add_attr("checked", "checked");
        }
        if disabled {
            cx.w.add_attr("disabled", "disabled");
        }
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
        cx.w.add_attr("for", &iid);
        cx.w.render_begin_tag("label");
        // ASP.NET `RadioButton.Render` writes the item text as it is (lab: `Don't` in `Security/JunkEmail.ascx` keeps its apostrophe)
        cx.w.write(&text_of(it));
        cx.w.render_end_tag();
        if span {
            cx.w.render_end_tag();
        }
        super::uplevel::item_close(cx);
    }
    cx.w.render_end_tag();
    Ok(())
}

/// `TextArea : TextBox` (multi line): `TextBox` attributes, the encoded text and no line break in front of it
/// (`TextArea.Render`). `MaxLength` adds the client handlers of `TextArea.OnPreRender` (browser dependent, not ported: refused).
fn text_area(cx: &mut Ctx, c: &Ctl, watermark: bool) -> Res<()> {
    // The handlers depend on the browser (`Util.IsIE`/`IsSafari`/`IsFirefox`); the engine has no user agent,
    // so the branch of a browser none of them knows (what the lab sent to curl) is written.
    let max_length = c.attr("MaxLength").and_then(|v| v.trim().parse::<i32>().ok()).filter(|m| *m > 0);
    cx.w.add_attr("name", &super::render::uid_in(cx, c));
    cx.w.add_attr("rows", c.attr("Rows").or(c.attr("rows")).unwrap_or("2"));
    cx.w.add_attr("cols", c.attr("Columns").unwrap_or("20"));
    // `TextBox.AddAttributesToRender`: `ReadOnly` before the id
    if c.attr("ReadOnly").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        cx.w.add_attr("readonly", "readonly");
    }
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(
        &mut cx.w,
        c,
        &[
            "id",
            "rows",
            "columns",
            "text",
            "watermarktext",
            "watermarkcssclass",
            "watermarkid",
            "maxlength",
            "readonly",
        ],
    );
    if let Some(m) = max_length {
        cx.text_area_handlers();
        cx.w.add_attr("maxLength", &m.to_string());
    }
    cx.w.render_begin_tag("textarea");
    cx.w.write(&encode_text(c.attr("Text").unwrap_or("")));
    cx.w.render_end_tag();
    if watermark {
        // `WaterMarkedTextArea`: the `TextBoxWatermarkExtender` child (no markup, id `watermarkBehavior` in the naming container)
        // is a component of the text area's script control.
        let scope = c
            .cid
            .strip_suffix(c.id.as_deref().unwrap_or("\u{0}"))
            .unwrap_or("");
        let wid = format!(
            "{scope}{}",
            c.attr("WatermarkID").unwrap_or("watermarkBehavior")
        );
        let mut d = Desc::default();
        d.component("WatermarkBehavior", &wid);
        create(cx, "WaterMarkedTextArea", &d, Some(&c.cid));
        let mut d = Desc::default();
        d.str(
            "WatermarkCssClass",
            c.attr("WaterMarkCssClass").unwrap_or(""),
        );
        d.str("WatermarkText", c.attr("WatermarkText").unwrap_or(""));
        d.str("id", &wid);
        create(
            cx,
            "AjaxControlToolkit.TextBoxWatermarkBehavior",
            &d,
            Some(&c.cid),
        );
        cx.watermark_submit(false, c.attr("WatermarkID").unwrap_or("watermarkBehavior"), &wid);
    }
    Ok(())
}

/// `CountryInfoSelector : DropDownList`: an empty entry (unless `SkipEmptyCountry`), then every country in the order of the localized
/// names.
fn country_info_selector(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("role", "combobox");
    cx.w.add_attr("name", &super::render::uid_in(cx, c));
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "skipemptycountry"]);
    cx.w.render_begin_tag("select");
    let option = |cx: &mut Ctx, value: &str, text: &str| {
        cx.w.add_attr("value", value);
        cx.w.render_begin_tag("option");
        cx.w.write(&anti_xss(text));
        cx.w.render_end_tag();
        cx.w.write_line();
    };
    if !c
        .attr("SkipEmptyCountry")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        option(cx, "", "");
    }
    for (code, name, _) in super::countries::COUNTRIES.iter() {
        option(cx, code, name);
    }
    cx.w.render_end_tag();
    Ok(())
}

/// The page's encoder is `AntiXssEncoder`: markup characters and `'` are entities, Latin letters are not (lab: `Åland Islands`).
fn anti_xss(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '&' => "&amp;".to_owned(),
            '"' => "&quot;".to_owned(),
            '\'' => "&#39;".to_owned(),
            c if matches!(c as u32, 0x2000..=0x206F | 0xFEFF | 0x7F..=0x9F) => {
                format!("&#{};", c as u32)
            }
            c => c.to_string(),
        })
        .collect()
}

/// `Control.ResolveClientUrl(url)` for `~/x` urls: relative to the directory of the page (`/ecp/UsersGroups/Page.aspx` and
/// `~/UsersGroups/X.aspx` give `X.aspx`, `~/Pickers/P.aspx` gives `../Pickers/P.aspx`). Other urls are kept.
pub(super) fn resolve_client_url(cx: &Ctx, url: &str) -> String {
    let Some(rest) = url.strip_prefix("~/") else {
        return url.to_owned();
    };
    let page = cx
        .env
        .path
        .strip_prefix("/ecp/")
        .or_else(|| cx.env.path.strip_prefix("/ECP/"))
        .unwrap_or("");
    let mut dir: Vec<&str> = page.split('/').collect();
    dir.pop();
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let target: Vec<&str> = path.split('/').collect();
    let common = dir
        .iter()
        .zip(target.iter())
        .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
        .count()
        .min(target.len().saturating_sub(1));
    let mut out = "../".repeat(dir.len() - common);
    out.push_str(&target[common..].join("/"));
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

/// `EcpSingleSelect : EcpTextBoxSelectBase : PickerControl : PickerControlBase` (a `div` and naming container) with an `InlineSelector`
/// child (a `div`): a table with the read-only text box, the clear link and the browse button.
fn single_select(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    picker_control(cx, c, false)
}

/// `EcpSingleSelect`, or `RecipientPickerControl : PickerControl` (no skin width, its own browse text and value property, the
/// OWA picker's helper).
pub(super) fn picker_control(cx: &mut Ctx, c: &Ctl, recipient: bool) -> Res<()> {
    if c.kids
        .iter()
        .any(|k| matches!(&k.k, K::Ext(t) if t == "content"))
    {
        return super::engine::unsupported(
            "EcpSingleSelect with a Content template",
        );
    }
    let query_bound = c.attr("QueryDataBound").filter(|v| !v.is_empty());
    let hide_clear = c
        .attr("HideClearButton")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    // WebControl.Enabled false (markup, or `Util.MakeControlRbacDisabled`): `disabled` and the `aspNetDisabled` class on the controls
    let disabled = c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) || cx.disabled > 0;
    let sel = format!("{}_ctl00", c.cid);
    let part = |name: &str| format!("{sel}_{name}");
    let text_name = super::render::uid_in(
        cx,
        &Ctl {
            id: Some("pickerTextBox".to_owned()),
            cid: part("pickerTextBox"),
            ..c.clone()
        },
    );
    let (browse_text, clear_text) = (
        match c.attr("BrowseButtonText").filter(|t| recipient && !t.is_empty()) {
            Some(t) => t.to_owned(),
            None => cx.env.string("Strings", "Browse")?,
        },
        cx.env.string("Strings", "ClearSelectionTooltip")?,
    );
    let clear_img = cx.theme("clear1x1.gif");

    cx.w.add_attr("id", &c.cid);
    if disabled {
        cx.w.add_attr("disabled", "disabled");
        cx.w.add_attr("class", "aspNetDisabled");
    }
    super::engine::add_markup_attrs(
        &mut cx.w,
        c,
        &[
            "id",
            "enabled",
            "skinid",
            "pickerformurl",
            "displayproperty",
            "valueproperty",
            "dialogheight",
            "dialogwidth",
            "hideclearbutton",
            "text",
            "browsebuttontext",
            "emptyvaluetext",
            "querydatabound",
            "singleselect",
            "preferowapicker",
            "width",
            "height",
        ],
    );
    // Of the named skin (`Theme`, over the markup) or the markup; `Fixed.skin` has no
    // default `EcpSingleSelect` skin, so an instance without that `SkinID` has only what its markup says
    for name in ["Height", "Width"] {
        if let Some(v) = super::editors::skin_value(cx, "EcpSingleSelect", c.attr("SkinID"), name).or_else(|| c.attr(name).map(str::to_owned)).filter(|_| !recipient) {
            cx.w.add_style_up(&name.to_ascii_lowercase(), &v);
        }
    }
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &sel);
    if disabled {
        cx.w.add_attr("disabled", "disabled");
        cx.w.add_attr("class", "aspNetDisabled");
    }
    cx.w.render_begin_tag("div");
    // the outer table: [text box and clear link] [browse button]
    for (k, v) in [
        ("class", "singleSelect"),
        ("cellspacing", "1"),
        ("cellpadding", "0"),
        ("role", "presentation"),
    ] {
        cx.w.add_attr(k, v);
    }
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    for (k, v) in [
        ("class", "pickerTextBoxContainer"),
        ("cellspacing", "0"),
        ("cellpadding", "0"),
        ("role", "presentation"),
    ] {
        cx.w.add_attr(k, v);
    }
    cx.w.collapse();
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "pickerTextBoxTd");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("name", &text_name);
    cx.w.add_attr("type", "text");
    cx.w.add_attr("readonly", "readonly");
    cx.w.add_attr("id", &part("pickerTextBox"));
    if disabled {
        cx.w.add_attr("disabled", "disabled");
    }
    cx.w.add_attr("class", if disabled { "aspNetDisabled pickerTextBox" } else { "pickerTextBox" });
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // indicator cell: the text is empty on the server, so the clear link is hidden
    cx.w.add_attr("id", &part("indCell"));
    cx.w.add_attr(
        "class",
        if hide_clear {
            "hidden"
        } else {
            "pickerTextBoxIndicatorTd"
        },
    );
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &part("clearButton"));
    cx.w.add_attr("title", &clear_text);
    if !hide_clear {
        cx.w.add_attr("class", "hidden");
    }
    cx.w.add_attr("onclick", "javascript:return false;");
    // a disabled `HyperLink` has no `href`
    if !disabled {
        cx.w.add_attr_raw("href", "#");
    }
    cx.w.render_begin_tag("a");
    cx.w.add_attr("id", &part("ImageClearButton"));
    cx.w.add_attr(
        "class",
        &format!(
            " {}",
            super::sprites::css_class("ClearDefault").unwrap_or_default()
        ),
    );
    cx.w.add_attr("title", &clear_text);
    cx.w.add_attr_raw("src", &clear_img);
    cx.w.add_attr("alt", &clear_text);
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.add_attr("class", "pickerTextBoxImageAlter");
    cx.w.render_begin_tag("span");
    cx.w.write("\u{d7}");
    cx.w.render_end_tag();
    hidden_for_sr(cx, &part("clearButton"));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // browse button (`IconButton : HtmlButton`)
    cx.w.render_begin_tag("td");
    cx.w.write(&format!(
        "<button id=\"{}\" class=\"pickerBrowseButton{}\" type=\"button\" data-TextTagName=\"span\"{}>",
        part("browseButton"),
        if cx.browser.is_ie() { "&#32;pickerBrowseButton-IE" } else { "" },
        if disabled { " disabled=\"disabled\"" } else { "" }
    ));
    hidden_for_sr(cx, &part("browseButton"));
    cx.w.add_attr("class", " ");
    cx.w.add_attr("title", "");
    cx.w.add_attr_raw("src", &clear_img);
    cx.w.add_attr("alt", "");
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.render_begin_tag("span");
    cx.w.write(&anti_xss(&browse_text));
    cx.w.render_end_tag();
    cx.w.write("</button>");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // The hidden label bound to `QueryDataBound`
    if query_bound.is_some() {
        cx.w.add_attr("id", &format!("{}_queryBoundLabel", c.cid));
        cx.w.add_attr("class", "hidden");
        cx.w.render_begin_tag("span");
        cx.w.render_end_tag();
    }
    let mut owa_util = false;
    // `RecipientPickerControl.PreferOwaPicker` (true unless the markup says otherwise)
    if recipient && !c.attr("PreferOwaPicker").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        // the `InlineSelector` is created before the helper
        inline_selector(cx, &sel, &part, hide_clear);
        owa_util = super::inboxrules_ui::owa_picker_util(cx, &c.cid);
    }
    cx.w.render_end_tag();

    let el = |id: &str| format!("$get(\"{id}\")");
    if !recipient || c.attr("PreferOwaPicker").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        inline_selector(cx, &sel, &part, hide_clear);
    }
    let mut d = Desc::default();
    // `RecipientPickerControl()`: the member picker unless the page names another
    let form = c.attr("PickerFormUrl").filter(|u| !u.is_empty()).or_else(|| recipient.then_some("~/Pickers/MemberPicker.aspx"));
    if let Some(u) = form {
        d.str("PickerFormUrl", &resolve_client_url(cx, u));
    }
    d.str(
        "DisplayProperty",
        c.attr("DisplayProperty").unwrap_or("DisplayName"),
    );
    d.str(
        "ValueProperty",
        c.attr("ValueProperty").unwrap_or(if recipient { "PrimarySmtpAddress" } else { "Identity" }),
    );
    for (attr, prop) in [
        ("DialogHeight", "DialogHeight"),
        ("DialogWidth", "DialogWidth"),
    ] {
        if let Some(v) = c.attr(attr).and_then(|v| v.trim().parse::<i32>().ok()) {
            d.raw(prop, v.to_string());
        }
    }
    d.str_nonempty("EmptyValueText", c.attr("EmptyValueText").unwrap_or(""));
    if let Some(q) = query_bound {
        // EcpTextBoxSelectBase.BuildScriptDescriptor
        d.raw("QueryDataBound", el(&format!("{}_queryBoundLabel", c.cid)));
        d.str("QueryDataBoundName", q);
    }
    d.component("InlineSelector", &sel);
    if recipient {
        d.bool("AllowTyping", true);
        if c.attr("SingleSelect").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            d.bool("SingleSelect", true);
        }
        d.bool("UseVoicemailPicker", false);
        if owa_util {
            d.component("OwaPickerUtil", &format!("{}_owaUtil", c.cid));
        }
    }
    create(cx, if recipient { "RecipientPickerControl" } else { "EcpSingleSelect" }, &d, Some(&c.cid));
    Ok(())
}

fn inline_selector(cx: &mut Ctx, sel: &str, part: &dyn Fn(&str) -> String, hide_clear: bool) {
    let el = |id: String| format!("$get(\"{id}\")");
    let mut d = Desc::default();
    d.raw("BrowseButton", el(part("browseButton")));
    d.bool("HideClearButton", hide_clear);
    d.raw("Indicator", el(part("clearButton")));
    d.raw("IndicatorTd", el(part("indCell")));
    d.raw("TextBox", el(part("pickerTextBox")));
    create(cx, "InlineSelector", &d, Some(sel));
}

/// `Util.CreateHiddenForSRLabel("", id)`: an empty `label` for the control, hidden but read by screen readers.
fn hidden_for_sr(cx: &mut Ctx, for_id: &str) {
    cx.w.add_attr("for", for_id);
    cx.w.add_attr("id", &format!("{for_id}_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("label");
    cx.w.render_end_tag();
}

/// `AdhocValues : ScriptControlBase` (a `var`): the `Role` values of its `Values` as a script property.
fn adhoc_values(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    // (name, JSON value): `Role.Value` is `LoginUtil.IsInRoles`, `ValuePair.Value` the bound text
    let mut pairs: Vec<(String, String)> = Vec::new();
    for v in c.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if t == "values")) {
        for r in v.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if t == "ecp:role" || t == "ecp:valuepair" || t == "ecp:stringvaluepair")).take(100) {
            let Some(name) = r.attr("Name") else {
                return super::engine::unsupported("AdhocValues: a value needs a Name");
            };
            let value = if matches!(&r.k, K::Ext(t) if t == "ecp:role") {
                let Some(rbac) = r.attr("Rbac") else {
                    return super::engine::unsupported("AdhocValues: a Role needs Rbac");
                };
                cx.env.roles.is_in_any_role(rbac).to_string()
            } else if matches!(&r.k, K::Ext(t) if t == "ecp:stringvaluepair") {
                super::rules::dc_json(r.attr("StringValue").unwrap_or(""))
            } else {
                // a null binding leaves the attribute out of the control (`Value\0null`); the `JsonDictionary` is written by the `DataContractJsonSerializer`
                // (lab `ViewUserMailboxDetails.aspx`: an apostrophe stays)
                r.attr("Value").map_or_else(|| "null".to_owned(), super::rules::dc_json)
            };
            if !pairs.iter().any(|(n, _)| n == name) {
                pairs.push((name.to_owned(), value));
            }
        }
    }
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("class", "hidden");
    cx.w.add_attr("data-control", "AdhocValues");
    cx.w.render_begin_tag("var");
    cx.w.render_end_tag();
    let values: String = pairs
        .iter()
        .map(|(n, v)| format!(",{}:{v}", super::ecp::js_json(n)))
        .collect();
    let mut d = Desc::default();
    d.str("Name", c.attr("Name").unwrap_or("AdhocValues"));
    d.raw("Values", format!("{{\"__type\":\"JsonDictionaryOfanyType:#Microsoft.Exchange.Management.ControlPanel\"{values}}}"));
    create(cx, "AdhocValues", &d, Some(&c.cid));
    Ok(())
}

/// ASP.NET `RadioButton` (a `CheckBox`): attributes other than the control's own go to a wrapping `span` (no id); the `input` is named by
/// the naming container and `GroupName` (`RadioButton.UniqueGroupName`: the container's `UniqueID` and the group) and its `value` is the control's `ID`.
fn radio_button(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let own = |k: &str| matches!(k.to_ascii_lowercase().as_str(), "id" | "text" | "checked" | "onclick" | "value" | "cssclass" | "runat" | "autopostback" | "textalign" | "groupname");
    let span_attrs: Vec<&(String, String)> = c.attrs.iter().filter(|(k, _)| !k.contains('\u{0}') && !own(k)).collect();
    let wrap = !span_attrs.is_empty() || c.attr("CssClass").is_some();
    if wrap {
        if let Some(cl) = c.attr("CssClass") {
            cx.w.add_attr("class", cl);
        }
        for (k, v) in &span_attrs {
            cx.w.add_attr(k, v);
        }
        cx.w.render_begin_tag("span");
    }
    // `UniqueGroupName`
    let uid = super::render::uid_in(cx, c);
    let container = uid.rsplit_once('$').map_or("", |(a, _)| a);
    let group = c.attr("GroupName").unwrap_or("");
    let name = if group.is_empty() { uid.clone() } else if container.is_empty() { group.to_owned() } else { format!("{container}${group}") };
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("type", "radio");
    cx.w.add_attr("name", &name);
    let own_id = c.id.as_deref().unwrap_or_else(|| c.cid.rsplit('_').next().unwrap_or(&c.cid));
    cx.w.add_attr("value", c.attr("Value").unwrap_or(own_id));
    if c.attr("Checked").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        cx.w.add_attr("checked", "checked");
    }
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    // ASP.NET `CheckBox.Render`: the label only when `Text` is not empty
    if !text_of(c).is_empty() {
        cx.w.add_attr("for", &c.cid);
        cx.w.render_begin_tag("label");
        cx.w.write(&text_of(c));
        cx.w.render_end_tag();
    }
    if wrap {
        cx.w.render_end_tag();
    }
    Ok(())
}

/// ASP.NET `DropDownList`: `name`, `disabled` when the control or a parent panel is disabled, `id`, `class`, the markup attributes, then
/// one `option` per `ListItem` (`selected` first, `value`, the text encoded).
fn drop_down_list(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("name", &super::render::uid_in(cx, c));
    if cx.disabled > 0 || c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        cx.w.add_attr("disabled", "disabled");
    }
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "enabled"]);
    cx.w.render_begin_tag("select");
    for k in c.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if t == "asp:listitem")) {
        if k.attr("Selected").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            cx.w.add_attr("selected", "selected");
        }
        let text = k.attr("Text").unwrap_or("");
        cx.w.add_attr("value", k.attr("Value").unwrap_or(text));
        cx.w.render_begin_tag("option");
        if k.attr("\u{1}Bidi").is_some() {
            // lab (`Customize/Regional.aspx`, the culture and time zone lists): the direction marks are numeric entities, letters stay as they are
            cx.w.write(&text.chars().map(|c| match c {
                '\u{200E}' | '\u{200F}' => format!("&#{};", c as u32),
                c if (c as u32) >= 160 && (c as u32) < 256 => c.to_string(),
                c => encode_text(&c.to_string()),
            }).collect::<String>());
        } else {
            cx.w.write(&encode_text(text));
        }
        cx.w.render_end_tag();
        cx.w.write_line();
    }
    cx.w.render_end_tag();
    Ok(())
}
