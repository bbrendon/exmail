//! The slab layout and the list view (plan slice 7): `SlabTable`/`SlabFrame`/`CaptionPanel`/`HelpControl`/`EllipsisLabel`, `ListView` with its
//! `ColumnHeader`s, tool bar, search box (`FilterTextBox` with the watermark and auto complete extenders) and `WebServiceListSource`, and the
//! `DetailsPane`. Ported from `Microsoft.Exchange.Management.ControlPanel` (`SlabTable`, `SlabFrame`, `CaptionPanel`, `SlabHandler`,
//! `RecipientSlabControl`) and `.WebControls` (`ListView`, `ColumnHeader`, `FilterTextBox`, `DetailsPane`, `WebServiceListSource`).

use super::cmds::{self, Command, Kind};
use super::ecp::{Desc, create, js_encode, js_json};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::{Ctx, render as render_ctl};
use super::shell::json_dc;
use super::sprites;

const TAGS: [&str; 25] = [
    "ecp:publicfolderslistview",
    "ecp:publicfoldercolumnheader",
    // `servers.rs`
    "ecp:serverlistview",
    "ecp:vdirlistview",
    "ecp:vdirdetailspane",
    "ecp:databaseswebservicelistsource",
    "ecp:schedulercontrol",
    "slab:table",
    "ecp:listview",
    "ecp:columnheader",
    "ecp:commandcolumnheader",
    "columns",
    "commands",
    "ecp:detailspane",
    "typemappings",
    "ecp:typemapping",
    "ecp:separatorcommand",
    "ecp:command",
    "ecp:wizardcommand",
    "ecp:propertiescommand",
    // subclasses that only differ by the client type (`ClientScriptResource`): Office365GroupMembershipListView, DetailsPaneWith*
    "ecp:office365groupmembershiplistview",
    "ecp:detailspanewithrestorefunctionality",
    "ecp:detailspanewithguestinfo",
    "ecp:viewdetailscommand",
    "ecp:removecommand",
];

/// Is `tag` (lower case) a control this module renders?
pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag) || cmds::COMMAND_TAGS.contains(&tag)
}

/// Naming containers (`ListView : ScriptControlBase` is a plain control but its children are named below it by the page;
/// `DetailsPane : INamingContainer`).
pub fn is_container(tag: &str) -> bool {
    matches!(tag, "ecp:listview" | "ecp:serverlistview" | "ecp:vdirlistview" | "ecp:vdirdetailspane" | "ecp:publicfolderslistview" | "ecp:detailspane" | "ecp:office365groupmembershiplistview" | "ecp:detailspanewithrestorefunctionality" | "ecp:detailspanewithguestinfo")
}

/// Property elements and values never get an automatic id.
pub fn no_auto_id(tag: &str) -> bool {
    !matches!(tag, "ecp:detailspane" | "ecp:vdirdetailspane" | "ecp:databaseswebservicelistsource" | "ecp:schedulercontrol" | "ecp:detailspanewithrestorefunctionality" | "ecp:detailspanewithguestinfo" | "slab:table")
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "slab:table" => slab_table(cx, c),
        "ecp:listview" => list_view(cx, c, "ListView"),
        "ecp:publicfolderslistview" => list_view(cx, c, "PublicFoldersListView"),
        "ecp:office365groupmembershiplistview" => list_view(cx, c, "Office365GroupMembershipListView"),
        "ecp:detailspane" => details_pane(cx, c, "DetailsPane"),
        "ecp:detailspanewithrestorefunctionality" => details_pane(cx, c, "DetailsPaneWithRestoreFunctionality"),
        "ecp:detailspanewithguestinfo" => details_pane(cx, c, "DetailsPaneWithGuestInfo"),
        "ecp:serverlistview" => list_view(cx, c, "ServerListView"),
        "ecp:vdirlistview" => list_view(cx, c, "VDirListView"),
        "ecp:vdirdetailspane" => details_pane(cx, c, "VDirDetailsPane"),
        "ecp:databaseswebservicelistsource" => super::servers::databases_source(cx, c),
        "ecp:schedulercontrol" => super::servers::scheduler(cx, c),
        // read by their owners
        _ => Ok(()),
    }
}

pub(super) fn cname(cid: &str) -> String {
    // UniqueID: the page's master container `ctl00`, then the naming containers
    format!("ctl00${}", cid.replace('_', "$"))
}

pub(super) fn url_encode_help(s: &str) -> String {
    s.replace('&', "&amp;")
}

/// `HelpUtil.BuildEhcHref` for an EAC help id.
pub(super) fn help_href(cx: &Ctx, help_id: &str) -> String {
    if cx.page.options_theme {
        return format!("http://o15.officeredir.microsoft.com/r/rlidOfficeWebHelp?p1=OLWAENDUSER&clid=1033&ver=25&v={}&mode=Desktop&helpid=ms.exch.owao.{help_id}", cx.env.build);
    }
    format!("http://technet.microsoft.com/{}/library/ms.exch.eac.{}(EXCHG.150).aspx?v={}&l=0", cx.env.culture, help_id, cx.env.build)
}

/// `SlabHandler` + `SlabTable` for a page that holds one slab (`IsSingleSlabPage`). The ids are the ones the lab's naming containers
/// produce for this layout: the table `ctl00` in the content place holder, its frame `ctl02`, the slab control `ctl01` below the frame.
fn slab_table(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let table_id = "ResultPanePlaceHolder_ctl00";
    let frame_id = format!("{table_id}_ctl02");
    let help_id = c.attr("HelpId").unwrap_or("");
    let title = c.attr("Title").unwrap_or("");
    let caption = if c.attr("Caption").is_some_and(|v| !v.trim().is_empty()) { c.attr("Caption").unwrap_or("") } else { title };
    let hide_border = c.attr("HideSlabBorder").is_some_and(|v| v.eq_ignore_ascii_case("true"));

    if c.attr("NoAccess").is_some() {
        return super::mailflow::empty_slab(cx, table_id, help_id);
    }
    cx.w.add_attr("id", table_id);
    cx.w.add_attr("class", "baseFrm");
    // SlabTable.AddButtonPanel: a slab whose `Properties` has a save method marks the table; one the user may set needs the slab's save
    // button (`ShowButtonPanelIfNeeded`), which this table does not have
    if let Some(p) = c.kids.iter().find(|k| matches!(&k.k, super::engine::K::Ext(t) if t == "ecp:properties"))
        && p.attr("HasSaveMethod").is_none_or(|v| v.eq_ignore_ascii_case("true"))
    {
        if !super::options::read_only(cx, p)? {
            return unsupported("a slab with a save button on a slab page");
        }
        cx.w.add_attr("data-type", "MultiPropertyPageViewModel");
    }
    cx.w.render_begin_tag("div");
    // SlabTable.PopulateChildControls: the content panel holds the table of slab rows and columns
    cx.w.add_attr("class", "slbTblCtnPnl");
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
    cx.w.add_attr("valign", "top");
    cx.w.render_begin_tag("td");
    // SlabFrame
    let label_id = format!("{frame_id}_CaptionPanel_lblText_textContainer");
    cx.w.add_attr("class", if hide_border { "slbFrm noBorderAlways slbLf slbTp" } else { "slbFrm slbLf slbTp" });
    cx.w.add_attr("fill", "100");
    cx.w.add_attr("testid", help_id);
    cx.w.add_attr("tabindex", "0");
    cx.w.add_attr("role", "region");
    cx.w.add_attr("aria-labelledby", &label_id);
    cx.w.add_style("visibility", "hidden");
    cx.w.render_begin_tag("div");
    // SlabTable.AddCaptionPanelOrHelpControl: the only slab shows or publishes its help (`showhelp`)
    let help = if show_help(cx) { Help::Shown(help_id) } else { Help::Hidden(help_id) };
    let hidden = hide_caption(cx, c);
    caption_panel_full(cx, &frame_id, Some(caption), Some(help), hidden)?;
    cx.w.add_attr("class", if hide_border { "cttPane noBorderAlways" } else { "cttPane" });
    cx.w.render_begin_tag("div");
    for k in &c.kids {
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.bool("DockEnabled", true);
    create(cx, "SlabTable", &d, Some(table_id));
    Ok(())
}

pub(super) fn show_help(cx: &Ctx) -> bool {
    !cx.env.query_value("showhelp").is_some_and(|v| v.trim().eq_ignore_ascii_case("false"))
}

/// The caption of a slab without border, and of a primary slab when the help is not shown.
pub(super) fn hide_caption(cx: &Ctx, slab: &Ctl) -> bool {
    let on = |n: &str| slab.attr(n).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    on("HideSlabBorder") || (on("IsPrimarySlab") && !show_help(cx))
}

/// The help part of a `CaptionPanel` (`AddHelpButton`) or table: the link (`HelpControl.ShowHelp`), or the hidden help control
/// that only publishes the link (`NeedPublishHelpLinkWhenHidden`).
#[derive(Clone, Copy)]
pub(super) enum Help<'a> {
    Shown(&'a str),
    Hidden(&'a str),
}

pub(super) fn publish_help_link(cx: &mut Ctx, help_id: &str) {
    let href = help_href(cx, help_id);
    cx.startup.push(format!("window.getHelpLink = function() {{return '{}';}};\n", super::ecp::js_encode(&href)));
}

/// `CaptionPanel` with its parts as the owner sets them: `ShowCaption` (the text) and `ShowHelp` (the help link of `help_id`).
pub(super) fn caption_panel_with(cx: &mut Ctx, frame_id: &str, text: Option<&str>, help_id: Option<&str>) -> Res<()> {
    caption_panel_full(cx, frame_id, text, help_id.map(Help::Shown), false)
}

/// `CaptionPanel` with the help as `SlabFrame.ShowHelp`/`PublishHelp` set it and `hidden` (`SlabFrame.HideCaption`: `display:none`).
pub(super) fn caption_panel_full(cx: &mut Ctx, frame_id: &str, text: Option<&str>, help: Option<Help>, hidden: bool) -> Res<()> {
    let cp = format!("{frame_id}_CaptionPanel");
    let lbl = format!("{cp}_lblText");
    cx.w.add_attr("id", &cp);
    cx.w.add_attr("class", "capPane");
    if text.is_none() {
        // the caption panel of a slab table (`SlabTable.AddCaptionPanelOrHelpControl`: `dock=top`, `ShowCaption=false`)
        cx.w.add_attr("dock", "top");
    }
    if hidden {
        // SlabFrame.Page_PreRenderComplete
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
    if let Some(text) = text {
        // EllipsisLabel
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
    if let Some(help_part) = help {
        // `HtmlTableRow`: a line break between the cells
        cx.w.write_line();
        cx.w.add_attr("class", "helpTd");
        cx.w.render_begin_tag("td");
        match help_part {
            Help::Shown(help_id) => {
                // HelpControl (`ShowHelp`): a div around the link
                cx.w.render_begin_tag("div");
                let help = cx.env.string("Strings", "Help")?;
                cx.w.add_attr("id", &format!("{cp}_HelpLink"));
                cx.w.add_attr("title", &help);
                cx.w.add_attr("class", "helpLink");
                cx.w.add_attr("onclick", "PopupWindowManager.showHelpClient(this.href); return false;");
                cx.w.add_attr_raw("href", &url_encode_help(&help_href(cx, help_id)));
                cx.w.render_begin_tag("a");
                cx.w.write(&encode_text(&help));
                cx.w.render_end_tag();
                cx.w.render_end_tag();
            }
            Help::Hidden(help_id) => publish_help_link(cx, help_id),
        }
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    // `HtmlTable` ends with a line break
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_end_tag();
    Ok(())
}

// ---- ListView -------------------------------------------------------------------------------------------------------

pub(super) struct Column {
    name: String,
    pub(super) sort: String,
    pub(super) text: String,
    width: Option<(String, &'static str)>,
    features: u32,
    command: Option<CommandCol>,
    /// `PublicFolderColumnHeader`
    public_folder: bool,
}

/// The extra properties of a `CommandColumnHeader`.
pub(super) struct CommandCol {
    css: String,
    commands: Vec<String>,
    use_text: bool,
    check_box: bool,
    check_box_header: bool,
}

/// `CommandColumnHeader.ToJavaScript` checks.
fn command_column(k: &Ctl, name: &str) -> Res<CommandCol> {
    let commands: Vec<String> = k.attr("Commands").unwrap_or("").split(',').map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()).collect();
    let (use_text, check_box) = (flag(k, "UseCommandText", false), flag(k, "UseCheckBox", false));
    if commands.is_empty() {
        return unsupported("CommandColumnHeader without commands");
    }
    if (check_box && (commands.len() != 2 || name.is_empty())) || (!check_box && !use_text && !name.is_empty() && commands.len() != 1) {
        return unsupported("CommandColumnHeader with an invalid Commands list");
    }
    Ok(CommandCol { css: k.attr("ButtonCssClass").unwrap_or("").to_owned(), commands, use_text, check_box, check_box_header: flag(k, "UseCheckBoxInHeader", false) })
}

fn parse_unit(v: &str) -> Option<(String, &'static str)> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    if let Some(n) = v.strip_suffix('%') {
        let n: f64 = n.trim().parse().ok()?;
        return Some((fmt_num(n), "%"));
    }
    let n = v.strip_suffix("px").unwrap_or(v).trim().parse::<f64>().ok()?;
    Some((fmt_num(n), "px"))
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 { format!("{}", n as i64) } else { format!("{n}") }
}

fn flag(c: &Ctl, name: &str, default: bool) -> bool {
    c.attr(name).map_or(default, |v| v.eq_ignore_ascii_case("true"))
}

/// `ColumnHeader` elements after `ListView.UpdateColumns` (role filter).
pub(super) fn columns(cx: &Ctx, lv: &Ctl, sortable: bool) -> Res<Vec<Column>> {
    let mut out = Vec::new();
    // `<Columns>` is a plain tag of the markup: its headers are children of the list view
    for k in &lv.kids {
        let K::Ext(t) = &k.k else { continue };
        if t != "ecp:columnheader" && t != "ecp:commandcolumnheader" && t != "ecp:publicfoldercolumnheader" {
            continue;
        }
        let command = t == "ecp:commandcolumnheader";
        // `PublicFolderColumnHeader()`: `AllowHTML`
        let public_folder = t == "ecp:publicfoldercolumnheader";
        for (a, _) in &k.attrs {
            let a = a.to_ascii_lowercase();
            if !["name", "text", "width", "defaultoff", "role", "issortable", "sortexpression", "formatstring", "emptytext", "enablecolumnresize", "enableexport", "enablecolumnselect", "allowhtml", "textalign", "commands", "usecheckbox", "usecommandtext", "usecheckboxinheader", "buttoncssclass"].contains(&a.as_str()) {
                return unsupported(format!("column attribute {a}"));
            }
        }
        if let Some(r) = k.attr("Role")
            && !r.is_empty()
            && !cx.env.roles.is_in_role(r)
        {
            continue;
        }
        let name = k.attr("Name").unwrap_or("").to_owned();
        let is_sortable = sortable && flag(k, "IsSortable", true);
        let sort = if is_sortable { k.attr("SortExpression").filter(|s| !s.is_empty()).unwrap_or(&name).to_owned() } else { String::new() };
        let mut features = 0;
        if flag(k, "EnableExport", true) {
            features |= 1;
        }
        if flag(k, "EnableColumnSelect", true) {
            features |= 2;
        }
        if flag(k, "EnableColumnResize", true) {
            features |= 4;
        }
        if flag(k, "DefaultOff", false) {
            features |= 8;
        }
        // `CommandColumnHeader.AllowHTML` is always true
        if command || public_folder || flag(k, "AllowHTML", false) {
            features |= 16;
        }
        let command = if command { Some(command_column(k, &name)?) } else { None };
        out.push(Column { name, sort, text: k.attr("Text").unwrap_or("").to_owned(), width: k.attr("Width").and_then(parse_unit), features, command, public_folder });
    }
    Ok(out)
}

impl Column {
    /// `ColumnHeader.ToJavaScript`.
    pub(super) fn js(&self, rtl: bool) -> String {
        let (w, u) = match &self.width {
            Some((n, u)) => (n.clone(), *u),
            None => ("\"auto\"".to_owned(), ""),
        };
        if let Some(c) = &self.command {
            let list = c.commands.iter().map(|x| js_json(x)).collect::<Vec<_>>().join(",");
            return format!(
                "new CommandColumnHeader(\"{}\",\"{}\",\"\",\"{}\",\"\",\"{}\",[{list}],{},{},{},\"{}\",{w},\"{u}\",{})",
                self.name,
                self.sort,
                if rtl { "right" } else { "left" },
                c.css,
                c.use_text,
                c.check_box,
                c.check_box_header,
                js_encode(&self.text),
                self.features
            );
        }
        // `PublicFolderColumnHeader.ToJavaScript`: the width is a string and the text is written as it is
        if self.public_folder {
            return format!(
                "new PublicFolderColumnHeader(\"{}\",\"{}\",\"\",\"{}\",\"\",\"{}\",\"{w}\",\"{u}\",{})",
                self.name,
                self.sort,
                if rtl { "right" } else { "left" },
                self.text,
                self.features
            );
        }
        format!(
            "new ColumnHeader(\"{}\",\"{}\",\"\",\"{}\",\"\",\"{}\",{w},\"{u}\",{})",
            self.name,
            self.sort,
            if rtl { "right" } else { "left" },
            js_encode(&self.text),
            self.features
        )
    }
}

/// `ServiceUrl="~/DDI/DDIService.svc?schema=MailboxService"` -> `/ecp/DDI/...`
pub(super) fn service_url(raw: &str) -> String {
    match raw.strip_prefix("~/") {
        Some(r) => format!("/ecp/{r}"),
        None => raw.to_owned(),
    }
}

thread_local! {
    /// Client ids of the list views rendered so far (`DetailsPane.SourceID` is found with `FindControl`, which ignores the case).
    static LIST_IDS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn list_view(cx: &mut Ctx, c: &Ctl, client_type: &str) -> Res<()> {
    list_view_in(cx, c, client_type, None).map(|_| ())
}

/// A list view inside a `PickerContent`: the list source belongs to the picker, which also decides the feature bits that depend on the selection mode.
pub(super) struct InPicker<'a> {
    pub source_id: &'a str,
    pub features: u32,
}

/// What a picker needs of the list view: the binding of the search text for its list source.
pub(super) struct ListInfo {
    pub search_binding: Option<String>,
}

pub(super) fn list_view_in(cx: &mut Ctx, c: &Ctl, client_type: &str, picker: Option<&InPicker>) -> Res<ListInfo> {
    LIST_IDS.with(|l| {
        let mut l = l.borrow_mut();
        if l.len() >= 64 {
            l.remove(0);
        }
        l.push(c.cid.clone());
    });
    for (k, _) in &c.attrs {
        let k = k.to_ascii_lowercase();
        let ok = k.starts_with("vm-")
            || [
                "showtitle", "width", "height", "nameproperty", "searchbuttontooltip", "searchbarmaxlength", "searchtextboxtooltip", "searchtextboxwatermarktext", "skinid", "showheader",
                "showsearchbar", "showsearchbarontoolbar", "showtoolbar", "clientsort", "datasourceid", "progressdelay", super::servers::SERVER_LIST, super::servers::VDIR_TYPES, "localsearchviewmodel", "enableautosuggestion", "autosuggestionpropertynames", "autosuggestionpropertyvalues",
                "supportasyncgetlist", "emptydatatext", "onclientitemupdated", "preload", "refreshafter", "identityproperty", "data-datasource", "showstatus", "captiontext", super::delivery_pages::NO_REFRESH, "serviceurl", "multiselect", "sortproperty", "sortdirection", "allowsorting", "cssclass", super::slabcode::FEATURE_SET, super::slabcode::RECIPIENT_SLAB,
                super::connectors::VIEWS,
            ]
            .contains(&k.as_str());
        if !ok {
            return unsupported(format!("ListView attribute {k}"));
        }
    }
    let search = flag(c, "ShowSearchBar", false);
    let local = c.attr("LocalSearchViewModel").is_some_and(|v| !v.is_empty());
    let on_toolbar = flag(c, "ShowSearchBarOnToolBar", false);
    if search && local && (!on_toolbar || c.attr("LocalSearchViewModel") != Some("LocalSearchViewModel")) {
        return unsupported("ListView with a search bar other than the one on the tool bar");
    }
    let caption = c.attr("CaptionText").filter(|t| !t.is_empty());
    let title = flag(c, "ShowTitle", true);
    if title && caption.is_none() {
        return unsupported("ListView with a title");
    }
    let cid = c.cid.clone();
    // `DataSourceID`: the list source is a control of its own
    // a `ListSource` holds the items on the page: no service, so no refresh
    let held = c.attr("DataSourceID").and_then(|name| super::dockpanel::source(&cid, name));
    let source = match c.attr("DataSourceID").filter(|_| held.is_none()) {
        Some(name) => match super::servers::source(&cid, c.id.as_deref().unwrap_or(""), name) {
            Some(s) => Some(s),
            None => return unsupported("ListView DataSourceID without its source"),
        },
        None => None,
    };
    let url = source.as_ref().map_or_else(|| service_url(c.attr("ServiceUrl").unwrap_or("")), |s| s.url.clone());
    let search_id = format!("{cid}_SearchBox");
    let tb_id = format!("{cid}_ToolBar");
    let ls_id = held.clone().or_else(|| source.as_ref().map(|s| s.cid.clone())).unwrap_or_else(|| format!("{cid}_listSource"));
    let rtl = cx.env.is_rtl();

    // Commands: the markup's, then the inline search (CreateChildControls), then Refresh (OnLoad) -- ApplyRolesFilter
    let mut commands: Vec<Command> = cmds::parse_commands(cx, c)?;
    if search && on_toolbar {
        commands.push(Command::inline_search(cx, "SearchBar")?);
    }
    // (the delivery report's list view has no `Refresh` command: lab, `DeliveryReport.aspx` has no tool bar)
    if held.is_none() && c.attr(super::delivery_pages::NO_REFRESH).is_none() {
        commands.push(Command::refresh(cx)?);
    }
    let allow_sorting = flag(c, "AllowSorting", true);
    let cols = columns(cx, c, allow_sorting)?;
    // `ListView.UpdateColumns`: the first sortable column when the page names none
    let sort_prop = match c.attr("SortProperty") {
        Some(p) => Some(p.to_owned()),
        None if allow_sorting => cols.iter().find(|k| !k.sort.is_empty()).map(|k| k.sort.clone()),
        None => None,
    };
    let supports_async = flag(c, "SupportAsyncGetList", false);

    // the div
    cx.w.add_attr("id", &cid);
    let class = if picker.is_some() { "pickerListView ListView" } else { "ListView" };
    // the page's `CssClass` comes first
    cx.w.add_attr("class", &match c.attr("CssClass").filter(|_| picker.is_none()) {
        Some(own) => format!("{own} {class}"),
        None => class.to_owned(),
    });
    for (k, v) in &c.attrs {
        if k.to_ascii_lowercase().starts_with("vm-") || k.eq_ignore_ascii_case("data-dataSource") {
            cx.w.add_attr(k, v);
        }
    }
    cx.w.add_attr("role", "application");
    cx.w.list_view_size(c.attr("Height"));
    cx.w.render_begin_tag("div");
    let views = super::connectors::views_of(c);
    if !views.is_empty() {
        let types: Vec<(String, String)> = c
            .attr(super::servers::VDIR_TYPES)
            .map(|v| v.split('\n').filter_map(|i| i.split_once('\t')).map(|(t, v)| (t.to_owned(), v.to_owned())).collect())
            .unwrap_or_default();
        super::connectors::views_panel(cx, &cid, &views, &types)?;
    }
    // tool bar
    let shown = commands.iter().any(|m| m.visible);
    // `ListView.OnLoad`: without commands the tool bar is removed
    let has_toolbar = !commands.is_empty() || held.is_some();
    if has_toolbar {
        cx.w.add_attr("class", if views.is_empty() { "ToolBarContainer" } else { "ToolBarContainer WithViewsPanel" });
        cx.w.add_style("display", if shown { "" } else { "none" });
        cx.w.render_begin_tag("div");
        cmds::render_toolbar(cx, &tb_id, "ListViewToolBar", &commands)?;
        cx.w.render_end_tag();
    }
    // search bar
    if search {
        // `CreateSearchBar`: on the tool bar the id is static (the command moves it) and the bar starts hidden
        cx.w.add_attr("id", &if on_toolbar { "SearchBar".to_owned() } else { format!("{cid}_SearchBar") });
        cx.w.add_attr("class", "SearchBar");
        cx.w.add_attr("role", "search");
        if on_toolbar {
            cx.w.add_style("display", "none");
        }
        cx.w.render_begin_tag("div");
        cx.w.render_begin_tag("div");
        filter_text_box(cx, c, &search_id, &url)?;
        cx.w.render_end_tag();
        cx.w.render_end_tag();
    }
    // the list source (a picker has its own)
    if picker.is_none() && source.is_none() && held.is_none() {
        cx.w.add_attr("id", &ls_id);
        cx.w.add_attr("name", &cname(&ls_id));
        cx.w.add_attr("type", "hidden");
        cx.w.add_attr("value", "");
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();

    let search_binding = search.then(|| format!("\"SearchText\":new ComponentBinding('{search_id}','{}')", if local { "advancedSearch" } else { "filterText" }));
    // WebServiceMethod "Refresh" with the filter bindings, then the list source (a picker has its own)
    if picker.is_none() && held.is_none() && !source.as_ref().is_some_and(|s| s.plain) {
    let refresh_id = format!("{ls_id}_Refresh");
    let mut d = Desc::default();
    d.bool("AlwaysInvokeSave", false);
    d.str("ExceptionHandlerIDs", "");
    d.str("MethodName", "GetList");
    d.raw("ParameterNames", "7");
    // `ListView.OnLoad`: the filter bindings (`SearchText`), then the sort bindings (`ShowHeader && !ClientSort`)
    let mut filter = if views.is_empty() { String::new() } else { format!("\"SelectedView\":new ComponentBinding('{cid}_ViewFilterDropDown','filterValue')") };
    // `VDirListView.OnLoad` adds its binding before `ListView.OnLoad` adds the view's
    if c.attr(super::servers::VDIR_TYPES).is_some() {
        filter.insert_str(0, &format!("\"SelectedVDirType\":new ComponentBinding('{cid}_VDirTypeDropDown','filterValue'){}", if filter.is_empty() { "" } else { "," }));
    }
    if search {
        if !filter.is_empty() {
            filter.push(',');
        }
        filter.push_str(& format!("\"SearchText\":new ComponentBinding('{search_id}','{}')", if local { "advancedSearch" } else { "filterText" }));
    }
    if client_type == "PublicFoldersListView" {
        if !filter.is_empty() {
            filter.push(',');
        }
        filter.push_str(&format!("\"ShowAll\":new ComponentBinding('{cid}','showAll')"));
    }
    // `ClientSort |= SupportAsyncGetList`
    let client_sort = supports_async || flag(c, "ClientSort", false);
    let sort = if flag(c, "ShowHeader", true) && !client_sort {
        format!("\"Direction\":new ComponentBinding('{cid}','SortDirection'),\"PropertyName\":new ComponentBinding('{cid}','SortProperty')")
    } else {
        String::new()
    };
    d.raw("Parameters", format!("[new DataContractBinding(Object,{{{filter}}}),new DataContractBinding(Object,{{{sort}}})]"));
    d.str("ServiceUrl", &url);
    d.str("id", &refresh_id);
    create(cx, "WebServiceMethod", &d, None);
    let mut d = Desc::default();
    if client_sort {
        d.bool("ClientSort", true);
    }
    d.str("ServiceUrl", &url);
    if supports_async {
        d.bool("SupportAsyncGetList", true);
    }
    if let Some(after) = c.attr("RefreshAfter").filter(|v| !v.trim().is_empty()) {
        let names: Vec<String> = after.split(',').map(|n| super::ecp::js_json(n.trim())).collect();
        d.raw("RefreshAfter", format!("[{}]", names.join(",")));
    }
    d.component("RefreshWebServiceMethod", &refresh_id);
    match &source {
        Some(s) => super::servers::source_descriptor(cx, s, &refresh_id),
        None => create(cx, "WebServiceListSource", &d, Some(&ls_id)),
    }
    }

    // ListView descriptor. `Features`: Title 1, SearchBar 2, Status 4, IsEditable 8, AllowSorting 0x10, ShowHeader 0x20, MultiSelect 0x40, ViewsPanel 0x80, EnableColumnResize 0x100
    // `ListView.OnLoad`: the status bar is off by default on a page of the Options feature set
    let mut features = if let Some(p) = picker { p.features } else if cx.page.options_theme { 0x100 } else { 4 | 0x100 };
    // `ListView.ShowStatus` set by the page wins
    if let Some(v) = c.attr("ShowStatus").filter(|_| picker.is_none()) {
        features = (features & !4) | if v.eq_ignore_ascii_case("true") { 4 } else { 0 };
    }
    if picker.is_none() && title {
        features |= 1;
    }
    if search {
        features |= 2;
    }
    if !views.is_empty() {
        features |= 0x80;
    }
    if allow_sorting {
        features |= 0x10;
    }
    if flag(c, "ShowHeader", true) {
        features |= 0x20;
    }
    // `ListView.MultiSelect` (constructor: true)
    if picker.is_none() && flag(c, "MultiSelect", true) {
        features |= 0x40;
    }
    let mut d = Desc::default();
    d.raw("Columns", format!("[{}]", cols.iter().map(|k| k.js(rtl)).collect::<Vec<_>>().join(",")));
    let empty = match c.attr("EmptyDataText") {
        Some(t) => t.to_owned(),
        None => cx.env.string("Strings", "ListViewEmptyDataText")?,
    };
    d.str("EmptyDataText", &empty);
    if let Some(t) = caption {
        d.str("CaptionText", t);
    }
    d.raw("Features", features.to_string());
    // `InlineEditMaxLength` is 0 unless the page sets it (the property has no default in the constructor)
    d.raw("InlineEditMaxLength", "0");
    if let Some(p) = c.attr("ProgressDelay") {
        let Ok(p) = p.parse::<u32>() else { return unsupported("ListView ProgressDelay") };
        d.raw("ProgressDelay", p.to_string());
    }
    if let Some(r) = c.attr(super::servers::SERVER_LIST) {
        d.raw("ServerListResult", r);
    }
    let name_prop = c.attr("NameProperty").unwrap_or("Name");
    if name_prop != "Name" {
        d.str("NameProperty", name_prop);
    }
    match c.attr("SortDirection").map(str::to_ascii_lowercase).as_deref() {
        None | Some("ascending") => {}
        Some("descending") => d.raw("SortDirection", "1"),
        Some(_) => return unsupported("ListView SortDirection"),
    }
    if let Some(s) = &sort_prop {
        d.str("SortProperty", s);
    }
    if let Some(h) = c.attr("OnClientItemUpdated").filter(|h| !h.is_empty()) {
        d.event("itemUpdated", h);
    }
    if let Some(p) = c.attr("IdentityProperty").filter(|p| *p != "Identity") {
        d.str("IdentityProperty", p);
    }
    d.component("DataSource", picker.map_or(&ls_id, |p| p.source_id));
    if search {
        d.component("SearchTextBox", &search_id);
    }
    if has_toolbar {
        d.component("ToolBar", &tb_id);
    }
    if !views.is_empty() {
        d.component("ViewFilterDropDown", &format!("{cid}_ViewFilterDropDown"));
    }
    if c.attr(super::servers::VDIR_TYPES).is_some() {
        d.component("VDirTypeDropDown", &format!("{cid}_VDirTypeDropDown"));
    }
    create(cx, client_type, &d, Some(&cid));
    Ok(ListInfo { search_binding })
}

/// `FilterTextBox` of the list view's search bar with its watermark and auto complete extenders.
pub(super) fn filter_text_box(cx: &mut Ctx, lv: &Ctl, id: &str, service: &str) -> Res<()> {
    let lv_id = &lv.cid;
    let tip = lv.attr("SearchTextBoxToolTip").unwrap_or("");
    let watermark = lv.attr("SearchTextBoxWatermarkText").unwrap_or("");
    // `FilterTextBox.searchButtonToolTip` starts as `Strings.SearchButtonTooltip`
    let default_tip = cx.env.string("Strings", "SearchButtonTooltip")?;
    let search_tip = lv.attr("SearchButtonToolTip").unwrap_or(&default_tip);
    let max = lv.attr("SearchBarMaxLength").unwrap_or("256");
    let suggest = flag(lv, "EnableAutoSuggestion", false);
    let hidden_text = if watermark.is_empty() { "filter or search" } else { watermark };
    let clear = cx.theme("clear1x1.gif");
    cx.w.write(&format!("<table id='{id}_container' cellspacing='0' cellpadding='0' class='filterTextBoxContainer' role=\"presentation\" >"));
    cx.w.write("<tr>");
    cx.w.write("<td class='filterTextBoxTd'>");
    // the label for screen readers
    cx.w.add_attr("for", id);
    cx.w.add_attr("id", &format!("{id}_label"));
    cx.w.add_attr("class", "HiddenForScreenReader");
    cx.w.render_begin_tag("label");
    cx.w.write(&encode_text(hidden_text));
    cx.w.render_end_tag();
    // the text box
    cx.w.add_attr("name", &cname(id));
    cx.w.add_attr("type", "text");
    cx.w.add_attr("maxlength", max);
    cx.w.add_attr("id", id);
    if !tip.is_empty() {
        cx.w.add_attr("title", tip);
    }
    cx.w.add_attr("class", "filterTextBox");
    // `RecipientSlabControl.OnPreRender`, `ListView.OnPreRender` (only with a `LocalSearchViewModel`)
    if lv.attr("LocalSearchViewModel").is_some_and(|v| !v.is_empty()) {
        if !super::pickers::in_picker() {
            cx.w.add_attr("vm-ValidPropertyValueRange", &valid_values(lv));
        }
        cx.w.add_attr("data-type", lv.attr("LocalSearchViewModel").unwrap_or(""));
        cx.w.add_attr("data-control", "FilterTextBox");
        cx.w.add_attr("data-text", "{Text}");
        cx.w.add_attr("data-advancedSearch", "{AdvancedSearch, Mode=OneWay}");
        cx.w.add_attr("vm-SimpleSearchFields", lv.attr("vm-SimpleSearchFields").unwrap_or(""));
    } else if lv.attr(super::slabcode::RECIPIENT_SLAB).is_some() && !super::pickers::in_picker() {
        cx.w.add_attr("vm-ValidPropertyValueRange", &valid_values(lv));
    }
    if id.ends_with("_SearchBox") {
        cx.w.add_style_up("width", "100%");
    }
    cx.w.add_no_border();
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    cx.w.write("</td>");
    cx.w.write(&format!("<td class='filterIndicatorTd EnabledToolBarItem' id='{id}_indicatorTd'>"));
    // the search button
    cx.w.add_attr("id", &format!("{id}_SearchButton"));
    cx.w.add_attr("title", search_tip);
    cx.w.add_attr("onclick", "javascript:return false;");
    cx.w.add_attr_raw("href", &super::pickers::hash_href());
    cx.w.render_begin_tag("a");
    cx.w.add_attr("id", &format!("{id}_SearchButton_ImageSearchButton"));
    let button = if matches!(&lv.k, K::Ext(t) if t == "ecp:publicfolderslistview") { "Start" } else { "SearchDefault" };
    cx.w.add_attr("class", &format!(" {}", sprites::css_class(button).unwrap_or_default()));
    cx.w.add_attr("title", search_tip);
    cx.w.add_attr_raw("src", &clear);
    cx.w.add_attr("alt", search_tip);
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.add_attr("title", search_tip);
    cx.w.add_attr("class", "filterIndicatorImageAlter");
    cx.w.render_begin_tag("span");
    cx.w.write("&#9654;");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // extenders: the watermark, the auto complete (its web service method first)
    // `FilterTextBox` always has the watermark extender, whose `OnLoad` registers the submit statement. The automatic id is
    // `ctl03` in a list view's search bar; a picker's own box has one control more before it (lab: `MemberPicker.aspx`,
    // `SourcePublicFolderPicker.aspx`, `SecurityPrincipalPicker.aspx`), two in `RoleGroupPicker.aspx`
    let n = if id.ends_with("_SearchBox") {
        "ctl03"
    } else if cx.env.path.ends_with("/RoleGroupPicker.aspx") {
        "ctl05"
    } else {
        "ctl04"
    };
    cx.watermark_submit(false, n, &format!("{lv_id}_{n}"));
    if !watermark.is_empty() {
        let mut d = Desc::default();
        d.str("WatermarkCssClass", "TextBoxWatermark");
        d.str("WatermarkText", watermark);
        d.str("id", &format!("{lv_id}_ctl03"));
        create(cx, "AjaxControlToolkit.TextBoxWatermarkBehavior", &d, Some(id));
    }
    if suggest {
        let wsm = format!("{lv_id}_WebServiceMethod");
        let mut d = Desc::default();
        d.bool("AlwaysInvokeSave", false);
        d.str("ExceptionHandlerIDs", "");
        d.str("MethodName", "GetList");
        d.raw("ParameterNames", "7");
        d.raw("Parameters", "[]");
        d.str("ServiceUrl", &format!("{service}&workflow=GetSuggestion"));
        d.str("id", &wsm);
        create(cx, "WebServiceMethod", &d, None);
        let mut d = Desc::default();
        d.str("AutoSuggestionPropertyNames", lv.attr("AutoSuggestionPropertyNames").unwrap_or(""));
        d.str("AutoSuggestionPropertyValues", lv.attr("AutoSuggestionPropertyValues").unwrap_or(""));
        d.raw("CompletionInterval", "1000");
        d.bool("FixedMinimumPrefixLength", false);
        d.raw("MinimumPrefixLength", "2");
        d.str("id", &format!("{lv_id}_ctl04"));
        d.component("WebServiceMethod", &wsm);
        create(cx, "EcpAutoCompleteBehavior", &d, Some(id));
    }
    let mut d = Desc::default();
    d.str("ClearButtonToolTip", &cx.env.string("Strings", "ClearButtonTooltip")?);
    d.bool("EnableAutoSuggestion", suggest);
    d.str("SearchButtonToolTip", search_tip);
    create(cx, "FilterTextBox", &d, Some(id));
    cx.w.write("</td>");
    cx.w.write("</tr>");
    cx.w.write("</table>");
    Ok(())
}

/// `RecipientSlabControl.OnPreRender`: the values the advanced search accepts, lower-cased JSON.
fn valid_values(lv: &Ctl) -> String {
    // `dictValidRecTypes[RecipientFilterEditorFeatureSet]`; the property's default is the first enum member, `Contacts`
    let set = lv.attr(super::slabcode::FEATURE_SET).unwrap_or("Contacts");
    let kinds = match set {
        "DistributionGroups" => "mailnonuniversalgroup,mailuniversaldistributiongroup,mailuniversalsecuritygroup,dynamicdistributiongroup,groupmailbox",
        "Mailboxes" => "usermailbox,linkedmailbox,legacymailbox,remoteusermailbox",
        "ResourceMailboxes" => "roommailbox,equipmentmailbox",
        "SharedMailboxes" => "sharedmailbox",
        "Members" => "members",
        // the guest type needs the `ModernGroupsAllowAddingGuestInO365GroupMembership` flight (off)
        _ => "mailcontact,mailuser",
    };
    let mut out = format!(
        "[{{\"key\":\"emailaddresspolicyenabled\",\"value\":\"true,false\"}},{{\"key\":\"litigationholdenabled\",\"value\":\"true,false\"}},{{\"key\":\"umenabled\",\"value\":\"true,false\"}},{{\"key\":\"recipienttypedetails\",\"value\":\"{kinds}\"}}"
    );
    if set != "DistributionGroups" {
        // `CountryInfo.AllCountryInfos`: the code and the display name of each country
        let countries = super::countries::COUNTRIES.iter().flat_map(|(c, _, n)| [c.to_lowercase(), (*n).to_owned()]).collect::<Vec<_>>().join(",");
        out.push_str(&format!(",{{\"key\":\"countryorregion\",\"value\":\"{countries}\"}}"));
    }
    out.push(']');
    out
}

// ---- DetailsPane ----------------------------------------------------------------------------------------------------

pub(super) fn details_pane(cx: &mut Ctx, c: &Ctl, client_type: &str) -> Res<()> {
    cx.progress = true;
    let id = c.cid.clone();
    let Some(source) = c.attr("SourceID") else { return unsupported("DetailsPane without SourceID") };
    // the list view of the same naming container
    let list_id = format!("{}{}", id.rsplit_once('_').map_or("", |(p, _)| p).to_owned() + "_", source);
    let list_id = LIST_IDS.with(|l| l.borrow().iter().rev().find(|i| i.eq_ignore_ascii_case(&list_id)).cloned()).unwrap_or(list_id);
    let base = c.attr("BaseUrl").unwrap_or("");
    if base.is_empty() {
        return unsupported("DetailsPane without BaseUrl");
    }
    let class = match c.attr("CssClass") {
        Some(s) if !s.is_empty() => format!("{s} masterDetailsPane"),
        _ => "masterDetailsPane".to_owned(),
    };
    let loading = cx.env.string("Strings", "Loading")?;
    let no_perm = cx.env.string("Strings", "NoPermissionToView")?;
    cx.w.add_attr("id", &id);
    cx.w.add_attr("class", &class);
    if let Some(dock) = c.attr("dock") {
        cx.w.add_attr("dock", dock);
    }
    cx.w.render_begin_tag("div");
    let panel = |cx: &mut Ctx, n: &str, cls: &str| {
        cx.w.add_attr("id", &format!("{id}_{n}"));
        cx.w.add_attr("class", cls);
        cx.w.render_begin_tag("div");
        cx.w.render_end_tag();
    };
    panel(cx, "topEmptyPanel", "masterTopEmptyPane");
    panel(cx, "middleEmptyPanel", "masterMiddleEmptyPane");
    let commands = cmds::parse_commands(cx, c)?;
    let tb_id = format!("{id}_ToolBar");
    let has_toolbar = commands.iter().any(|m| m.visible);
    if has_toolbar {
        cx.w.add_attr("class", "ToolBarContainer");
        cx.w.render_begin_tag("div");
        cmds::render_toolbar(cx, &tb_id, "ListViewToolBar", &commands)?;
        cx.w.render_end_tag();
    }
    cx.w.add_attr("id", &format!("{id}_contentPanel"));
    cx.w.add_attr("class", c.attr("ContentPaneCssClass").filter(|s| !s.is_empty()).unwrap_or("masterDetailsContentPane"));
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &format!("{id}_loadingDiv"));
    cx.w.add_attr("class", "loadingDetails");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr_raw("src", &cx.theme("progress_sm.gif"));
    cx.w.add_attr("alt", &loading);
    cx.w.add_style("margin-top", "1px");
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    // `Literal`: pass through
    cx.w.write(&loading);
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{id}_detailsFrame"));
    cx.w.add_attr("frameborder", "0");
    // `HtmlGenericControl`: the style is one of the attributes, in insertion order
    cx.w.add_attr_raw("style", "width:100%;height:100%;display:none;");
    cx.w.add_attr("class", "detailsFrame");
    if cx.browser.is_ie() {
        let src = super::uplevel::blank_htm(cx);
        cx.w.add_attr("src", &src);
    }
    cx.w.render_begin_tag("Iframe");
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{id}_noPermissionDiv"));
    cx.w.add_attr("class", "noPermissionPane");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.write(&no_perm);
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    panel(cx, "bottomEmptyPanel", "masterBottomEmptyPane");
    cx.w.render_end_tag();

    // descriptor
    let mapping = |url: &str, ty: Option<&str>, cx: &Ctx| {
        format!(
            "{{\"__type\":\"TypeMapping:ECP\",\"BaseUrl\":{},\"InRole\":{},\"Type\":{}}}",
            json_dc(url),
            cx.url_access(url),
            ty.map_or("null".to_owned(), json_dc)
        )
    };
    let mut maps = Vec::new();
    {
        for m in &c.kids {
            if !matches!(&m.k, K::Ext(t) if t == "ecp:typemapping") {
                continue;
            }
            let u = m.attr("BaseUrl").unwrap_or("");
            if u.trim().is_empty() {
                return unsupported("TypeMapping without BaseUrl");
            }
            maps.push(mapping(u, m.attr("Type"), cx));
        }
    }
    let mut d = Desc::default();
    let type_prop = c.attr("TypeProperty").filter(|s| !s.trim().is_empty()).unwrap_or("Type");
    if type_prop != "Type" {
        d.str("TypeProperty", type_prop);
    }
    if let Some(a) = c.attr("ArgumentProperty").filter(|s| !s.trim().is_empty()) {
        d.str("ArgumentProperty", a);
    }
    d.raw("BaseTypeMapping", mapping(base, None, cx));
    d.raw("TypeMappings", format!("[{}]", maps.join(",")));
    for (k, n) in [("ContentPanel", "contentPanel"), ("LoadingDiv", "loadingDiv"), ("NoPermissionDiv", "noPermissionDiv"), ("TopEmptyPanel", "topEmptyPanel"), ("MiddleEmptyPanel", "middleEmptyPanel"), ("BottomEmptyPanel", "bottomEmptyPanel"), ("Frame", "detailsFrame")] {
        d.raw(k, format!("$get({})", js_json(&format!("{id}_{n}"))));
    }
    d.bool("ShowPaddingPanels", true);
    if flag(c, "SuppressFrameCache", false) {
        d.bool("SuppressFrameCache", true);
    }
    d.str("FrameTitle", c.attr("FrameTitle").unwrap_or("Details"));
    d.component("ListView", &list_id);
    if let Some(t) = c.attr("FrameTitle").filter(|t| !t.is_empty()) {
        d.str("FrameTitle", t);
    }
    if has_toolbar {
        d.component("Toolbar", &tb_id);
    }
    create(cx, client_type, &d, Some(&id));
    Ok(())
}

pub fn _unused(_: &Kind) {}
