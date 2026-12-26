//! The delivery report pages: `PersonalSettings/DeliveryReport.aspx` (`DeliveryReportProperties`, `DockPanel`,
//! `DeliveryReportSummary`) and the two `DeliveryReports.slab` (`DeliveryReportsSlab`), with the small controls only
//! they use (`EllipsisLabel`, `RecipientPickerControl`, a declared `WebServiceListSource`).

use super::ecp::{Desc, create, js_json};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::{Ctx, render as render_ctl};

/// The sub-type `engine` gives `ecp:DeliveryReportProperties`.
pub const REPORT: &str = "DeliveryReportProperties";
pub const REPORT_TAG: &str = "ecp:deliveryreportproperties";
/// Marks the report's list view, which has no `Refresh` command.
pub const NO_REFRESH: &str = "x-norefresh";

const DOCK: &str = "ecp:dockpanel";
const SUMMARY: &str = "ecp:deliveryreportsummary";
const ELLIPSIS: &str = "ecp:ellipsislabel";
const PICKER: &str = "ecp:recipientpickercontrol";
const SOURCE: &str = "ecp:webservicelistsource";
const SLAB: &str = "ecp:deliveryreportsslab";
/// `HtmlButton` (`<button runat="server">`).
const BUTTON: &str = "button";
const TAGS: [&str; 7] = [DOCK, SUMMARY, ELLIPSIS, PICKER, SOURCE, SLAB, BUTTON];

/// The most recipients the report lists before the summary says to search (`DeliveryReportSummary`).
const LARGE_RECIPIENT_LIST: &str = "30";

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag)
}

pub fn slab_class(class: &str) -> bool {
    class == "Microsoft.Exchange.Management.ControlPanel.DeliveryReportsSlab"
}

/// `ClientScriptResource`s and the slab's `CombineScript(FVAResource)`.
pub fn prepare(cx: &mut Ctx, tree: &[Ctl]) {
    fn walk(cx: &mut Ctx, c: &Ctl) {
        // (`delivery.js` builds on `WizardProperties.js`, which comes first)
        if matches!(&c.k, K::Ext(t) if t == SLAB || t == SUMMARY) {
            for s in ["wizardproperties.js", "delivery.js"] {
                if !cx.extra_scripts.contains(&s) {
                    cx.extra_scripts.push(s);
                }
            }
        }
        if matches!(&c.k, K::Ext(t) if t == SLAB)
            && let Some(r) = c.attr("FVAResource").filter(|r| !r.is_empty())
            && !cx.combine.iter().any(|x| x == r)
        {
            cx.combine.push(r.to_owned());
        }
        for k in &c.kids {
            walk(cx, k);
        }
    }
    for c in tree {
        walk(cx, c);
    }
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        DOCK => dock_panel(cx, c),
        SUMMARY => summary(cx, c),
        ELLIPSIS => {
            ellipsis_label(cx, c);
            Ok(())
        }
        PICKER => super::inputs::picker_control(cx, c, true),
        SOURCE => list_source(cx, c),
        SLAB => slab(cx, c),
        BUTTON => {
            html_button(cx, c);
            Ok(())
        }
        _ => unsupported("delivery report control"),
    }
}

fn find<'a>(c: &'a Ctl, id: &str) -> Option<&'a Ctl> {
    if c.id.as_deref().is_some_and(|i| i.eq_ignore_ascii_case(id)) {
        return Some(c);
    }
    c.kids.iter().find_map(|k| find(k, id))
}

fn set(c: &mut Ctl, id: &str, name: &str, value: String) -> Res<()> {
    let Some(t) = c.find_mut(id) else { return unsupported(format!("no control {id} on the delivery report page")) };
    t.attrs.retain(|(k, _)| k != name);
    t.attrs.push((name.to_owned(), value));
    Ok(())
}

fn cid_of(c: &Ctl, id: &str) -> Res<String> {
    match find(c, id) {
        Some(t) => Ok(t.cid.clone()),
        None => unsupported(format!("no control {id} on the delivery report page")),
    }
}

/// `ListView.OnLoad` (`ShowHeader && !ClientSort`): the sort bindings of the list source.
fn sort_bindings(list: &str) -> String {
    format!("\"Direction\":new ComponentBinding('{list}','SortDirection'),\"PropertyName\":new ComponentBinding('{list}','SortProperty')")
}

/// `DeliveryReportPage.SetupFilterBindings` and `WrapperPanel_PreRender`: the filter of the recipient list, what the
/// summary needs and the `Email` command.
fn setup(cx: &Ctx, tree: &mut Ctl, id: &str) -> Res<()> {
    let list = cid_of(tree, "ListView_DeliveryReportRecipients")?;
    let summary = cid_of(tree, "recipientSummary")?;
    let to = cid_of(tree, "toAddress")?;
    // `RecipientMessageTrackingReportId.Parse`
    let (report, recipient) = match id.rfind(",Recip=") {
        Some(n) if n > 0 => (&id[..n], &id[n + ",Recip=".len()..]),
        _ => (id, ""),
    };
    let text = super::delivery::contract_json;
    let recipients = if recipient.is_empty() { format!("new ComponentBinding('{to}','value')") } else { format!("new StaticBinding({})", text(recipient)) };
    let filter = format!("\"Identity\":new StaticBinding({}),\"RecipientStatus\":new ComponentBinding('{summary}','Status'),\"Recipients\":{recipients}", text(report));
    set(tree, "deliveryStatusDataSource", "x-filter", filter)?;
    set(tree, "deliveryStatusDataSource", "x-sort", sort_bindings(&list))?;
    set(tree, "ListView_DeliveryReportRecipients", NO_REFRESH, "true".to_owned())?;

    // `GetDeliveryReportUrl`; `ExecutingUserIsAllowedOWA` is true (there is no per-mailbox OWA switch)
    let Some(mut url) = (cx.env.preload)("DeliveryReportUrl", "", "", cx.env.path) else { return unsupported("the address of the report page") };
    if cx.env.query_value("isowa").is_some_and(|v| v.eq_ignore_ascii_case("n")) {
        url.push_str("?isowa=n");
        if let Some(pane) = tree.find_mut("deliveryReportDetailsPane")
            && let Some(command) = pane.kids.iter_mut().find(|k| matches!(&k.k, K::Ext(t) if t == "ecp:popupcommand"))
        {
            command.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("NavigateUrl"));
            command.attrs.push(("NavigateUrl".to_owned(), "mailto:?subject={0}&body={1}".to_owned()));
        }
    } else {
        set(tree, "recipientSummary", "x-owa", "true".to_owned())?;
    }
    set(tree, "recipientSummary", "x-url", url)
}

/// `DeliveryReportProperties.OnLoad`: without an `id`, `MsgId` and `Mbx` are searched for (`MessageTrackingSearch.GetList`,
/// with the caller's roles and the cmdlet's access check) and the first result is the report; `Err` is the answer of a
/// search that failed or found nothing.
fn jump_off(cx: &Ctx) -> Res<Result<(String, serde_json::Value), String>> {
    let value = |n: &str| cx.env.query_value(n).filter(|v| !v.is_empty());
    let (Some(message), Some(mailbox)) = (value("MsgId"), value("Mbx")) else {
        // `Properties.OnPreRender`: `UrlRequiresId` without an `ObjectIdentity` is a `BadQueryParameterException("id")`
        return unsupported(super::pickers::BAD_QUERY);
    };
    // `Identity.FromIdParameter(mailboxId)`
    let body = serde_json::json!({"filter": {"Identity": {"RawIdentity": mailbox, "DisplayName": mailbox}, "MessageEntryId": message}, "sort": null}).to_string();
    let Some(json) = (cx.env.preload)("DssCall", "PersonalSettings/MessageTrackingSearch.svc", "GetList", &body) else { return unsupported("the delivery report search was refused") };
    let results: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
    let ok = results.get("ErrorRecords").and_then(serde_json::Value::as_array).is_none_or(Vec::is_empty);
    let found = results.pointer("/Output/0/Identity/RawIdentity").and_then(serde_json::Value::as_str).filter(|_| ok);
    let Some(found) = found else { return Ok(Err(json)) };
    // `new Identity(new RecipientMessageTrackingReportId(.., recip).RawIdentity, recip)`
    let recipient = cx.env.query_value("recip");
    let raw = match &recipient {
        Some(r) => format!("{found},Recip={r}"),
        None => found.to_owned(),
    };
    Ok(Ok((raw, recipient.map_or(serde_json::Value::Null, serde_json::Value::String))))
}

/// `Properties.OnPreRender` of the report pane: `MessageTrackingReport.GetObject` of the page's `id` (with the caller's
/// roles and access checks, as the service), the content and the `PropertyPage` descriptor. A jump-off that found nothing
/// has no `ObjectIdentity`: `WrapperPanel_PreRender` hides the panel, `UseSetObject` is off and the results are the
/// search's.
pub(super) fn report_properties(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    const SERVICE: &str = "PersonalSettings/MessageTrackingReport.svc";
    let report = match cx.env.query_value("id").filter(|v| !v.is_empty()) {
        Some(id) => Ok((id.clone(), serde_json::Value::String(id))),
        None => jump_off(cx)?,
    };
    let (identity, json) = match &report {
        Ok((id, display)) => {
            let body = serde_json::json!({"identity": {"RawIdentity": id, "DisplayName": display}}).to_string();
            let Some(json) = (cx.env.preload)("DssCall", SERVICE, "GetObject", &body) else { return unsupported("the delivery report service refused the report") };
            let text = super::delivery::contract_json;
            let display = display.as_str().map_or_else(|| "null".to_owned(), text);
            (Some((id.clone(), format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":{display},\"RawIdentity\":{}}}", text(id)))), json)
        }
        Err(search) => (None, search.clone()),
    };

    let Some(content) = c.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "content")) else { return unsupported("Properties without Content") };
    let mut content = content.clone();
    let prefix = c.cid.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("").to_owned();
    let pane = c.cid.clone();
    let warning = format!("{prefix}warningPanel");
    let container = format!("{prefix}contentContainer");
    match &identity {
        Some((id, _)) => setup(cx, &mut content, id)?,
        None => {
            let Some(panel) = content.find_mut("wrapperPanel") else { return unsupported("the panel of the report page") };
            panel.visible = false;
        }
    }
    let bindings = super::options::prepare_content(cx, &mut content)?;

    cx.w.add_attr("id", &pane);
    cx.w.add_attr("class", &c.attr("CssClass").map_or_else(|| "propPane".to_owned(), |v| format!("{v} propPane")));
    cx.w.render_begin_tag("div");
    super::options::warning_panel(cx, &warning);
    cx.w.add_attr("id", &container);
    cx.w.render_begin_tag("div");
    for k in &content.kids {
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();
    let url = super::slab::service_url(c.attr("ServiceUrl").unwrap_or(""));
    // `ReadOnly` (no bound control left) has no save method
    if identity.is_some() {
        super::options::service_method(cx, &format!("{prefix}Save"), "SetObject", 4, &url);
    }
    super::options::service_method(cx, &format!("{prefix}Refresh"), "GetObject", 5, &url);
    cx.w.render_end_tag();

    let mut d = Desc::default();
    d.raw("Bindings", bindings);
    d.raw("CaptionControl", format!("$get(\"{}_caption\")", super::dialog::PLACEHOLDER));
    d.raw("CaptionTextField", "function($_){ return $_.Identity.DisplayName; }");
    d.str("ContentContainerID", &container);
    d.raw("JsonResults", js_json(&json));
    d.raw("NameProperty", "null");
    if let Some((_, identity)) = &identity {
        d.raw("ObjectIdentity", identity.clone());
        d.bool("RequireDataAtInitialize", true);
        d.bool("UseSetObject", true);
    }
    d.str("WarningPanelID", &warning);
    d.component("Form", "aspnetForm");
    d.component("RefreshWebServiceMethod", &format!("{prefix}Refresh"));
    if identity.is_some() {
        d.component("SaveWebServiceMethod", &format!("{prefix}Save"));
    }
    create(cx, "PropertyPage", &d, Some(&pane));
    Ok(())
}

/// `DockPanel : ScriptControlBase`: the content in a panel that fills it.
fn dock_panel(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("id", &c.cid);
    if let Some(class) = c.attr("CssClass") {
        cx.w.add_attr("class", class);
    }
    cx.w.render_begin_tag("div");
    if let Some(content) = c.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "content")) {
        cx.w.add_attr("id", &format!("{}_contentContainer", c.cid));
        if cx.browser.uplevel {
            cx.w.add_style("height", "100%");
        }
        cx.w.render_begin_tag("div");
        for k in &content.kids {
            render_ctl(cx, k)?;
        }
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    create(cx, "DockPanel", &Desc::default(), Some(&c.cid));
    Ok(())
}

/// `HtmlContainerControl`: the id, the other attributes in markup order, the text of `InnerText`.
fn html_button(cx: &mut Ctx, c: &Ctl) {
    cx.w.add_attr("id", &c.cid);
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "innertext"]);
    cx.w.render_begin_tag("button");
    cx.w.write(&encode_text(c.attr("innerText").unwrap_or("")));
    cx.w.render_end_tag();
}

/// `EllipsisLabel`: a one-cell table whose text is cut with an ellipsis.
fn ellipsis_label(cx: &mut Ctx, c: &Ctl) {
    cx.w.add_attr("id", &c.cid);
    for (k, v) in [("cellspacing", "0"), ("cellpadding", "0"), ("border", "0")] {
        cx.w.add_attr(k, v);
    }
    cx.w.add_style("table-layout", "fixed");
    cx.w.add_style("width", "100%");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{}_textContainer", c.cid));
    cx.w.add_style("overflow", "hidden");
    cx.w.add_style("white-space", "nowrap");
    cx.ellipsis();
    cx.w.render_begin_tag("div");
    cx.w.write("");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    create(cx, "EllipsisLabel", &Desc::default(), Some(&c.cid));
}

/// `DeliveryReportSummary`: `CreateChildControls` (the two rows and the `NewMailMessage` method) and `BuildScriptDescriptor`.
fn summary(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let id = c.cid.clone();
    // `DeliveryReportSummary` sits in the same naming container as the list view and the source
    let container = id.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("").to_owned();
    let to_date = cx.env.string("OwaOptionStrings", "SummaryToDate")?;
    let large = cx.env.string("OwaOptionStrings", "LargeRecipientList")?.replace("{0}", LARGE_RECIPIENT_LIST);
    let (table, links, row, mail) = (format!("{id}_summaryTable"), format!("{id}_recipientStatusLinks"), format!("{id}_largeRecipTxtRow"), format!("{id}_NewMailMessage"));
    cx.w.add_attr("id", &id);
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &table);
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("id", &links);
    cx.w.render_begin_tag("td");
    cx.w.render_begin_tag("span");
    cx.w.write(&encode_text(&to_date));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.add_attr("id", &row);
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.render_begin_tag("span");
    cx.w.write(&encode_text(&large));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();

    let url = super::slab::service_url(c.attr("MailMessageServiceUrl").unwrap_or(""));
    super::options::service_method(cx, &mail, "NewObject", 3, &url);
    let mut d = Desc::default();
    d.str("DeliveryReportUrl", c.attr("x-url").unwrap_or(""));
    if c.attr("x-owa").is_some() {
        d.bool("IsOWA", true);
    }
    d.raw("LargeRecipientsTextRow", format!("$get(\"{row}\")"));
    d.raw("RecipientsStatusLinksCell", format!("$get(\"{links}\")"));
    let source = format!("{container}{}", c.attr("ListViewDataSourceID").unwrap_or(""));
    d.component("DeliveryStatusDataSourceRefreshMethod", &format!("{source}_Refresh"));
    d.component("ListView", &format!("{container}{}", c.attr("ListViewID").unwrap_or("")));
    d.component("ListViewDataSource", &source);
    d.component("NewMailMessageWebServiceMethod", &mail);
    create(cx, "DeliveryReportSummary", &d, Some(&id));
    Ok(())
}

/// A declared `WebServiceListSource`: the hidden input, the `GetList` method with the filter and sort bindings and the
/// source component.
fn list_source(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let Some(url) = c.attr("ServiceUrl") else { return unsupported("WebServiceListSource without ServiceUrl") };
    let url = super::slab::service_url(url);
    super::servers::register(super::servers::Source { cid: c.cid.clone(), url: url.clone(), defer: String::new(), plain: true, at: cx.startup.len() });
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("name", &super::slab::cname(&c.cid));
    cx.w.add_attr("type", "hidden");
    cx.w.add_attr("value", "");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    let refresh = format!("{}_Refresh", c.cid);
    let mut d = Desc::default();
    d.bool("AlwaysInvokeSave", false);
    d.str("ExceptionHandlerIDs", "");
    d.str("MethodName", "GetList");
    d.raw("ParameterNames", "7");
    d.raw("Parameters", format!("[new DataContractBinding(Object,{{{}}}),new DataContractBinding(Object,{{{}}})]", c.attr("x-filter").unwrap_or(""), c.attr("x-sort").unwrap_or("")));
    d.str("ServiceUrl", &url);
    d.str("id", &refresh);
    create(cx, "WebServiceMethod", &d, None);
    let mut d = Desc::default();
    d.str("ServiceUrl", &url);
    d.component("RefreshWebServiceMethod", &refresh);
    create(cx, "WebServiceListSource", &d, Some(&c.cid));
    Ok(())
}

/// `DeliveryReportsSlab.OnLoad` (`SetupFilterBindings`) and the slab control around its content.
pub fn slab_on_load(sattrs: &[(String, String)], kids: &mut Vec<Ctl>) -> Res<()> {
    let cid = "ResultPanePlaceHolder_ctl00_ctl02_ctl01";
    let mut wrapper = Ctl { k: K::Ext(SLAB.to_owned()), id: None, cid: cid.to_owned(), attrs: Vec::new(), kids: std::mem::take(kids), visible: true };
    if let Some((_, v)) = sattrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("FVAResource")) {
        wrapper.attrs.push(("FVAResource".to_owned(), v.clone()));
    }
    let subject = cid_of(&wrapper, "subjectTextBox")?;
    let from = cid_of(&wrapper, "fromAddress")?;
    let to = cid_of(&wrapper, "toAddress")?;
    let list = cid_of(&wrapper, "listViewSearchResults")?;
    let mailbox = find(&wrapper, "pickerMailboxToSearch").map(|m| m.cid.clone());
    let mut filter = mailbox.map_or(String::new(), |m| format!("\"Identity\":new ComponentBinding('{m}','value'),"));
    filter.push_str(&format!("\"Sender\":new ComponentBinding('{from}','value'),\"Recipients\":new ComponentBinding('{to}','value'),\"Subject\":new ClientControlBinding('{subject}','value')"));
    set(&mut wrapper, "messageTrackingsearchDataSource", "x-filter", filter)?;
    set(&mut wrapper, "messageTrackingsearchDataSource", "x-sort", sort_bindings(&list))?;
    // `Panel.DefaultButton`
    let button = cid_of(&wrapper, "searchButton")?;
    if let Some(pane) = wrapper.find_mut("pane") {
        pane.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("DefaultButton"));
        pane.attrs.push(("onkeypress".to_owned(), format!("javascript:return EcpWebForm_FireDefaultButton(event, '{button}')")));
    }
    kids.push(wrapper);
    Ok(())
}

/// `DeliveryReportsSlab : SlabControl, IScriptControl`: `Render`, `OnInit` (the field validation assistant on
/// `searchParamsFvaCanvas`) and `BuildScriptDescriptor`.
fn slab(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let id = c.cid.clone();
    cx.w.add_attr("id", &id);
    if cx.browser.uplevel {
        cx.w.add_style("height", "100%");
    }
    cx.w.render_begin_tag("div");
    for k in &c.kids {
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();
    let fva = c.attr("FVAResource").unwrap_or("");
    let canvas = cid_of(c, "searchParamsFvaCanvas")?;
    if !fva.is_empty() {
        let mut d = Desc::default();
        d.str("Canvas", &canvas);
        d.str("HelpLinkPrefix", &super::slab::help_href(cx, "{0}"));
        d.str("IndentCssClass", "baseFrmFvaIndent");
        d.str("LocStringsResource", fva);
        d.str("id", &format!("{id}_ctl00"));
        create(cx, "FVASettings", &d, Some(&canvas));
    }
    let mut d = Desc::default();
    for (key, control) in [("ClearButton", "clearButton"), ("FromAddressRadioButton", "rbFromAddress"), ("SearchButton", "searchButton"), ("SubjectTextBox", "subjectTextBox"), ("ToAddressRadioButton", "rbToAddress")] {
        d.raw(key, format!("$get(\"{}\")", cid_of(c, control)?));
    }
    d.str_nonempty("FvaResource", fva);
    for (key, control) in [("FromEditor", "fromAddress"), ("ListView", "listViewSearchResults"), ("ListViewDataSource", "messageTrackingsearchDataSource"), ("ToEditor", "toAddress")] {
        d.component(key, &cid_of(c, control)?);
    }
    d.component("ListViewRefreshMethod", &format!("{}_Refresh", cid_of(c, "messageTrackingsearchDataSource")?));
    if let Some(m) = find(c, "pickerMailboxToSearch") {
        d.component("MailboxPicker", &m.cid);
    }
    create(cx, "DeliveryReportsSlab", &d, Some(&id));
    Ok(())
}
