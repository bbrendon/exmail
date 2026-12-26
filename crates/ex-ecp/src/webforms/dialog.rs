//! The property page frame (plan slice 7c): `BaseForm`/`OrgSettingsPage` (caption, bookmarks, content panel, `ButtonsPanel`, the
//! field validation assistant), `PropertyPageSheet` with its `Section`s, `HideSection`, and the ASP.NET `LoginView` that
//! the dialogs use for role dependent markup. Ported from `Microsoft.Exchange.Management.ControlPanel` (`BaseForm`, `ButtonsPanel`,
//! `PropertyPageSheet`, `DataContextProvider`, `Section`) and `.WebControls` (`Bookmark`, `HideSection`,
//! `FieldValidationAssistantExtender`, `EllipsisLabel`). Trace: `analysis/104-ecp-mailboxes-trace.md`.

use super::ecp::{Desc, create, js_encode};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::{Ctx, render as render_ctl};
use super::writer::encode_attr;

/// The placeholder `BaseForm` fills: `IMasterPage.ContentPlaceHolder` of `CommonMaster`.
pub const PLACEHOLDER: &str = "ResultPanePlaceHolder";
/// The control that `BaseForm.InjectDefaultLayoutControls` puts into the placeholder (built by `shell.rs`).
pub const BASEFORM: &str = "dlg:baseform";
/// Marks a page whose code behind is `OrgSettingsContentPage` (a script control on the form; renders nothing).
pub const ORG_SETTINGS_PAGE: &str = "dlg:orgsettingscontentpage";
/// Marks a `BaseForm` page whose code behind is `OrgSettingsPage`: its `ClientScriptResource("BaseForm", "...OrgSettings.js")`.
pub const ORG_SETTINGS_FORM: &str = "dlg:orgsettingspage";
/// Marks a page whose code behind is `EcpSdoBaseContentPage` (the script control `EcpSdoBaseContentPage` of `Common.js` on the form).
pub const SDO_PAGE: &str = "dlg:ecpsdobasecontentpage";

const TAGS: [&str; 28] = [
    "asp:scriptmanagerproxy",
    "scripts",
    "asp:scriptreference",
    "ecp:valuepair",
    "values",
    BASEFORM,
    ORG_SETTINGS_PAGE,
    ORG_SETTINGS_FORM,
    SDO_PAGE,
    "ecp:propertypagesheet",
    "ecp:wizardformsheet",
    "ecp:ecpwizardstep",
    "ecp:sdopropertysheet",
    "sections",
    "ecp:section",
    "content",
    "ecp:hidesection",
    "asp:loginview",
    "rolegroups",
    "asp:rolegroup",
    "contenttemplate",
    "unsupported",
    "ecp:role",
    "streettemplate",
    "citytemplate",
    "stateprovincetemplate",
    "zippostaltemplate",
    "countrytemplate",
];

const EDITORS: [&str; 3] = [
    "ecp:webservicedropdown",
    "ecp:ecpcollectioneditor",
    "ecp:emailaddresscollectioneditor",
];

/// Is `tag` (lower case) a control this module renders?
pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag) || EDITORS.contains(&tag) || super::inputs::known(tag) || super::ddgctl::known(tag)
}

/// Naming containers: `PropertyPageSheet`, `Section` (its template lives in the `contentContainer` panel), `LoginView`.
pub fn is_container(tag: &str) -> bool {
    matches!(tag, "ecp:propertypagesheet" | "ecp:wizardformsheet" | "ecp:sdopropertysheet" | "ecp:section" | "asp:loginview") || EDITORS.contains(&tag) || super::inputs::is_container(tag) || super::ddgctl::is_container(tag)
}

/// What follows the client id of a container in the ids of its children.
pub fn container_suffix(tag: &str) -> &'static str {
    if tag == "ecp:section" { "_contentContainer_" } else { "_" }
}

/// Controls that take part in the automatic `ctlNN` numbering of their naming container. Property elements and the
/// section/role helpers never do.
pub fn no_auto_id(tag: &str) -> bool {
    !matches!(tag, "asp:loginview" | "unsupported" | "ecp:hidesection" | "ecp:wizardformsheet") && !EDITORS.contains(&tag) && !super::inputs::auto_id(tag) && !super::ddgctl::auto_id(tag)
}

fn kids_of<'a>(c: &'a Ctl, tag: &str) -> Option<&'a Ctl> {
    c.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == tag))
}

fn is_ext(c: &Ctl, tag: &str) -> bool {
    matches!(&c.k, K::Ext(t) if t == tag)
}

fn any_ext<'a>(c: &'a Ctl, tag: &str, out: &mut Vec<&'a Ctl>) {
    if is_ext(c, tag) {
        out.push(c);
    }
    for k in &c.kids {
        any_ext(k, tag, out);
    }
}

/// `Section.Visible`: `PropertyPageSheet.OnPreRender` hides sections whose `SetRoles` the user lacks; `HideSection.OnPreRender`
/// hides the section it sits in.
fn section_visible(cx: &Ctx, s: &Ctl) -> bool {
    if s.attr("SetRoles").is_some_and(|r| !r.is_empty() && !cx.env.roles.is_in_any_role(r)) {
        return false;
    }
    let mut h = Vec::new();
    any_ext(s, "ecp:hidesection", &mut h);
    h.is_empty()
}

fn sections_of(sheet: &Ctl) -> Vec<&Ctl> {
    let mut v = Vec::new();
    if let Some(s) = kids_of(sheet, "sections") {
        v.extend(s.kids.iter().filter(|k| is_ext(k, "ecp:section")));
    }
    v
}

fn find_sheet(c: &Ctl) -> Option<&Ctl> {
    if is_ext(c, "ecp:propertypagesheet") || is_ext(c, "ecp:wizardformsheet") {
        return Some(c);
    }
    c.kids.iter().find_map(find_sheet)
}

/// `BaseForm` as the page built it.
pub struct Frame<'a> {
    pub c: &'a Ctl,
}

impl Frame<'_> {
    fn placeholder_cid(&self) -> &str {
        PLACEHOLDER
    }
    pub(super) fn commit_id(&self) -> String {
        format!("{}_ButtonsPanel_btnCommit", self.placeholder_cid())
    }
    fn cancel_id(&self) -> String {
        format!("{}_ButtonsPanel_btnCancel", self.placeholder_cid())
    }
    fn content_id(&self) -> String {
        format!("{}_contentPanel", self.placeholder_cid())
    }
}

/// `BaseForm.BuildScriptDescriptor` and the form level state of `DataContextProvider.OnPreRender`: runs before the form is written
/// (the `BaseForm` descriptor is the first one of the page; the form carries the view model attributes).
pub fn prepare(cx: &mut Ctx, tree: &[Ctl]) -> Res<()> {
    if tree.iter().any(|c| is_ext(c, ORG_SETTINGS_PAGE)) {
        create(cx, "OrgSettingsContentPage", &Desc::default(), Some("aspnetForm"));
    }
    if tree.iter().any(|c| is_ext(c, SDO_PAGE)) {
        create(cx, "EcpSdoBaseContentPage", &Desc::default(), Some("aspnetForm"));
    }
    let Some(frame) = tree.iter().find_map(find_frame) else {
        let mut sheets = Vec::new();
        for c in tree {
            any_ext(c, "ecp:propertypagesheet", &mut sheets);
        }
        if !sheets.is_empty() && !cx.extra_scripts.contains(&"wizardproperties.js") {
            cx.extra_scripts.push("wizardproperties.js");
        }
        // `DataContextProvider.OnPreRender` writes `data-type` and the `vm-*` properties on the control itself (lab: `BulkEditVDir.Master`)
        if let Some(sheet) = sheets.first() {
            let sections = sections_of(sheet);
            sheet_form_attrs(cx, sheet, &sections, true)?;
            cx.sheet_own = Some((sheet.cid.clone(), std::mem::take(&mut cx.form_attrs)));
        }
        return super::mailflow::pre_scripts(cx, tree);
    };
    let f = Frame { c: frame };
    // scripts: `ClientScriptResource` of `BaseForm` and `OrgSettingsPage`
    cx.extra_scripts.push("wizardproperties.js");
    let wizard = super::connectors::is_wizard_form(f.c);
    if f.c.attr("Inherits").is_some_and(|i| i.ends_with(".OrgSettingsPage") || i.ends_with(".CommonSwitchPage")) {
        cx.extra_scripts.push("orgsettings.js");
    }
    super::mailflow::pre_scripts(cx, tree)?;
    if wizard {
        cx.extra_scripts.push("wizard.js");
    }
    let fva = f.c.attr("FVAResource").unwrap_or("").to_owned();
    if !fva.is_empty() {
        // BaseForm.OnPreRender: `ToolkitScriptManager.CombineScript(FVAResource)`
        cx.combine.push(fva.clone());
    }
    let sheet = find_sheet(frame);
    let sections = sheet.map(sections_of).unwrap_or_default();
    // BaseForm.Render: more than one section -> the bookmark strip, and the first section keeps the focus
    let mut d = Desc::default();
    d.bool("AlwaysCheckDataLoss", f.c.attr("AlwaysCheckDataLoss").is_some_and(|v| v.eq_ignore_ascii_case("true")));
    d.raw("CancelButton", format!("$get(\"{}\")", f.cancel_id()));
    // a read-only form has no commit button in the control tree: its `ClientID` is the bare id (lab: `PreviewPicker.aspx`)
    d.raw("CommitButton", format!("$get(\"{}\")", if super::pickers::read_only(f.c) { "btnCommit".to_owned() } else { f.commit_id() }));
    d.raw("ContentPanel", format!("$get(\"{}\")", f.content_id()));
    let hide_fva = f.c.attr("HideFieldValidationAssistant").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if hide_fva {
        d.bool("HideFieldValidationAssistant", true);
        d.raw("FvaResource", if fva.is_empty() { "null".to_owned() } else { super::ecp::js_json(&fva) });
    } else {
        d.bool("FvaEnabled", true);
        // `AddProperty("FvaResource", (object)FVAResource)`: a null when the page names none (lab: `EditJournalReportNdrAddress.aspx`)
        d.raw("FvaResource", if fva.is_empty() { "null".to_owned() } else { super::ecp::js_json(&fva) });
    }
    if wizard {
        d.raw("BackButton", format!("$get(\"{}_ButtonsPanel_btnBack\")", PLACEHOLDER));
        d.raw("NextButton", format!("$get(\"{}_ButtonsPanel_btnNext\")", PLACEHOLDER));
    }
    d.bool("HideDefaultCancelAction", false);
    d.bool("SetInitialFocus", sections.len() <= 1 && f.c.attr("SetInitialFocus").is_none_or(|v| !v.eq_ignore_ascii_case("false")));
    let inherits = f.c.attr("Inherits").unwrap_or("");
    if super::pickers::is_popup_form(inherits) {
        d.bool("PassingDataOnClient", true);
        cx.extra_scripts.push("pickers.js");
        if let Some(t) = f.c.attr("ConverterType").filter(|t| !t.is_empty()) {
            d.raw("Converter", format!("new {t}()"));
        }
        if super::pickers::is_picker_form(inherits) {
            super::pickers::form_descriptor(cx, frame, &mut d)?;
        }
    }
    // the `PickerContent` of a `PropertiesPickerForm` brings its script as well
    if super::pickers::is_form(inherits) && !super::pickers::is_popup_form(inherits) {
        cx.extra_scripts.push("pickers.js");
    }
    create(cx, if wizard { "EcpWizardForm" } else { super::pickers::client_type(inherits).unwrap_or("BaseForm") }, &d, Some("aspnetForm"));
    if let Some(sheet) = sheet {
        sheet_form_attrs(cx, sheet, &sections, false)?;
    }
    Ok(())
}

fn find_frame(c: &Ctl) -> Option<&Ctl> {
    if is_ext(c, BASEFORM) {
        return Some(c);
    }
    c.kids.iter().find_map(find_frame)
}

/// `PropertyPageSheet.ResolveServiceUrl`: a `sn` in the query string names the DDI schema and replaces whatever the markup says
/// (`EditArchiveMailbox.aspx?sn=EditArchiveMailbox` declares no `ServiceUrl`); a name that is not `^[0-9a-z]+$` (no case) is refused.
fn sheet_service_url(cx: &Ctx, sheet: &Ctl) -> Res<String> {
    let Some(name) = cx.env.query_value("sn").filter(|n| !n.trim().is_empty()) else { return Ok(sheet.attr("ServiceUrl").unwrap_or("").to_owned()) };
    if !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return unsupported(super::BAD_REQUEST);
    }
    Ok(format!("~/DDI/DDIService.svc?schema={name}"))
}

/// `PropertyPageSheet.OnPreRender`: with `PreLoadData` (the default) the answer of `GetObjectOnDemand(ObjectIdentity,
/// Sections[0].WorkflowName)`, `GetObject(ObjectIdentity)` (`UseSetObject`) or `GetObjectForNew`, which the client then
/// does not ask for again.
fn preload_results(cx: &mut Ctx, sheet: &Ctl, sections: &[&Ctl], url: &str, use_set: bool) -> Option<String> {
    let off = |name: &str| sheet.attr(name).is_some_and(|v| v.eq_ignore_ascii_case("false"));
    // no preload for `Collaboration`: the object comes from the opener
    if url.is_empty() || off("PreLoadData") || data_transfer_mode(cx).is_ok_and(|m| m == 1) {
        return None;
    }
    let schema = url.split_once('?').map_or("", |(_, q)| q);
    // `PropertyPageSheet.ObjectIdentity`: the query string field `IdQueryStringField` ("id")
    let id = cx.env.query_value(sheet.attr("IdQueryStringField").filter(|f| !f.is_empty()).unwrap_or("id")).filter(|id| !id.is_empty());
    if sheet.attr("ReadOnDemand").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        (cx.env.preload)("GetObjectOnDemand", schema, sections.first()?.attr("WorkflowName").unwrap_or(""), &id?)
    } else if use_set {
        (cx.env.preload)("GetObject", schema, "", &id.unwrap_or_default())
    } else {
        (cx.env.preload)("GetObjectForNew", schema, "", "")
    }
}

/// `PropertyPageSheet.DataTransferMode`: the query's `dtm`, `Enum.TryParse` (case matters; a number is taken as it is, and a
/// comma list of names is their bitwise OR); the pane of a
/// list's `PropertyCommand` sends `Isolation`, and the client then keeps the preloaded object (`PopupFormViewModel.initialize`).
fn data_transfer_mode(cx: &Ctx) -> Res<i32> {
    let Some(text) = cx.env.query_value("dtm").filter(|t| !t.is_empty()) else { return Ok(0) };
    let text = text.trim();
    if text.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+') {
        return text.parse().or_else(|_| unsupported(super::BAD_QUERY));
    }
    text.split(',').try_fold(0, |all, name| match name.trim() {
        "Default" => Ok(all),
        "Collaboration" => Ok(all | 1),
        "Isolation" => Ok(all | 2),
        _ => unsupported(super::BAD_QUERY),
    })
}

/// `DataContextProvider.OnPreRender` of the `PropertyPageSheet` (a `BaseForm` page: the attributes go to the form) and
/// `PropertyPageSheet.OnPreRender` (the preloaded `GetObject` answer).
fn sheet_form_attrs(cx: &mut Ctx, sheet: &Ctl, sections: &[&Ctl], own: bool) -> Res<()> {
    let vm = sheet.attr("ViewModel").unwrap_or(if is_ext(sheet, "ecp:wizardformsheet") { "WizardViewModel" } else { "PropertyPageViewModel" }).to_owned();
    cx.form_attrs.push(("data-type".into(), vm));
    // dictionary of the properties in insertion order: UseSetObject (constructor), DataTransferMode, PreLoadResults, ServiceUrl
    // PropertyPageSheet.UseSetObject (default true)
    let use_set = sheet.attr("UseSetObject").is_none_or(|v| !v.eq_ignore_ascii_case("false"));
    cx.form_attrs.push(("vm-UseSetObject".into(), use_set.to_string()));
    let dtm = data_transfer_mode(cx)?;
    cx.form_attrs.push(("vm-DataTransferMode".into(), format!("json:{dtm}")));
    let url = sheet_service_url(cx, sheet)?;
    let url = url.as_str();
    let preloaded = preload_results(cx, sheet, sections, url, use_set);
    if let Some(json) = preloaded {
        cx.form_attrs.push(("vm-PreLoadResults".into(), format!("json:{json}")));
    }
    if !url.is_empty() {
        cx.form_attrs.push(("vm-ServiceUrl".into(), super::slab::service_url(url)));
    }
    for (k, v) in &sheet.attrs {
        // a sheet that carries the attributes itself has its own `vm-*` markup attributes in front already
        if !own && k.len() > 3 && k[..3].eq_ignore_ascii_case("vm-") {
            cx.form_attrs.push((k.clone(), v.clone()));
        }
    }
    Ok(())
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        BASEFORM => base_form(cx, c),
        ORG_SETTINGS_PAGE | ORG_SETTINGS_FORM | SDO_PAGE => Ok(()),
        "asp:scriptmanagerproxy" | "scripts" | "asp:scriptreference" => Ok(()),
        "ecp:propertypagesheet" | "ecp:wizardformsheet" => property_sheet(cx, c),
        "ecp:ecpwizardstep" => super::connectors::wizard_step(cx, c),
        "ecp:sdopropertysheet" => sdo_sheet(cx, c),
        "ecp:section" => section(cx, c),
        "sections" | "content" | "contenttemplate" | "values" => {
            for k in &c.kids {
                render_ctl(cx, k)?;
            }
            Ok(())
        }
        "asp:loginview" => login_view(cx, c),
        // marks the section, renders nothing
        "ecp:hidesection" | "ecp:role" | "ecp:valuepair" | "unsupported" => Ok(()),
        "ecp:webservicedropdown" => super::editors::web_service_drop_down(cx, c),
        "ecp:ecpcollectioneditor" => super::editors::collection_editor(cx, c, false),
        "ecp:emailaddresscollectioneditor" => super::editors::collection_editor(cx, c, true),
        t if super::ddgctl::known(t) => super::ddgctl::render(cx, c, t),
        t => super::inputs::render(cx, c, t),
    }
}

/// `asp:LoginView` with `RoleGroups`: the template of the first group the user is in (`RoleGroupCollection.GetMatchingRoleGroup`:
/// `User.IsInRole` for every role of the comma separated list); the template is instantiated in the view (a naming container).
fn login_view(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let Some(groups) = kids_of(c, "rolegroups") else { return Ok(()) };
    for g in groups.kids.iter().filter(|g| is_ext(g, "asp:rolegroup")) {
        let roles = g.attr("Roles").unwrap_or("");
        if cx.env.roles.is_in_any_role(roles) {
            if let Some(t) = kids_of(g, "contenttemplate") {
                for k in &t.kids {
                    render_ctl(cx, k)?;
                }
            }
            return Ok(());
        }
    }
    Ok(())
}

/// `BaseForm` + `ButtonsPanel` + `EllipsisLabel` + `Bookmark` + `FieldValidationAssistantExtender`.
fn base_form(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let _frame = super::perm::FrameGuard::enter();
    let f = Frame { c };
    let ph = PLACEHOLDER;
    let sheet = find_sheet(c);
    let sections = sheet.map(sections_of).unwrap_or_default();
    let bookmarks = sections.len() > 1;
    cx.progress = true; // ButtonsPanel: Util.RequireUpdateProgressPopUp
    let show_header = super::pickers::show_header(c);
    let no_cap = if show_header { super::pickers::no_caption(c) } else { "" };
    let class = format!("baseFrm prpg {}{no_cap} {}", if show_header { "sHdr" } else { "noHdr" }, if bookmarks { "sBmk" } else { "nobmk" });
    cx.w.add_attr("id", &format!("{ph}_inPagePanel"));
    cx.w.add_attr("class", &class);
    // Panel.DefaultButton: the commit button (read-only forms: the cancel button)
    if !super::connectors::is_wizard_form(c) {
        // The cancel button of a read-only form
        let default = if super::pickers::read_only(c) { f.cancel_id() } else { f.commit_id() };
        cx.w.add_attr("onkeypress", &format!("javascript:return EcpWebForm_FireDefaultButton(event, '{default}')"));
    }
    cx.w.render_begin_tag("div");

    // caption: BaseForm.OnPreRender (a binding expression becomes `data-value`); without a header the caption is not rendered
    if show_header {
    cx.w.add_attr("class", "prpgCap");
    cx.w.add_attr("data-control", "ContainerControl");
    cx.w.add_attr("data-cssbinder-uppercase", "{ShowCapitalCaption, Mode=OneWay}");
    cx.w.render_begin_tag("div");
    let caption = c.attr("Caption").unwrap_or("");
    let cap_id = format!("{ph}_caption");
    cx.w.add_attr("id", &cap_id);
    if caption.is_empty() {
        cx.w.add_attr("data-value", "{DefaultCaptionText, Mode=OneWay}");
    } else if caption.starts_with('{') {
        cx.w.add_attr("data-value", caption);
    }
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("border", "0");
    cx.w.add_style("table-layout", "fixed");
    cx.w.add_style("width", "100%");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{cap_id}_textContainer"));
    cx.w.add_attr("class", " capEllipsisDivLabel");
    if !caption.is_empty() {
        cx.w.add_attr("aria-label", if caption.starts_with('{') { "" } else { caption });
    }
    cx.w.add_style("overflow", "hidden");
    cx.w.add_style("white-space", "nowrap");
    cx.ellipsis();
    cx.w.render_begin_tag("div");
    cx.w.write(&if caption.starts_with('{') { String::new() } else { encode_text(caption) });
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    create(cx, "EllipsisLabel", &Desc::default(), Some(&cap_id));
    cx.w.render_end_tag();
    }

    if bookmarks {
        cx.w.add_attr("class", "bookmark");
        cx.w.add_attr("data-control", "Bookmark");
        cx.w.render_begin_tag("div");
        let shown: Vec<&&Ctl> = sections.iter().filter(|s| section_visible(cx, s)).collect();
        for (n, s) in shown.into_iter().enumerate() {
            let title = s.attr("Title").unwrap_or("");
            let wf = s.attr("WorkflowName").unwrap_or("");
            let name = s.id.as_deref().unwrap_or("");
            // `Section.ClientVisibilityBinding` (`Bookmark.Render`, `{4}`)
            let binding = s.attr("ClientVisibilityBinding").filter(|b| !b.is_empty());
            let binding = binding.map_or(String::new(), |b| format!("data-control=\"Panel\" data-visible=\"{b}\""));
            cx.w.write(&format!(
                "<span {binding}><a name=\"{name}\" id=\"bookmarklink_{n}\" role=\"tab\" ecp_index=\"{n}\" workflow=\"{wf}\">{}</a><div class=\"bmSplit\" ></div></span>",
                encode_text(title)
            ));
        }
        cx.w.write("<div id=\"ptr\" class=\"ptr CommonSprite ArrowExpand\" style=\"display:none\" ></div>");
        cx.w.render_end_tag();
    }

    let wizard = super::connectors::is_wizard_form(c);
    cx.w.add_attr("id", &f.content_id());
    cx.w.add_attr("class", if wizard { "cttPane  positionStatic " } else { "cttPane" });
    cx.w.render_begin_tag("div");
    for k in &c.kids {
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();

    if wizard {
        super::connectors::wizard_buttons(cx, &f.commit_id(), &f.cancel_id())?;
    } else {
        buttons_panel(cx, &f)?;
    }
    let saved = super::perm::invoke_save(cx, &f.commit_id(), &f.cancel_id(), &format!("{ph}_ButtonsPanel"))?;

    // FieldValidationAssistantExtender (added to the panel last): the descriptor of the extender
    if !c.attr("HideFieldValidationAssistant").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        let mut d = Desc::default();
        d.str("Canvas", &f.content_id());
        d.str("HelpLinkPrefix", &super::slab::help_href(cx, "{0}"));
        d.str("IndentCssClass", "baseFrmFvaIndent");
        d.str_nonempty("LocStringsResource", c.attr("FVAResource").unwrap_or(""));
        d.str("id", &format!("{ph}_ctl0{}", if saved || wizard { 2 } else { 1 }));
        create(cx, "FVASettings", &d, Some(&f.content_id()));
    }
    cx.w.render_end_tag();
    Ok(())
}

/// A `PropertyPageSheet` inside a slab: `DataContextProvider.OnPreRender` writes the view model on the sheet's own element.
pub(super) fn own_sheet_attrs(cx: &mut Ctx, sheet: &Ctl) -> Res<()> {
    sheet_form_attrs(cx, sheet, &[], true)?;
    cx.sheet_own = Some((sheet.cid.clone(), std::mem::take(&mut cx.form_attrs)));
    Ok(())
}

/// `ButtonsPanel` in the `SaveCancel` state.
fn buttons_panel(cx: &mut Ctx, f: &Frame) -> Res<()> {
    let ph = PLACEHOLDER;
    let save = match f.c.attr("CommitButtonText") {
        Some(t) if !t.is_empty() => t.to_owned(),
        _ => cx.env.string("Strings", if super::pickers::is_popup_form(f.c.attr("Inherits").unwrap_or("")) { "OkButtonText" } else { "CommitButtonText" })?,
    };
    // `BaseForm.CancelButtonText` set by the page's code behind
    let cancel = match f.c.attr("CancelButtonText") {
        Some(t) => t.to_owned(),
        None => cx.env.string("Strings", "CancelButtonText")?,
    };
    cx.w.add_attr("id", &format!("{ph}_ButtonsPanel"));
    cx.w.add_attr("class", "btnPane");
    cx.w.render_begin_tag("div");
    if super::pickers::read_only(f.c) {
        cx.w.add_attr("id", &f.cancel_id());
        cx.w.add_attr("data-control", "Button");
        cx.w.add_attr("data-Command", "{CancelCommand, Mode=OneWay}");
        cx.w.render_begin_tag("button");
        cx.w.write(&encode_text(&cx.env.string("ClientStrings", "Close")?));
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        return Ok(());
    }
    cx.w.add_attr("id", &f.commit_id());
    cx.w.add_attr("data-control", "Button");
    cx.w.add_attr("data-Command", "{SaveCommand, Mode=OneWay}");
    cx.w.add_attr("data-visible", "{IsReadOnly, Mode=OneWay, ConvertTo=ValueConverter.Not}");
    cx.w.render_begin_tag("button");
    cx.w.write(&encode_text(&save));
    cx.w.render_end_tag();
    cx.w.add_attr("id", &f.cancel_id());
    cx.w.add_attr("data-control", "Button");
    cx.w.add_attr("data-Command", "{CancelCommand, Mode=OneWay}");
    cx.w.add_attr("data-text", &format!("{{IsReadOnly, Mode=OneWay, ConvertTo=ValueConverter.IIF, ConverterParameter=json:[ImportedStrings.Close,'{}']}}", js_encode(&cancel)));
    cx.w.render_begin_tag("button");
    cx.w.write(&encode_text(&cancel));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}

/// `SDOPropertySheet : PropertyPageSheet` (the details pane page of a list): the constructor sets `UseWarningPanel`, `HasSaveMethod = false`,
/// `CssClass = "DetailsProperties"` and `ViewModel = "SDOViewModel"`. The page has no `BaseForm`, so `DataContextProvider.OnPreRender`
/// writes the view model attributes on the sheet's own `div`.
fn sdo_sheet(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("class", "DetailsProperties propPane");
    // the sheet's own `vm-*` attributes (`vm-propertiesToRefreshListView`) are view model properties: written before `data-type`
    for (k, v) in &c.attrs {
        // `WebControl.Attributes`, in markup order: `uid` is no property either (`ViewDatabaseDetails.aspx`)
        if k.eq_ignore_ascii_case("uid") || (k.len() > 3 && k[..3].eq_ignore_ascii_case("vm-")) {
            cx.w.add_attr(k, v);
        }
    }
    cx.w.add_attr("data-type", c.attr("ViewModel").unwrap_or("SDOViewModel"));
    let use_set = c.attr("UseSetObject").is_none_or(|v| !v.eq_ignore_ascii_case("false"));
    cx.w.add_attr("vm-UseSetObject", &use_set.to_string());
    let dtm = data_transfer_mode(cx)?;
    cx.w.add_attr("vm-DataTransferMode", &format!("json:{dtm}"));
    let url = sheet_service_url(cx, c)?;
    if let Some(json) = preload_results(cx, c, &[], &url, use_set) {
        cx.w.add_attr("vm-PreLoadResults", &format!("json:{json}"));
    }
    if !url.is_empty() {
        cx.w.add_attr("vm-ServiceUrl", &super::slab::service_url(&url));
    }
    cx.w.render_begin_tag("div");
    let wp = format!("{}_warningPanel", c.cid);
    cx.w.add_attr("id", &wp);
    cx.w.add_attr("class", "PropertyPaneWarningPanel");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.write(&format!("<td></td><td><span id=\"{wp}_WarningMessage\"></span></td>"));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    if let Some(content) = kids_of(c, "content") {
        cx.w.add_attr("id", &format!("{}_contentContainer", c.cid));
        cx.w.render_begin_tag("div");
        for k in &content.kids {
            render_ctl(cx, k)?;
        }
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.bool("UseWarningPanel", true);
    d.raw("WarningPanel", format!("$get(\"{wp}\")"));
    create(cx, "SDOPropertySheet", &d, Some(&c.cid));
    Ok(())
}

/// `PropertyPageSheet`: a `div` with the class of the page and `propPane`; `PropertyPageSheet.BuildScriptDescriptor`.
fn property_sheet(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let class = match c.attr("CssClass") {
        Some(cl) if !cl.is_empty() => format!("{cl} propPane"),
        _ => "propPane".to_owned(),
    };
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("class", &class);
    // `WebControl.Attributes`: markup attributes the sheet has no property for (`PropertyPageSheet` is not `Properties`: `UrlRequiresId` and
    // `CaptionTextField` of a page written for `Properties` land on the div as they are, in markup order)
    let own = cx.sheet_own.as_ref().filter(|(id, _)| *id == c.cid).map(|(_, a)| a.clone());
    for (k, v) in &c.attrs {
        let l = k.to_ascii_lowercase();
        if !["id", "runat", "serviceurl", "usesetobject", "readondemand", "cssclass", "viewmodel", "hassavemethod", "preloaddata"].contains(&l.as_str()) && (own.is_some() || !l.starts_with("vm-")) && !l.starts_with("data-") && !k.contains('\u{0}') {
            cx.w.add_attr(k, v);
        }
    }
    for (k, v) in own.iter().flatten() {
        cx.w.add_attr(k, v);
    }
    cx.w.render_begin_tag("div");
    // `PropertyPageSheet.CreateChildControls`: a `Content` template is instantiated in a `PropertiesContentPanel` (`contentContainer`)
    if let Some(content) = kids_of(c, "content") {
        cx.w.add_attr("id", &format!("{}_contentContainer", c.cid));
        cx.w.render_begin_tag("div");
        for k in &content.kids {
            render_ctl(cx, k)?;
        }
        cx.w.render_end_tag();
    }
    // the sections of the sheet; the first visible one stays displayed, the others are hidden by `BaseForm.Render`
    let sections = sections_of(c);
    let multi = sections.len() > 1;
    if let Some(s) = kids_of(c, "sections") {
        let mut first = true;
        for (i, sec) in s.kids.iter().enumerate() {
            if is_ext(sec, "ecp:section") {
                let idx = sections.iter().position(|x| std::ptr::eq(*x, sec)).unwrap_or(i);
                let visible = section_visible(cx, sec);
                if visible {
                    section(cx, &{
                        let mut s2 = sec.clone();
                        if multi && idx != 0 {
                            s2.attrs.push(("style".into(), "display:none;".into()));
                        }
                        s2
                    })?;
                }
                first = false;
            }
            // the text between the sections is not part of the `Sections` collection
        }
        let _ = first;
    }
    cx.w.render_end_tag();
    let mut d = Desc::default();
    // `AddProperty(.., skipFalseValue: true)`
    if c.attr("ReadOnDemand").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        d.bool("ReadOnDemand", true);
    }
    if let Some(first) = sections.first() {
        d.str_nonempty("InitialLoadedWorkflow", first.attr("WorkflowName").unwrap_or(""));
    }
    create(cx, "PropertyPageSheet", &d, Some(&c.cid));
    Ok(())
}

/// `Section`: the anchor and the content container.
fn section(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let name = c.id.as_deref().unwrap_or("");
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("class", "section");
    // `WebControl.Attributes`: the markup attributes the control has no property for (`SetRoles` is one, `Collapsed` another), in markup order
    for (k, v) in &c.attrs {
        if !["id", "runat", "title", "workflowname", "clientvisibilitybinding", "style", "enabled", "cssclass"].contains(&k.to_ascii_lowercase().as_str()) && !k.contains('\u{0}') {
            cx.w.add_attr(k, v);
        }
    }
    cx.w.add_attr("data-control", "Section");
    cx.w.add_attr("Workflow", c.attr("WorkflowName").unwrap_or(""));
    if let Some(s) = c.attr("style") {
        cx.w.add_attr_raw("style", s);
    }
    cx.w.render_begin_tag("div");
    // HtmlAnchor
    cx.w.write(&format!("<a name=\"{}\" class=\"dspBlock\" tabindex=\"-1\"></a>", encode_attr_plain(name)));
    cx.w.add_attr("id", &format!("{}_contentContainer", c.cid));
    cx.w.add_attr("class", "secCnt");
    cx.w.render_begin_tag("div");
    if let Some(t) = kids_of(c, "content") {
        for k in &t.kids {
            render_ctl(cx, k)?;
        }
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}

fn encode_attr_plain(s: &str) -> String {
    encode_attr(s).replace("&#32;", " ")
}

pub fn _unused() -> Res<()> {
    unsupported("")
}
