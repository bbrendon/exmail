//! The controls of the permission pages (plan slice 9b): `Properties` with `Sections` or with the options a typed service page uses
//! (`UseSetObject`, `GetObjectForNew`, `HasSaveMethod`, `CaptionTextField`...), `ScopePickerControl`, `GroupedCheckBoxTree`,
//! `GroupedCheckBoxList`, `CollectionViewer`. Ported from `Microsoft.Exchange.Management.ControlPanel` (`Properties`, `WebServiceMethod`,
//! `IdentityParameterBinding`) and `.WebControls` (`ScopePickerControl`, `GroupedCheckBoxTree`, `GroupedCheckBoxList`,
//! `GroupedCheckBoxTreeItem`, `CollectionViewer`, `GroupHeader`, `Util.MakeControlRbacDisabled`).
//! Trace: `analysis/109-ecp-permissions-trace.md` section 5. Anything the controls do beyond what these pages use is refused.

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::options::{apply_roles, ids_of, mark_associations, remove_meta};
use super::render::{Ctx, render as render_ctl, uid_in};
use super::shell::json_dc;
use super::slab::service_url;
use super::writer::encode_attr;
use std::cell::Cell;

const TAGS: [&str; 8] = [
    "ecp:scopepickercontrol",
    "ecp:groupedcheckboxtree",
    "ecp:groupedcheckboxlist",
    "ecp:groupheader",
    "ecp:identityparameterbinding",
    "ecp:collectionviewer",
    "groups",
    "filterparameters",
];

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag)
}

thread_local! {
    /// The page being rendered is a `BaseForm` (`Properties` finds the caption label and the form of its page).
    static IN_FRAME: Cell<bool> = const { Cell::new(false) };
    /// The `Save` methods the panes of this page registered (`ButtonsPanel.SaveWebServiceMethods`).
    static SAVES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// A pane without a service (the values go to the opener): the lab's form numbers its next control `ctl02` as with a save method.
    static PANE_WITHOUT_SERVICE: Cell<bool> = const { Cell::new(false) };
}

/// `ButtonsPanel.OnPreRender` (`SaveCancel` state): the `InvokeWebService` extender of the commit button, when a pane has a save method.
/// Returns whether the panel had a save method: the extender then takes the auto id `ctl01` of the form, the next one is `ctl02`.
pub fn invoke_save(cx: &mut Ctx, commit: &str, cancel: &str, panel: &str) -> Res<bool> {
    let saves = SAVES.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let bare = PANE_WITHOUT_SERVICE.with(|f| f.replace(false));
    match saves.as_slice() {
        [] => Ok(bare),
        [one] => {
            let mut d = Desc::default();
            d.str("AssociateElementID", cancel);
            d.bool("CloseAfterSuccess", true);
            d.bool("EnableConfirmation", true);
            d.bool("EnableProgressPopup", true);
            d.bool("IsSaveMethod", true);
            d.str("WebServiceMethodIDs", one);
            d.str("id", &format!("{panel}_webServiceBehaviorForCommit"));
            create(cx, "InvokeWebService", &d, Some(commit));
            Ok(true)
        }
        _ => unsupported("more than one SaveWebServiceMethod while the buttons panel is in the SaveCancel state"),
    }
}

/// Marks the rendering of a `BaseForm` page; reset when dropped.
pub struct FrameGuard;

impl FrameGuard {
    pub fn enter() -> FrameGuard {
        IN_FRAME.with(|f| f.set(true));
        SAVES.with(|s| s.borrow_mut().clear());
        PANE_WITHOUT_SERVICE.with(|f| f.set(false));
        FrameGuard
    }
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        IN_FRAME.with(|f| f.set(false));
    }
}

/// Scripts the page needs before it renders: `ScopePickerControl` is `ClientScriptResource("ScopePickerControl", "...Users.js")`; the lab's
/// pages with it also load `Rules.js` in front of it.
pub fn prepare(cx: &mut Ctx, tree: &[Ctl]) {
    fn any(c: &Ctl) -> bool {
        matches!(&c.k, K::Ext(t) if t == "ecp:scopepickercontrol") || c.kids.iter().any(any)
    }
    // `DeviceAccessRuleProperties`: `ClientScriptResource` DeviceAccessRule.js
    fn device_rule(c: &Ctl) -> bool {
        c.attr(super::options::SUBTYPE) == Some("DeviceAccessRuleProperties") || c.kids.iter().any(device_rule)
    }
    if tree.iter().any(device_rule) && !cx.extra_scripts.contains(&"deviceaccessrule.js") {
        cx.extra_scripts.push("deviceaccessrule.js");
    }
    if tree.iter().any(any) {
        for s in ["rules.js", "users.js"] {
            if !cx.extra_scripts.contains(&s) {
                cx.extra_scripts.push(s);
            }
        }
    }
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:scopepickercontrol" => scope_picker(cx, c),
        "ecp:groupedcheckboxtree" => grouped(cx, c, true),
        "ecp:groupedcheckboxlist" => grouped(cx, c, false),
        "ecp:collectionviewer" => collection_viewer(cx, c),
        // `Groups`, `FilterParameters` and their items are read by their owner
        _ => Ok(()),
    }
}

fn flag(c: &Ctl, name: &str, default: bool) -> bool {
    c.attr(name).map_or(default, |v| v.eq_ignore_ascii_case("true"))
}

/// The service a page refers to as a path below `/ecp/` (`UsersGroups/AdminRoleGroups.svc`).
fn service_key(url: &str) -> String {
    service_url(url).trim_start_matches("/ecp/").trim_start_matches('/').to_owned()
}

/// A call of a typed service while the page renders (`GetObject`, `GetObjectForNew`, `GetList`), as the caller of the page.
/// `None`: the service did not answer (a failure or a denial); the page is refused, like an exception in Exchange.
fn call(cx: &Ctx, url: &str, method: &str, body: &str) -> Option<String> {
    (cx.env.preload)("DssCall", &service_key(url), method, body)
}

/// `Identity.ParseIdentity(text)` as the `identity` argument of a service method.
fn identity_arg(id: Option<&str>) -> String {
    match id {
        Some(i) if !i.is_empty() => format!("{{\"identity\":{{\"DisplayName\":{},\"RawIdentity\":{}}}}}", json_dc(i), json_dc(i)),
        _ => "{\"identity\":null}".to_owned(),
    }
}

// ---- Properties -----------------------------------------------------------------------------------------------------

/// Does this `Properties` need the full control (sections, or an option the options pages do not use)?
pub fn wants(c: &Ctl) -> bool {
    // the delivery report panes are rendered by `options::properties`
    if matches!(c.attr(super::options::SUBTYPE), Some(super::delivery::DETAIL | super::delivery_pages::REPORT)) {
        return false;
    }
    // the pane of the Account page (`ViewAccountProperties`, no save method) is rendered by `options::properties`
    if c.attr(super::options::SUBTYPE) == Some(super::account::SUBTYPE) {
        return false;
    }
    c.kids.iter().any(|k| matches!(&k.k, K::Ext(t) if t == "sections"))
        || c.attrs.iter().any(|(k, _)| matches!(k.to_ascii_lowercase().as_str(), "usesetobject" | "getobjectfornew" | "hassavemethod" | "alwaysinvokesave" | "usewarningpanel" | "saveconfirmationtext"))
        || IN_FRAME.with(Cell::get) // a pane of a `BaseForm` page: the commit action, the caption field is `Identity.DisplayName` by default
        || c.attr(super::options::SUBTYPE) == Some("DeviceAccessRuleProperties")
}

pub fn in_frame() -> bool {
    IN_FRAME.with(Cell::get)
}

struct Opts {
    use_set: bool,
    for_new: bool,
    has_save: bool,
    always_save: Option<bool>,
    requires_id: bool,
    caption_field: String,
    warning: bool,
    confirm: String,
    /// `SkipReadOnlyCheck`: the pane saves even when every bound control is read only.
    skip_read_only: bool,
    /// `SaveMethodExpression`: the script that names the service method to save with.
    method_expression: String,
    /// `WebServiceParameterNames.Identity`
    identity_only: bool,
}

fn options(c: &Ctl) -> Res<Opts> {
    let mut o = Opts { use_set: true, for_new: false, has_save: true, always_save: None, requires_id: true, caption_field: "Identity.DisplayName".to_owned(), warning: false, confirm: String::new(), skip_read_only: false, method_expression: String::new(), identity_only: false };
    for (k, v) in &c.attrs {
        if k.contains('\u{0}') {
            return unsupported(format!("Properties attribute {k}"));
        }
        let t = v.eq_ignore_ascii_case("true");
        match k.to_ascii_lowercase().as_str() {
            "runat" | "serviceurl" | "id" | "passingdataonclient" | "data-ex-bindings" => {}
            _ if *k == super::options::SUBTYPE => {}
            // written with the pane's own class below
            "cssclass" if v == "PickerPane" => {}
            "usesetobject" => o.use_set = t,
            "getobjectfornew" => o.for_new = t,
            "hassavemethod" => o.has_save = t,
            "alwaysinvokesave" => o.always_save = Some(t),
            "urlrequiresid" => o.requires_id = t,
            "captiontextfield" => o.caption_field = v.clone(),
            "usewarningpanel" => o.warning = t,
            "saveconfirmationtext" => o.confirm = v.clone(),
            "skipreadonlycheck" => o.skip_read_only = t,
            "savemethodexpression" => o.method_expression = v.clone(),
            "parameterset" if v.eq_ignore_ascii_case("Identity") => o.identity_only = true,
            other => return unsupported(format!("Properties attribute {other}")),
        }
    }
    Ok(o)
}

/// `Properties.CreateClientBindings` for one bound control; the flag says whether the control can be set (not all bindings disable the page).
fn binding_of(b: &Ctl) -> Res<(String, bool)> {
    let cid = &b.cid;
    if b.attr("ClientPropertyName").is_some() {
        return unsupported("ClientPropertyName binding");
    }
    let mandatory = match b.attr("MandatoryParam") {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return unsupported("MandatoryParam attribute value can either be 'true' or 'false'"),
    };
    let (inner, enabled) = match &b.k {
        // `Label`: `LabelBinding`, `NonEncodedLabelBinding` for `EncodeHtml=false`; never mandatory
        K::Label => {
            return match b.attr("EncodeHtml") {
                None | Some("true") => Ok((format!("new LabelBinding('{cid}')"), false)),
                Some("false") => Ok((format!("new NonEncodedLabelBinding('{cid}')"), false)),
                Some(_) => unsupported("EncodeHtml attribute value can either be 'true' or 'false'"),
            };
        }
        // `Properties.IsReadOnly`: a read-only box is a `NeverDirtyBinding` and does not count as a control to set
        K::TextBox if flag(b, "ReadOnly", false) => return Ok((format!("new NeverDirtyBinding(new ValueBinding('{cid}'))"), false)),
        K::TextBox => (format!("new ValueBinding('{cid}')"), true),
        K::Ext(t) if t == "ecp:textarea" && flag(b, "ReadOnly", false) => return Ok((format!("new NeverDirtyBinding(new ValueBinding('{cid}'))"), false)),
        K::Ext(t) if t == "ecp:textarea" => (format!("new ValueBinding('{cid}')"), true),
        // `EcpSingleSelect` and the radio button list are script controls with a `value`: `ComponentBinding`
        // a disabled picker (`Enabled=false`, `Util.MakeControlRbacDisabled`) is read only: `NeverDirtyBinding`, not settable
        K::Ext(t) if t == "ecp:ecpsingleselect" => {
            if b.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
                return Ok((format!("new NeverDirtyBinding(new ComponentBinding('{cid}','value'))"), false));
            }
            (format!("new ComponentBinding('{cid}','value')"), true)
        }
        K::Ext(t) if t == "asp:radiobuttonlist" => {
            // two boolean items make the list mandatory when an extender targets it (`options::bindings`): not ported here
            let items: Vec<&str> = b.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if t == "asp:listitem")).filter_map(|k| k.attr("Value")).collect();
            if items.len() == 2 && items.iter().all(|i| *i == "true" || *i == "false") {
                return unsupported("a boolean radio button list in a pane");
            }
            (format!("new ComponentBinding('{cid}','value')"), true)
        }
        K::CheckBox => (format!("new ClientControlBinding('{cid}','checked')"), true),
        K::Ext(t) if t == "ecp:enumdropdownlist" => (format!("new ComboBoxBinding('{cid}','value')"), true),
        // `RuleEditor` (an `IScriptControl` with a `value`): the whole object (`DataBoundProperty="*"`)
        K::Ext(t) if t == "ecp:inboxruleeditor" => (format!("new ComponentBinding('{cid}','value')"), true),
        // `IScriptControl`: `ComponentBinding` on `value`
        K::Ext(t) if matches!(t.as_str(), "ecp:webservicedropdown" | "ecp:scopepickercontrol" | "ecp:journalruleeditor" | "ecp:transportruleeditor" | "ecp:ecpcollectioneditor" | "ecp:groupedcheckboxtree" | "ecp:groupedcheckboxlist" | "ecp:collectionviewer") => {
            if flag(b, "ReadOnly", false) && t == "ecp:ecpcollectioneditor" {
                return Ok((format!("new NeverDirtyBinding(new ComponentBinding('{cid}','value'))"), false));
            }
            (format!("new ComponentBinding('{cid}','value')"), t != "ecp:collectionviewer" && t != "ecp:groupedcheckboxlist")
        }
        // `WaterMarkedTextArea` is an `IScriptControl`
        K::Ext(t) if t == "ecp:watermarkedtextarea" => (format!("new ComponentBinding('{cid}','value')"), true),
        // `PickerContent` in a `Properties` (`Pickers/OptionalRPTsPicker.aspx`)
        K::Ext(t) if t == "ecp:pickercontent" => (format!("new ComponentBinding('{cid}','value')"), true),
        _ => return unsupported("binding of this control type is not ported"),
    };
    // `Properties.IsReadOnly`
    if !mandatory && super::options::is_read_only(b) {
        return Ok((format!("new NeverDirtyBinding({inner})"), false));
    }
    Ok((if mandatory { format!("new MandatoryBinding({inner})") } else { inner }, enabled))
}

fn bound<'a>(c: &'a Ctl, out: &mut Vec<&'a Ctl>) {
    if !c.visible || c.attr("Visible").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return;
    }
    if c.attr("DataBoundProperty").is_some_and(|v| !v.is_empty()) {
        out.push(c);
    }
    for k in &c.kids {
        bound(k, out);
    }
}

/// `Properties` bound to a typed service: the pane, its warning panel, the content or the sections, the `Save` and `Refresh` methods and the
/// `PropertyPage` descriptor with the preloaded answer.
pub fn properties(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let o = options(c)?;
    super::inboxrules_ui::set_use_set(o.use_set);
    // `RuleEditor.UseSetObject` reads the pane it is in
    super::rules::USE_SET_OBJECT.with(|u| u.set(o.use_set));
    // Without a `ServiceUrl` there are no Save and Refresh methods and no data is read
    // (the pages of a `PopupForm` that hand their values to the opener)
    let service = c.attr("ServiceUrl").filter(|s| !s.is_empty()).map(service_url);
    let has_service = service.is_some();
    if !has_service && IN_FRAME.with(Cell::get) {
        PANE_WITHOUT_SERVICE.with(|f| f.set(true));
    }
    let service = service.unwrap_or_default();
    let content = c.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "content"));
    let sections = c.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "sections"));
    if content.is_some() && sections.is_some() {
        return unsupported("Properties control cannot have both sections and content");
    }
    if c.kids.iter().any(|k| !matches!(&k.k, K::Text(t) if t.trim().is_empty()) && !matches!(&k.k, K::Ext(t) if t == "content" || t == "sections")) {
        return unsupported("Properties child other than Content and Sections");
    }
    let Some(body) = content.or(sections) else { return unsupported("Properties without Content or Sections") };
    let prefix = c.cid.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("").to_owned();

    // OnPreRender: the object (`ObjectIdentity` is the `id` of the query)
    let id = cx.env.query_value("id").filter(|v| !v.is_empty());
    let require_data = has_service && (o.use_set || o.for_new);
    if require_data && o.requires_id && id.is_none() {
        // `BadQueryParameterException("id")`
        return unsupported("Properties needs an id in the query");
    }
    let json = if !has_service {
        None
    } else if o.use_set {
        match call(cx, &service, "GetObject", &identity_arg(id.as_deref())) {
            Some(j) => Some(j),
            None => return unsupported("the typed service did not answer GetObject"),
        }
    } else if o.for_new {
        match call(cx, &service, "GetObjectForNew", &identity_arg(id.as_deref())) {
            Some(j) => Some(j),
            None => return unsupported("the typed service did not answer GetObjectForNew"),
        }
    } else {
        None
    };

    // PreRenderComplete: the roles filter, the client bindings
    let mut tree = body.clone();
    apply_roles(cx, &mut tree)?;
    let mut all_ids = Vec::new();
    ids_of(&tree, &mut all_ids);
    mark_associations(&mut tree, &all_ids, &[]);
    add_query_labels(&mut tree);
    let mut list = Vec::new();
    bound(&tree, &mut list);
    // `Properties.AddBinding` of the code behind comes first: `property=control client id|client property`
    let mut parts: Vec<(String, String)> = c
        .attr("data-ex-bindings")
        .unwrap_or("")
        .split(';')
        .filter_map(|b| {
            let (p, rest) = b.split_once('=')?;
            let (id, client) = rest.split_once('|')?;
            Some((p.to_owned(), format!("new ClientControlBinding('{id}','{client}')")))
        })
        .collect();
    let mut all_disabled = true;
    for b in list {
        let prop = b.attr("DataBoundProperty").unwrap_or("").to_owned();
        let (text, enabled) = binding_of(b)?;
        if parts.iter().any(|(p, _)| *p == prop) {
            return unsupported(format!("two controls bound to {prop}"));
        }
        // Properties.CreateClientBindings: a `NeverDirtyBinding` only counts when the pane reads an object (`UseSetObject`)
        if !o.use_set && text.starts_with("new NeverDirtyBinding(") {
            continue;
        }
        all_disabled &= !enabled;
        parts.push((prop, text));
    }
    let bindings_js = format!("new DataContractBinding(Object,{{{}}})", parts.iter().map(|(p, t)| format!("{}:{t}", super::ecp::js_json(p))).collect::<Vec<_>>().join(","));
    // Render: `RemoveMetaAttributes`
    remove_meta(&mut tree);

    let in_frame = IN_FRAME.with(Cell::get);
    let pane = c.cid.clone();
    let warning = format!("{prefix}warningPanel");
    let container = format!("{prefix}contentContainer");
    let save_id = format!("{prefix}Save");
    let refresh_id = format!("{prefix}Refresh");
    cx.w.add_attr("id", &pane);
    // the pane's own `CssClass` (`PickerPane`, `codebehind::on_load`) stands before the class of `Properties`
    match c.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("CssClass")) {
        Some((_, v)) if v == "PickerPane" => cx.w.add_attr("class", "PickerPane propPane"),
        _ => cx.w.add_attr("class", "propPane"),
    }
    // a markup attribute that is no property of `Properties` is written as it is (`PassingDataOnClient` is the page's, not the pane's)
    if let Some((k, v)) = c.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("PassingDataOnClient")) {
        cx.w.add_attr(k, v);
    }
    cx.w.render_begin_tag("div");
    // WebControlExtension.CreateWarningPanel
    cx.w.add_attr("id", &warning);
    cx.w.add_attr("class", "PropertyPaneWarningPanel");
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.write(&format!("<td></td><td><span id=\"{warning}_WarningMessage\"></span></td>"));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    // `Save` (`SetObject` = 4, `NewObject` = 3) and `Refresh` (`GetObject` = 5), `WebServiceMethod.BuildScriptDescriptor`; they are children of the
    // pane: with a `Content` template they come after it, with `Sections` before the sections (lab)
    let methods = |cx: &mut Ctx| {
        let mut method = |id: &str, name: &str, names: i32, always: bool| {
            let mut d = Desc::default();
            d.bool("AlwaysInvokeSave", always);
            d.str("ExceptionHandlerIDs", "");
            d.str("MethodName", name);
            d.raw("ParameterNames", names.to_string());
            d.raw("Parameters", "[]");
            d.str("ServiceUrl", &service);
            d.str("id", id);
            create(cx, "WebServiceMethod", &d, None);
        };
        if !has_service {
            return;
        }
        if o.has_save {
            // `ParameterNames`: `Identity` 1, `SetObject` 4, `NewObject` 3
            let names = if o.identity_only { 1 } else if o.use_set { 4 } else { 3 };
            method(&save_id, if o.use_set { "SetObject" } else { "NewObject" }, names, o.always_save.unwrap_or(!o.use_set));
        }
        if o.use_set {
            method(&refresh_id, "GetObject", 5, false);
        }
    };
    if content.is_some() {
        cx.w.add_attr("id", &container);
        cx.w.render_begin_tag("div");
        for k in &tree.kids {
            render_ctl(cx, k)?;
        }
        cx.w.render_end_tag();
        methods(cx);
    } else {
        methods(cx);
        // the sections of the pane (`Properties.Sections`); the text between them is not part of the collection, and a section the user
        // may not see (`SetRoles`) is hidden (`PropertyPageSheet.OnPreRender`)
        for k in &tree.kids {
            if matches!(&k.k, K::Ext(t) if t == "ecp:section") && k.attr("SetRoles").is_none_or(|r| r.is_empty() || cx.env.roles.is_in_any_role(r)) {
                render_ctl(cx, k)?;
            }
        }
    }
    cx.w.render_end_tag();

    // Properties.GetScriptDescriptor
    let mut d = Desc::default();
    d.raw("Bindings", bindings_js);
    if json.as_ref().is_some_and(|j| j.trim() != "null") && !o.method_expression.is_empty() {
        d.raw("SaveMethodExpression", format!("function($_){{ return {}}}", o.method_expression));
    }
    if in_frame && !o.caption_field.is_empty() {
        d.raw("CaptionControl", format!("$get(\"{}_caption\")", super::dialog::PLACEHOLDER));
        d.raw("CaptionTextField", format!("function($_){{ return $_.{}; }}", o.caption_field));
    }
    if content.is_some() {
        d.str("ContentContainerID", &container);
    }
    // a service that answers null (`GetObjectForNew` of a null identity) leaves `Results` null: no `JsonResults`
    if let Some(j) = json.as_ref().filter(|j| j.trim() != "null") {
        d.str("JsonResults", j);
    }
    // `NameProperty != "Name"`: null
    d.raw("NameProperty", "null");
    if require_data && let Some(i) = &id {
        d.raw("ObjectIdentity", format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":{},\"RawIdentity\":{}}}", json_dc(i), json_dc(i)));
    }
    if o.use_set || o.for_new {
        d.bool("RequireDataAtInitialize", true);
    }
    if o.use_set {
        d.bool("UseSetObject", true);
    }
    if o.warning {
        d.bool("UseWarningPanel", true);
    }
    d.str_nonempty("SaveConfirmationText", &o.confirm);
    d.str("WarningPanelID", &warning);
    if in_frame {
        d.component("Form", "aspnetForm");
    }
    if has_service && o.use_set {
        d.component("RefreshWebServiceMethod", &refresh_id);
    }
    if has_service && o.has_save && (!all_disabled || o.skip_read_only) {
        d.component("SaveWebServiceMethod", &save_id);
        if in_frame {
            SAVES.with(|s| s.borrow_mut().push(save_id.clone()));
        }
    }
    // Its own type and the two pickers (`FindControl` of the content container)
    if c.attr(super::options::SUBTYPE) == Some("DeviceAccessRuleProperties") {
        for (name, id) in [("DeviceTypeSelector", "pkrDeviceFamily"), ("DeviceModelSelector", "pkrDeviceModel")] {
            let Some(k) = find_by_id(&tree, id) else { return unsupported(format!("DeviceAccessRuleProperties without {id}")) };
            d.component(name, &k.cid);
        }
        create(cx, "DeviceAccessRuleProperties", &d, Some(&pane));
        return Ok(());
    }
    create(cx, "PropertyPage", &d, Some(&pane));
    Ok(())
}

/// `EcpTextBoxSelectBase.CreateChildControls`: with `QueryDataBound` a hidden `Label` bound to that property follows the picker.
fn add_query_labels(c: &mut Ctl) {
    for k in &mut c.kids {
        add_query_labels(k);
    }
    if matches!(&c.k, K::Ext(t) if t == "ecp:ecpsingleselect")
        && let Some(q) = c.attr("QueryDataBound").filter(|q| !q.is_empty()).map(str::to_owned)
    {
        let cid = format!("{}_queryBoundLabel", c.cid);
        c.kids.push(Ctl { k: K::Label, id: Some("queryBoundLabel".to_owned()), cid, attrs: vec![("DataBoundProperty".to_owned(), q)], kids: Vec::new(), visible: true });
    }
}

fn find_by_id<'a>(c: &'a Ctl, id: &str) -> Option<&'a Ctl> {
    if c.id.as_deref().is_some_and(|i| i.eq_ignore_ascii_case(id)) {
        return Some(c);
    }
    c.kids.iter().find_map(|k| find_by_id(k, id))
}

// ---- ScopePickerControl ---------------------------------------------------------------------------------------------

fn synth(k: K, id: &str, cid: String, attrs: Vec<(&str, &str)>) -> Ctl {
    Ctl { k, id: Some(id.to_owned()), cid, attrs: attrs.into_iter().map(|(a, b)| (a.to_owned(), b.to_owned())).collect(), kids: Vec::new(), visible: true }
}

/// `ScopePickerControl` (not in the datacenter): the scope list, the organizational unit text box and the label of a role group with
/// several scopes.
fn scope_picker(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let url = c.attr("ServiceUrl").unwrap_or("");
    if url.is_empty() {
        return unsupported("ScopePickerControl without a ServiceUrl");
    }
    // the control's own `SetRoles` is applied by `Properties` (an unmet one refused the page); the child's are applied here
    if !cx.env.roles.is_in_any_role("Get-ManagementScope") {
        return unsupported("control disabled by SetRoles (Get-ManagementScope)");
    }
    let cid = c.cid.clone();
    let uid = uid_in(cx, c);
    let ou_label = cx.env.string("Strings", "OULabel")?;
    let multi = cx.env.string("Strings", "MultipleScopeInRoleGroup")?;
    let id = |n: &str| format!("{cid}_{n}");
    cx.w.add_attr("id", &cid);
    cx.w.add_attr("class", "scopePickerControl");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &id("ScopeTable"));
    cx.w.add_attr("class", "scopePickerTable");
    cx.w.render_begin_tag("table");
    // row 1: the radio button and the scope list
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "scopeControlRadioCell");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("helpId", "EditRoleGroup_Scope");
    cx.w.render_begin_tag("span");
    cx.w.add_attr("id", &id("rbScope"));
    cx.w.add_attr("type", "radio");
    cx.w.add_attr("name", &format!("{uid}$EditRoleGroupScope"));
    cx.w.add_attr("value", "rbScope");
    cx.w.add_attr("checked", "checked");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.add_attr("class", "scopeControlComboCell");
    cx.w.render_begin_tag("td");
    let combo = synth(K::Ext("ecp:webservicedropdown".into()), "comboScope", id("comboScope"), vec![("ServiceUrl", url), ("helpId", "EditRoleGroup_Scope")]);
    super::editors::web_service_drop_down(cx, &combo)?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    // the empty row
    // an empty `HtmlTableRow` writes no line for its (absent) cells: begin tag, line, end tag
    cx.w.write("<tr class=\"scopePickerEmptyRow\">");
    cx.w.write_line();
    cx.w.write("</tr>");
    cx.w.write_line();
    // the label of the organizational unit
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &id("tbxOU_label"));
    cx.w.render_begin_tag("span");
    cx.w.write(&encode_text(&ou_label));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    // row 4: the radio button and the organizational unit
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "scopeControlRadioCell");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("class", "scopeControlRadioCell");
    cx.w.add_attr("helpId", "EditRoleGroup_OU");
    cx.w.render_begin_tag("span");
    cx.w.add_attr("id", &id("rbOU"));
    cx.w.add_attr("type", "radio");
    cx.w.add_attr("name", &format!("{uid}$EditRoleGroupScope"));
    cx.w.add_attr("value", "rbOU");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.add_attr("class", "scopeControlComboCell");
    cx.w.render_begin_tag("td");
    let tbx = if cx.env.roles.is_in_any_role("Get-OrganizationalUnit") {
        synth(K::TextBox, "tbxOU", id("tbxOU"), vec![("CssClass", "ouTextBoxStyle"), ("helpId", "EditRoleGroup_OU")])
    } else {
        synth(K::TextBox, "tbxOU", id("tbxOU"), vec![("ReadOnly", "true"), ("CssClass", "ouTextBoxStyle ReadOnly"), ("helpId", "EditRoleGroup_OU"), ("rbacDisabled", "true")])
    };
    render_ctl(cx, &tbx)?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    // the label for several scopes (`Label.Text` is not encoded)
    cx.w.add_attr("id", &id("lblMultipleScopeScenario"));
    cx.w.render_begin_tag("span");
    cx.w.write(&multi);
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    let mut d = Desc::default();
    for (k, n) in [("MultipleScopeLabel", "lblMultipleScopeScenario"), ("OrganizationalUnitLabel", "tbxOU_label"), ("OrganizationalUnitRadioButton", "rbOU"), ("OrganizationalUnitTextBox", "tbxOU"), ("ScopeRadioButton", "rbScope"), ("ScopeTable", "ScopeTable")] {
        d.raw(k, format!("$get(\"{}\")", id(n)));
    }
    d.component("ScopeComboBox", &id("comboScope"));
    create(cx, "ScopePickerControl", &d, Some(&cid));
    Ok(())
}

// ---- CollectionViewer -----------------------------------------------------------------------------------------------

/// `CollectionViewer`: an empty `div` the client fills; `DisplayProperty` selects what is shown of each item.
fn collection_viewer(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut display = String::new();
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" | "databoundproperty" | "cssclass" | "id" | "setroles" | "norolestate" | "data-value" => {}
            "displayproperty" => display = v.clone(),
            other => return unsupported(format!("CollectionViewer attribute {other}")),
        }
    }
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass").filter(|s| !s.is_empty()) {
        cx.w.add_attr("class", cl);
    }
    // `WebControl.Attributes` follow the control's own attributes
    if let Some(v) = c.attr("data-value") {
        cx.w.add_attr("data-value", v);
    }
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    let mut d = Desc::default();
    if display.is_empty() {
        d.raw("DisplayProperty", "function($_){ return $_; }");
    } else {
        if !display.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') {
            return unsupported("CollectionViewer DisplayProperty");
        }
        d.raw("DisplayProperty", format!("function($_){{ return $_.{display}; }}"));
    }
    d.bool("WrapItems", false);
    create(cx, "CollectionViewer", &d, Some(&c.cid));
    Ok(())
}

// ---- GroupedCheckBoxTree / GroupedCheckBoxList ----------------------------------------------------------------------

struct Item {
    raw: String,
    display: String,
    name: String,
    description: String,
    group: String,
    parent: Option<String>,
}

fn text_of(v: &serde_json::Value, k: &str) -> String {
    v.get(k).and_then(serde_json::Value::as_str).unwrap_or("").to_owned()
}

/// `Label.Text` and `LiteralControl` text are written as they are; the three markup characters are encoded here because the names and
/// descriptions come from role definitions an administrator can choose.
fn literal(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The check boxes of the items a service returns, in the groups the markup names.
fn grouped(cx: &mut Ctx, c: &Ctl, tree: bool) -> Res<()> {
    for (k, _) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" | "id" | "databoundproperty" | "groupwebservice" | "defaultgrouptext" | "helpid" | "setroles" | "norolestate" | "readonly" => {}
            other => return unsupported(format!("GroupedCheckBox attribute {other}")),
        }
    }
    let read_only = flag(c, "ReadOnly", false);
    // the editable list is not used by the pages ported so far
    if tree == read_only {
        return unsupported(if tree { "GroupedCheckBoxTree ReadOnly" } else { "an editable GroupedCheckBoxList" });
    }
    let Some(svc) = c.attr("GroupWebService").filter(|s| !s.is_empty()) else { return unsupported("GroupedCheckBox without GroupWebService") };
    // the groups and the filter
    let mut groups: Vec<(String, String)> = Vec::new();
    let mut filter = serde_json::Map::new();
    for k in &c.kids {
        match &k.k {
            K::Text(t) if t.trim().is_empty() => {}
            K::Ext(t) if t == "groups" => {
                for g in &k.kids {
                    match &g.k {
                        K::Text(t) if t.trim().is_empty() => {}
                        K::Ext(t) if t == "ecp:groupheader" => groups.push((g.id.clone().unwrap_or_default(), g.attr("Text").unwrap_or("").to_owned())),
                        _ => return unsupported("GroupedCheckBox Groups item"),
                    }
                }
            }
            K::Ext(t) if t == "filterparameters" => {
                for b in &k.kids {
                    match &b.k {
                        K::Text(t) if t.trim().is_empty() => {}
                        K::Ext(t) if t == "ecp:identityparameterbinding" => {
                            let (Some(name), Some(field)) = (b.attr("Name"), b.attr("QueryStringField")) else { return unsupported("IdentityParameterBinding without Name or QueryStringField") };
                            match cx.env.query_value(field).filter(|v| !v.is_empty()) {
                                Some(v) => {
                                    filter.insert(name.to_owned(), serde_json::json!({"DisplayName": v, "RawIdentity": v}));
                                }
                                None if flag(b, "Optional", false) => {}
                                None => return unsupported(format!("the query has no {field}")),
                            }
                        }
                        _ => return unsupported("GroupedCheckBox FilterParameters item"),
                    }
                }
            }
            other => return unsupported(format!("GroupedCheckBox child {other:?}")),
        }
    }
    let default_text = match c.attr("DefaultGroupText") {
        Some(t) => t.to_owned(),
        None => cx.env.string("Strings", "DefaultGroupText")?,
    };
    groups.push(("Ungrouped".to_owned(), default_text));

    // `InvokeDataItemWebService`; the filter is null without parameters
    let filter = if filter.is_empty() { serde_json::Value::Null } else { serde_json::Value::Object(filter) };
    let body = serde_json::json!({"filter": filter, "sort": null}).to_string();
    let Some(answer) = call(cx, svc, "GetList", &body) else { return unsupported("the group service did not answer GetList") };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&answer) else { return unsupported("the group service did not answer with JSON") };
    let d = v.get("d").unwrap_or(&v);
    if d.get("ErrorRecords").and_then(serde_json::Value::as_array).is_some_and(|e| !e.is_empty()) {
        return unsupported("the group service failed");
    }
    let rows = d.get("Output").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    if rows.is_empty() || rows.len() > 10_000 {
        return unsupported("no items or too many items");
    }
    let items: Vec<Item> = rows
        .iter()
        .map(|r| Item {
            raw: r.get("Identity").map(|i| text_of(i, "RawIdentity")).unwrap_or_default(),
            display: r.get("Identity").map(|i| text_of(i, "DisplayName")).unwrap_or_default(),
            name: text_of(r, "Name"),
            description: text_of(r, "Description"),
            group: text_of(r, "Group"),
            parent: r.get("Parent").and_then(serde_json::Value::as_str).filter(|p| !p.is_empty()).map(str::to_owned),
        })
        .collect();

    // `GetHeaderFor`: the header whose id is the item's `Group`, else the default group
    let header_of = |it: &Item| groups.iter().position(|g| g.0 == it.group).unwrap_or(groups.len() - 1);
    let mut by_group: Vec<Vec<usize>> = vec![Vec::new(); groups.len()];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); items.len()];
    for (i, it) in items.iter().enumerate() {
        if !tree || it.parent.is_none() {
            by_group[header_of(it)].push(i);
        }
    }
    if tree {
        for (i, it) in items.iter().enumerate() {
            if it.parent.is_some() {
                // `GetRootFor`: `hash[item.Group]`, the root item of that group (a missing one is a `KeyNotFoundException`)
                let Some(root) = items.iter().rposition(|r| r.parent.is_none() && r.group == it.group) else { return unsupported("an item without the root of its group") };
                children[root].push(i);
            }
        }
    }

    let uid = uid_in(cx, c);
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("class", if read_only { " GroupedCheckBoxControl ReadOnlyGroupedCheckBoxControl" } else { " GroupedCheckBoxControl" });
    if let Some(h) = c.attr("helpId") {
        cx.w.add_attr("helpId", h);
    }
    cx.w.add_attr("name", &uid);
    cx.w.render_begin_tag("div");
    let ident = |it: &Item| format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":{},\"RawIdentity\":{}}}", json_dc(&it.display), json_dc(&it.raw));
    let check = |cx: &mut Ctx, it: &Item, root: bool| {
        cx.w.add_attr("id", &format!("{}_{}", c.cid, it.raw));
        cx.w.add_attr("type", "checkbox");
        cx.w.add_attr("name", &format!("{uid}${}", it.raw));
        cx.w.add_attr("class", if root { " GroupedCheckBox  GroupedCheckBoxParent" } else { " GroupedCheckBox " });
        cx.w.add_attr("value", &ident(it));
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
    };
    let panel = |cx: &mut Ctx, it: &Item| {
        cx.w.add_attr("id", &format!("{}_{}_label", c.cid, it.raw));
        cx.w.add_attr("class", " GroupedCheckBoxItem");
        cx.w.add_attr("aria-hidden", "false");
        cx.w.render_begin_tag("div");
        cx.w.add_attr("class", "GroupedCheckBoxItemCaption");
        cx.w.render_begin_tag("div");
        cx.w.write(&literal(&it.name));
        cx.w.render_end_tag();
        cx.w.add_attr("class", "GroupedCheckBoxItemDescription");
        cx.w.render_begin_tag("div");
        cx.w.write(&literal(&it.description));
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        cx.w.add_attr("class", " GroupedCheckBoxFooter");
        cx.w.render_begin_tag("div");
        cx.w.render_end_tag();
    };
    for (gi, (_, text)) in groups.iter().enumerate() {
        if by_group[gi].is_empty() {
            continue;
        }
        cx.w.add_attr("class", " GroupedCheckBoxGroup");
        cx.w.render_begin_tag("div");
        cx.w.add_attr("class", "GroupedCheckBoxGroupCaption");
        cx.w.render_begin_tag("div");
        cx.w.write(&literal(text));
        cx.w.render_end_tag();
        if tree {
            for &r in &by_group[gi] {
                let root = &items[r];
                cx.w.write("<ul role=\"group\"><li>");
                check(cx, root, true);
                panel(cx, root);
                if !children[r].is_empty() {
                    cx.w.write(&format!("<ul id=\"{}\" class=\"&#32;GroupedCheckBoxSubList\">", encode_attr(&format!("{}_{}_sublist", c.cid, root.raw))));
                    for &k in &children[r] {
                        cx.w.write("<li>");
                        check(cx, &items[k], false);
                        panel(cx, &items[k]);
                        cx.w.write("</li>");
                    }
                    cx.w.write("</ul>");
                }
                cx.w.write("</li></ul>");
            }
        } else {
            cx.w.write("<ul role=\"group\">");
            for &i in &by_group[gi] {
                cx.w.write(&format!("<li value=\"{}\">", encode_attr(&ident(&items[i]))));
                panel(cx, &items[i]);
                cx.w.write("</li>");
            }
            cx.w.write("</ul>");
        }
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    let mut d = Desc::default();
    if !tree {
        d.bool("ReadOnly", read_only);
    }
    create(cx, if tree { "GroupedCheckBoxTree" } else { "GroupedCheckBoxList" }, &d, Some(&c.cid));
    Ok(())
}
