//! A slab table with several slabs in columns and the global save button (the Messaging page of the user options, slice 12c).
//! Ported from `Microsoft.Exchange.Management.ControlPanel.SlabTable` (`DispatchComponents`, `Refactor`, `PopulateChildControls`,
//! `PopulateSlabColumns`, `AddCaptionPanelOrHelpControl`, `AddButtonPanel`, `ShowButtonPanelIfNeeded`), `SlabColumn`, `SlabFrame`
//! (`PrepareSlabsForScreenReader`) and `ButtonsPanel` (the `Save` state with the `glbSvPnl` class).
//! Trace: `analysis/112-ecp-options-trace.md` section 9. Other layouts (rows around the columns, pixel widths, slabs without a pane)
//! are refused.

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::options::{blank, flag};
use super::render::{Ctx, render as render_ctl};
use super::slab;

/// A `SlabColumn` after `SlabColumn.Refactor`: its width in percent (`None`: no width) and the slabs the user may use.
pub(super) struct Column {
    width: Option<f64>,
    slabs: Vec<Ctl>,
}

fn percent(v: &str) -> Res<Option<f64>> {
    let v = v.trim();
    if v.is_empty() {
        return Ok(None);
    }
    // `Unit`: only a percentage is supported by `SlabTable.PopulateSlabColumns` ("Slab column width of type other than percentage")
    match v.strip_suffix('%').and_then(|n| n.trim().parse::<f64>().ok()) {
        Some(n) if (0.0..=100.0).contains(&n) => Ok(Some(n)),
        _ => unsupported("slab column width other than a percentage"),
    }
}

/// `SlabColumn` of the markup: `Width` and its `SlabControl`s; the slabs the user lacks the roles for are dropped (`SlabControl.AccessibleToUser`).
pub(super) fn column(cx: &Ctx, col: &Ctl) -> Res<Column> {
    let mut width = None;
    for (k, v) in &col.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" => {}
            "width" => width = percent(v)?,
            _ => return unsupported(format!("SlabColumn attribute {k}")),
        }
    }
    let mut slabs = Vec::new();
    for item in &col.kids {
        if blank(item) {
            continue;
        }
        if item.k != K::User || item.attr("Inherits") != Some("SlabControl") {
            return unsupported("SlabColumn content that is not a SlabControl");
        }
        if item.attr("Roles").is_some_and(|r| !r.is_empty() && !cx.env.roles.is_in_any_role(r)) {
            continue;
        }
        slabs.push(item.clone());
    }
    Ok(Column { width, slabs })
}

/// A width as `Unit.ToString` writes a percentage.
fn unit(n: f64) -> String {
    let n = (n * 1_000_000.0).round() / 1_000_000.0;
    if n.fract() == 0.0 { format!("{}%", n as i64) } else { format!("{n}%") }
}

/// `SlabTable.Refactor`: a column without slabs goes; when percentages were lost the others share them.
fn refactor(mut columns: Vec<Column>) -> Vec<Column> {
    let (mut all, mut kept, mut lost) = (0.0, 0.0, false);
    for c in &columns {
        if let Some(w) = c.width {
            all += w;
            if c.slabs.is_empty() {
                lost = true;
            } else {
                kept += w;
            }
        }
    }
    columns.retain(|c| !c.slabs.is_empty());
    if lost && kept != 0.0 {
        let scale = all / kept;
        for c in &mut columns {
            c.width = c.width.map(|w| w * scale);
        }
    }
    columns
}

/// `SlabTable` with columns: every slab in a frame, the caption panel with the help link of the table (several slabs), one save button
/// for all of them (`ShowGlobalSaveButton`: more than one slab with a save method).
pub(super) fn slab_table(cx: &mut Ctx, c: &Ctl, columns: Vec<Column>) -> Res<()> {
    for (k, _) in &c.attrs {
        if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "helpid") {
            return unsupported(format!("SlabTable attribute {k}"));
        }
    }
    // EcpContentPage.OnPreInit: `showhelp=false`: the table gets a hidden help control (`AddCaptionPanelOrHelpControl`), which takes
    // the first auto id of the table (`ctl02`; lab `Customize/Messaging.aspx?showhelp=false`: the frames start at `ctl03`)
    let show = slab::show_help(cx);
    let columns = refactor(columns);
    let total: usize = columns.iter().map(|c| c.slabs.len()).sum();
    if total < 2 {
        return unsupported("a table with columns needs two accessible slabs (one is the single slab page)");
    }
    let table_cid = c.cid.clone();
    let table_help = c.attr("HelpId").unwrap_or("").to_owned();
    // the frames are numbered in the order they are created (`ctl02`...), each holds its slab as `ctl01`
    struct Frame {
        cid: String,
        slab: Ctl,
        top: bool,
        first_column: bool,
    }
    let mut cols: Vec<(Option<f64>, Vec<Frame>)> = Vec::new();
    let mut n = if show { 2 } else { 3 };
    for (ci, col) in columns.iter().enumerate() {
        let mut frames = Vec::new();
        for (si, item) in col.slabs.iter().enumerate() {
            let frame_cid = format!("{table_cid}_ctl{n:02}");
            let slab_cid = format!("{frame_cid}_ctl01");
            let mut control = item.clone();
            let old = format!("{}_", control.cid);
            for k in &mut control.kids {
                super::engine::reprefix(k, &old, &format!("{slab_cid}_"));
            }
            control.cid = slab_cid;
            frames.push(Frame { cid: frame_cid, slab: control, top: si == 0, first_column: ci == 0 });
            n += 1;
        }
        cols.push((col.width, frames));
    }
    // the save methods of the slabs, in frame order
    let mut saves = Vec::new();
    for (_, frames) in &cols {
        for f in frames {
            let sc = &f.slab;
            for (k, _) in &sc.attrs {
                if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "inherits" | "title" | "helpid" | "caption" | "roles" | "featureset" | "hideslabborder" | "includecssfiles") {
                    return unsupported(format!("SlabControl attribute {k}"));
                }
            }
            super::slabtable::include_css_files(sc)?;
            if sc.attr("FeatureSet").is_some_and(|x| !x.eq_ignore_ascii_case("Options")) {
                return unsupported("SlabControl.FeatureSet other than Options");
            }
            // SlabControl.PropertiesControl: the first `IBaseFormContentControl`
            let Some(props) = sc.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "ecp:properties")) else {
                return unsupported("slab without a Properties control");
            };
            let prefix = props.cid.strip_suffix(props.id.as_deref().unwrap_or("\u{0}")).unwrap_or("").to_owned();
            saves.push(format!("{prefix}Save"));
        }
    }

    let btn_id = format!("{table_cid}_ButtonsPanel");
    let commit_id = format!("{btn_id}_btnCommit");
    cx.w.add_attr("id", &table_cid);
    cx.w.add_attr("class", "baseFrm");
    cx.w.add_attr("data-type", "MultiPropertyPageViewModel");
    cx.w.add_attr("onkeydown", &format!("javascript:return EcpSlabTable_FireSaveButton(event, '{commit_id}')"));
    cx.w.render_begin_tag("div");
    // AddCaptionPanelOrHelpControl: several slabs and `ShowHelp`: the caption panel with only the help link
    if show {
        slab::caption_panel_with(cx, &table_cid, None, Some(&table_help))?;
    } else {
        slab::publish_help_link(cx, &table_help);
    }
    cx.w.add_attr("class", if show { "slbTblCtnPnl topSpc btmSpc" } else { "slbTblCtnPnl btmSpc" });
    cx.w.add_attr("dock", "fill");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("class", "slbTbl");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("role", "presentation");
    cx.w.render_begin_tag("table");
    cx.w.add_attr("srow", "f");
    cx.w.render_begin_tag("tr");
    let mut used = 0.0;
    let mut any_empty = false;
    for (width, frames) in &cols {
        cx.w.add_attr("valign", "top");
        match width {
            Some(w) => {
                used += w.trunc();
                cx.w.add_width(&unit(*w));
            }
            None => any_empty = true,
        }
        cx.w.render_begin_tag("td");
        for f in frames {
            let sc = &f.slab;
            let hide_border = flag(sc, "HideSlabBorder");
            let help_id = sc.attr("HelpId").unwrap_or("");
            let title = sc.attr("Title").unwrap_or("");
            let caption = if sc.attr("Caption").is_some_and(|v| !v.trim().is_empty()) { sc.attr("Caption").unwrap_or("") } else { title };
            let label_id = format!("{}_CaptionPanel_lblText_textContainer", f.cid);
            let mut class = if hide_border { "slbFrm noBorderAlways" } else { "slbFrm" }.to_owned();
            if f.first_column {
                class.push_str(" slbLf");
            }
            // `noSlabInTopRow`: no slab in a row above the columns, so the first slab of each column is at the top
            if f.top {
                class.push_str(" slbTp");
            }
            cx.w.add_attr("class", &class);
            cx.w.add_attr("testid", help_id);
            cx.w.add_attr("tabindex", "0");
            cx.w.add_attr("role", "region");
            cx.w.add_attr("aria-labelledby", &label_id);
            cx.w.add_style("visibility", "hidden");
            cx.w.render_begin_tag("div");
            slab::caption_panel_full(cx, &f.cid, Some(caption), None, slab::hide_caption(cx, sc))?;
            cx.w.add_attr("class", if hide_border { "cttPane noBorderAlways" } else { "cttPane" });
            cx.w.render_begin_tag("div");
            for k in &sc.kids {
                render_ctl(cx, k)?;
            }
            cx.w.render_end_tag();
            cx.w.render_end_tag();
        }
        cx.w.render_end_tag();
    }
    // a table whose columns do not add up to 100 percent gets a cell for the rest
    if !any_empty && used < 100.0 {
        cx.w.add_width(&unit(100.0 - used));
        cx.w.render_begin_tag("td");
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // ButtonsPanel in the `Save` state (`glbSvPnl`, `SetFocusCssOnSaveButton`)
    let save = cx.env.string("Strings", "CommitButtonText")?;
    cx.w.add_attr("id", &btn_id);
    cx.w.add_attr("class", "btnPane glbSvPnl");
    cx.w.add_attr("dock", "bottom");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &commit_id);
    cx.w.add_attr("data-control", "Button");
    cx.w.add_attr("data-Command", "{SaveCommand, Mode=OneWay}");
    cx.w.add_attr("class", "btnSave");
    cx.w.add_attr("data-visible", "{IsReadOnly, Mode=OneWay, ConvertTo=ValueConverter.Not}");
    cx.w.render_begin_tag("button");
    cx.w.write(&encode_text(&save));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // ButtonsPanel.OnPreRender: the `InvokeWebService` extender of the commit button, with the save method of every slab
    let mut d = Desc::default();
    d.bool("EnableConfirmation", true);
    d.bool("EnableProgressPopup", true);
    d.bool("IsSaveMethod", true);
    d.str("WebServiceMethodIDs", &saves.join(","));
    d.str("id", &format!("{btn_id}_webServiceBehaviorForCommit"));
    create(cx, "InvokeWebService", &d, Some(&commit_id));
    let mut d = Desc::default();
    d.bool("DockEnabled", true);
    create(cx, "SlabTable", &d, Some(&table_cid));
    Ok(())
}
