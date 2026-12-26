//! The delivery report pages (`PersonalSettings/DeliveryReport*.aspx`, `*/DeliveryReports.slab`).

use super::ecp::{Desc, js_json};
use super::engine::{Ctl, K, Res, unsupported};
use super::render::{Ctx, render as render_ctl};
use super::writer::html_encode;

/// The sub-type `engine` gives `ecp:DeliveryReportDetailProperties`.
pub const DETAIL: &str = "DeliveryReportDetailProperties";
pub const DETAIL_TAG: &str = "ecp:deliveryreportdetailproperties";

/// `TrackingEventType.Fail`.
const FAIL: i64 = 2;
/// `TrackingEventType.Expand`.
const EXPAND: i64 = 5;

/// A string as `DataContractJsonSerializer` writes it: `/` escaped, so that the text cannot end the script element.
pub(super) fn contract_json(s: &str) -> String {
    let mut o = String::from("\"");
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '/' => o.push_str("\\/"),
            // (`<!--` would change how the browser reads the script element)
            '<' if chars.peek() == Some(&'!') => o.push_str("\\u003c"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// A `Literal` holding markup that is already encoded.
fn markup(text: String) -> Ctl {
    Ctl { k: K::Literal, id: None, cid: String::new(), attrs: vec![("Text".to_owned(), text)], kids: Vec::new(), visible: true }
}

/// The events of the recipient's path, every logged value
/// through `EncodingLabel` (HTML encoding). `servers` are `TrackingEventRow.Server`, which the page reads and the
/// service does not send, `owned` the identity of the group an expansion names when the caller owns it (`AddEditGroupLink`)
/// and `edit` the text of its link.
pub(super) fn event_details(events: &[serde_json::Value], servers: &[serde_json::Value], owned: &[serde_json::Value], edit: &str) -> String {
    let span = |class: &str, text: &str| format!("<span{class}>{}</span>", html_encode(text));
    let mut o = String::new();
    let mut previous = None;
    for (i, e) in events.iter().enumerate() {
        let get = |k: &str| e.get(k).and_then(serde_json::Value::as_str).unwrap_or_default();
        let kind = e.get("TrackingEvent").and_then(serde_json::Value::as_i64).unwrap_or(99);
        if let Some(p) = previous {
            o.push_str(if p != kind { "<p></p>" } else { "<br /><br />" });
        }
        if previous != Some(kind) {
            o.push_str(&span("", get("EventTypeDescription")));
            o.push_str("<br />");
        }
        let (date, server) = (get("EventDateTime"), servers.get(i).and_then(serde_json::Value::as_str).unwrap_or_default());
        if !date.is_empty() || !server.is_empty() {
            let line = if date.is_empty() || server.is_empty() { format!("{date}{server}") } else { format!("{date} {server}") };
            o.push_str(&span("", &line));
            o.push_str("<br />");
        }
        o.push_str(&span(if kind == FAIL { " class=\"ErrorText\"" } else { "" }, get("EventDescription")));
        let data: Vec<&str> = e.get("EventData").and_then(serde_json::Value::as_array).map(|d| d.iter().filter_map(serde_json::Value::as_str).collect()).unwrap_or_default();
        if kind == FAIL && !data.is_empty() {
            o.push_str("<br /><p class=\"failedDeliveryDetailText\">");
            o.push_str(&span("", &data.join("\n")));
            o.push_str("</p>");
        }
        if kind == EXPAND
            && let Some(group) = owned.get(i).and_then(serde_json::Value::as_str)
        {
            // `HtmlAnchor` to `~/MyGroups/EditDistributionGroup.aspx?id=..` from a page of `PersonalSettings`
            let url = format!("../MyGroups/EditDistributionGroup.aspx?id={group}");
            let script = format!("PopupWindowManager.OpenWindow('{url}', 'editGroups', BuildCenteredWindowFeatureString(600, 540, GlobalVariables.FeaturesForPopups));return false;");
            o.push_str(&format!("<br /><a href=\"{}\" target=\"editGroups\" onclick=\"{}\" title=\"{}\">{}</a>", html_encode(&url), html_encode(&script), html_encode(edit), html_encode(edit)));
        }
        previous = Some(kind);
    }
    o
}

fn append_to(c: &mut Ctl, id: &str, text: &str) -> bool {
    if c.id.as_deref() == Some(id) {
        c.kids.push(markup(text.to_owned()));
        return true;
    }
    c.kids.iter_mut().any(|k| append_to(k, id, text))
}

/// `Properties.OnPreRender` and `DeliveryReportDetailProperties.OnPreRender`: the page asks `RecipientTrackingDetails.svc`
/// for the report path named by `id` (with the caller's roles and access checks, as the service) and renders it.
pub(super) fn detail_properties(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    // `UrlRequiresId`: `BadQueryParameterException("id")`
    let Some(id) = cx.env.query_value("id").filter(|v| !v.is_empty()) else { return unsupported(super::pickers::BAD_QUERY) };
    let Some(answer) = (cx.env.preload)("DeliveryReportDetail", "", "", &id) else { return unsupported("the delivery report service did not answer") };
    let Ok(answer) = serde_json::from_str::<serde_json::Value>(&answer) else { return unsupported("the delivery report answer") };
    let json = answer.get("Json").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
    let results: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
    let servers = answer.get("Servers").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    let owned = answer.get("OwnedGroups").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    let edit = if owned.iter().any(serde_json::Value::is_string) { cx.env.string("OwaOptionStrings", "EditGroups")? } else { String::new() };
    // `SucceededWithValue`
    let succeeded = results.get("ErrorRecords").and_then(serde_json::Value::as_array).is_none_or(Vec::is_empty);
    let events = results.pointer("/Output/0/Events").and_then(serde_json::Value::as_array).filter(|_| succeeded).cloned();

    let Some(content) = c.kids.iter().find(|k| matches!(&k.k, K::Ext(t) if t == "content")) else { return unsupported("Properties without Content") };
    let mut content = content.clone();
    let prefix = c.cid.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("").to_owned();
    let pane = c.cid.clone();
    let warning = format!("{prefix}warningPanel");
    let container = format!("{prefix}contentContainer");
    let class = c.attr("CssClass").map_or_else(|| "propPane".to_owned(), |v| format!("{v} propPane"));

    cx.w.add_attr("id", &pane);
    cx.w.add_attr("class", &class);
    cx.w.render_begin_tag("div");
    super::options::warning_panel(cx, &warning);
    if let Some(events) = &events
        && !append_to(&mut content, "deliveryReportDetailsPane", &event_details(events, &servers, &owned, &edit))
    {
        return unsupported("the details pane of the report page");
    }
    let bindings = super::options::prepare_content(cx, &mut content)?;
    // `ContentContainer.Visible = false` without a result
    if events.is_some() {
        cx.w.add_attr("id", &container);
        cx.w.render_begin_tag("div");
        for k in &content.kids {
            render_ctl(cx, k)?;
        }
        cx.w.render_end_tag();
    }
    super::options::service_method(cx, &format!("{prefix}Refresh"), "GetObject", 5, "/ecp/PersonalSettings/RecipientTrackingDetails.svc");
    cx.w.render_end_tag();

    let mut d = Desc::default();
    d.raw("Bindings", bindings);
    d.str("ContentContainerID", &container);
    d.raw("JsonResults", js_json(&json));
    d.raw("NameProperty", "null");
    let id_json = contract_json(&id);
    d.raw("ObjectIdentity", format!("{{\"__type\":\"Identity:ECP\",\"DisplayName\":{id_json},\"RawIdentity\":{id_json}}}"));
    d.bool("RequireDataAtInitialize", true);
    d.bool("UseSetObject", true);
    d.bool("UseWarningPanel", true);
    d.str("WarningPanelID", &warning);
    d.component("RefreshWebServiceMethod", &format!("{prefix}Refresh"));
    super::ecp::create(cx, "PropertyPage", &d, Some(&pane));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_values_are_encoded_and_cannot_end_the_script() {
        let events = [serde_json::json!({"TrackingEvent": 2, "EventTypeDescription": "<b>", "EventDateTime": "", "EventDescription": "<script>alert(1)</script> \"x\" & 'y'", "EventData": ["</span><img src=x onerror=alert(1)>"]})];
        let out = event_details(&events, &[serde_json::json!("<srv>")], &[], "");
        assert!(!out.contains("<script") && !out.contains("<img") && !out.contains("<b>") && !out.contains("<srv>"), "{out}");
        assert!(out.contains("<span class=\"ErrorText\">&lt;script&gt;"), "{out}");
        // the link of an owned group, its text and identity encoded
        let events = [serde_json::json!({"TrackingEvent": 5, "EventTypeDescription": "e", "EventDateTime": "", "EventDescription": "d"})];
        let out = event_details(&events, &[], &[serde_json::json!("g'\"<x>")], "Edit <Groups>");
        assert!(out.contains("<br /><a href=\"../MyGroups/EditDistributionGroup.aspx?id=g") && out.contains(">Edit &lt;Groups&gt;</a>") && !out.contains("<x>"), "{out}");
        assert!(!event_details(&events, &[], &[serde_json::Value::Null], "Edit").contains("<a "));
        let id = contract_json("Message-Id=<a@x></script><!--<script>");
        assert!(!id.contains("</") && !id.contains("<!"), "{id}");
    }
}
