//! The picker pop-ups (`Pickers/*.aspx`, `PreviewPicker.aspx`, `ServerPicker.aspx`...): the code behind `PickerForm : PopupForm : BaseForm`
//! and the controls of the page, `PickerContent` (search panel, list view, selection panel with the `WellControl`) and
//! `PickerContentWithDetails` (master/details list). Trace: `analysis/113-ecp-pickers-trace.md`.
//!

use super::ecp::{Desc, create, js_json};
use super::engine::{Ctl, Env, K, Res, encode_text, unsupported};
use super::render::Ctx;
use super::slab;

/// The refusal the HTTP layer answers as `BadQueryParameterException` (the `badqueryparameter` error page, 400).
pub const BAD_QUERY: &str = "bad query parameter";
/// The refusal answered as `BadRequestException` (the `badrequest` error page, 400).
pub const BAD_REQUEST: &str = "bad request";

const PICKER_FORM: &str = "Microsoft.Exchange.Management.ControlPanel.PickerForm";
const POPUP_FORM: &str = "Microsoft.Exchange.Management.ControlPanel.PopupForm";
/// `CustomizedADUserPickerForm : PickerForm` (no code of its own; its own client type).
const CUSTOM_AD_FORM: &str = "Microsoft.Exchange.Management.ControlPanel.CustomizedADUserPickerForm";
/// `PropertiesPickerForm : BaseForm`: a `Properties` that hosts a `PickerContent` and saves what was picked
/// (`Pickers/OptionalRPTsPicker.aspx`).
const PROPERTIES_PICKER: &str = "Microsoft.Exchange.Management.ControlPanel.PropertiesPickerForm";

/// Is `inherits` a form of this module (`PopupForm` and the `PickerForm`s the pages derive from)?
pub fn is_form(inherits: &str) -> bool {
    is_picker_form(inherits) || inherits == POPUP_FORM || inherits == PROPERTIES_PICKER
}

/// `PopupForm` and its `PickerForm`s: the data goes back to the opener ("OK", `PassingDataOnClient`); a
/// `PropertiesPickerForm` saves it itself.
pub fn is_popup_form(inherits: &str) -> bool {
    is_picker_form(inherits) || inherits == POPUP_FORM
}

/// `PickerForm` (has a `PickerContent` and a selection mode) as opposed to `PopupForm`.
pub fn is_picker_form(inherits: &str) -> bool {
    // `DeviceModelPicker : PickerForm` (its label: `codebehind::on_load`)
    inherits == PICKER_FORM || inherits == CUSTOM_AD_FORM || inherits == "Microsoft.Exchange.Management.ControlPanel.DeviceModelPicker"
}

pub fn known(tag: &str) -> bool {
    matches!(tag, "ecp:pickercontent" | "ecp:pickercontentwithdetails" | "ecp:staticbinding" | "ecp:querystringbinding" | "listview")
}

pub fn is_container(tag: &str) -> bool {
    matches!(tag, "ecp:pickercontent" | "ecp:pickercontentwithdetails")
}

/// `PickerSelectionType` (`Enum.Parse`, ignoring case): `Single` 0, `Multiple` 1.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mode(i32);

impl Mode {
    pub fn multiple(self) -> bool {
        self.0 == 1
    }
    /// `PickerSelectionType.ToString().ToLower()`: an undefined number is written as it is.
    pub fn name(self) -> String {
        match self.0 {
            0 => "single".to_owned(),
            1 => "multiple".to_owned(),
            n => n.to_string(),
        }
    }
}

/// `PickerForm.OnLoad`: `(PickerSelectionType)Enum.Parse(typeof(PickerSelectionType), Request["mode"] ?? "", true)`; an `ArgumentException`
/// (empty, unknown name) is a `BadQueryParameterException("mode")`.
pub fn parse_mode(env: &Env) -> Res<Mode> {
    let raw = env.query_value("mode").unwrap_or_default();
    // `Enum.Parse` trims the value and takes a comma separated list of names or numbers (OR-ed); an empty one is an `ArgumentException`
    let mut v: i32 = 0;
    let t = raw.trim();
    if t.is_empty() {
        return unsupported(BAD_QUERY);
    }
    for part in t.split(',') {
        let p = part.trim();
        let n = if p.eq_ignore_ascii_case("single") {
            0
        } else if p.eq_ignore_ascii_case("multiple") {
            1
        } else if let Ok(n) = p.parse::<i32>() {
            n
        } else {
            return unsupported(BAD_QUERY);
        };
        v |= n;
    }
    Ok(Mode(v))
}

/// The `PickerContent` of the page (`PickerForm.PickerContent`: the first one in the content panel, else a recursive search).
pub fn find_content(c: &Ctl) -> Option<&Ctl> {
    if matches!(&c.k, K::Ext(t) if is_container(t)) {
        return Some(c);
    }
    c.kids.iter().find_map(find_content)
}

/// `PickerContentWithDetails.AddDetails`: the list view and a `DetailsPane` side by side in `masterDetailsTable`.
fn master_details(cx: &mut Ctx, c: &Ctl, lv_id: &str, url: &str) -> Res<()> {
    cx.w.add_attr("class", "masterDetailsTable");
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_style_up("border-width", "0px");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "rolePickerListCell");
    cx.w.add_attr("valign", "top");
    cx.w.render_begin_tag("td");
    picker_list_div(cx, lv_id);
    cx.w.render_end_tag();
    cx.w.add_attr("class", "rolePickerDetailsCell");
    cx.w.render_begin_tag("td");
    // a `DetailsPane` with `SuppressFrameCache`, `CssClass = rolePickerDetailsPane`, `SourceID` the list view, `FrameTitle = Strings.ViewDetails`
    let pane = Ctl {
        k: K::Ext("ecp:detailspane".to_owned()),
        id: Some("DetailedContent".to_owned()),
        cid: format!("{}_DetailedContent", c.cid),
        attrs: vec![
            ("SuppressFrameCache".to_owned(), "true".to_owned()),
            ("CssClass".to_owned(), "rolePickerDetailsPane".to_owned()),
            ("SourceID".to_owned(), "pickerListView".to_owned()),
            ("BaseUrl".to_owned(), resolve_client_url(cx.env, url)),
            ("FrameTitle".to_owned(), cx.env.string("Strings", "ViewDetails")?),
        ],
        kids: Vec::new(),
        visible: true,
    };
    slab::details_pane(cx, &pane, "DetailsPane")?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}

fn flag(c: &Ctl, name: &str, default: bool) -> bool {
    c.attr(name).map_or(default, |v| v.eq_ignore_ascii_case("true"))
}

/// A query value the way `HttpContext.Current.Request.QueryString[name]` gives it.
fn query_is(env: &Env, name: &str, want: &str) -> bool {
    env.query_value(name).as_deref() == Some(want)
}

/// The `PickerForm` descriptor additions: `SelectionMode` and the `PickerContent` component (`PickerForm.BuildScriptDescriptor`).
pub fn form_descriptor(cx: &Ctx, tree: &Ctl, d: &mut Desc) -> Res<()> {
    let mode = parse_mode(cx.env)?;
    d.str("SelectionMode", &mode.name());
    if let Some(pc) = find_content(tree) {
        d.component("PickerContent", &pc.cid);
    }
    Ok(())
}

/// Set by `codebehind::on_load` on the `PickerContent` of a `PropertiesPickerForm`.
pub const NO_STATUS: &str = "data-ex-nostatus";

const CONTENT_ATTRS: [&str; 16] = [
    "selectionmode", NO_STATUS,
    "serviceurl", "skinid", "hidesearchpanel", "supportasyncgetlist", "nameproperty", "returnidentities", "hascustomizedfilter", "sortproperty", "clientsort", "showheader",
    "identityproperty", "searchbarmaxlength", "detailsurl", "detailsproperty",
];

/// One filter binding of a `PickerContent` (`FilterParameters`): `(name, JavaScript)`; `None` is a `QueryStringBinding` without a value
/// that `PickerContent.OnPreRender` leaves out.
fn binding(cx: &Ctx, b: &Ctl, tag: &str) -> Res<Option<(String, String)>> {
    let name = b.attr("Name").unwrap_or("").to_owned();
    let value = match tag {
        "ecp:querystringbinding" => {
            let field = b.attr("QueryStringField").unwrap_or("");
            match cx.env.query_value(field) {
                Some(v) => v,
                None if flag(b, "Optional", false) => return Ok(None),
                None => return unsupported(BAD_QUERY),
            }
        }
        _ => b.attr("DefaultValue").unwrap_or("").to_owned(),
    };
    // `TargetType`: a string stays a string, a Boolean is converted (`DeviceTypePicker.aspx`)
    let js = match b.attr("TargetType") {
        None | Some("System.String") => super::shell::json_dc(&value),
        Some("System.Boolean") if value.eq_ignore_ascii_case("true") => "true".to_owned(),
        Some("System.Boolean") if value.eq_ignore_ascii_case("false") => "false".to_owned(),
        Some(t) => return unsupported(format!("StaticBinding TargetType {t}")),
    };
    Ok(Some((name, format!("new StaticBinding({js})"))))
}

fn filter_bindings(cx: &Ctx, c: &Ctl, group: bool) -> Res<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    for k in &c.kids {
        let K::Ext(t) = &k.k else { continue };
        match t.as_str() {
            "filterparameters" => out.extend(filter_bindings(cx, k, group)?),
            "ecp:staticbinding" | "ecp:querystringbinding" => {
                let name = k.attr("Name").unwrap_or("");
                // The `groupPicker=g` query picks `AllowedGroupRecipients` (renamed `AllowedRecipients`) over `AllowedRecipients`
                if (group && name == "AllowedRecipients") || (!group && name == "AllowedGroupRecipients") {
                    continue;
                }
                if let Some((n, js)) = binding(cx, k, t)? {
                    out.push((if group && n == "AllowedGroupRecipients" { "AllowedRecipients".to_owned() } else { n }, js));
                }
            }
            "ecp:identityparameterbinding" => return unsupported("IdentityParameterBinding in a picker"),
            _ => {}
        }
    }
    Ok(out)
}

/// `PickerContent` (and `PickerContentWithDetails`).
pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    if matches!(tag, "ecp:staticbinding" | "ecp:querystringbinding" | "listview") {
        return Ok(());
    }
    // `ResolveClientUrl` of a control in a template of a naming container (`asp:LoginView`) is relative to the page, not to the master (lab: `SecurityPrincipalPicker.aspx`)
    let direct = c.id.as_deref().is_some_and(|id| c.cid == format!("{}_{id}", super::dialog::PLACEHOLDER));
    set_hash_href(cx.env, direct);
    IN_PICKER.with(|p| p.set(true));
    let r = render_content(cx, c, tag);
    IN_PICKER.with(|p| p.set(false));
    HASH_HREF.with(|h| h.borrow_mut().clear());
    r
}

fn render_content(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    let details_url = c.attr("DetailsUrl").unwrap_or("");
    // Without a `DetailsUrl` the list view alone
    let details = tag == "ecp:pickercontentwithdetails" && !details_url.is_empty();
    // the markup attributes the control has no property for are written on its `div` (`WebControl.Attributes`; lab: `HelpId` of `PreviewPicker.aspx`)
    let extra: Vec<(&str, &str)> = c.attrs.iter().filter(|(k, _)| !CONTENT_ATTRS.contains(&k.to_ascii_lowercase().as_str()) && !k.contains('\u{0}')).map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mode = parse_mode(cx.env)?;
    let cid = c.cid.clone();
    let hide_search = flag(c, "HideSearchPanel", false);
    let supports_async = flag(c, "SupportAsyncGetList", false);
    let url_raw = c.attr("ServiceUrl").unwrap_or("");
    if url_raw.is_empty() && !hide_search {
        return unsupported("PickerContent without a ServiceUrl and a search panel");
    }
    if url_raw.is_empty() {
        return unsupported("PickerContent without a ServiceUrl");
    }
    let url = slab::service_url(url_raw);
    let allow_typing = query_is(cx.env, "allowtyping", "t");
    let group = query_is(cx.env, "groupPicker", "g");
    let show_well = mode.multiple() || allow_typing;
    let details_prop = c.attr("DetailsProperty").unwrap_or("");
    let ls_id = format!("{cid}_webServiceListSource");
    let lv_id = format!("{cid}_pickerListView");
    let search_id = format!("{cid}_txtSearch");
    let name_prop = c.attr("NameProperty").unwrap_or("DisplayName");
    let identity_prop = c.attr("IdentityProperty").unwrap_or("Identity");
    let rtl = cx.env.is_rtl();

    // the list view of the page: the `ListView` element of the markup (its attributes), else the defaults of the constructor
    let own_lv = c.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "listview"));
    if own_lv.is_some() && details {
        return unsupported("PickerContentWithDetails with a ListView element");
    }
    let allow_sorting = true;
    let cols = slab::columns(cx, c, allow_sorting)?;
    let sort_prop = match c.attr("SortProperty") {
        Some(p) => Some(p.to_owned()),
        None => cols.iter().find(|k| !k.sort.is_empty()).map(|k| k.sort.clone()),
    };
    let client_sort = supports_async || flag(c, "ClientSort", false);
    let show_header = flag(c, "ShowHeader", true);

    let mut features: u32 = 0x100 | 0x10;
    if show_header {
        features |= 0x20;
    }
    if (mode.multiple() || supports_async) && c.attr(NO_STATUS).is_none() {
        features |= 4;
    }
    if mode.multiple() {
        features |= 0x40;
    }
    // markup: the container, the list source, the search panel, the content panel, the bottom panel
    cx.w.add_attr("id", &cid);
    cx.w.add_attr("class", "pickerContainer");
    for (k, v) in extra {
        cx.w.add_attr(k, v);
    }
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &ls_id);
    cx.w.add_attr("name", &super::slab::cname(&ls_id));
    cx.w.add_attr("type", "hidden");
    cx.w.add_attr("value", "");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    let mut method_params = String::new();
    let mut filter_desc: Vec<String> = Vec::new();
    let mut details_desc: Vec<String> = Vec::new();
    let mut list_desc: Vec<String> = Vec::new();
    if !hide_search {
        // `FilterTextBox` in the search panel
        cx.w.add_attr("id", &format!("{cid}_searchPanel"));
        cx.w.add_attr("class", "searchPanel");
        cx.w.render_begin_tag("div");
        cx.w.add_attr("cellspacing", "0");
        cx.w.collapse();
        cx.w.add_attr("cellpadding", "0");
        cx.w.add_width("100%");
        cx.w.render_begin_tag("table");
        cx.w.render_begin_tag("tr");
        cx.w.add_attr("class", "pickerFilterCell");
        cx.w.render_begin_tag("td");
        let mark = cx.startup.len();
        let ft = Ctl { k: K::Text(String::new()), id: None, cid: cid.clone(), attrs: c.attr("SearchBarMaxLength").map(|m| vec![("SearchBarMaxLength".to_owned(), m.to_owned())]).unwrap_or_default(), kids: Vec::new(), visible: true };
        slab::filter_text_box(cx, &ft, &search_id, &url)?;
        // the descriptor of the text box follows the one of the list source (control order)
        filter_desc = cx.startup.split_off(mark);
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        method_params.push_str(&format!("\"SearchText\":new ComponentBinding('{search_id}','text')"));
    }
    if flag(c, "HasCustomizedFilter", false) {
        if !method_params.is_empty() {
            method_params.push(',');
        }
        method_params.push_str(&format!("\"CustomizedFilters\":new ComponentBinding('{cid}','CustomizedFilters')"));
    }
    cx.w.add_attr("id", &format!("{cid}_pickerContentPanel"));
    cx.w.add_attr("class", "contentPanel");
    cx.w.render_begin_tag("div");
    if let Some(lv) = own_lv {
        // the `ListView` element of the markup sets properties of the picker's list view (its tool bar, search box and commands)
        let mut attrs = lv.attrs.clone();
        attrs.push(("ShowTitle".to_owned(), "false".to_owned()));
        attrs.push(("ServiceUrl".to_owned(), url_raw.to_owned()));
        if !attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("NameProperty")) {
            attrs.push(("NameProperty".to_owned(), name_prop.to_owned()));
        }
        let mut kids = lv.kids.clone();
        kids.extend(c.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if t == "ecp:columnheader")).cloned());
        let lvc = Ctl { k: K::Ext("ecp:listview".to_owned()), id: Some("pickerListView".to_owned()), cid: lv_id.clone(), attrs, kids, visible: true };
        let m = cx.startup.len();
        let info = slab::list_view_in(cx, &lvc, "ListView", Some(&slab::InPicker { source_id: &ls_id, features }))?;
        list_desc = cx.startup.split_off(m);
        if let Some(b) = info.search_binding {
            if !method_params.is_empty() {
                method_params.push(',');
            }
            method_params.push_str(&b);
        }
    } else if details {
        let m = cx.startup.len();
        master_details(cx, c, &lv_id, details_url)?;
        details_desc = cx.startup.split_off(m);
    } else {
        picker_list_div(cx, &lv_id);
    }
    cx.w.render_end_tag();
    for (n, js) in filter_bindings(cx, c, group)? {
        if !method_params.is_empty() {
            method_params.push(',');
        }
        method_params.push_str(&format!("{}:{js}", js_json(&n)));
    }
    cx.w.add_attr("id", &format!("{cid}_bottom"));
    cx.w.add_attr("class", "bottom");
    cx.w.render_begin_tag("div");
    if !details_prop.is_empty() {
        return unsupported("PickerContent DetailsProperty");
    }
    if show_well {
        selection_panel(cx, &cid, &cx.env.string("Strings", "PickerFormItemsButtonText")?)?;
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    // script descriptors, in control order: the list source (with its `WebServiceMethod`), the search box, the list view, the well, the picker
    let sort_params = if show_header && !client_sort {
        format!("\"Direction\":new ComponentBinding('{lv_id}','SortDirection'),\"PropertyName\":new ComponentBinding('{lv_id}','SortProperty')")
    } else {
        String::new()
    };
    let refresh_id = format!("{ls_id}_Refresh");
    let mut d = Desc::default();
    d.bool("AlwaysInvokeSave", false);
    d.str("ExceptionHandlerIDs", "");
    d.str("MethodName", "GetList");
    d.raw("ParameterNames", "7");
    d.raw("Parameters", format!("[new DataContractBinding(Object,{{{method_params}}}),new DataContractBinding(Object,{{{sort_params}}})]"));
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
    d.component("RefreshWebServiceMethod", &refresh_id);
    create(cx, "WebServiceListSource", &d, Some(&ls_id));
    cx.startup.append(&mut filter_desc);
    let mut d = Desc::default();
    d.raw("Columns", format!("[{}]", cols.iter().map(|k| k.js(rtl)).collect::<Vec<_>>().join(",")));
    d.str("EmptyDataText", &cx.env.string("Strings", "ListViewEmptyDataText")?);
    d.raw("Features", features.to_string());
    d.raw("InlineEditMaxLength", "0");
    if identity_prop != "Identity" {
        d.str("IdentityProperty", identity_prop);
    }
    if name_prop != "Name" {
        d.str("NameProperty", name_prop);
    }
    if let Some(s) = &sort_prop {
        d.str("SortProperty", s);
    }
    d.component("DataSource", &ls_id);
    if own_lv.is_some() {
        cx.startup.append(&mut list_desc);
    } else {
        create(cx, "ListView", &d, Some(&lv_id));
    }
    cx.startup.append(&mut details_desc);
    if show_well {
        let mut d = Desc::default();
        d.str_nonempty("DisplayProperty", if cols.is_empty() { "DisplayName" } else { name_prop });
        d.str_nonempty("IdentityProperty", identity_prop);
        d.str_nonempty("RemoveLinkText", &cx.env.string("Strings", "WellControlRemoveLinkText")?);
        create(cx, "WellControl", &d, Some(&format!("{cid}_wellControl")));
    }
    // PickerContent.BuildScriptDescriptor
    let mut d = Desc::default();
    d.raw("AddButton", format!("$get(\"{cid}_btnAddItem\")"));
    d.raw("BottomPanel", format!("$get(\"{cid}_bottom\")"));
    d.raw("ContentPanel", format!("$get(\"{cid}_pickerContentPanel\")"));
    d.raw("DetailsPanel", format!("$get(\"{cid}_detailsPanel\")"));
    d.raw("DetailsTextBox", format!("$get(\"{cid}_detailsTextBox\")"));
    if details {
        d.bool("IsMasterDetailed", true);
    }
    if flag(c, "ReturnIdentities", false) {
        d.bool("ReturnIdentities", true);
    }
    if allow_typing {
        d.bool("AllowTyping", true);
    }
    d.raw("SearchPanel", format!("$get(\"{cid}_searchPanel\")"));
    d.str("SpriteSrc", &cx.theme("clear1x1.gif"));
    d.raw("WrapperControl", format!("$get(\"{}\")", wrapper_id(cx)));
    d.component("Form", "aspnetForm");
    d.component("ListSource", &ls_id);
    d.component("ListView", &lv_id);
    if !hide_search {
        d.component("FilterTextBox", &search_id);
    }
    if show_well {
        d.component("WellControl", &format!("{cid}_wellControl"));
    }
    create(cx, "PickerContent", &d, Some(&cid));
    Ok(())
}

/// `PickerForm.OnPreRender`: `PickerContent.WrapperControlID = ContentPanel.ClientID`.
fn wrapper_id(_cx: &Ctx) -> String {
    format!("{}_contentPanel", super::dialog::PLACEHOLDER)
}

/// The empty list view `div` (the script control fills it).
pub(super) fn picker_list_div(cx: &mut Ctx, id: &str) {
    cx.w.add_attr("id", id);
    cx.w.add_attr("class", "pickerListView ListView");
    cx.w.add_attr("role", "application");
    cx.w.list_view_size(None);
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
}

/// `PickerContent.CreateChildControls`: the selection panel with the add button and the well.
pub(super) fn selection_panel(cx: &mut Ctx, cid: &str, add_text: &str) -> Res<()> {
    cx.w.add_attr("id", &format!("{cid}_selectionPanel"));
    cx.w.add_attr("class", "selectionPanel");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_width("100%");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "selectButtonCell");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{cid}_btnAddItem"));
    cx.w.add_attr("type", "button");
    cx.w.add_attr("onClick", "javascript:return false;");
    cx.w.add_attr("class", "selectbutton");
    cx.w.render_begin_tag("button");
    cx.w.write(&encode_text(add_text));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.add_attr("class", "wellContainerCell");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("class", "wellWrapperTable");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{cid}_wellControl"));
    cx.w.add_attr("class", "wellControl");
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    Ok(())
}


/// The client type of the form (`ClientScriptResource` of the code-behind class), `None` for a plain `BaseForm`.
pub fn client_type(inherits: &str) -> Option<&'static str> {
    match inherits {
        PICKER_FORM | "Microsoft.Exchange.Management.ControlPanel.DeviceModelPicker" => Some("PickerForm"),
        CUSTOM_AD_FORM => Some("CustomizedADUserPickerForm"),
        POPUP_FORM => Some("PopupForm"),
        _ => None,
    }
}

/// `BaseForm.ShowHeader` (default true; `PickerForm` sets false in its constructor).
pub fn show_header(frame: &Ctl) -> bool {
    frame.attr("ShowHeader").map_or(!frame.attr("Inherits").is_some_and(is_picker_form), |v| v.eq_ignore_ascii_case("true"))
}

/// `PickerForm.OnPreRender`: a header without a caption gets ` noCap` after `sHdr`.
pub fn no_caption(frame: &Ctl) -> &'static str {
    if frame.attr("Inherits").is_some_and(is_picker_form) && frame.attr("Caption").is_none_or(str::is_empty) { " noCap" } else { "" }
}

/// `PickerForm` constructor and `OnLoad`: the defaults of the form and the `mode` of the query.
pub fn page_load(env: &Env, inherits: &str, attrs: &mut Vec<(String, String)>) -> Res<()> {
    if let Some(why) = refused_feature(env.path) {
        return unsupported(why);
    }
    if inherits == PROPERTIES_PICKER {
        parse_mode(env)?;
        if !attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("HideFieldValidationAssistant")) {
            attrs.push(("HideFieldValidationAssistant".to_owned(), "true".to_owned()));
        }
    }
    if is_picker_form(inherits) {
        parse_mode(env)?;
        if !attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("ShowHeader")) {
            attrs.push(("ShowHeader".to_owned(), "false".to_owned()));
        }
        if !attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("HideFieldValidationAssistant")) {
            attrs.push(("HideFieldValidationAssistant".to_owned(), "true".to_owned()));
        }
    }
    Ok(())
}

thread_local! {
    /// The `href` of `#` links (`ResolveClientUrl("#")`) inside a `PickerContent`: the page's directory is below the controls' directory (lab:
    /// `../#` on `Pickers/*.aspx`, `#` on slabs).
    static HASH_HREF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Sets the `href` of `#` links while it lives.
pub(super) struct HashHref(String);

impl HashHref {
    pub(super) fn set(href: &str) -> HashHref {
        HashHref(HASH_HREF.with(|h| std::mem::replace(&mut *h.borrow_mut(), href.to_owned())))
    }
}

impl Drop for HashHref {
    fn drop(&mut self) {
        HASH_HREF.with(|h| *h.borrow_mut() = std::mem::take(&mut self.0));
    }
}

/// The `href` of a `#` link of the control being rendered.
pub(super) fn hash_href() -> String {
    HASH_HREF.with(|h| {
        let h = h.borrow();
        if h.is_empty() { "#".to_owned() } else { h.clone() }
    })
}

thread_local! {
    static IN_PICKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Is a `PickerContent` being rendered?
pub(super) fn in_picker() -> bool {
    IN_PICKER.with(std::cell::Cell::get)
}

fn set_hash_href(env: &Env, direct: bool) {
    // the directories of the page below `/ecp/`
    let p = env.path.strip_prefix("/ecp/").or_else(|| env.path.strip_prefix("/ECP/")).unwrap_or("");
    let depth = p.matches('/').count();
    HASH_HREF.with(|h| *h.borrow_mut() = if depth == 0 || !direct { String::new() } else { format!("{}#", "../".repeat(depth)) });
}

/// `BaseForm.ReadOnly` (the page directive's `ReadOnly="true"`): the buttons panel is in the `ReadOnly` state.
pub fn read_only(frame: &Ctl) -> bool {
    frame.attr("ReadOnly").is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// `Control.ResolveClientUrl("~/x")`: app relative, written relative to the directory of the request (`UrlPath.MakeRelative`).
fn resolve_client_url(env: &Env, url: &str) -> String {
    let Some(rest) = url.strip_prefix("~/") else { return url.to_owned() };
    let p = env.path.strip_prefix("/ecp/").or_else(|| env.path.strip_prefix("/ECP/")).unwrap_or("");
    let dirs: Vec<&str> = p.split('/').collect::<Vec<_>>().split_last().map_or_else(Vec::new, |(_, d)| d.to_vec());
    let target: Vec<&str> = rest.split('/').collect();
    let mut common = 0;
    while common < dirs.len() && common + 1 < target.len() && dirs[common].eq_ignore_ascii_case(target[common]) {
        common += 1;
    }
    format!("{}{}", "../".repeat(dirs.len() - common), target[common..].join("/"))
}

/// Pickers of features exmail does not have (no cmdlets behind them): the page is refused, like a role failure would, never shown with made-up data.
/// The pages exist in the original; the features are Unified Messaging (`UMMailbox`, `FindMe`, `RecordGreeting`), Office 365 groups
/// (`UnifiedGroup*`, `GroupMailbox`), Exchange Online Protection (`MasterAccountPicker`, `FFO`), cross-premise / hybrid (`EsoPicker`),
/// data loss prevention (`DLPPolicy`), database availability groups, the database maintenance scheduler, the certificate and email address policy
/// previews.
pub fn refused_feature(path: &str) -> Option<&'static str> {
    let p = path.to_ascii_lowercase();
    let p = p.strip_prefix("/ecp/").unwrap_or(&p);
    match p {
        "pickers/ummailboxpicker.aspx" | "ruleseditor/findme.aspx" | "ruleseditor/recordgreeting.aspx" | "pickers/umautoattendantpicker.aspx" | "pickers/umdialplanpicker.aspx" | "pickers/umipgatewaypicker.aspx"
        | "pickers/ummailboxpolicypicker.aspx" | "pickers/umdialingrulegrouppicker.aspx" | "pickers/ongoingumdialingrulegrouppicker.aspx" => Some("Unified Messaging is not implemented"),
        "hybrid/hybriddomainpicker.aspx" => Some("hybrid configuration is not implemented"),
        "dlppolicy/sensitiveinformationpicker.aspx" => Some("data loss prevention is not implemented"),
        "pickers/unifiedgroupmemberpicker.aspx" | "pickers/unifiedgroupownerpicker.aspx" | "pickers/unifiedgroupsenderspicker.aspx" => Some("Office 365 groups are not implemented"),
        "pickers/masteraccountpicker.aspx" => Some("Exchange Online Protection master accounts are not implemented"),
        "pickers/esopicker.aspx" => Some("cross-premise (hybrid) pickers are not implemented"),
        "dlppolicy/policypicker.aspx" => Some("data loss prevention is not implemented"),
        "pickers/mailboxserverpickerformanagedagmember.aspx" => Some("database availability groups are not implemented"),
        "dbmgmt/databasescheduler.aspx" => Some("the database maintenance scheduler is not implemented"),
        "certmgmt/serverpicker.aspx" => Some("certificate management is not implemented"),
        "emailaddresspolicy/previewpicker.aspx" => Some("email address policies are not implemented"),
        _ => None,
    }
}
