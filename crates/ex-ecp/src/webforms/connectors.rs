//! Slice 10c: the connector pages (`ConnectorMgmt/*`): code behind of the slab and list view views.
//!

use super::engine::{Ctl, Env, Res, encode_text, unsupported};
use super::render::Ctx;

/// The attribute that carries `ListView.Views` (items `text \t value`, separated by `\n`) from a slab's `OnLoad` to the list view.
pub const VIEWS: &str = "x-views";

/// The slab classes of the connector pages with their own code behind.
pub(super) fn slab_class(inherits: &str) -> bool {
    ["Microsoft.Exchange.Management.ControlPanel.ReceiveConnectors", "Microsoft.Exchange.Management.ControlPanel.DisconnectedMailbox"].contains(&inherits)
}

/// `DisconnectedMailbox.OnLoad`: the views of the list are the servers `GetServerDropDown` answers, by name.
pub(super) fn disconnected_mailbox_on_load(env: &Env, kids: &mut [Ctl]) -> Res<()> {
    let Some(answer) = (env.preload)("GetList", "schema=DisconnectedMailbox&workflow=GetServerDropDown", "", "0") else {
        return unsupported("the server list of the disconnected mailboxes (GetServerDropDown) is not available");
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&answer) else { return unsupported("GetServerDropDown answered no JSON") };
    let Some(rows) = v.get("Output").and_then(|o| o.as_array()) else { return unsupported("GetServerDropDown answered no output") };
    let mut names: Vec<String> = rows.iter().take(1000).filter_map(|r| Some(r.get("Name")?.as_str()?.replace(['\n', '\t'], " "))).collect();
    names.sort();
    if let Some(lv) = first_list_view(kids).filter(|_| !names.is_empty()) {
        lv.attrs.push((VIEWS.to_owned(), names.iter().map(|n| format!("{n}\t{n}")).collect::<Vec<_>>().join("\n")));
    }
    Ok(())
}

/// `ListView.Views`.
pub(super) fn views_of(c: &Ctl) -> Vec<(String, String)> {
    c.attr(VIEWS)
        .map(|v| v.split('\n').filter_map(|i| i.split_once('\t')).map(|(t, v)| (t.to_owned(), v.to_owned())).collect())
        .unwrap_or_default()
}

fn first_list_view(kids: &mut [Ctl]) -> Option<&mut Ctl> {
    for k in kids {
        if matches!(&k.k, super::engine::K::Ext(t) if t == "ecp:listview") {
            return Some(k);
        }
        if let Some(f) = first_list_view(&mut k.kids) {
            return Some(f);
        }
    }
    None
}

/// `ReceiveConnectors.OnLoad`: the views of the list are the servers `GetServerDropDown` answers (`Fqdn` and `ServerData`).
/// The original lets a failing call's exception through (the page is not shown), and so does the refusal here; a list without
/// servers leaves the list view without views.
pub(super) fn receive_connectors_on_load(env: &Env, kids: &mut [Ctl]) -> Res<()> {
    let Some(answer) = (env.preload)("GetList", "schema=ReceiveConnectors&workflow=GetServerDropDown", "", "0") else {
        return unsupported("the server list of the receive connectors (GetServerDropDown) is not available");
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&answer) else { return unsupported("GetServerDropDown answered no JSON") };
    let Some(rows) = v.get("Output").and_then(|o| o.as_array()) else { return unsupported("GetServerDropDown answered no output") };
    let items: Vec<String> = rows
        .iter()
        .take(1000)
        .filter_map(|r| Some(format!("{}\t{}", r.get("Fqdn")?.as_str()?.replace(['\n', '\t'], " "), r.get("ServerData")?.as_str()?.replace(['\n', '\t'], " "))))
        .collect();
    if items.is_empty() {
        return Ok(());
    }
    if let Some(lv) = first_list_view(kids) {
        lv.attrs.push((VIEWS.to_owned(), items.join("\n")));
    }
    Ok(())
}

/// `FilterDropDown.RenderBeginTag` and its options.
fn filter_drop_down(cx: &mut Ctx, id: &str, label: &str, views: &[(String, String)], want: Option<&str>, style: Option<&str>) -> Res<()> {
    // FilterDropDown.RenderBeginTag
    let label = cx.env.string("Strings", label)?;
    cx.w.write("<table cellspacing='0' cellpadding='0' width='80%' style='margin-top:2px;margin-bottom:1px'>");
    cx.w.write("<tr>");
    cx.w.write("<td width='20%'>");
    cx.w.add_attr("id", &format!("{id}_label"));
    cx.w.render_begin_tag("span");
    cx.w.write(&encode_text(&label));
    cx.w.render_end_tag();
    cx.w.write("</td>");
    cx.w.write("<td width='80%'>");
    cx.w.add_attr("name", &format!("ctl00${}", id.replace('_', "$")));
    cx.w.add_attr("id", id);
    cx.w.add_style_up("width", "100%");
    if let Some(style) = style {
        cx.w.add_style("margin-top", style);
    }
    cx.w.render_begin_tag("select");
    let sel = want.and_then(|w| views.iter().position(|(_, v)| v == w));
    for (n, (text, value)) in views.iter().enumerate() {
        if sel == Some(n) {
            cx.w.add_attr("selected", "selected");
        }
        cx.w.add_attr("value", value);
        cx.w.render_begin_tag("option");
        cx.w.write(&encode_text(text));
        cx.w.render_end_tag();
        cx.w.write_line();
    }
    cx.w.render_end_tag();
    cx.w.write("</td>");
    cx.w.write("</tr>");
    cx.w.write("</table>");
    Ok(())
}

/// `ListView.CreateViewsPanel`: the `FilterDropDown` of the views, selecting the one of the query's `vw` if it names a view, and the
/// second drop down `VDirListView` adds to the panel (`types`, none for other lists).
pub(super) fn views_panel(cx: &mut Ctx, cid: &str, views: &[(String, String)], types: &[(String, String)]) -> Res<()> {
    let id = format!("{cid}_ViewFilterDropDown");
    let type_id = format!("{cid}_VDirTypeDropDown");
    cx.w.add_attr("id", &format!("{cid}_ViewsPanel"));
    cx.w.add_attr("class", "ViewsPanel");
    cx.w.render_begin_tag("div");
    cx.w.render_begin_tag("div");
    let want = cx.env.query_value("vw");
    filter_drop_down(cx, &id, "ViewFilterLabel", views, want.as_deref(), None)?;
    if !types.is_empty() {
        filter_drop_down(cx, &type_id, "SelectVDirTypeLabel", types, None, Some("30"))?;
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    super::ecp::create(cx, "FilterDropDown", &super::ecp::Desc::default(), Some(&id));
    if !types.is_empty() {
        super::ecp::create(cx, "FilterDropDown", &super::ecp::Desc::default(), Some(&type_id));
    }
    Ok(())
}

/// Is the page's code behind `EcpWizardForm : WizardFormBase : BaseForm`?
pub(super) fn is_wizard_form(frame: &Ctl) -> bool {
    frame.attr("Inherits").is_some_and(|i| i.ends_with(".EcpWizardForm"))
}

/// `ButtonsPanel` in the `Wizard` state with the `data-visible` bindings `EcpWizardForm.OnPreRender` adds.
pub(super) fn wizard_buttons(cx: &mut Ctx, commit: &str, cancel: &str) -> Res<()> {
    let ph = super::dialog::PLACEHOLDER;
    let back = cx.env.string("ClientStrings", "Back")?;
    let next = cx.env.string("ClientStrings", "Next")?;
    let finish = cx.env.string("Strings", "FinishButtonText")?;
    let cancel_text = cx.env.string("Strings", "CancelButtonText")?;
    cx.w.add_attr("id", &format!("{ph}_ButtonsPanel"));
    cx.w.add_attr("class", "btnPane");
    cx.w.render_begin_tag("div");
    for (id, cmd, vis, text) in [
        (format!("{ph}_ButtonsPanel_btnBack"), "{BackCommand, Mode=OneWay}", Some("{CanBack, Mode=OneWay}"), &back),
        (format!("{ph}_ButtonsPanel_btnNext"), "{NextCommand, Mode=OneWay}", Some("{CanNext, Mode=OneWay}"), &next),
        (commit.to_owned(), "{SaveCommand, Mode=OneWay}", Some("{IsCommitStep, Mode=OneWay}"), &finish),
        (cancel.to_owned(), "{CancelCommand, Mode=OneWay}", None, &cancel_text),
    ] {
        cx.w.add_attr("id", &id);
        cx.w.add_attr("data-control", "Button");
        cx.w.add_attr("data-Command", cmd);
        if let Some(v) = vis {
            cx.w.add_attr("data-visible", v);
        }
        cx.w.render_begin_tag("button");
        cx.w.write(&encode_text(text));
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    Ok(())
}

/// `EcpWizardStep`: a hidden panel with the view model of the step.
pub(super) fn wizard_step(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("data-type", c.attr("ViewModel").filter(|v| !v.is_empty()).unwrap_or("WizardStepViewModel"));
    if let Some(id) = c.id.as_deref().filter(|i| !i.is_empty()) {
        cx.w.add_attr("vm-ViewModelID", id);
    }
    if let Some(n) = c.attr("NextStepID").filter(|v| !v.is_empty()) {
        cx.w.add_attr("vm-NextViewModelID", n);
    }
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    for k in &c.kids {
        super::render::render(cx, k)?;
    }
    cx.w.render_end_tag();
    let mut d = super::ecp::Desc::default();
    if c.attr("FvaEnabled").is_none_or(|v| !v.eq_ignore_ascii_case("false")) {
        d.bool("FvaEnabled", true);
    }
    d.str_nonempty("Title", c.attr("Title").unwrap_or(""));
    d.component("Form", "aspnetForm");
    super::ecp::create(cx, "EcpWizardStep", &d, Some(&c.cid));
    Ok(())
}

/// Lab (`New*Connector.aspx`): the wizard sheet after the `ScriptManagerProxy` is `ctl01` of the content placeholder (the number the
/// proxy's literal text takes is measured, the rule behind it is not in the decompiled set).
pub(super) fn content_auto_start(path: &str) -> u32 {
    u32::from(matches!(path.rsplit('/').next().unwrap_or(""), "NewReceiveConnector.aspx" | "NewSendConnector.aspx" | "DeviceModelPicker.aspx" | "ConnectMailboxWizard.aspx"))
}
