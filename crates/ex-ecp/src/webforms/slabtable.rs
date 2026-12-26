//! `SlabTable` of a content page with `SlabColumn`s holding several slabs (`PhoneVoice/ActiveSyncAccess.aspx`, slice 11c). The one-slab tables
//! of the options pages stay in `options.rs`. Ported from `Microsoft.Exchange.Management.ControlPanel` (`SlabTable.OnInit`/`Refactor`/
//! `PopulateSlabColumnAndRows`/`PopulateSlabColumns`/`AddCaptionPanelOrHelpControl`/`AddButtonPanel`/`ShowButtonPanelIfNeeded`, `SlabColumn.Refactor`,
//! `SlabFrame`, `CaptionPanel`). Anything beyond what a page of the control panel uses is refused (rows above or below the columns, slabs
//! with a save button, fixed heights, the validation assistant).

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, encode_text, reprefix, unsupported};
use super::options::read_only;
use super::render::{Ctx, render as render_ctl};
use super::slab;

fn blank(c: &Ctl) -> bool {
    matches!(&c.k, K::Text(t) if t.trim().is_empty())
}

fn flag(c: &Ctl, name: &str) -> bool {
    c.attr(name).is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// `Unit` of `Width="N%"` (a percentage); an empty width is `None`.
fn width_of(v: Option<&str>) -> Res<Option<f64>> {
    match v.map(str::trim) {
        None | Some("") => Ok(None),
        Some(w) => match w.strip_suffix('%').and_then(|n| n.trim().parse::<f64>().ok()) {
            Some(p) if p.is_finite() && (0.0..=1000.0).contains(&p) => Ok(Some(p)),
            // `PopulateSlabColumns`: "Slab column width of type other than percentage is not supported."
            _ => unsupported(format!("slab column width {w}")),
        },
    }
}

struct Column {
    width: Option<f64>,
    slabs: Vec<Ctl>,
}

/// `Unit.ToString()` of a percentage.
fn percent(p: f64) -> String {
    if p.fract() == 0.0 { format!("{}%", p as i64) } else { format!("{p}%") }
}

pub fn render(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    for (k, _) in &c.attrs {
        if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "helpid") {
            return unsupported(format!("SlabTable attribute {k}"));
        }
    }
    // EcpContentPage.OnPreInit: `showhelp=false`: a hidden help control instead of the caption panel (`AddCaptionPanelOrHelpControl`),
    // which takes the table's first auto id (`ctl02`), so the frames start at `ctl03`
    let show = slab::show_help(cx);
    let table_cid = c.cid.clone();
    // SlabTable.DispatchComponents: columns only (a row above or below the columns is not ported)
    let mut columns: Vec<Column> = Vec::new();
    let (mut sum_all, mut sum_kept, mut dropped) = (0.0f64, 0.0f64, false);
    for k in &c.kids {
        match &k.k {
            _ if blank(k) => {}
            K::Ext(t) if t == "ecp:slabcolumn" => {
                for (a, _) in &k.attrs {
                    if !matches!(a.to_ascii_lowercase().as_str(), "runat" | "width") {
                        return unsupported(format!("SlabColumn attribute {a}"));
                    }
                }
                let width = width_of(k.attr("Width"))?;
                let mut slabs = Vec::new();
                for item in &k.kids {
                    if blank(item) {
                        continue;
                    }
                    if item.k != K::User || item.attr("Inherits") != Some("SlabControl") {
                        return unsupported("SlabColumn content that is not a SlabControl");
                    }
                    // SlabColumn.Refactor: `SlabControl.AccessibleToUser` (`LoginUtil.IsInRoles(user, Roles.Split(','))`)
                    if item.attr("Roles").is_some_and(|r| !r.is_empty() && !cx.env.roles.is_in_any_role(r)) {
                        continue;
                    }
                    slabs.push(item.clone());
                }
                if let Some(w) = width {
                    sum_all += w;
                    if slabs.is_empty() {
                        dropped = true;
                    } else {
                        sum_kept += w;
                    }
                }
                if !slabs.is_empty() {
                    columns.push(Column { width, slabs });
                }
            }
            _ => return unsupported("SlabTable content other than columns"),
        }
    }
    // SlabTable.Refactor: the widths of the removed columns go to the others
    if dropped && sum_kept != 0.0 {
        let f = sum_all / sum_kept;
        for col in &mut columns {
            if let Some(w) = col.width.as_mut() {
                *w *= f;
            }
        }
    }
    let total: usize = columns.iter().map(|c| c.slabs.len()).sum();
    if total < 2 {
        return unsupported("a slab table with columns and less than two slabs");
    }

    // the controls of the slabs: frames are numbered below the table (`ctl02`...), the slab is the second child of its frame (`ctl01`)
    struct Frame {
        cid: String,
        slab: Ctl,
        first_col: bool,
        first_in_col: bool,
        width: Option<f64>,
        col: usize,
    }
    let mut frames: Vec<Frame> = Vec::new();
    for (ci, col) in columns.iter().enumerate() {
        for (si, item) in col.slabs.iter().enumerate() {
            let frame_cid = format!("{table_cid}_ctl{:02}", if show { 2 } else { 3 } + frames.len());
            let slab_cid = format!("{frame_cid}_ctl01");
            let mut control = item.clone();
            let old = format!("{}_", control.cid);
            for k in &mut control.kids {
                reprefix(k, &old, &format!("{slab_cid}_"));
            }
            control.cid = slab_cid;
            for (k, _) in &control.attrs {
                if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "inherits" | "title" | "helpid" | "caption" | "roles" | "ishidden" | "alwaysdocksavebutton" | "isprimaryslab" | "featureset" | "hideslabborder" | "includecssfiles") {
                    return unsupported(format!("SlabControl attribute {k}"));
                }
            }
            include_css_files(&control)?;
            if control.attr("FeatureSet").is_some_and(|f| !f.eq_ignore_ascii_case("Options")) && control.attr("FeatureSet").is_some() {
                return unsupported("SlabControl.FeatureSet");
            }
            frames.push(Frame { cid: frame_cid, slab: control, first_col: ci == 0, first_in_col: si == 0, width: col.width, col: ci });
        }
    }
    // AddButtonPanel: a slab with a `Properties` that has a save method marks the table; the ones the user may set need a save button (not ported)
    let mut has_save = false;
    for f in &frames {
        if let Some(p) = f.slab.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "ecp:properties")) {
            let hsm = p.attr("HasSaveMethod").is_none_or(|v| v.eq_ignore_ascii_case("true"));
            if hsm {
                has_save = true;
                if !read_only(cx, p)? {
                    return unsupported("a slab with a save button in a table of several slabs");
                }
            }
        }
    }

    cx.w.add_attr("id", &table_cid);
    cx.w.add_attr("class", "baseFrm");
    if has_save {
        cx.w.add_attr("data-type", "MultiPropertyPageViewModel");
    }
    cx.w.render_begin_tag("div");
    // AddCaptionPanelOrHelpControl: several slabs and the help shown: a caption panel with the help link only
    if show {
        caption_panel(cx, &table_cid, "", c.attr("HelpId").unwrap_or(""), false, true, Some("top"))?;
    } else {
        slab::publish_help_link(cx, c.attr("HelpId").unwrap_or(""));
    }
    cx.w.add_attr("class", if show { "slbTblCtnPnl topSpc" } else { "slbTblCtnPnl" });
    cx.w.add_attr("dock", "fill");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("class", "slbTbl");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("role", "presentation");
    cx.w.render_begin_tag("table");
    // PopulateSlabColumns: one row, a top aligned cell per column
    cx.w.add_attr("srow", "f");
    cx.w.render_begin_tag("tr");
    let mut sum = 0.0f64;
    let mut auto_width = false;
    let mut col_open: Option<usize> = None;
    for f in &frames {
        if col_open != Some(f.col) {
            if col_open.is_some() {
                cx.w.render_end_tag();
            }
            col_open = Some(f.col);
            match f.width {
                Some(w) => sum += w.trunc(),
                None => auto_width = true,
            }
            cx.w.add_attr("valign", "top");
            if let Some(w) = f.width {
                cx.w.add_width(&percent(w));
            }
            cx.w.render_begin_tag("td");
        }
        frame(cx, f.cid.as_str(), &f.slab, f.first_col, f.first_in_col)?;
    }
    if col_open.is_some() {
        cx.w.render_end_tag();
    }
    if !auto_width && sum < 100.0 {
        cx.w.add_width(&percent(100.0 - sum));
        cx.w.render_begin_tag("td");
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag(); // tr
    cx.w.render_end_tag(); // table
    cx.w.render_end_tag(); // slbTblCtnPnl
    cx.w.render_end_tag(); // baseFrm
    let mut d = Desc::default();
    d.bool("DockEnabled", true);
    create(cx, "SlabTable", &d, Some(&table_cid));
    Ok(())
}

/// `SlabFrame` with its `CaptionPanel` and the slab in the `cttPane`.
fn frame(cx: &mut Ctx, frame_cid: &str, slab_ctl: &Ctl, first_col: bool, first_in_col: bool) -> Res<()> {
    let hide_border = flag(slab_ctl, "HideSlabBorder");
    let help_id = slab_ctl.attr("HelpId").unwrap_or("");
    let title = slab_ctl.attr("Title").unwrap_or("");
    let caption = if slab_ctl.attr("Caption").is_some_and(|v| !v.trim().is_empty()) { slab_ctl.attr("Caption").unwrap_or("") } else { title };
    let mut class = String::from(if hide_border { "slbFrm noBorderAlways" } else { "slbFrm" });
    if first_col {
        class.push_str(" slbLf");
    }
    if flag(slab_ctl, "UsePropertyPageStyle") {
        class.push_str(" slbPrpg");
    }
    if first_in_col {
        class.push_str(" slbTp");
    }
    cx.w.add_attr("class", &class);
    cx.w.add_attr("testid", help_id);
    cx.w.add_attr("tabindex", "0");
    cx.w.add_attr("role", "region");
    cx.w.add_attr("aria-labelledby", &format!("{frame_cid}_CaptionPanel_lblText_textContainer"));
    cx.w.add_style("visibility", "hidden");
    cx.w.render_begin_tag("div");
    // SlabFrame.HideCaption
    let hidden = slab::hide_caption(cx, slab_ctl);
    caption_panel_h(cx, frame_cid, caption, help_id, (true, false), None, hidden)?;
    cx.w.add_attr("class", if hide_border { "cttPane noBorderAlways" } else { "cttPane" });
    cx.w.render_begin_tag("div");
    for k in &slab_ctl.kids {
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}

/// `CaptionPanel`: the caption (an `EllipsisLabel`) and/or the help link.
fn caption_panel(cx: &mut Ctx, frame_id: &str, text: &str, help_id: &str, show_caption: bool, show_help: bool, dock: Option<&str>) -> Res<()> {
    caption_panel_h(cx, frame_id, text, help_id, (show_caption, show_help), dock, false)
}

/// `caption_panel` with `hidden` (`SlabFrame.HideCaption`).
fn caption_panel_h(cx: &mut Ctx, frame_id: &str, text: &str, help_id: &str, (show_caption, show_help): (bool, bool), dock: Option<&str>, hidden: bool) -> Res<()> {
    let cp = format!("{frame_id}_CaptionPanel");
    let lbl = format!("{cp}_lblText");
    cx.w.add_attr("id", &cp);
    cx.w.add_attr("class", "capPane");
    if let Some(d) = dock {
        cx.w.add_attr("dock", d);
    }
    if hidden {
        cx.w.add_style("display", "none");
    }
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("class", "tb ");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "captionTd");
    cx.w.render_begin_tag("td");
    if show_caption {
        cx.w.add_attr("id", &lbl);
        cx.w.add_attr("class", "hdrTxt");
        cx.w.add_attr("cellspacing", "0");
        cx.w.add_attr("cellpadding", "0");
        cx.w.add_attr("border", "0");
        cx.w.add_style("table-layout", "fixed");
        cx.w.add_style("width", "100%");
        cx.w.render_begin_tag("table");
        cx.w.render_begin_tag("tr");
        cx.w.render_begin_tag("td");
        cx.w.add_attr("id", &format!("{lbl}_textContainer"));
        cx.w.add_attr("role", "header");
        cx.w.add_attr("aria-label", text);
        cx.w.add_style("overflow", "hidden");
        cx.w.add_style("white-space", "nowrap");
        cx.ellipsis();
        cx.w.render_begin_tag("div");
        cx.w.write(&encode_text(text));
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        create(cx, "EllipsisLabel", &Desc::default(), Some(&lbl));
    }
    cx.w.render_end_tag();
    if show_help {
        cx.w.write_line();
        cx.w.add_attr("class", "helpTd");
        cx.w.render_begin_tag("td");
        cx.w.render_begin_tag("div");
        let help = cx.env.string("Strings", "Help")?;
        cx.w.add_attr("id", &format!("{cp}_HelpLink"));
        cx.w.add_attr("title", &help);
        cx.w.add_attr("class", "helpLink");
        cx.w.add_attr("onclick", "PopupWindowManager.showHelpClient(this.href); return false;");
        cx.w.add_attr_raw("href", &slab::url_encode_help(&slab::help_href(cx, help_id)));
        cx.w.render_begin_tag("a");
        cx.w.write(&encode_text(&help));
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_end_tag();
    Ok(())
}

// ---- rows and columns ---------------------------------------------------------------------------------------------------

/// An entry of a `SlabRow` (`SlabRow.Content`): a slab, or any other control (a `LoginView` with a banner).
enum Item<'a> {
    Slab(&'a Ctl),
    Other(&'a Ctl),
}

type FrameOf<'a> = dyn FnMut(&Ctl, bool, Option<bool>) -> (String, Ctl, String) + 'a;

/// Is `c` a slab control (`SlabControl`: a user control that inherits it)?
fn is_slab(c: &Ctl) -> bool {
    c.k == K::User && c.attr("Inherits") == Some("SlabControl")
}

/// The slabs a user may see (`SlabControl.AccessibleToUser`).
fn accessible(cx: &Ctx, c: &Ctl) -> bool {
    !c.attr("Roles").is_some_and(|r| !r.is_empty() && !cx.env.roles.is_in_any_role(r))
}

/// Does `render_rows` handle the table: a `SlabRow` (rows above or below the columns), or a single accessible slab without a `Properties`
/// control (a list slab)? The tables of `Properties` slabs stay with `options.rs` and `render`.
pub fn wants_rows(cx: &Ctx, c: &Ctl) -> bool {
    let comps: Vec<&Ctl> = c.kids.iter().filter(|k| !blank(k)).collect();
    if comps.is_empty() || !comps.iter().all(|k| matches!(&k.k, K::Ext(t) if t == "ecp:slabrow" || t == "ecp:slabcolumn")) {
        return false;
    }
    let slabs: Vec<&Ctl> = comps.iter().flat_map(|k| k.kids.iter()).filter(|k| is_slab(k) && accessible(cx, k)).collect();
    let has_props = slabs.iter().any(|s| s.kids.iter().any(|k| matches!(&k.k, K::Ext(t) if t == "ecp:properties")));
    // a lone list slab, in a column or a row of its own, is the single slab page of `options::slab_table`
    // (lab: `ReceiveConnectors.aspx`, `PublicFoldersMailboxes.aspx`); rows with more in them (`DistributionGroups.aspx`) are laid out here
    let lone = comps.len() == 1 && comps[0].kids.iter().filter(|k| !blank(k)).count() == 1;
    !has_props && !slabs.is_empty() && !lone && comps.iter().any(|k| matches!(&k.k, K::Ext(t) if t == "ecp:slabrow"))
}

/// `SlabTable.OnInit` (`DispatchComponents`, `Refactor`, `PopulateChildControls`) for tables with `SlabRow`s: rows above the columns,
/// the columns, rows below; one `SlabFrame` per accessible slab.
pub fn render_rows(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    for (k, _) in &c.attrs {
        if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "helpid") {
            return unsupported(format!("SlabTable attribute {k}"));
        }
    }
    // `EcpContentPage.OnPreInit`: `showhelp=false` is `ShowHelp = false`
    let show_help = !cx.env.query_value("showhelp").is_some_and(|v| v.eq_ignore_ascii_case("false"));
    let table_cid = c.cid.clone();
    let (mut top, mut bottom): (Vec<Vec<Item>>, Vec<Vec<Item>>) = (Vec::new(), Vec::new());
    let mut cols: Vec<(Option<f64>, Vec<&Ctl>)> = Vec::new();
    let (mut sum_all, mut sum_kept, mut dropped) = (0.0f64, 0.0f64, false);
    let mut state = 0;
    for k in c.kids.iter().filter(|k| !blank(k)) {
        let is_col = matches!(&k.k, K::Ext(t) if t == "ecp:slabcolumn");
        if is_col {
            if state == 2 {
                return unsupported("SlabRow between SlabColumns");
            }
            state = 1;
            for (a, _) in &k.attrs {
                if !matches!(a.to_ascii_lowercase().as_str(), "runat" | "width") {
                    return unsupported(format!("SlabColumn attribute {a}"));
                }
            }
            let width = width_of(k.attr("Width"))?;
            let slabs: Vec<&Ctl> = k.kids.iter().filter(|s| !blank(s)).collect();
            if slabs.iter().any(|s| !is_slab(s)) {
                return unsupported("SlabColumn content that is not a SlabControl");
            }
            // SlabColumn.Refactor / SlabTable.Refactor: a column without an accessible slab is removed and its width goes to the others
            let slabs: Vec<&Ctl> = slabs.into_iter().filter(|s| accessible(cx, s)).collect();
            if let Some(w) = width {
                sum_all += w;
                if slabs.is_empty() {
                    dropped = true;
                } else {
                    sum_kept += w;
                }
            }
            if !slabs.is_empty() {
                cols.push((width, slabs));
            }
        } else {
            for (a, _) in &k.attrs {
                if !a.eq_ignore_ascii_case("runat") {
                    return unsupported(format!("SlabRow attribute {a}"));
                }
            }
            let items: Vec<Item> = k.kids.iter().filter(|i| !blank(i)).filter(|i| !(is_slab(i) && !accessible(cx, i))).map(|i| if is_slab(i) { Item::Slab(i) } else { Item::Other(i) }).collect();
            if state == 0 {
                top.push(items);
            } else {
                state = 2;
                bottom.push(items);
            }
        }
    }
    if dropped && sum_kept != 0.0 {
        let f = sum_all / sum_kept;
        for w in cols.iter_mut().filter_map(|c| c.0.as_mut()) {
            *w *= f;
        }
    }
    let slab_count = top.iter().chain(bottom.iter()).flatten().filter(|i| matches!(i, Item::Slab(_))).count() + cols.iter().map(|c| c.1.len()).sum::<usize>();
    if slab_count == 0 {
        return unsupported("a slab table without an accessible slab");
    }
    // frames are numbered below the table: `ctl02` and up; a control without an ID that stands in a row before them takes one number
    // (lab: `DistributionGroups.aspx` has two `LoginView`s in front of its slab and the frame is `ctl03`; `PersonalGroups.aspx` names its
    // `LoginView` and the first frame is `ctl02`)
    let unnamed_rows = top.iter().flatten().any(|i| matches!(i, Item::Other(o) if o.id.is_none()));
    // several slabs and no help: the hidden help control takes the table's next id (`AddCaptionPanelOrHelpControl`)
    let mut next_frame = 2 + u32::from(unnamed_rows) + u32::from(!show_help && slab_count > 1);
    // `slbTp`: the first slab of the rows above, else the first of every column
    let no_top_slab = !top.iter().flatten().any(|i| matches!(i, Item::Slab(_)));
    let mut first_top = true;
    let mut frame_for = |slab: &Ctl, left: bool, column_first: Option<bool>| -> (String, Ctl, String) {
        let frame_cid = format!("{table_cid}_ctl{next_frame:02}");
        next_frame += 1;
        let slab_cid = match &slab.id {
            Some(id) => format!("{frame_cid}_{id}"),
            None => format!("{frame_cid}_ctl01"),
        };
        let mut control = slab.clone();
        let old = format!("{}_", control.cid);
        for k in &mut control.kids {
            reprefix(k, &old, &format!("{slab_cid}_"));
        }
        control.cid = slab_cid;
        let mut class = String::from(if flag(&control, "HideSlabBorder") { "slbFrm noBorderAlways" } else { "slbFrm" });
        if left {
            class.push_str(" slbLf");
        }
        let topmost = match column_first {
            Some(first) => no_top_slab && first,
            None => std::mem::take(&mut first_top) && !no_top_slab,
        };
        if topmost {
            class.push_str(" slbTp");
        }
        (frame_cid, control, class)
    };
    // AddButtonPanel: a slab with a `Properties` that has a save method needs the buttons of the table (not ported)
    // the controls are built in the order of the table: rows above, columns, rows below
    cx.w.add_attr("id", &table_cid);
    cx.w.add_attr("class", "baseFrm");
    cx.w.render_begin_tag("div");
    let help_id = c.attr("HelpId").unwrap_or("").to_owned();
    let single = slab_count == 1;
    if !single && show_help {
        // AddCaptionPanelOrHelpControl: several slabs and the help shown: a caption panel with the help link only
        caption_panel(cx, &table_cid, "", &help_id, false, true, Some("top"))?;
    } else if !single {
        // the hidden `HelpControl` publishes its link before the slabs register their scripts
        slab::publish_help_link(cx, &help_id);
    }
    cx.w.add_attr("class", if !single && show_help { "slbTblCtnPnl topSpc" } else { "slbTblCtnPnl" });
    cx.w.add_attr("dock", "fill");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("class", "slbTbl");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("role", "presentation");
    cx.w.render_begin_tag("table");
    let has_top = !top.iter().all(Vec::is_empty);
    let _ = has_top;
    let col_span = if cols.is_empty() { 0 } else { cols.len() + usize::from(cols.iter().all(|c| c.0.is_some()) && cols.iter().map(|c| c.0.unwrap_or(0.0).trunc()).sum::<f64>() < 100.0) };
    let rows = |cx: &mut Ctx, list: &[Vec<Item>], frame_for: &mut FrameOf| -> Res<()> {
        for item in list.iter().flatten() {
            cx.w.render_begin_tag("tr");
            if col_span > 0 {
                cx.w.add_attr("colspan", &col_span.to_string());
            }
            cx.w.render_begin_tag("td");
            match item {
                Item::Slab(s) => {
                    let (fid, control, class) = frame_for(s, true, None);
                    frame_with_class(cx, &fid, &control, &class, single, show_help)?;
                }
                // the row is no naming container: a named control of it belongs to the table's
                Item::Other(o) => match o.id.as_deref().and_then(|id| o.cid.strip_suffix(id)) {
                    Some(old) => {
                        let mut o = (*o).clone();
                        reprefix(&mut o, old, &format!("{table_cid}_"));
                        render_ctl(cx, &o)?;
                    }
                    None => render_ctl(cx, o)?,
                },
            }
            cx.w.render_end_tag();
            cx.w.render_end_tag();
        }
        Ok(())
    };
    // `AddDummyTopRow`: a row of the widths of the columns above the column row when there are rows above
    if has_top && !cols.is_empty() {
        // `TableRow.Height = Unit(0, Pixel)`, a style an uplevel browser gets
        if cx.browser.uplevel {
            cx.w.add_attr("style", "height:0px;");
        }
        cx.w.render_begin_tag("tr");
        for (w, _) in &cols {
            if let Some(w) = w {
                cx.w.add_width(&percent(*w));
            }
            cx.w.render_begin_tag("td");
            cx.w.render_end_tag();
        }
        cx.w.render_end_tag();
    }
    rows(cx, &top, &mut frame_for)?;
    if !cols.is_empty() {
        cx.w.add_attr("srow", "f");
        cx.w.render_begin_tag("tr");
        let (mut sum, mut auto_width) = (0.0f64, false);
        for (ci, (w, slabs)) in cols.iter().enumerate() {
            match w {
                Some(w) => sum += w.trunc(),
                None => auto_width = true,
            }
            cx.w.add_attr("valign", "top");
            if let Some(w) = w {
                cx.w.add_width(&percent(*w));
            }
            cx.w.render_begin_tag("td");
            for (si, s) in slabs.iter().enumerate() {
                let (fid, control, class) = frame_for(s, ci == 0, Some(si == 0));
                frame_with_class(cx, &fid, &control, &class, single, show_help)?;
            }
            cx.w.render_end_tag();
        }
        if !auto_width && sum < 100.0 {
            cx.w.add_width(&percent(100.0 - sum));
            cx.w.render_begin_tag("td");
            cx.w.render_end_tag();
        }
        cx.w.render_end_tag();
    }
    rows(cx, &bottom, &mut frame_for)?;
    cx.w.render_end_tag(); // table
    cx.w.render_end_tag(); // slbTblCtnPnl
    cx.w.render_end_tag(); // baseFrm
    let mut d = Desc::default();
    d.bool("DockEnabled", true);
    create(cx, "SlabTable", &d, Some(&table_cid));
    Ok(())
}

/// A `SlabFrame` of the rows and columns of `render_rows`: the same as `frame`, with the class the table computed and the help of a single
/// slab in its caption (`SlabFrame.ShowHelp`, `PublishHelp`).
fn frame_with_class(cx: &mut Ctx, frame_cid: &str, slab_ctl: &Ctl, class: &str, show_help_link: bool, show_help: bool) -> Res<()> {
    let hide_border = flag(slab_ctl, "HideSlabBorder");
    let help_id = slab_ctl.attr("HelpId").unwrap_or("");
    let title = slab_ctl.attr("Title").unwrap_or("");
    let caption = if slab_ctl.attr("Caption").is_some_and(|v| !v.trim().is_empty()) { slab_ctl.attr("Caption").unwrap_or("") } else { title };
    cx.w.add_attr("class", class);
    cx.w.add_attr("testid", help_id);
    cx.w.add_attr("tabindex", "0");
    cx.w.add_attr("role", "region");
    cx.w.add_attr("aria-labelledby", &format!("{frame_cid}_CaptionPanel_lblText_textContainer"));
    cx.w.add_style("visibility", "hidden");
    cx.w.render_begin_tag("div");
    // a single slab shows the help of the table in its caption (`AddCaptionPanelOrHelpControl`: `slabFrame.ShowHelp = showHelp`)
    if show_help_link {
        caption_with_help(cx, frame_cid, caption, help_id, show_help, slab::hide_caption(cx, slab_ctl))?;
    } else {
        caption_panel(cx, frame_cid, caption, help_id, true, false, None)?;
    }
    // `SlabFrame` of a single slab with `ShowHelp` false still publishes the help link (`PublishHelp`)
    if show_help_link && !show_help {
        slab::publish_help_link(cx, help_id);
    }
    cx.w.add_attr("class", if hide_border { "cttPane noBorderAlways" } else { "cttPane" });
    cx.w.render_begin_tag("div");
    for k in &slab_ctl.kids {
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}

/// The caption panel of a single slab: `ShowHelp` true writes the help link, false leaves the help cell empty; a primary slab's panel
/// is then hidden too (`SlabFrame.HideCaption`; lab `DistributionGroups.aspx?showhelp=false`: `style="display:none;"`).
fn caption_with_help(cx: &mut Ctx, frame_id: &str, text: &str, help_id: &str, show_help: bool, hidden: bool) -> Res<()> {
    if show_help {
        return caption_panel(cx, frame_id, text, help_id, true, true, None);
    }
    let cp = format!("{frame_id}_CaptionPanel");
    let lbl = format!("{cp}_lblText");
    cx.w.add_attr("id", &cp);
    cx.w.add_attr("class", "capPane");
    if hidden {
        cx.w.add_style("display", "none");
    }
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("class", "tb ");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "captionTd");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &lbl);
    cx.w.add_attr("class", "hdrTxt");
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("border", "0");
    cx.w.add_style("table-layout", "fixed");
    cx.w.add_style("width", "100%");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{lbl}_textContainer"));
    cx.w.add_attr("role", "header");
    cx.w.add_attr("aria-label", text);
    cx.w.add_style("overflow", "hidden");
    cx.w.add_style("white-space", "nowrap");
    cx.ellipsis();
    cx.w.render_begin_tag("div");
    cx.w.write(&encode_text(text));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    create(cx, "EllipsisLabel", &Desc::default(), Some(&lbl));
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.add_attr("class", "helpTd");
    cx.w.render_begin_tag("td");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_end_tag();
    let _ = help_id;
    Ok(())
}

/// The one style sheet a slab of a table names (the home page's quick links).
pub(super) const HOME_CSS: &str = "HomePageSprite.css";

/// Refuses a slab whose `IncludeCssFiles` `add_css_files` would not put into the head.
pub(super) fn include_css_files(slab: &Ctl) -> Res<()> {
    match slab.attr("IncludeCssFiles") {
        Some(f) if !f.eq_ignore_ascii_case(HOME_CSS) => unsupported(format!("SlabControl.IncludeCssFiles {f}")),
        _ => Ok(()),
    }
}

pub(super) fn add_css_files(cx: &mut Ctx, tree: &[Ctl]) {
    for c in tree {
        if c.attr("IncludeCssFiles").is_some_and(|f| f.eq_ignore_ascii_case(HOME_CSS))
            && c.attr("Roles").is_none_or(|r| r.is_empty() || cx.env.roles.is_in_any_role(r))
            && !cx.css_files.contains(&HOME_CSS)
        {
            cx.css_files.push(HOME_CSS);
        }
        add_css_files(cx, &c.kids);
    }
}
