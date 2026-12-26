//! The data controls of the property pages: `WebServiceDropDown` and `EcpCollectionEditor` (with its `ListSource`, `ListView` and
//! `ToolBar`). Ported from `Microsoft.Exchange.Management.ControlPanel.WebControls` (`WebServiceDropDown`, `EcpCollectionEditor`,
//! `RemoveCommand`) and `Microsoft.Exchange.Management.ControlPanel` (`WebServiceMethod`). The rendering of the `select` and the
//! hidden field is taken from the lab capture of `EditMailbox.aspx`.

use super::cmds::{self, Command};
use super::ecp::{Desc, create};
use super::engine::{Ctl, Res, encode_text};
use super::inputs::resolve_client_url;
use super::render::{Ctx, render as render_ctl, uid_in};
use super::slab::{columns, service_url};

/// Attributes that are properties of the control, not markup.
fn is_property(name: &str, props: &[&str]) -> bool {
    props.iter().any(|p| p.eq_ignore_ascii_case(name))
}

fn flag(c: &Ctl, name: &str, default: bool) -> bool {
    c.attr(name).map_or(default, |v| v.eq_ignore_ascii_case("true"))
}

/// `WebServiceMethod.BuildScriptDescriptor` of a `GetList` refresh (`WebServiceDropDown.UpdateParameters`).
fn refresh_method(cx: &mut Ctx, id: &str, url: &str, method: &str, sort: &str) {
    let mut d = Desc::default();
    d.bool("AlwaysInvokeSave", false);
    d.str("ExceptionHandlerIDs", "");
    d.str("MethodName", method);
    d.raw("ParameterNames", "7");
    let sorting = if sort.is_empty() { "{}".to_owned() } else { format!("{{\"PropertyName\":new StaticBinding({}),\"Direction\":new StaticBinding(0)}}", super::ecp::js_json(sort)) };
    d.raw("Parameters", format!("[new DataContractBinding(Object,{{}}),new DataContractBinding(Object,{sorting})]"));
    d.str("ServiceUrl", &service_url(url));
    d.str("id", id);
    create(cx, "WebServiceMethod", &d, None);
}

/// `WebServiceDropDown`: a `select` whose entries the client fills from the service. With `RefreshProperties` the client reloads it
/// through a `WebServiceMethod` child; otherwise the page asks the service while it renders and passes the answer as `Results`.
pub fn web_service_drop_down(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let url = c.attr("ServiceUrl").unwrap_or("");
    let allowed = c.attr("SetRoles").is_none_or(|r| r.is_empty() || cx.env.roles.is_in_any_role(r)) && !url.is_empty();
    let refresh = c.attr("RefreshProperties").unwrap_or("");
    let method = c.attr("WebServiceMethodName").unwrap_or("GetList");
    let sort = c.attr("SortProperty").unwrap_or("");
    let refresh_id = format!("{}_WebServiceDropDownRefresh", c.cid);

    cx.w.add_attr("role", "combobox");
    cx.w.add_attr("name", &uid_in(cx, c));
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "serviceurl", "sortproperty", "refreshproperties", "webservicemethodname", "initialvalue", "sortdirection", "skinid"]);
    cx.w.render_begin_tag("select");
    cx.w.render_end_tag();

    let mut d = Desc::default();
    let mut results = None;
    if allowed && refresh.is_empty() {
        // `ServiceUrl.ServiceInstance.GetList(null, sortOptions)`
        let q = url.split_once('?').map_or("", |(_, q)| q);
        // a typed service (`ManagementScopes.svc`): `GetList(null, null)`
        results = if url.contains(".svc") && !url.contains('?') {
            (cx.env.preload)("DssCall", url.trim_start_matches("~/").trim_start_matches("/ecp/"), "GetList", "{\"filter\":null,\"sort\":null}")
        } else {
            (cx.env.preload)("GetList", q, sort, "0")
        };
    }
    if let Some(r) = &results {
        d.raw("Results", r.clone());
    }
    // For accepted domains the `Text` of the first `Selected` item (the default domain)
    let mut initial = c.attr("InitialValue").filter(|v| !v.is_empty()).map(str::to_owned);
    if initial.is_none()
        && let Some(r) = &results
        && let Ok(j) = serde_json::from_str::<serde_json::Value>(r)
        && j.get("__type").and_then(|t| t.as_str()) == Some("AcceptedDomainResults:ECP")
    {
        initial = j.get("Output").and_then(|o| o.as_array()).and_then(|o| o.iter().find(|x| x.get("Selected").and_then(serde_json::Value::as_bool) == Some(true))).and_then(|x| x.get("Text")).and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(str::to_owned);
    }
    if let Some(v) = &initial {
        d.str("InitialValue", v);
    }
    if allowed && !refresh.is_empty() {
        d.str("RefreshProperties", refresh);
        d.component("RefreshWebServiceMethod", &refresh_id);
    }
    create(cx, "WebServiceDropDown", &d, Some(&c.cid));
    if allowed && !refresh.is_empty() {
        refresh_method(cx, &refresh_id, url, method, sort);
    }
    Ok(())
}

/// Properties of `EcpCollectionEditor` (and its subclass) that markup sets; any other attribute is written to the `div`.
const EDITOR_PROPS: [&str; 24] = [
    "id", "skinid", "wholelisteditorurl", "allowsorting", "pickerformurl", "editcommandurl", "readonly", "dialogwidth", "dialogheight", "addcommanddialogwidth", "addcommanddialogheight", "editcommanddialogwidth",
    "editcommanddialogheight", "valueproperty", "viewdetailscommandurl", "splitaddremove", "disableremove", "emptydatatext", "listviewcssclass", "ignorecasewhencomparison", "isusingowapeoplepicker", "keeporderchange",
    "showlistviewheader", "pickercallertype",
];

/// `EcpCollectionEditor`: the hidden `ListSource` field and a `ListView` with the tool bar of the editor's commands.
///
/// `email` is `EmailAddressCollectionEditor : EcpCollectionEditor` (constructor: `DialogWidth = 600`, `ListViewCssClass =
/// "MailAddressCollectionEditorListView"`; client type `EmailAddressCollectionEditor`).
/// The value of `attr` in the `Fixed.skin` entry of `tag` with the `SkinID` (ASP.NET applies a theme's skin properties to a control of that
/// type and skin id; the file is the operator's own, read at run time).
pub(super) fn skin_value(cx: &Ctx, tag: &str, skin_id: Option<&str>, attr: &str) -> Option<String> {
    let id = skin_id?;
    let text = std::fs::read_to_string(cx.env.client_dir.join("App_Themes/Default/Fixed.skin")).ok()?;
    let line = text.lines().find(|l| l.contains(&format!("ecp:{tag} ")) && l.contains(&format!("SkinID=\"{id}\"")))?;
    let key = format!("{attr}=\"");
    let i = line.find(&key)? + key.len();
    let j = line[i..].find('"')?;
    Some(line[i..i + j].to_owned())
}

pub fn collection_editor(cx: &mut Ctx, c: &Ctl, email: bool) -> Res<()> {
    // `Control.ResolveClientUrl` is relative to the directory of the control that declares the editor: in a master page of another
    // directory the `#` links of its tool bar lead there (lab `MyGroups/NewDistributionGroup.aspx`: `../UsersGroups/#`)
    let _master = c.attr(super::codebehind::MASTER_HASH).map(super::pickers::HashHref::set);
    editor(cx, c, email)
}

fn editor(cx: &mut Ctx, c: &Ctl, email: bool) -> Res<()> {
    let read_only = flag(c, "ReadOnly", false);
    let whole = c.attr("WholeListEditorUrl").unwrap_or("");
    let edit_url = c.attr("EditCommandUrl").unwrap_or("");
    let picker = c.attr("PickerFormUrl").unwrap_or("");
    let ds_id = format!("{}_DataSource", c.cid);
    let lv_id = format!("{}_listview", c.cid);
    let tb_id = format!("{lv_id}_ToolBar");

    // AddAttributesToRender
    if read_only {
        cx.w.add_attr("readonly", "readonly");
    }
    // A skin belongs to one control type
    let tag = if email { "EmailAddressCollectionEditor" } else { "EcpCollectionEditor" };
    let skin_class = skin_value(cx, tag, c.attr("SkinID"), "CssClass").or_else(|| c.attr("CssClass").map(str::to_owned)).unwrap_or_default();
    let mut class = format!("EcpCollectionEditor {skin_class}");
    if read_only && c.attr("ViewDetailsCommandUrl").is_none_or(str::is_empty) {
        class.push_str(" EcpCollectionEditorReadOnly");
    }
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("class", &class);
    super::engine::add_markup_attrs(&mut cx.w, c, &EDITOR_PROPS.iter().chain(&["cssclass", "runat", "width", "height", super::codebehind::OWA_PICKER_CALLER, super::codebehind::MASTER_HASH]).copied().collect::<Vec<_>>());
    let tag = if email { "EmailAddressCollectionEditor" } else { "EcpCollectionEditor" };
    for name in ["Height", "Width"] {
        if let Some(v) = skin_value(cx, tag, c.attr("SkinID"), name).or_else(|| c.attr(name).map(str::to_owned)) {
            cx.w.add_style_up(&name.to_ascii_lowercase(), &v);
        }
    }
    cx.w.render_begin_tag("div");

    // ListSource
    cx.w.add_attr("id", &ds_id);
    cx.w.add_attr("name", &uid_in(cx, &Ctl { id: Some("DataSource".into()), cid: ds_id.clone(), ..c.clone() }));
    cx.w.add_attr("type", "hidden");
    cx.w.add_attr("value", "");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    create(cx, "ListSource", &Desc::default(), Some(&ds_id));

    // the commands: InitListviewCommandCollection
    let mut commands: Vec<Command> = Vec::new();
    let roles = c.attr("SetRoles").unwrap_or("");
    let allowed = roles.is_empty() || cx.env.roles.is_in_any_role(roles);
    if !whole.is_empty() {
        let alt = cx.env.string("Strings", "EditCommandText")?;
        commands.push(Command::plain("", "SelectionIndependent", &format!("$find('{}').editWholeListCommand();", c.cid), &alt, "ToolBarProperties"));
    } else if !read_only {
        let add_alt = cx.env.string("Strings", "CollectionEditorAddText")?;
        if allowed {
            commands.push(Command::plain("Add", "SelectionIndependent", &format!("$find('{}').addCommand();", c.cid), &add_alt, "MetroAdd"));
        }
        if !edit_url.is_empty() && allowed {
            let alt = c.attr("EditCommandImgAltText").map_or_else(|| cx.env.string("Strings", "EditCommandText"), |v| Ok(v.to_owned()))?;
            commands.push(Command::plain("", "RequiresSingleSelection", &format!("$find('{}').editCommand();", c.cid), &alt, "ToolBarProperties").into_default());
        }
        if !flag(c, "DisableRemove", false) && allowed {
            let alt = cx.env.string("Strings", "RemoveCommandText")?;
            commands.push(
                Command::plain(
                    "Delete",
                    "SupportsMultipleSelection",
                    "",
                    &alt,
                    "ToolBarRemove",
                )
                .into_remove(),
            );
        }
    }

    // The editor's `AddCommand` / `RemoveCommand` properties (`<RemoveCommand Visible="false"/>`), which the parser leaves
    // as text of the control
    for k in &c.kids {
        let super::engine::K::Text(t) = &k.k else { continue };
        for (tag, name) in [("<AddCommand ", "Add"), ("<RemoveCommand ", "Delete")] {
            let hidden = t.split_once(tag).and_then(|(_, rest)| rest.split_once('>')).is_some_and(|(attrs, _)| attrs.contains("Visible=\"false\""));
            if hidden {
                commands.iter_mut().filter(|m| m.name == name).for_each(|m| m.visible = false);
            }
        }
    }

    // ListView (ShowSearchBar, ShowTitle, ShowStatus off)
    let allow_sorting = flag(c, "AllowSorting", true);
    let cols = columns(cx, c, allow_sorting)?;
    let show_header = flag(c, "ShowListviewHeader", true) && cols.iter().any(|k| !k.text.is_empty());
    cx.w.add_attr("id", &lv_id);
    cx.w.add_attr(
        "class",
        &format!(
            "{} ListView",
            c.attr("ListViewCssClass").unwrap_or(if email {
                "MailAddressCollectionEditorListView"
            } else {
                "collectionEditorListView"
            })
        ),
    );
    cx.w.add_attr("role", "application");
    cx.w.list_view_size(None);
    cx.w.render_begin_tag("div");
    // a list view without commands has no tool bar (lab: the read-only editors)
    if !commands.is_empty() {
        cx.w.add_attr("class", "ToolBarContainer");
        // a tool bar none of whose commands is visible is hidden (lab: the prompt languages of `EditServer.aspx`)
        cx.w.add_style("display", if commands.iter().any(|m| m.visible) { "" } else { "none" });
        cx.w.render_begin_tag("div");
        cmds::render_toolbar(cx, &tb_id, "ListViewToolBar", &commands)?;
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    // Features: Title 1, SearchBar 2, Status 4, IsEditable 8, AllowSorting 0x10, ShowHeader 0x20, MultiSelect 0x40, ViewsPanel 0x80, EnableColumnResize 0x100
    let mut features = 0x40 | 0x100;
    if allow_sorting {
        features |= 0x10;
    }
    if show_header {
        features |= 0x20;
    }
    let rtl = cx.env.is_rtl();
    let mut d = Desc::default();
    d.raw("Columns", format!("[{}]", cols.iter().map(|k| k.js(rtl)).collect::<Vec<_>>().join(",")));
    match c.attr("EmptyDataText") {
        Some(t) if !t.is_empty() => d.str("EmptyDataText", t),
        _ => d.raw("EmptyDataText", "null"),
    }
    d.raw("Features", features.to_string());
    d.raw("InlineEditMaxLength", "0");
    // `ListView.SortProperty` defaults to the first sortable column
    if let Some(k) = cols.iter().find(|k| !k.sort.is_empty()) {
        d.str("SortProperty", &k.sort);
    }
    if let Some(v) = c.attr("ValueProperty").filter(|v| !v.is_empty()) {
        d.str("IdentityProperty", v);
    }
    d.component("DataSource", &ds_id);
    if !commands.is_empty() {
        d.component("ToolBar", &tb_id);
    }
    create(cx, "ListView", &d, Some(&lv_id));

    // the editor's own template content
    // only the `Content` template is rendered; the columns are read above
    for t in c.kids.iter().filter(|k| matches!(&k.k, super::engine::K::Ext(t) if t == "content")) {
        for k in &t.kids {
            render_ctl(cx, k)?;
        }
    }
    cx.w.render_end_tag();

    let mut d = Desc::default();
    if let Some(v) = c.attr("ValueProperty").filter(|v| *v != "Identity" && !v.is_empty()) {
        d.str("ValueProperty", v);
    }
    // `AddUrlProperty(.., ResolveClientUrl)`: relative to the page
    let url = |u: &str| {
        if u.is_empty() {
            None
        } else {
            Some(resolve_client_url(cx, u))
        }
    };
    if let Some(u) = url(edit_url) {
        d.str("EditCommandUrl", &u);
    }
    if let Some(u) = url(picker) {
        d.str("PickerFormUrl", &u);
    }
    if flag(c, "SplitAddRemove", false) {
        d.bool("SplitAddRemove", true);
    }
    d.bool("UseModalPopup", !edit_url.is_empty());
    d.bool("UseModalessForAdd", false);
    if let Some(u) = url(whole) {
        d.str("WholeListEditorUrl", &u);
    }
    for (attr, prop, default) in [
        ("DialogHeight", "DialogHeight", 530),
        ("DialogWidth", "DialogWidth", 450),
        ("AddCommandDialogHeight", "AddCommandDialogHeight", 0),
        ("AddCommandDialogWidth", "AddCommandDialogWidth", 0),
        ("EditCommandDialogHeight", "EditCommandDialogHeight", 0),
        ("EditCommandDialogWidth", "EditCommandDialogWidth", 0),
    ] {
        let own = c.attr(attr).and_then(|v| v.trim().parse::<i32>().ok());
        if let Some(v) = own.or(if email && attr == "DialogWidth" {
            Some(600)
        } else {
            None
        }) && v != default
        {
            d.raw(prop, v.to_string());
        }
    }
    d.component("DataSource", &ds_id);
    d.component("ListView", &lv_id);
    if read_only {
        d.bool("ReadOnly", true);
    }
    let caller = c.attr(super::codebehind::OWA_PICKER_CALLER);
    d.bool("IsUsingOwaPeoplePicker", caller.is_some());
    d.raw("PickerCallerType", caller.unwrap_or("0"));
    d.bool("IgnoreCaseWhenComparison", flag(c, "IgnoreCaseWhenComparison", false));
    d.bool("KeepOrderChange", flag(c, "KeepOrderChange", false));
    create(
        cx,
        if email {
            "EmailAddressCollectionEditor"
        } else {
            "EcpCollectionEditor"
        },
        &d,
        Some(&c.cid),
    );
    let _ = (is_property, encode_text);
    Ok(())
}
