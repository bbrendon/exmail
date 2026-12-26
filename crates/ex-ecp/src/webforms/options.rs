//! The slab layout of a content page and the controls of an options slab (plan slice 12): `SlabTable`/`SlabRow` with its `SlabFrame`
//! and `ButtonsPanel`, `Properties` (the property pane bound to a typed service, with the client bindings and the preloaded
//! `GetObject` answer) and `InlineEditor` (list view with an input bar). Ported from `Microsoft.Exchange.Management.ControlPanel`
//! (`SlabTable`, `SlabRow`, `SlabControl`, `SlabFrame`, `ButtonsPanel`, `Properties`, `PropertiesContentPanel`, `WebServiceMethod`,
//! `InvokeWebService`) and `.WebControls` (`InlineEditor`, `ListView`, `ListViewInputPanel`, `WebControlExtension.CreateWarningPanel`).
//! Trace: `analysis/112-ecp-options-trace.md` section 3. Anything the controls do beyond what the options pages use is refused.

use super::cmds::{self, Command};
use super::ecp::{Desc, create, js_json};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::{Ctx, render as render_ctl};
use super::slab;

const TAGS: [&str; 5] = ["ecp:slabtable", "ecp:slabrow", "ecp:slabcolumn", "ecp:properties", "ecp:inlineeditor"];

/// The attribute that names the script type of a `Properties` subclass (`AutomaticRepliesProperties`).
pub const SUBTYPE: &str = "\u{1}Type";

/// Marks the table `SlabHandler` builds (`IsSingleSlabPage`, one `SlabColumn`).
const HANDLER: &str = "\u{1}Handler";

/// Is `name` (lower case) one of the `Properties` meta attributes (`DataBoundProperty`, `SetRoles`...)?
pub fn is_meta(name: &str) -> bool {
    META.iter().any(|m| m.eq_ignore_ascii_case(name))
}

/// The marker the engine puts on a `ControlAssociationExtender` whose associated control is a plain HTML element
/// (`ExtenderControlBase` finds no server control of that id and writes the id as it is).
pub const LITERAL_ID: char = '\u{1}';

/// The slab classes of the options pages that need no code of their own beyond the controls (`AutomaticRepliesSlab`'s `Page_Load` only
/// changes texts for a user without the internal-message role, which is refused where it applies).
pub fn slab_class(inherits: &str) -> bool {
    matches!(inherits, "Microsoft.Exchange.Management.ControlPanel.AutomaticRepliesSlab")
}

fn a_help(column: &Ctl) -> String {
    column.kids.first().and_then(|u| u.attr("HelpId")).unwrap_or("").to_owned()
}

/// The `SlabTable` the slab handler builds around an options slab: one row, the slab as a `SlabControl` in it.
pub fn slab_table_of(attrs: Vec<(String, String)>, kids: Vec<Ctl>) -> Ctl {
    let mut a = attrs;
    a.push(("Inherits".to_owned(), "SlabControl".to_owned()));
    let user = Ctl { k: K::User, id: None, cid: "ResultPanePlaceHolder_ctl00_ctl02_ctl01".into(), attrs: a, kids, visible: true };
    let column = Ctl { k: K::Ext("ecp:slabcolumn".into()), id: None, cid: String::new(), attrs: Vec::new(), kids: vec![user], visible: true };
    let help = a_help(&column);
    Ctl { k: K::Ext("ecp:slabtable".into()), id: None, cid: "ResultPanePlaceHolder_ctl00".into(), attrs: vec![(HANDLER.to_owned(), "1".to_owned()), ("HelpId".to_owned(), help)], kids: vec![column], visible: true }
}

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag) || super::calendar_ui::TAGS.contains(&tag) || super::options_controls::TAGS.contains(&tag) || super::account::TAGS.contains(&tag) || super::mobile::TAGS.contains(&tag)
}

/// Naming containers: `InlineEditor : INamingContainer`; `Properties` is none, but its `Content` is instantiated in the
/// `PropertiesContentPanel` named `contentContainer` (the children are named below it).
pub fn is_container(tag: &str) -> bool {
    matches!(tag, "ecp:inlineeditor" | "ecp:properties" | "ecp:dockpanel") || super::options_controls::TAGS.contains(&tag)
}

/// What follows the client id of a container in the ids of its children (`prefix` is the enclosing naming container's).
pub fn child_prefix(tag: &str, cid: &str, prefix: &str) -> String {
    if tag == "ecp:properties" { format!("{prefix}contentContainer_") } else if tag == "ecp:dockpanel" { format!("{cid}_contentContainer_") } else { format!("{cid}_") }
}

/// Controls without an automatic `ctlNN` id: the rows and columns of the slab table are property elements.
pub fn no_auto_id(tag: &str) -> bool {
    !matches!(tag, "ecp:slabtable" | "ecp:inlineeditor")
}

/// Scripts the page needs before it renders (the references are written at the top of the form).
pub fn prepare(cx: &mut Ctx, tree: &[Ctl]) {
    fn any(c: &Ctl, tag: &str) -> bool {
        matches!(&c.k, K::Ext(t) if t == tag) || c.kids.iter().any(|k| any(k, tag))
    }
    // `Properties`: `ClientScriptResource` WizardProperties.js; `InlineEditor`: Rules.js
    for (tag, script) in [("ecp:properties", "wizardproperties.js"), ("ecp:inlineeditor", "rules.js"), ("ecp:recipientconditioneditor", "rules.js"), ("ecp:customattributeeditor", "rules.js")] {
        if tree.iter().any(|c| any(c, tag)) && !cx.extra_scripts.contains(&script) {
            cx.extra_scripts.push(script);
        }
    }
    super::slabtable::add_css_files(cx, tree);
    // `AutomaticRepliesProperties`: AutomaticReplies.js; `RichTextEditor`: richtexteditor.js and the editor style sheets (`CommonMaster.AddCssFiles`)
    fn subtype(c: &Ctl) -> bool {
        c.attr(SUBTYPE) == Some("AutomaticRepliesProperties") || c.kids.iter().any(subtype)
    }
    if tree.iter().any(subtype) {
        cx.extra_scripts.push("automaticreplies.js");
    }
    if tree.iter().any(|c| any(c, "ecp:richtexteditor")) {
        cx.extra_scripts.push("richtexteditor.js");
        cx.css_files.extend(["nbsprite1.mouse.css", "EditorStyles.mouse.css"]);
    }
    // `ReadingPaneProperties`: Messaging.js (a `ClientScriptResource` of the subclass)
    fn reading_pane(c: &Ctl) -> bool {
        c.attr(SUBTYPE) == Some("ReadingPaneProperties") || c.kids.iter().any(reading_pane)
    }
    if tree.iter().any(reading_pane) {
        cx.extra_scripts.push("messaging.js");
    }
    // A slab with a property page sheet: `ClientScriptResource` WizardProperties.js of `PropertyPageSheet`, and
    // `SlabControl.OnPreRender`'s `CombineScript(FVAResource)`
    fn sheet_slab(cx: &mut Ctx, c: &Ctl, in_slab: bool) {
        let in_slab = in_slab || matches!(&c.k, K::Ext(t) if t == "ecp:slabtable");
        if in_slab {
            if matches!(&c.k, K::Ext(t) if t == "ecp:propertypagesheet") && !cx.extra_scripts.contains(&"wizardproperties.js") {
                cx.extra_scripts.push("wizardproperties.js");
            }
            if let Some(r) = c.attr("FVAResource").filter(|r| !r.is_empty())
                && !cx.combine.iter().any(|x| x == r)
            {
                cx.combine.push(r.to_owned());
            }
        }
        for k in &c.kids {
            sheet_slab(cx, k, in_slab);
        }
    }
    for c in tree {
        sheet_slab(cx, c, false);
    }
    super::delivery_pages::prepare(cx, tree);
    super::perm::prepare(cx, tree);
    super::inboxrules_ui::prepare(cx, tree);
    super::calendar_ui::prepare(cx, tree);
    super::rules::prepare(cx, tree);
    // `SlabFrame.InitSaveButton` creates the `ButtonsPanel` of a slab whose `Properties` has a save method, even when it stays hidden
    fn save_slab(c: &Ctl) -> bool {
        (matches!(&c.k, K::Ext(t) if t == "slab:table") && c.kids.iter().any(|k| matches!(&k.k, K::Ext(t) if t == "ecp:properties") && k.attr("HasSaveMethod").is_none_or(|v| v.eq_ignore_ascii_case("true"))))
            || c.kids.iter().any(save_slab)
    }
    // ButtonsPanel: Util.RequireUpdateProgressPopUp (only a slab with a save method has one)
    fn saves(c: &Ctl) -> bool {
        (matches!(&c.k, K::Ext(t) if t == "ecp:properties" || t == "ecp:propertypagesheet") && !c.attr("HasSaveMethod").is_some_and(|v| v.eq_ignore_ascii_case("false"))) || c.kids.iter().any(saves)
    }
    if tree.iter().any(|c| (any(c, "ecp:slabtable") && saves(c)) || save_slab(c)) {
        cx.progress = true;
    }
    // `RegionalProperties`: Regional.js (`ClientScriptResource`)
    fn regional(c: &Ctl) -> bool {
        c.attr(SUBTYPE) == Some(super::regional_ui::SUBTYPE) || c.kids.iter().any(regional)
    }
    if tree.iter().any(regional) && !cx.extra_scripts.contains(&"regional.js") {
        cx.extra_scripts.push("regional.js");
    }
    // `ViewAccountProperties`: Users.js (the lab loads Rules.js in front of it, like `ScopePickerControl`'s page)
    fn account(c: &Ctl) -> bool {
        c.attr(SUBTYPE) == Some(super::account::SUBTYPE) || c.kids.iter().any(account)
    }
    if tree.iter().any(account) {
        for s in ["rules.js", "users.js"] {
            if !cx.extra_scripts.contains(&s) {
                cx.extra_scripts.push(s);
            }
        }
    }
}

/// The `Control` directive of a slab user control (`SlabControl`: `Title`, `HelpId`, `Roles`...) becomes the attributes of its tag, so the
/// slab table reads them like the properties the compiled control has.
/// The slab classes whose code behind `slabcode::on_load` ports (the `.slab` handler accepts the same ones).
pub(super) fn is_recipient_slab(class: &str) -> bool {
    matches!(
        class,
        "Microsoft.Exchange.Management.ControlPanel.WebControls.RecipientSlabControl"
            | "Microsoft.Exchange.Management.ControlPanel.WebControls.DistributionGroupsSlabControl"
            | "Microsoft.Exchange.Management.ControlPanel.AdminRoleGroupsSlab"
    )
}

pub fn slab_directive(b: &super::engine::Builder, doc: &super::engine::Doc) -> Res<Vec<(String, String)>> {
    let Some(inherits) = doc.directive_attr("Control", "Inherits") else { return Ok(Vec::new()) };
    // `RegionalSettingsSlab : SlabControl` only fills two lists (`regional_ui::fill`, done by its `Properties`)
    // the slab classes of the Calendar page only fill drop-down lists (`calendar_ui::on_load`); `CalendarNotificationSlab` is a `SlabControl` with a role gate
    // the slab classes the slab handler knows (`shell::render_page`): their code behind is applied by `slabcode::on_load`
    let known = is_recipient_slab(inherits) || super::mailflow::slab_class(inherits) || super::connectors::slab_class(inherits);
    if !known && !inherits.ends_with(".SlabControl") && inherits != "SlabControl" && !inherits.ends_with(".CalendarAppearanceSlab") && !inherits.ends_with(".CalendarReminderSlab") && !inherits.ends_with(".CalendarNotificationSlab") && !inherits.ends_with(".RegionalSettingsSlab") {
        return Ok(Vec::new());
    }
    let mut out = vec![("Inherits".to_owned(), "SlabControl".to_owned())];
    for (k, v) in doc.directive("Control").map(Vec::as_slice).unwrap_or(&[]) {
        if matches!(k.to_ascii_lowercase().as_str(), "language" | "inherits" | "autoeventwireup" | "codebehind") {
            continue;
        }
        if let Some(v) = b.resolve_value(v)? {
            out.push((k.clone(), v));
        }
    }
    Ok(out)
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:slabtable" => slab_table(cx, c),
        "ecp:properties" => properties(cx, c),
        "ecp:inlineeditor" => inline_editor(cx, c),
        t if super::calendar_ui::TAGS.contains(&t) => super::calendar_ui::render(cx, c, t),
        t if super::options_controls::TAGS.contains(&t) => super::options_controls::render(cx, c, t),
        t if super::account::TAGS.contains(&t) => super::account::render(cx, c, t),
        t if super::mobile::TAGS.contains(&t) => super::mobile::render(cx, c, t),
        // a column of slabs is not used by the options pages; the row is read by its table
        _ => unsupported(format!("{tag} outside of a slab table")),
    }
}

pub(super) fn flag(c: &Ctl, name: &str) -> bool {
    c.attr(name).is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

pub(super) fn blank(c: &Ctl) -> bool {
    matches!(&c.k, K::Text(t) if t.trim().is_empty())
}

fn is_hidden(c: &Ctl) -> bool {
    !c.visible || c.attr("Visible").is_some_and(|v| v.eq_ignore_ascii_case("false"))
}

/// `UniqueID` of a client id (`ctl00$` per master, naming containers joined by `$`).
pub(super) fn unique_id(cx: &Ctx, cid: &str) -> String {
    format!("{}{}", cx.name_prefix, cid.replace('_', "$"))
}

// ---- SlabTable ------------------------------------------------------------------------------------------------------

/// A slab of the table after `SlabRow.Refactor`.
struct Slab {
    control: Ctl,
}

/// `SlabTable.OnInit` (`DispatchComponents`, `Refactor`, `PopulateChildControls`) and `Render`. One slab with a `Properties` control
/// and its own save button (`ShowButtonPanelIfNeeded`, the `saveSlabFrames.Count == 1` branch) is ported; other layouts are refused.
fn slab_table(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    for (k, _) in &c.attrs {
        if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "helpid") && k != HANDLER {
            return unsupported(format!("SlabTable attribute {k}"));
        }
    }
    // a table with `SlabRow`s or one list slab (`slabtable::render_rows`, which also follows `showhelp`)
    if c.attr(HANDLER).is_none() && super::slabtable::wants_rows(cx, c) {
        return super::slabtable::render_rows(cx, c);
    }
    // a table of one column with one slab is the single slab page, like the slab handler's (lab: `Customize/Regional.aspx`)
    let lone = {
        let cols: Vec<&Ctl> = c.kids.iter().filter(|k| !blank(k)).collect();
        cols.len() == 1 && matches!(&cols[0].k, K::Ext(t) if t == "ecp:slabcolumn") && cols[0].kids.iter().filter(|k| !blank(k)).count() == 1
    };
    let handler = c.attr(HANDLER).is_some() || lone;
    // columns of slabs (a content page with several slabs, slice 11c)
    // A table whose slabs have a save button to show (the Messaging page, `options_multi`) differs from the read-only ones of `slabtable`.
    if !handler && c.kids.iter().any(|k| matches!(&k.k, K::Ext(t) if t == "ecp:slabcolumn")) {
        let mut saves = false;
        for slab in c.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if t == "ecp:slabcolumn")).flat_map(|col| col.kids.iter()) {
            if slab.k != K::User || slab.attr("Roles").is_some_and(|r| !r.is_empty() && !cx.env.roles.is_in_any_role(r)) {
                continue;
            }
            if let Some(p) = slab.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "ecp:properties"))
                && p.attr("HasSaveMethod").is_none_or(|v| v.eq_ignore_ascii_case("true"))
                && !read_only(cx, p)?
            {
                saves = true;
            }
        }
        if !saves {
            return super::slabtable::render(cx, c);
        }
    }
    let table_cid = c.cid.clone();
    let frame_cid = format!("{table_cid}_ctl02");
    let slab_cid = format!("{frame_cid}_ctl01");
    let mut slabs: Vec<Slab> = Vec::new();
    let mut cell_width: Option<String> = None;
    let mut columns = Vec::new();
    for row in &c.kids {
        match &row.k {
            _ if blank(row) => {}
            K::Ext(t) if t == "ecp:slabrow" || (t == "ecp:slabcolumn" && handler) => {
                for (k, v) in &row.attrs {
                    // a lone column's width (`SlabColumn Width="100%"`, `PopulateSlabColumns`: the cell's `width`)
                    if k.eq_ignore_ascii_case("width") && lone && v.trim().ends_with('%') {
                        cell_width = Some(v.trim().to_owned());
                    } else if !k.eq_ignore_ascii_case("runat") {
                        return unsupported(format!("SlabRow attribute {k}"));
                    }
                }
                for item in &row.kids {
                    if blank(item) {
                        continue;
                    }
                    if item.k != K::User || item.attr("Inherits") != Some("SlabControl") {
                        return unsupported("SlabRow content that is not a SlabControl");
                    }
                    // SlabRow.Refactor: `SlabControl.AccessibleToUser` (`LoginUtil.IsInRoles(user, Roles.Split(','))`)
                    if item.attr("Roles").is_some_and(|r| !r.is_empty() && !cx.env.roles.is_in_any_role(r)) {
                        continue;
                    }
                    // the slab is a naming container below its frame (`ctl01`)
                    let mut control = item.clone();
                    let old = format!("{}_", control.cid);
                    // a slab with an id of its own keeps it below the frame (lab: `ConnectorMgmt/ReceiveConnectors.aspx`, `ctl02_ReceiveConnectorsList`)
                    let own_cid = item.id.as_ref().map_or_else(|| slab_cid.clone(), |id| format!("{frame_cid}_{id}"));
                    for k in &mut control.kids {
                        super::engine::reprefix(k, &old, &format!("{own_cid}_"));
                    }
                    control.cid = own_cid;
                    slabs.push(Slab { control });
                }
            }
            // several columns of slabs: `options_multi`
            K::Ext(t) if t == "ecp:slabcolumn" => columns.push(super::options_multi::column(cx, row)?),
            _ => return unsupported("SlabTable content"),
        }
    }
    if !columns.is_empty() {
        if !slabs.is_empty() {
            return unsupported("SlabRow and SlabColumn in one table");
        }
        return super::options_multi::slab_table(cx, c, columns);
    }
    if slabs.len() != 1 {
        return unsupported(format!("{} accessible slabs in the table (one is ported)", slabs.len()));
    }
    let s = &slabs[0];
    let sc = &s.control;
    for (k, _) in &sc.attrs {
        if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "inherits" | "title" | "helpid" | "caption" | "roles" | "alwaysdocksavebutton" | "isprimaryslab" | "featureset" | "hideslabborder" | "recipientfiltereditorfeatureset" | "showsearchbar" | "fvaresource" | "usepropertypagestyle" | "showclosebutton") {
            return unsupported(format!("SlabControl attribute {k}"));
        }
    }
    if sc.attr("FeatureSet").is_some_and(|f| !f.eq_ignore_ascii_case("Options")) {
        return unsupported("SlabControl.FeatureSet other than Options");
    }
    let hide_border = flag(sc, "HideSlabBorder");
    let help_id = sc.attr("HelpId").unwrap_or("");
    let title = sc.attr("Title").unwrap_or("");
    let caption = if sc.attr("Caption").is_some_and(|v| !v.trim().is_empty()) { sc.attr("Caption").unwrap_or("") } else { title };
    // SlabControl.PropertiesControl: the first `IBaseFormContentControl` among the slab's own controls
    // A slab without one (a list view slab: `AddButtonPanel` finds no save method) has no buttons panel either. The other
    // `IBaseFormContentControl` ported is a `PropertyPageSheet` with a `Content` template (`ChangePassword.ascx`).
    if sc.kids.iter().any(|k| super::render::contains_tag(k, &["ecp:sdopropertysheet", "ecp:wizardformsheet"])) {
        return unsupported("a slab with a property page sheet");
    }
    let sheet = sc.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "ecp:propertypagesheet"));
    if let Some(sheet) = sheet
        && sheet.kids.iter().any(|k| matches!(&k.k, K::Ext(t) if t == "sections"))
    {
        return unsupported("a slab with a property page sheet with sections");
    }
    let fva = sc.attr("FVAResource").unwrap_or("").to_owned();
    if !fva.is_empty() && sheet.is_none() {
        return unsupported("SlabControl.FVAResource without a property page sheet");
    }
    let props = sc.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "ecp:properties"));
    // `Properties.ReadOnly`: no save button, no `onkeydown` of the table
    let ro = match props {
        Some(p) => read_only(cx, p)?,
        // `PropertyPageSheet`: `IBaseFormContentControl.ReadOnly` is false
        None => sheet.is_none(),
    };
    let btn_id = format!("{frame_cid}_ButtonsPanel");
    let commit_id = format!("{btn_id}_btnCommit");

    // `AddButtonPanel`: only a slab whose `Properties` has a save method (`HasSaveMethod`) gets the buttons panel
    let has_save = props.or(sheet).is_some_and(|p| !p.attr("HasSaveMethod").is_some_and(|v| v.eq_ignore_ascii_case("false")));
    let close = flag(sc, "ShowCloseButton");
    if close && has_save {
        return unsupported("SlabControl.ShowCloseButton on a slab with a save method");
    }
    cx.w.add_attr("id", &table_cid);
    cx.w.add_attr("class", "baseFrm");
    // SlabTable.AddButtonPanel (a slab with a save method) and Render (`saveButtonClientID`)
    if has_save {
        cx.w.add_attr("data-type", "MultiPropertyPageViewModel");
    }
    if has_save && !ro {
        cx.w.add_attr("onkeydown", &format!("javascript:return EcpSlabTable_FireSaveButton(event, '{commit_id}')"));
    }
    cx.w.render_begin_tag("div");
    // `ShowButtonPanelIfNeeded`: the content pane gets `btmSpc` under the table's own buttons
    cx.w.add_attr("class", if close { "slbTblCtnPnl btmSpc" } else { "slbTblCtnPnl" });
    cx.w.add_attr("dock", "fill");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("class", "slbTbl");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("role", "presentation");
    cx.w.render_begin_tag("table");
    // SlabTable.PopulateSlabRows: a row, a cell and the frame
    // `PopulateSlabColumns`: the row is marked `srow="f"`, the cell of a column without a width is top aligned
    if handler {
        cx.w.add_attr("srow", "f");
    }
    cx.w.render_begin_tag("tr");
    if handler {
        cx.w.add_attr("valign", "top");
        if let Some(w) = &cell_width {
            cx.w.add_width(w);
        }
    }
    cx.w.render_begin_tag("td");
    // SlabFrame: the first frame of the table also has `slbTp`
    let label_id = format!("{frame_cid}_CaptionPanel_lblText_textContainer");
    let prpg = if flag(sc, "UsePropertyPageStyle") { " slbPrpg" } else { "" };
    let border = if hide_border { " noBorderAlways" } else { "" };
    cx.w.add_attr("class", &format!("slbFrm{border} slbLf{prpg} slbTp"));
    // `AddCaptionPanelOrHelpControl`: the single slab page of the slab handler fills the page
    if c.attr(HANDLER).is_some() {
        cx.w.add_attr("fill", "100");
    }
    cx.w.add_attr("testid", help_id);
    cx.w.add_attr("tabindex", "0");
    cx.w.add_attr("role", "region");
    cx.w.add_attr("aria-labelledby", &label_id);
    // ShowButtonPanelIfNeeded: the lone save slab with `AlwaysDockSaveButton`
    if flag(sc, "AlwaysDockSaveButton") && !handler {
        cx.w.add_attr("fill", "100");
    }
    cx.w.add_style("visibility", "hidden");
    cx.w.render_begin_tag("div");
    // SlabTable.AddCaptionPanelOrHelpControl: the only slab shows or publishes its help (`EcpContentPage.OnPreInit`: `showhelp`)
    let help = if slab::show_help(cx) { slab::Help::Shown(help_id) } else { slab::Help::Hidden(help_id) };
    let hidden = slab::hide_caption(cx, sc);
    slab::caption_panel_full(cx, &frame_cid, Some(caption), Some(help), hidden)?;
    let content_pane = format!("{frame_cid}_ctl00");
    if !fva.is_empty() {
        cx.w.add_attr("id", &content_pane);
    }
    cx.w.add_attr("class", &format!("{}{}", if hide_border { "cttPane noBorderAlways" } else { "cttPane" }, if fva.is_empty() { "" } else { " reservedSpaceForFVA" }));
    cx.w.render_begin_tag("div");
    if let Some(sheet) = sheet {
        super::dialog::own_sheet_attrs(cx, sheet)?;
    }
    for k in &sc.kids {
        render_ctl(cx, k)?;
    }
    if !fva.is_empty() {
        // The extender is the slab's last control, on the content pane
        let mut d = Desc::default();
        d.str("Canvas", &content_pane);
        d.str("HelpLinkPrefix", &slab::help_href(cx, "{0}"));
        d.str("IndentCssClass", "baseFrmFvaIndent");
        d.str("LocStringsResource", &fva);
        d.str("id", &format!("{}_ctl00", sc.cid));
        create(cx, "FVASettings", &d, Some(&content_pane));
    }
    cx.w.render_end_tag();
    if has_save && !ro {
        // ButtonsPanel in the `Save` state (SlabFrame.InitSaveButton, SetFocusCssOnSaveButton)
        let save = cx.env.string("Strings", "CommitButtonText")?;
        cx.w.add_attr("id", &btn_id);
        cx.w.add_attr("class", "btnPane");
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
    }
    if has_save && !ro && sheet.is_none() {
        // ButtonsPanel.OnPreRender: the `InvokeWebService` extender of the commit button (a sheet saves through its view model)
        let commit_id = format!("{btn_id}_btnCommit");
        let prefix = props.map_or(String::new(), |p| p.cid.strip_suffix(p.id.as_deref().unwrap_or("\u{0}")).unwrap_or("").to_owned());
        let mut d = Desc::default();
        d.bool("EnableConfirmation", true);
        d.bool("EnableProgressPopup", true);
        d.bool("IsSaveMethod", true);
        d.str("WebServiceMethodIDs", &format!("{prefix}Save"));
        d.str("id", &format!("{btn_id}_webServiceBehaviorForCommit"));
        create(cx, "InvokeWebService", &d, Some(&commit_id));
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    if close {
        close_panel(cx, &table_cid)?;
    }
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.bool("DockEnabled", true);
    create(cx, "SlabTable", &d, Some(&table_cid));
    Ok(())
}

/// The table's `ButtonsPanel` in the `ReadOnly` state with `CloseWindowOnCancel`.
fn close_panel(cx: &mut Ctx, table_cid: &str) -> Res<()> {
    let close = cx.env.string("ClientStrings", "Close")?;
    let id = format!("{table_cid}_ButtonsPanel");
    cx.progress = true; // ButtonsPanel: Util.RequireUpdateProgressPopUp
    cx.w.add_attr("id", &id);
    cx.w.add_attr("class", "btnPane glbClsPnl");
    cx.w.add_attr("dock", "bottom");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &format!("{id}_btnCancel"));
    cx.w.add_attr("data-control", "Button");
    cx.w.add_attr("data-Command", "{CancelCommand, Mode=OneWay}");
    cx.w.add_attr("onclick", "window.close();");
    cx.w.render_begin_tag("button");
    cx.w.write(&encode_text(&close));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}

// ---- Properties -----------------------------------------------------------------------------------------------------

/// `Properties.RemoveMetaAttributes`.
const META: [&str; 8] = ["DataBoundProperty", "BoundControlProperty", "ClientPropertyName", "SetRoles", "NoRoleState", "EncodeHtml", "MandatoryParam", "SortedDirection"];

pub(super) fn remove_meta(c: &mut Ctl) {
    c.attrs.retain(|(k, _)| !META.iter().any(|m| m.eq_ignore_ascii_case(k)));
    for k in &mut c.kids {
        remove_meta(k);
    }
}

pub(super) fn ids_of(c: &Ctl, out: &mut Vec<String>) {
    if let Some(id) = &c.id {
        out.push(id.to_ascii_lowercase());
    }
    for k in &c.kids {
        ids_of(k, out);
    }
}

/// `Properties.ReadOnly` (`allControlsDisabled`) of a pane before it renders: no control bound to a property that the user may set.
pub(super) fn read_only(cx: &Ctx, props: &Ctl) -> Res<bool> {
    let Some(content) = props.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "content")) else { return Ok(false) };
    let mut tree = content.clone();
    apply_roles(cx, &mut tree)?;
    Ok(bindings(&tree, &[])?.1)
}

/// `Properties.ApplyRolesFilterRecursive` (no versionable object: the typed services' objects are not `IVersionable`).
/// A control the user may not set is hidden (`NoRoleState=Hide`) or made RBAC-disabled (`Util.MakeControlRbacDisabled`: `Enabled=false`,
/// `rbacDisabled`). The label `<id>_label` follows its control.
pub(super) fn apply_roles(cx: &Ctx, c: &mut Ctl) -> Res<()> {
    // the templates of the role groups the user is not in are never instantiated (`LoginView`)
    super::account::prune_login_views(cx, c);
    let (mut hidden, mut disabled) = (Vec::new(), Vec::new());
    apply_roles_in(cx, c, &mut hidden, &mut disabled)?;
    mark_labels(c, &hidden, &disabled);
    Ok(())
}

fn apply_roles_in(cx: &Ctx, c: &mut Ctl, hidden: &mut Vec<String>, disabled: &mut Vec<String>) -> Res<()> {
    if let Some(roles) = c.attr("SetRoles").map(str::to_owned)
        && !roles.is_empty()
        && !cx.env.roles.is_in_any_role(&roles)
    {
        if c.attr("NoRoleState").is_some_and(|v| v == "Hide") {
            c.visible = false;
            hidden.push(c.cid.clone());
        } else if c.attr("NoRoleState").is_some() {
            return unsupported("NoRoleState other than Hide");
        } else {
            match &c.k {
                K::Ext(t) if t == "ecp:ecpcollectioneditor" || t == "ecp:emailaddresscollectioneditor" || t == "ecp:inlineeditor" => set_attr(c, "ReadOnly", "true"),
                K::TextBox => read_only_text_box(c),
                K::Ext(t) if t == "ecp:textarea" || t == "ecp:watermarkedtextarea" => read_only_text_box(c),
                // the other `WebControl`s
                K::Label | K::CheckBox => set_attr(c, "Enabled", "false"),
                K::Ext(t) if t == "ecp:ecpsingleselect" || t == "asp:radiobuttonlist" => set_attr(c, "Enabled", "false"),
                _ => return unsupported("control disabled by SetRoles (Util.MakeControlRbacDisabled is not ported for this control)"),
            }
            set_attr(c, "rbacDisabled", "true");
            if c.attr("helpId").is_some_and(|v| !v.is_empty()) {
                set_attr(c, "helpId", "");
            }
            c.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("MandatoryParam"));
            disabled.push(c.cid.clone());
        }
    }
    for k in &mut c.kids {
        apply_roles_in(cx, k, hidden, disabled)?;
    }
    Ok(())
}

/// `Util.MakeControlRbacDisabled` of a `TextBox`: `ReadOnly`, and the class that says so.
fn read_only_text_box(c: &mut Ctl) {
    set_attr(c, "ReadOnly", "true");
    let class = format!("{} ReadOnly", c.attr("CssClass").unwrap_or(""));
    set_attr(c, "CssClass", &class);
}

fn set_attr(c: &mut Ctl, name: &str, value: &str) {
    match c.attrs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
        Some((_, v)) => *v = value.to_owned(),
        None => c.attrs.push((name.to_owned(), value.to_owned())),
    }
}

/// `Properties.FindAssociatedLabel`: the label `<id>_label` of the container is hidden or disabled with its control.
fn mark_labels(c: &mut Ctl, hidden: &[String], disabled: &[String]) {
    if matches!(&c.k, K::Label) {
        let owner = |l: &[String]| l.iter().any(|h| format!("{h}_label") == c.cid);
        if owner(hidden) {
            c.visible = false;
        } else if owner(disabled) {
            set_attr(c, "Enabled", "false");
            set_attr(c, "rbacDisabled", "true");
        }
    }
    for k in &mut c.kids {
        mark_labels(k, hidden, disabled);
    }
}

/// `ControlAssociationExtender` descriptors need to know whether the associated control is a server control of the container
/// (`ExtenderControlBase.AddElementProperty` resolves it with `FindControl`) and whether the target is a `RadioButtonList`
/// (`GetScriptDescriptors`); the extender's tag gets both facts.
pub(super) fn mark_associations(c: &mut Ctl, ids: &[String], radios: &[String]) {
    if matches!(&c.k, K::Ext(t) if t == "ecp:controlassociationextender") {
        if let Some(a) = c.attr("AssociatedControlId").map(str::to_owned)
            && !ids.contains(&a.to_ascii_lowercase())
        {
            for (k, v) in &mut c.attrs {
                if k.eq_ignore_ascii_case("AssociatedControlId") {
                    *v = format!("{LITERAL_ID}{a}");
                }
            }
        }
        if c.attr("TargetControlID").is_some_and(|t| radios.contains(&t.to_ascii_lowercase())) {
            c.attrs.push(("IsRadioBtnList".to_owned(), "true".to_owned()));
        }
    }
    for k in &mut c.kids {
        mark_associations(k, ids, radios);
    }
}

/// A bound control of the pane, in tree order (`Properties.GetVisibleClientBoundControls`).
fn bound<'a>(c: &'a Ctl, out: &mut Vec<&'a Ctl>) {
    if is_hidden(c) {
        return;
    }
    if c.attr("DataBoundProperty").is_some_and(|v| !v.is_empty()) {
        out.push(c);
    }
    for k in &c.kids {
        bound(k, out);
    }
}

fn radio_items(c: &Ctl) -> Vec<String> {
    c.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if t == "asp:listitem")).map(|k| k.attr("Value").map_or_else(|| super::engine::text_of(k), str::to_owned)).collect()
}

/// `Properties.CreateClientBindings`: the `DataContractBinding` of the pane. `None` binding means a control type that is not ported.
fn bindings(c: &Ctl, targets: &[String]) -> Res<(String, bool)> {
    let mut list = Vec::new();
    bound(c, &mut list);
    let mut parts: Vec<(String, String)> = Vec::new();
    let mut all_disabled = true;
    for b in list {
        let prop = b.attr("DataBoundProperty").unwrap_or("").to_owned();
        let mandatory_attr = b.attr("MandatoryParam");
        if mandatory_attr.is_some_and(|m| m != "true" && m != "false") {
            return unsupported("MandatoryParam attribute value can either be 'true' or 'false'");
        }
        // `DeliveryReportSummary` is bound on the property it names
        if b.attr("ClientPropertyName").is_some() && !matches!(&b.k, K::Ext(t) if t == "ecp:deliveryreportsummary") {
            return unsupported("ClientPropertyName binding");
        }
        let mandatory = mandatory_attr == Some("true");
        let cid = &b.cid;
        let (inner, force_mandatory) = match &b.k {
            // IScriptControl (`EcpRadioButtonList`, `InlineEditor`): ComponentBinding on `value`
            K::Ext(t) if t == "asp:radiobuttonlist" => {
                let items = radio_items(b);
                let two_bool = items.len() == 2 && ((items[0] == "true" && items[1] == "false") || (items[0] == "false" && items[1] == "true"));
                let associated = two_bool && b.id.as_ref().is_some_and(|id| targets.contains(&id.to_ascii_lowercase()));
                (format!("new ComponentBinding('{cid}','value')"), associated)
            }
            K::Ext(t) if t == "ecp:inlineeditor" => {
                if flag(b, "ReadOnly") {
                    return unsupported("a read-only InlineEditor in a pane");
                }
                (format!("new ComponentBinding('{cid}','value')"), false)
            }
            K::Ext(t) if t == "ecp:ellipsislabel" || t == "ecp:webservicelistsource" => {
                if parts.iter().any(|(p, _)| *p == prop) {
                    return unsupported(format!("two controls bound to {prop}"));
                }
                parts.push((prop, format!("new NeverDirtyBinding(new ComponentBinding('{cid}','value'))")));
                continue;
            }
            K::Ext(t) if t == "ecp:deliveryreportsummary" => (format!("new ComponentBinding('{cid}','RecipientCounts')"), false),
            // the script controls with a `Value` (`ControlValueProperty`): `ComponentBinding`
            K::Ext(t) if super::options_controls::TAGS.contains(&t.as_str()) => (format!("new ComponentBinding('{cid}','value')"), false),
            // `DaysOfWeekSelector` has a `ControlValueProperty("Value")`: `ComponentBinding`
            K::Ext(t) if t == "ecp:daysofweekselector" => (format!("new ComponentBinding('{cid}','value')"), false),
            // `EcpSingleSelect` is a script control with a `value`: `ComponentBinding`; a disabled one (`Util.MakeControlRbacDisabled`) is read only
            K::Ext(t) if t == "ecp:ecpsingleselect" => {
                if b.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
                    parts.push((prop, format!("new NeverDirtyBinding(new ComponentBinding('{cid}','value'))")));
                    continue;
                }
                (format!("new ComponentBinding('{cid}','value')"), false)
            }
            // DropDownList: `ComboBoxBinding` on `value`; with `SortedDirection` a `SortedComboBoxBinding` (lab: `Ascending` is `true`)
            K::Ext(t) if t == "asp:dropdownlist" || t == "ecp:enumdropdownlist" => match b.attr("SortedDirection") {
                None => (format!("new ComboBoxBinding('{cid}','value')"), false),
                Some(d) if d.eq_ignore_ascii_case("ascending") => (format!("new SortedComboBoxBinding('{cid}','value',true)"), false),
                Some(d) if d.eq_ignore_ascii_case("descending") => (format!("new SortedComboBoxBinding('{cid}','value',false)"), false),
                Some(_) => return unsupported("SortedDirection binding"),
            },
            // CheckBox: `ClientControlBinding` on `checked`
            K::CheckBox => (format!("new ClientControlBinding('{cid}','checked')"), false),
            // `DownloadedImage`: `ImageUrlBinding(control, readOnly)`; the image is enabled, so never wrapped
            K::Ext(t) if t == "ecp:downloadedimage" => (format!("new ImageUrlBinding('{cid}', {})", flag(b, "ReadOnly")), false),
            // `StatisticsBar` is a script control: `ComponentBinding` on `value`
            K::Ext(t) if t == "ecp:statisticsbar" => (format!("new ComponentBinding('{cid}','value')"), false),
            // a read-only text box: `ValueBinding`, never dirty
            K::TextBox if flag(b, "ReadOnly") => (format!("new NeverDirtyBinding(new ValueBinding('{cid}'))"), false),
            K::TextBox => (format!("new ValueBinding('{cid}')"), false),
            // Label: `LabelBinding` / `NonEncodedLabelBinding` (EncodeHtml=false); a label does not make the pane settable
            K::Label => {
                let inner = match b.attr("EncodeHtml") {
                    None | Some("true") => format!("new LabelBinding('{cid}')"),
                    Some("false") => format!("new NonEncodedLabelBinding('{cid}')"),
                    Some(_) => return unsupported("EncodeHtml attribute value can either be 'true' or 'false'"),
                };
                if parts.iter().any(|(p, _)| *p == prop) {
                    return unsupported(format!("two controls bound to {prop}"));
                }
                parts.push((prop, inner));
                continue;
            }
            // `WaterMarkedTextArea` is an `IScriptControl`
            K::Ext(t) if t == "ecp:watermarkedtextarea" => (format!("new ComponentBinding('{cid}','value')"), false),
            // `PickerContent` in a `Properties` (`Pickers/OptionalRPTsPicker.aspx`)
            K::Ext(t) if t == "ecp:pickercontent" => (format!("new ComponentBinding('{cid}','value')"), false),
            _ => return unsupported("binding of this control type is not ported"),
        };
        // `Properties.IsReadOnly` / `CreateClientBindings`: a read-only control is a `NeverDirtyBinding` and does not make the pane settable
        let read_only = is_read_only(b);
        if !read_only {
            all_disabled = false;
        }
        let text = if mandatory || force_mandatory {
            format!("new MandatoryBinding({inner})")
        } else if read_only && !inner.starts_with("new NeverDirtyBinding(") {
            format!("new NeverDirtyBinding({inner})")
        } else {
            inner
        };
        if parts.iter().any(|(p, _)| *p == prop) {
            return unsupported(format!("two controls bound to {prop}"));
        }
        parts.push((prop, text));
    }
    let body = parts.iter().map(|(p, t)| format!("{}:{t}", js_json(p))).collect::<Vec<_>>().join(",");
    Ok((format!("new DataContractBinding(Object,{{{body}}})"), all_disabled))
}

/// `Properties.IsReadOnly`: a text box or a collection editor by `ReadOnly`, any other control by `Enabled`.
pub(super) fn is_read_only(c: &Ctl) -> bool {
    match &c.k {
        K::TextBox => flag(c, "ReadOnly"),
        K::Ext(t) if matches!(t.as_str(), "ecp:textarea" | "ecp:watermarkedtextarea" | "ecp:ecpcollectioneditor" | "ecp:emailaddresscollectioneditor") => flag(c, "ReadOnly"),
        _ => c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")),
    }
}

/// `WebServiceMethod.BuildScriptDescriptor` of the `Save` and `Refresh` methods.
pub(super) fn service_method(cx: &mut Ctx, id: &str, method: &str, names: i32, url: &str) {
    let mut d = Desc::default();
    d.bool("AlwaysInvokeSave", false);
    d.str("ExceptionHandlerIDs", "");
    d.str("MethodName", method);
    d.raw("ParameterNames", names.to_string());
    d.raw("Parameters", "[]");
    d.str("ServiceUrl", url);
    d.str("id", id);
    create(cx, "WebServiceMethod", &d, None);
}

/// `WebControlExtension.CreateWarningPanel`
pub(super) fn warning_panel(cx: &mut Ctx, id: &str) {
    let warning = id.to_owned();
    cx.w.add_attr("id", &warning);
    cx.w.add_attr("class", "PropertyPaneWarningPanel");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.render_end_tag();
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{warning}_WarningMessage"));
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
}

/// The client bindings of a property pane's content, which is made ready to render (`Properties.OnPreRenderComplete`).
pub(super) fn prepare_content(cx: &Ctx, tree: &mut Ctl) -> Res<String> {
    apply_roles(cx, tree)?;
    let mut ids = Vec::new();
    ids_of(tree, &mut ids);
    let (bindings_js, _) = bindings(tree, &[])?;
    mark_associations(tree, &ids, &[]);
    remove_meta(tree);
    Ok(bindings_js)
}

/// `Properties` with a `Content` template and a typed service (`UseSetObject`): the pane, its warning panel, the content container,
/// the `Save`/`Refresh` methods and the `PropertyPage` descriptor with the preloaded `GetObject` answer.
fn properties(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    if super::perm::wants(c) {
        return super::perm::properties(cx, c);
    }
    if c.attr(SUBTYPE) == Some(super::delivery_pages::REPORT) {
        return super::delivery_pages::report_properties(cx, c);
    }
    if c.attr(SUBTYPE) == Some(super::delivery::DETAIL) {
        return super::delivery::detail_properties(cx, c);
    }
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" | "serviceurl" => {}
            "onrefreshsucceed" if !v.is_empty() => {}
            _ if k == SUBTYPE => {}
            // UrlRequiresId=false: the object is the executing user's (`id` of the query is the object identity: not ported)
            "urlrequiresid" if v.eq_ignore_ascii_case("false") => {}
            // `ObjectIdentity == null` with `UrlRequiresId`: `BadQueryParameterException("id")`
            "urlrequiresid" if v.eq_ignore_ascii_case("true") => return unsupported("Properties needs an id in the query"),
            // CaptionTextField="": no caption binding
            "captiontextfield" if v.is_empty() => {}
            // a property of the answer that is the caption (`function($_){ return $_.<name>; }`)
            "captiontextfield" if script_name(v) && !v.contains('.') => {}
            "hassavemethod" if v.eq_ignore_ascii_case("false") => {}
            "onrefreshsucceed" if script_name(v) => {}
            other => return unsupported(format!("Properties attribute {other}")),
        }
    }
    let no_save = c.attr("HasSaveMethod").is_some_and(|v| v.eq_ignore_ascii_case("false"));
    if c.attr("UrlRequiresId").is_none() || c.attr("CaptionTextField").is_none() {
        return unsupported("Properties needs an id in the query or a caption field");
    }
    if cx.env.query_value("id").is_some_and(|v| !v.is_empty()) {
        return unsupported("Properties with an object identity");
    }
    let Some(service) = c.attr("ServiceUrl").filter(|s| !s.is_empty()) else { return unsupported("Properties without a ServiceUrl") };
    let service = slab::service_url(service);
    let mut content = None;
    for k in &c.kids {
        match &k.k {
            _ if blank(k) => {}
            K::Ext(t) if t == "content" => content = Some(k),
            _ => return unsupported("Properties child other than Content"),
        }
    }
    let Some(content) = content else { return unsupported("Properties without Content") };
    let prefix = c.cid.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("").to_owned();

    // PreRenderComplete: the roles filter, the client bindings
    let mut tree = content.clone();
    super::account::prune_login_views(cx, &mut tree);
    let view_account = c.attr(SUBTYPE) == Some(super::account::SUBTYPE);
    if view_account {
        // `ViewAccountProperties.OnPreRender`: `Identity.FromExecutingUserId()` is appended to the launchers' urls
        let Some(user) = (cx.env.preload)("ExecutingUserId", "", "", "") else { return unsupported("the executing user's identity is not available") };
        super::account::prepare_launchers(&mut tree, &c.cid, c.id.as_deref().unwrap_or(""), &user)?;
    }
    // `RegionalSettingsSlab.Page_Load`: the language and time zone lists
    let regional = c.attr(SUBTYPE) == Some(super::regional_ui::SUBTYPE);
    let regional_sets = if regional {
        let Some(data) = (cx.env.preload)("RegionalData", "", "", "") else { return unsupported("the regional lists are not available") };
        let data = super::regional_ui::decode(&data);
        super::regional_ui::fill(&mut tree, &data);
        Some((data.date_sets, data.time_sets))
    } else {
        None
    };
    apply_roles(cx, &mut tree)?;
    let mut ids = Vec::new();
    ids_of(&tree, &mut ids);
    let mut targets = Vec::new();
    fn extender_targets(c: &Ctl, out: &mut Vec<String>) {
        if matches!(&c.k, K::Ext(t) if t == "ecp:controlassociationextender")
            && let Some(t) = c.attr("TargetControlID")
        {
            out.push(t.to_ascii_lowercase());
        }
        for k in &c.kids {
            extender_targets(k, out);
        }
    }
    extender_targets(&tree, &mut targets);
    let (bindings_js, all_disabled) = bindings(&tree, &targets)?;
    // `Properties.ReadOnly` (`allControlsDisabled`): the descriptor has no `SaveWebServiceMethod`, the slab no save button
    let radios: Vec<String> = {
        fn radios_of(c: &Ctl, out: &mut Vec<String>) {
            if matches!(&c.k, K::Ext(t) if t == "asp:radiobuttonlist")
                && let Some(id) = &c.id
            {
                out.push(id.to_ascii_lowercase());
            }
            for k in &c.kids {
                radios_of(k, out);
            }
        }
        let mut v = Vec::new();
        radios_of(&tree, &mut v);
        v
    };
    mark_associations(&mut tree, &ids, &radios);
    // OnPreRender: `ServiceUrl.GetObject(ObjectIdentity)` (UseSetObject)
    let Some(json) = (cx.env.preload)("GetObjectService", &service, "", "") else {
        return unsupported("the typed service did not answer GetObject");
    };
    // Render: `RemoveMetaAttributes`
    remove_meta(&mut tree);

    let pane = c.cid.clone();
    let warning = format!("{prefix}warningPanel");
    let container = format!("{prefix}contentContainer");
    cx.w.add_attr("id", &pane);
    cx.w.add_attr("class", "propPane");
    cx.w.render_begin_tag("div");
    // WebControlExtension.CreateWarningPanel
    warning_panel(cx, &warning);
    // PropertiesContentPanel
    cx.w.add_attr("id", &container);
    cx.w.render_begin_tag("div");
    for k in &tree.kids {
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();
    // CreateChildControls: the save method, then the refresh method (`WebServiceParameterNames.SetObject` = 4, `GetObject` = 5)
    if !no_save {
        service_method(cx, &format!("{prefix}Save"), "SetObject", 4, &service);
    }
    service_method(cx, &format!("{prefix}Refresh"), "GetObject", 5, &service);
    // `CalendarAppearanceProperties` / `CalendarWorkflowProperties`: one more method, `UpdateObject` with the identity (`ParameterNames` 1)
    let extra = c.attr(SUBTYPE).and_then(super::calendar_ui::extra_method);
    if let Some(m) = extra {
        service_method(cx, &format!("{prefix}{m}"), "UpdateObject", 1, &service);
    }
    cx.w.render_end_tag();

    // Properties.GetScriptDescriptor
    let mut d = Desc::default();
    d.raw("Bindings", bindings_js);
    d.str("ContentContainerID", &container);
    d.str("JsonResults", &json);
    // `NameProperty != "Name"`: null
    d.raw("NameProperty", "null");
    d.bool("RequireDataAtInitialize", true);
    d.bool("UseSetObject", true);
    d.str("WarningPanelID", &warning);
    // `Properties.GetScriptDescriptor`: `Form` when the page is a `BaseForm`
    if super::perm::in_frame() {
        d.component("Form", "aspnetForm");
    }
    d.component("RefreshWebServiceMethod", &format!("{prefix}Refresh"));
    if !no_save && !all_disabled {
        d.component("SaveWebServiceMethod", &format!("{prefix}Save"));
    }
    // `Properties.GetScriptDescriptor`: the caption of the slab frame shows the answer's `CaptionTextField` (the frame's `CaptionLabel`)
    if let Some(field) = c.attr("CaptionTextField").filter(|f| !f.is_empty()) {
        let Some(frame) = prefix.strip_suffix("_ctl01_") else { return unsupported("a caption field outside of a slab frame") };
        d.raw("CaptionTextField", format!("function($_){{ return $_.{field}; }}"));
        d.raw("CaptionControl", format!("$get(\"{frame}_CaptionPanel_lblText_textContainer\")"));
    }
    if let Some(f) = c.attr("OnRefreshSucceed").filter(|f| !f.is_empty()) {
        d.raw("OnRefreshSucceed", f);
    }
    if view_account {
        // `ViewAccountProperties.GetScriptDescriptor`: the photo (`FindImage` of `imgUserPhoto`)
        let Some(img) = find_visible(&tree, "imgUserPhoto") else { return unsupported("the Account page without its photo") };
        d.raw("Image", format!("$get(\"{}\")", img.cid));
        create(cx, super::account::SUBTYPE, &d, Some(&pane));
        return Ok(());
    }
    if c.attr(SUBTYPE) == Some("AutomaticRepliesProperties") {
        // AutomaticRepliesProperties.GetScriptDescriptors: the pickers and editors that are visible, by the id of the control
        for (name, id) in [("StartTimePicker", "dtpStartTime"), ("EndTimePicker", "dtpEndTime"), ("InternalMessageEditor", "rteInternalMessage"), ("ExternalMessageEditor", "rteExternalMessage")] {
            if let Some(k) = find_visible(&tree, id) {
                d.component(name, &k.cid);
            }
        }
        create(cx, "AutomaticRepliesProperties", &d, Some(&pane));
        return Ok(());
    }
    if let (Some(m), Some(ty)) = (extra, c.attr(SUBTYPE)) {
        d.component("UpdateWebServiceMethod", &format!("{prefix}{m}"));
        create(cx, ty, &d, Some(&pane));
        return Ok(());
    }
    if let Some((dates, times)) = regional_sets {
        // `RegionalProperties.GetScriptDescriptors`
        d.raw("LanguageDateSets", dates);
        d.raw("LanguageTimeSets", times);
        create(cx, super::regional_ui::SUBTYPE, &d, Some(&pane));
        return Ok(());
    }
    if c.attr(SUBTYPE) == Some("ReadingPaneProperties") {
        // ReadingPaneProperties.GetScriptDescriptors: the script type of the subclass, the properties of `Properties`
        create(cx, "ReadingPaneProperties", &d, Some(&pane));
        return Ok(());
    }
    create(cx, "PropertyPage", &d, Some(&pane));
    Ok(())
}

/// A script member or property name (`RefreshUserTileName`, `ProfileCaption`): the text is written into the page's script.
fn script_name(v: &str) -> bool {
    !v.is_empty() && v.len() < 64 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// `Control.FindControl(id)` below the content container that is visible.
fn find_visible<'a>(c: &'a Ctl, id: &str) -> Option<&'a Ctl> {
    if c.id.as_deref().is_some_and(|i| i.eq_ignore_ascii_case(id)) {
        return (!is_hidden(c)).then_some(c);
    }
    c.kids.iter().find_map(|k| find_visible(k, id))
}

// ---- InlineEditor ---------------------------------------------------------------------------------------------------

/// `InlineEditor`: the hidden `ListSource`, a `ListView` (editable, no header, no search bar) with the edit and remove commands and the
/// `ListViewInputPanel` (text box with a watermark, add button).
pub(super) fn inline_editor(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    inline_editor_control(cx, c)
}

/// Marks an `InlineEditor` the code builds itself (`SimpleEntryEditor`: its `EncodingLabel` child `label` comes first).
pub const LABEL_MARKER: &str = "\u{0}label";

/// `InlineEditor` for a control built in code (`StringArrayModalEditor`, slice 8d: `ddgctl.rs`).
pub(super) fn inline_editor_control(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut class = "InlineEditor".to_owned();
    let mut lv_class = "InlineEditorListView ".to_owned();
    let (mut watermark, mut regex, mut regex_msg) = (String::new(), String::new(), String::new());
    let mut max_len = 128;
    let mut html: Vec<&(String, String)> = Vec::new();
    let mut size: [Option<&str>; 2] = [None, None];
    for kv in &c.attrs {
        let (k, v) = kv;
        if k.contains('\u{0}') {
            continue;
        }
        match k.to_ascii_lowercase().as_str() {
            "runat" => {}
            // `WebControl.Width`/`Height` of the markup: styles on a `div`, so only an uplevel browser gets them
            "height" => size[0] = Some(v),
            "width" => size[1] = Some(v),
            "cssclass" => class = v.clone(),
            // InlineEditor.ListViewCssClass: `value + " " + current`
            "listviewcssclass" => lv_class = format!("{v} {lv_class}"),
            "inputwatermarktext" => watermark = v.clone(),
            "validationexpression" => regex = v.clone(),
            "validationerrormessage" => regex_msg = v.clone(),
            "maxlength" => max_len = v.trim().parse::<usize>().map_err(|_| super::engine::Unsupported("MaxLength".into()))?.min(10_000),
            "readonly" | "duplicatehandlingtype" | "enabled" | "tooltip" | "style" | "skinid" | "accesskey" | "tabindex" | "visible" => {
                return unsupported(format!("InlineEditor property {k}"));
            }
            k if META.iter().any(|m| m.eq_ignore_ascii_case(k)) => {}
            _ => html.push(kv),
        }
    }
    let cid = c.cid.clone();
    let ds_id = format!("{cid}_DataSource");
    let lv_id = format!("{cid}_listview");
    let tb_id = format!("{lv_id}_ToolBar");
    let ib_id = format!("{lv_id}_InputBar");
    let tx_id = format!("{ib_id}_TextBox");
    let edit_alt = cx.env.string("Strings", "EditCommandText")?;
    let remove_alt = cx.env.string("Strings", "RemoveCommandText")?;
    let add_alt = cx.env.string("Strings", "InlineEditorAddAlternateText")?;

    cx.w.add_attr("id", &cid);
    cx.w.add_attr("class", &class);
    for (k, v) in html {
        cx.w.add_attr(k, v);
    }
    for (name, v) in ["height", "width"].into_iter().zip(size) {
        if let Some(v) = v {
            cx.w.add_style_up(name, v);
        }
    }
    cx.w.render_begin_tag("div");
    // `SimpleEntryEditor<T>`: the edit control starts with a hidden label (`EncodingLabel` `label`)
    if c.attrs.iter().any(|(k, _)| k == LABEL_MARKER) {
        cx.w.add_attr("id", &format!("{cid}_label"));
        cx.w.add_attr("class", "HiddenForScreenReader");
        cx.w.render_begin_tag("span");
        cx.w.render_end_tag();
    }
    // controls the owner put into the editor before its own children (`SimpleEntryEditor`'s hidden label)
    for k in &c.kids {
        super::render::render(cx, k)?;
    }
    // ListSource
    cx.w.add_attr("id", &ds_id);
    cx.w.add_attr("name", &unique_id(cx, &ds_id));
    cx.w.add_attr("type", "hidden");
    cx.w.add_attr("value", "");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    create(cx, "ListSource", &Desc::default(), Some(&ds_id));

    // ListView
    cx.w.add_attr("id", &lv_id);
    cx.w.add_attr("class", &format!("{lv_class} ListView"));
    cx.w.add_attr("role", "application");
    cx.w.list_view_size(None);
    cx.w.render_begin_tag("div");
    // InlineEditor.CreateChildControls: the edit command (selection mode `RequiresSingleSelectionDisabledOnInlineEdit`), the remove
    // command (`RemoveCommand(useDeleteImage: false)`)
    let edit = Command::plain("", "RequiresSingleSelectionDisabledOnInlineEdit", &format!("$find('{cid}').editCommand();"), &edit_alt, "ToolBarProperties").into_default();
    let remove = Command::plain("Delete", "SupportsMultipleSelection", "", &remove_alt, "ToolBarRemove").into_remove();
    cx.w.add_attr("class", "ToolBarContainer");
    cx.w.add_style("display", "");
    cx.w.render_begin_tag("div");
    cmds::render_toolbar(cx, &tb_id, "ListViewToolBar", &[edit, remove])?;
    cx.w.render_end_tag();
    // ListViewInputPanel
    cx.w.add_attr("id", &ib_id);
    cx.w.add_attr("class", "InputPanel");
    cx.w.render_begin_tag("div");
    cx.w.add_width("100%");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "InputCell");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("name", &unique_id(cx, &tx_id));
    cx.w.add_attr("type", "text");
    cx.w.add_attr("maxlength", &max_len.to_string());
    cx.w.add_attr("id", &tx_id);
    cx.w.add_attr("class", "InputTextBox");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    // Util.CreateHiddenForSRLabel
    cx.w.add_attr("for", &tx_id);
    cx.w.add_attr("id", &format!("{tx_id}_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("label");
    cx.w.write(&encode_text(&watermark));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{ib_id}_imageCell"));
    cx.w.add_attr("class", "ButtonCell");
    cx.w.render_begin_tag("td");
    let add = Command::plain("", "SelectionIndependent", "", &add_alt, "MetroAdd");
    cx.w.add_attr("id", &format!("{ib_id}_addBtn"));
    cx.w.add_attr("class", "ToolBarItem  ToolBarButton EnabledToolBarItem");
    cx.w.add_style_up("border-width", "0px");
    cx.w.render_begin_tag("div");
    cmds::button_link(cx, &add)?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    create(cx, "ListViewInputPanel", &Desc::default(), Some(&ib_id));
    // TextBoxWatermarkExtender
    let mut d = Desc::default();
    d.str("WatermarkCssClass", "TextBoxWatermark");
    d.str("WatermarkText", &watermark);
    d.str("id", &format!("{ib_id}_WaterMarkExtender"));
    create(cx, "AjaxControlToolkit.TextBoxWatermarkBehavior", &d, Some(&tx_id));
    cx.watermark_submit(false, "WaterMarkExtender", &format!("{ib_id}_WaterMarkExtender"));
    cx.w.render_end_tag();
    // ListView.BuildScriptDescriptor: IsEditable 8 + MultiSelect 0x40 + EnableColumnResize 0x100; the single column is 100% wide
    let rtl = cx.env.is_rtl();
    let mut d = Desc::default();
    d.raw("Columns", format!("[new ColumnHeader(\"\",\"\",\"\",\"{}\",\"\",\"\",100,\"%\",7)]", if rtl { "right" } else { "left" }));
    d.raw("EmptyDataText", "null");
    d.raw("Features", "328");
    d.raw("IdentityProperty", "null");
    d.raw("NameProperty", "null");
    if max_len != 128 {
        d.raw("InlineEditMaxLength", max_len.to_string());
    }
    d.component("DataSource", &ds_id);
    d.component("InputTextBox", &ib_id);
    d.component("ToolBar", &tb_id);
    create(cx, "ListView", &d, Some(&lv_id));
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    // InlineEditor.BuildScriptDescriptor
    let mut d = Desc::default();
    if !regex.is_empty() {
        d.raw("ValidationExpression", format!("function($_) {{ return /{regex}/.test($_) }}"));
        d.str("ValidationErrorMessage", &regex_msg);
    }
    d.raw("DuplicateHandlingType", "0");
    d.component("DataSource", &ds_id);
    d.component("ListView", &lv_id);
    create(cx, "InlineEditor", &d, Some(&cid));
    Ok(())
}

// ---- Regex expression builder -----------------------------------------------------------------------------------------

/// `<%$ Regex:Id %>`: `CommonRegex.GetRegexExpressionById`.
pub fn common_regex(id: &str) -> Option<&'static str> {
    Some(match id.trim() {
        "Domain" => "^[-a-zA-Z0-9_.]+$",
        "EmailOrDomain" => "^@?[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~\\u00A0-\\uD7FF\\uE000-\\uFFFF-]+(\\.[a-z-A-Z0-9.!#$%&'*+/=?^_`{|}~\\u00A0-\\uD7FF\\uE000-\\uFFFF-]+)+$|^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~\\u00A0-\\uD7FF\\uE000-\\uFFFF-\\.]+@[a-zA-Z0-9\\u00A0-\\uD7FF\\uE000-\\uFFFF-]+(\\.[a-z-A-Z0-9\\u00A0-\\uD7FF\\uE000-\\uFFFF-]+)+$",
        "IpAddress" => "^([0-9]|[1-9][0-9]|1[0-9][0-9]|2[0-4][0-9]|25[0-5])([.]([0-9]|[1-9][0-9]|1[0-9][0-9]|2[0-4][0-9]|25[0-5])){3}$",
        "UMNumberingPlanFormat" => "^[+]?[x0-9]+$",
        "E164" => "^[+](([0-9]){1,15})$",
        "DsnCode" => "^[2|4|5]\\.[0-9]\\.[0-9]$",
        _ => return None,
    })
}
