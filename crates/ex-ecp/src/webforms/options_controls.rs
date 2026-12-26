//! Script controls of the options slabs that carry their own data: `DateTimePicker` and `RichTextEditor`
//! (`Microsoft.Exchange.Management.ControlPanel.WebControls`). Trace: `analysis/112-ecp-options-trace.md` section 4.

use super::ecp::{Desc, create, js_json};
use super::engine::{Ctl, Res, encode_text, unsupported};
use super::render::Ctx;

pub const TAGS: [&str; 3] = ["ecp:datetimepicker", "ecp:richtexteditor", "ecp:legacyenumcheckboxlist"];

/// What `DateTimePicker` reads from the user's session (`RbacPrincipal.TimeFormat`, `EacRbacPrincipal.DateFormat`,
/// `LocalSession.WeekStartDay`, the user's time zone): the host answers the `UserPreferences` preload with this JSON.
struct Prefs {
    time_format: String,
    date_format: String,
    week_start: i64,
    today: String,
}

fn prefs(cx: &Ctx) -> Res<Prefs> {
    let Some(j) = (cx.env.preload)("UserPreferences", "", "", "") else { return unsupported("the user's regional settings are not available") };
    let v: serde_json::Value = serde_json::from_str(&j).map_err(|_| super::engine::Unsupported("UserPreferences".into()))?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_owned);
    match (s("TimeFormat"), s("DateFormat"), v.get("WeekStartDay").and_then(|x| x.as_i64()), s("Today")) {
        (Some(time_format), Some(date_format), Some(week_start), Some(today)) => Ok(Prefs { time_format, date_format, week_start, today }),
        _ => unsupported("UserPreferences"),
    }
}

/// `DateTime.ToString(format)` for the time formats of the culture patterns (`h:mm tt`, `hh:mm tt`, `H:mm`, `HH:mm`) of a
/// full hour or half hour; other patterns are refused.
pub(super) fn time_text(format: &str, minutes: u32) -> Option<String> {
    let (h, m) = (minutes / 60, minutes % 60);
    let (h12, ampm) = (if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" });
    Some(match format {
        "h:mm tt" => format!("{h12}:{m:02} {ampm}"),
        "hh:mm tt" => format!("{h12:02}:{m:02} {ampm}"),
        "H:mm" => format!("{h}:{m:02}"),
        "HH:mm" => format!("{h:02}:{m:02}"),
        _ => return None,
    })
}

/// `ToJsonString()` of a string (`DataContractJsonSerializer`: `/` is written as `\/`).
fn js_text(s: &str) -> String {
    js_json(s).replace('/', "\\/")
}

fn json_list(items: &[&str]) -> String {
    format!("[{}]", items.iter().map(|s| js_json(s)).collect::<Vec<_>>().join(","))
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:datetimepicker" => date_time_picker(cx, c),
        "ecp:legacyenumcheckboxlist" => legacy_enum_check_box_list(cx, c),
        _ => rich_text_editor(cx, c),
    }
}

/// `DateTimePicker` (ctor, `CreateChildControls`, `OnLoad`/`FillTimeDropDownList`, `BuildScriptDescriptor`).
fn date_time_picker(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut has_time = false;
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" => {}
            "hastimepicker" => has_time = v.eq_ignore_ascii_case("true"),
            k if super::options::is_meta(k) => {}
            other => return unsupported(format!("DateTimePicker attribute {other}")),
        }
    }
    // the day and month names are the current culture's (the options pages run in en-US here)
    if !cx.env.culture.eq_ignore_ascii_case("en-US") {
        return unsupported("DateTimePicker outside of en-US");
    }
    let p = prefs(cx)?;
    let cid = c.cid.clone();
    let part = |n: &str| format!("{cid}_{n}");
    let clear = cx.theme("clear1x1.gif");

    cx.w.add_attr("id", &cid);
    cx.w.add_attr("class", "dateTimePicker");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "5");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &part("datePicker"));
    cx.w.add_attr("class", " datePicker DropDown");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &part("dateComboBox"));
    cx.w.add_attr("class", "datePicker dropDownBox");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("class", "ddBoxTbl");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "ddBoxTxtTd");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &part("dateText"));
    if cx.browser.is_ie() {
        cx.w.add_attr("class", "dateTextIE");
    }
    cx.w.render_begin_tag("span");
    cx.w.write("---");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.add_attr("class", "ddBoxImgTd");
    cx.w.render_begin_tag("td");
    // CommonSprite: `CommonSprite ArrowDown` (the image id of the sprite)
    cx.w.add_attr("id", &part("dropArrow"));
    cx.w.add_attr("class", " CommonSprite ArrowDown");
    cx.w.add_attr("title", "");
    cx.w.add_attr_raw("src", &clear);
    cx.w.add_attr("alt", "");
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.add_attr("id", &part("calendar"));
    cx.w.add_attr("class", "dpDd");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // the time column: `Util.CreateHiddenForSRLabel(string.Empty, timePicker.ID)` and the drop down list
    if !has_time {
        cx.w.add_style("display", "none");
    }
    cx.w.render_begin_tag("td");
    cx.w.add_attr("for", &part("timePicker"));
    cx.w.add_attr("id", &part("timePicker_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("label");
    cx.w.render_end_tag();
    let name = super::render::uid_in(cx, &Ctl { id: Some("timePicker".to_owned()), cid: part("timePicker"), ..c.clone() });
    cx.w.add_attr("name", &name);
    cx.w.add_attr("id", &part("timePicker"));
    if !has_time {
        cx.w.add_attr("disabled", "disabled");
    }
    // `WebControl.RenderBeginTag` of a disabled control (`timePicker.Enabled = HasTimePicker`) puts `aspNetDisabled` first (lab: rule date range)
    cx.w.add_attr("class", if has_time { "timePicker" } else { "aspNetDisabled timePicker" });
    cx.w.render_begin_tag("select");
    let last = if has_time { 1410 } else { 0 };
    let mut i = 0;
    while i <= last {
        let Some(text) = time_text(&p.time_format, i) else { return unsupported(format!("time format {}", p.time_format)) };
        cx.w.add_attr("value", &i.to_string());
        cx.w.render_begin_tag("option");
        cx.w.write(&encode_text(&text));
        cx.w.render_end_tag();
        cx.w.write_line();
        i += 30;
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    // BuildScriptDescriptor
    let mut d = Desc::default();
    d.raw("AbbreviatedDayNames", json_list(&["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]));
    d.raw("AbbreviatedMonthNames", json_list(&["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec", ""]));
    for (k, n) in [("Calendar", "calendar"), ("DateComboBox", "dateComboBox"), ("DatePicker", "datePicker"), ("DateText", "dateText")] {
        d.raw(k, format!("$get(\"{}\")", part(n)));
    }
    d.str("GeneralizedDateTimeFormat", "yyyy/MM/dd HH:mm:ss");
    d.bool("HasTimePicker", has_time);
    d.raw("MonthNames", json_list(&["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December", ""]));
    d.raw("OneLetterDayNames", json_list(&["S", "M", "T", "W", "T", "F", "S"]));
    d.raw("TimePicker", format!("$get(\"{}\")", part("timePicker")));
    d.str("Today", &p.today);
    d.raw("WeekStartDay", p.week_start.to_string());
    d.str("WeekdayDateFormat", &weekday_date_format(&p.date_format));
    d.str("YearMonthFormat", "'MMMM' yyyy");
    create(cx, "DateTimePicker", &d, Some(&cid));
    Ok(())
}

/// `EcpDateTimeHelper.GetWeekdayDateFormat(serverSideFormat: false)` for a culture that is none of the Japanese, Korean or Thai ones.
fn weekday_date_format(date: &str) -> String {
    format!("ddd {date}").replace("ddd", "'ddd'")
}

/// `RichTextEditor` (`CreateChildControls`, `BuildScriptDescriptor`, `OnPreRender`).
fn rich_text_editor(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut max_length = 0i64;
    let mut message_font = false;
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" => {}
            "maxlength" => max_length = v.trim().parse().map_err(|_| super::engine::Unsupported("RichTextEditor MaxLength".into()))?,
            "ismessagefonteditor" => message_font = v.eq_ignore_ascii_case("true"),
            k if super::options::is_meta(k) => {}
            other => return unsupported(format!("RichTextEditor attribute {other}")),
        }
    }
    let client = |k: &str| -> Res<String> { cx.env.string("Clients", k) };
    let list = |keys: &[&str]| -> Res<String> {
        let mut v = Vec::new();
        for k in keys {
            v.push(client(k)?);
        }
        Ok(format!("[{}]", v.iter().map(|s| js_text(s)).collect::<Vec<_>>().join(",")))
    };
    let tooltips = list(&[
        "FormatbarTooltipsBold", "FormatbarTooltipsItalics", "FormatbarTooltipsUnderline", "FormatbarTooltipsStrikethrough", "FormatbarTooltipsAlignLeft",
        "FormatbarTooltipsCenter", "FormatbarTooltipsAlignRight", "FormatbarTooltipsBullets", "FormatbarTooltipsNumbering", "FormatbarTooltipsDecreaseIndent",
        "FormatbarTooltipsIncreaseIndent", "FormatbarTooltipsHighlight", "FormatbarTooltipsFontColor", "FormatbarTooltipsRemoveFormattingEraser",
        "FormatbarTooltipsInsertHorizontalRule", "FormatbarTooltipsUndo", "FormatbarTooltipsRedo", "FormatbarTooltipsInsertHyperlink",
        "FormatbarTooltipsRemoveHyperlink", "FormatbarTooltipsSuperscript", "FormatbarTooltipsSubscript", "FormatbarTooltipsLeftToRight",
        "FormatbarTooltipsRightToLeft", "FormatbarTooltipsCustomize",
    ])?;
    let biu = list(&["ButtonB", "ButtonI", "ButtonU"])?;
    let customize = list(&[
        "CustomizePaneTooltipsBoldItalicsUnderline", "CustomizePaneTooltipsStrikeThrough", "CustomizePaneTooltipsAlign", "CustomizePaneTooltipsBulletsNumbering",
        "CustomizePaneTooltipsIndent", "CustomizePaneTooltipsHighlight", "CustomizePaneTooltipsFontColor", "CustomizePaneTooltipsRemoveFormattingEraser",
        "CustomizePaneTooltipsInsertHorizontalRule", "CustomizePaneTooltipsUndoRedo", "CustomizePaneTooltipsInsertRemoveHyperlink",
        "CustomizePaneTooltipsSuperscriptSubscript", "CustomizePaneTooltipsLtrRtl", "CustomizePaneTooltipsCustomize",
    ])?;
    let none = js_text(&client("None")?);
    let cid = c.cid.clone();
    let part = |n: &str| format!("{cid}_{n}");

    cx.w.add_attr("id", &cid);
    cx.w.add_attr("class", "richTextEditor");
    let ie = cx.browser.is_ie();
    if ie {
        cx.w.add_attr("tabindex", "0");
    }
    cx.w.render_begin_tag("div");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &part("divFmtBr"));
    cx.w.add_attr("class", "formatBarInUMC");
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &part("divErrBr"));
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    // `HtmlGenericControl` with the tag name `Iframe` (`HtmlTextWriterTag.Iframe.ToString()`)
    cx.w.add_attr("id", &part("ifBdy"));
    // `RichTextEditor.CreateChildControls`: the message font editor's frame is a preview
    cx.w.add_attr("class", if message_font { "richTextFrame messageFontPreview" } else { "richTextFrame" });
    cx.w.add_attr("frameborder", "0");
    if ie {
        let src = super::uplevel::blank_htm(cx);
        cx.w.add_attr("src", &src);
    }
    cx.w.render_begin_tag("Iframe");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    if ie {
        cx.w.write(&format!("<div id=\"{cid}_endDiv\" class=\"OffScreen\" tabindex=\"0\"></div>"));
    }

    let mut d = Desc::default();
    if ie {
        d.raw("EndDiv", format!("$get(\"{}\")", part("endDiv")));
    }
    d.raw("ButtonTooltips", tooltips);
    d.raw("ButtonsBIU", biu);
    d.raw("CustomizeTooltips", customize);
    d.raw("ErrorBar", format!("$get(\"{}\")", part("divErrBr")));
    d.str("FormatBarID", &part("divFmtBr"));
    d.raw("IFrameBody", format!("$get(\"{}\")", part("ifBdy")));
    d.bool("IsMessageFontEditor", message_font);
    if max_length > 0 {
        // `ReservedSpace = TextConverterHelper.SanitizeHtml("<br/>").Length - 5`: the document frame the converter adds
        d.raw("MaxLength", (max_length - RESERVED_SPACE).to_string());
    }
    d.raw("NoneButtonString", none);
    create(cx, "RichTextEditor", &d, Some(&cid));
    Ok(())
}

/// `RichTextEditor.ReservedSpace` (lab: `MaxLength="128000"` is written as 127965).
const RESERVED_SPACE: i64 = 35;

/// `LegacyEnumCheckBoxList : CheckBoxList` (a flow layout list of check boxes, one `input` + `label` per item, `br` between them; the client
/// script combines the values of the checked items). `OnPreRender` adds `cellspacing`/`cellpadding`; the script component carries the item values.
fn legacy_enum_check_box_list(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    for (k, _) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" | "cssclass" => {}
            k if super::options::is_meta(k) => {}
            other => return unsupported(format!("LegacyEnumCheckBoxList attribute {other}")),
        }
    }
    let items: Vec<&Ctl> = c.kids.iter().filter(|k| matches!(&k.k, super::engine::K::Ext(t) if t == "asp:listitem")).take(64).collect();
    let mut values = Vec::new();
    for it in &items {
        let v = it.attr("Value").map_or_else(|| super::engine::text_of(it), str::to_owned);
        // `int.Parse(Items[i].Value)`
        let Ok(n) = v.trim().parse::<i32>() else { return unsupported("LegacyEnumCheckBoxList item value that is no integer") };
        values.push(n);
    }
    let mut d = Desc::default();
    d.raw("CheckBoxValues", format!("[{}]", values.iter().map(i32::to_string).collect::<Vec<_>>().join(",")));
    d.str("id", &c.cid);
    if items.is_empty() {
        create(cx, "LegacyEnumCheckBoxList", &d, None);
        return Ok(());
    }
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    if cx.browser.uplevel && c.id.as_deref() == Some("checklist") {
        cx.w.add_attr("cellspacing", "2");
    }
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("cellpadding", "0");
    super::uplevel::list_open(cx);
    let name = super::render::uid_in(cx, c);
    for (i, it) in items.iter().enumerate() {
        super::uplevel::item_open(cx, i);
        let iid = format!("{}_{i}", c.cid);
        cx.w.add_attr("id", &iid);
        cx.w.add_attr("type", "checkbox");
        // the list is a naming container: the items are `<list>$<index>`
        cx.w.add_attr("name", &format!("{name}${i}"));
        cx.w.add_attr("value", &values[i].to_string());
        if it.attr("Selected").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            cx.w.add_attr("checked", "checked");
        }
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
        cx.w.add_attr("for", &iid);
        cx.w.render_begin_tag("label");
        cx.w.write(&super::engine::text_of(it));
        cx.w.render_end_tag();
        super::uplevel::item_close(cx);
    }
    cx.w.render_end_tag();
    create(cx, "LegacyEnumCheckBoxList", &d, None);
    Ok(())
}
