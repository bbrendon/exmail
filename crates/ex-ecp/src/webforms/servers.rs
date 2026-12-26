//! The controls of the Servers, Databases and Virtual directories slabs that are not plain list views.
//!

use super::ecp::{Desc, js_json};
use super::engine::{Ctl, Env, K, Res, unsupported};
use super::render::Ctx;
use std::cell::RefCell;

/// Attribute of a list view set by `vdir_on_load`: the `PowerShellResults` of `GetServerDropDown`.
pub(super) const SERVER_LIST: &str = "x-server-list-result";
/// Attribute of a list view set by `vdir_on_load`: the options of the second filter drop down (`value\ttext` lines).
pub(super) const VDIR_TYPES: &str = "x-vdir-types";

const TYPES: [&str; 8] = ["Autodiscover", "EAS", "ECP", "EWS", "Mapi", "OAB", "OWA", "PowerShell"];

/// A list source declared as its own control, rendered by the list view that names it (`DataSourceID`).
#[derive(Clone)]
pub(super) struct Source {
    pub cid: String,
    pub url: String,
    pub defer: String,
    /// A `WebServiceListSource` of its own that renders its two components itself (the list view creates none).
    pub plain: bool,
    /// Where the control was rendered in the startup scripts: its components are registered there.
    pub at: usize,
}

thread_local! {
    static SOURCES: RefCell<Vec<Source>> = const { RefCell::new(Vec::new()) };
}

/// The source `name` of the naming container of the list view `list_cid`.
pub(super) fn source(list_cid: &str, list_id: &str, name: &str) -> Option<Source> {
    // the naming container's prefix: the client id without the control's own id (which may hold underscores)
    let want = format!("{}{name}", list_cid.strip_suffix(list_id).unwrap_or(""));
    SOURCES.with(|s| s.borrow().iter().rev().find(|x| x.cid.eq_ignore_ascii_case(&want)).cloned())
}

pub(super) fn register(entry: Source) {
    SOURCES.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() >= 64 {
            s.remove(0);
        }
        s.push(entry);
    });
}

/// The hidden input of `DatabasesWebServiceListSource`; its two components are created by the list view.
pub(super) fn databases_source(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let Some(url) = c.attr("ServiceUrl") else { return unsupported("DatabasesWebServiceListSource without ServiceUrl") };
    let entry = Source { cid: c.cid.clone(), url: super::slab::service_url(url), defer: c.attr("DeferLoadWorkflowName").unwrap_or("").to_owned(), at: cx.startup.len(), plain: false };
    register(entry);
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("name", &super::slab::cname(&c.cid));
    cx.w.add_attr("type", "hidden");
    cx.w.add_attr("value", "");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    Ok(())
}

/// The descriptor of the source component.
pub(super) fn source_descriptor(cx: &mut Ctx, s: &Source, refresh_id: &str) {
    let mut d = Desc::default();
    d.str("DeferLoadWorkflowName", &s.defer);
    d.str("ServiceUrl", &s.url);
    d.component("RefreshWebServiceMethod", refresh_id);
    super::ecp::create(cx, "DatabasesWebServiceListSource", &d, Some(&s.cid));
    // the refresh method and the source (the last two scripts) belong to the source control, which precedes the list view
    if s.at + 2 <= cx.startup.len() {
        let own = cx.startup.split_off(cx.startup.len() - 2);
        cx.startup.splice(s.at..s.at, own);
    }
}

fn first_vdir_list_view(kids: &mut [Ctl]) -> Option<&mut Ctl> {
    for k in kids {
        if matches!(&k.k, K::Ext(t) if t == "ecp:vdirlistview") {
            return Some(k);
        }
        if let Some(f) = first_vdir_list_view(&mut k.kids) {
            return Some(f);
        }
    }
    None
}

/// `VDirListView.OnLoad`: the server filter is what `GetServerDropDown` answers (`All servers` first, then each FQDN in
/// order), the second filter the virtual directory types.
pub(super) fn vdir_on_load(env: &Env, kids: &mut [Ctl]) -> Res<()> {
    let Some(lv) = first_vdir_list_view(kids) else { return Ok(()) };
    let Some(answer) = (env.preload)("GetList", "schema=VirtualDirectory&workflow=GetServerDropDown", "", "0") else {
        return unsupported("the server list of the virtual directories (GetServerDropDown) is not available");
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&answer) else { return unsupported("GetServerDropDown answered no JSON") };
    let Some(rows) = v.get("Output").and_then(|o| o.as_array()) else { return unsupported("GetServerDropDown answered no output") };
    let mut fqdns: Vec<String> = rows.iter().take(1000).filter_map(|r| Some(r.get("Fqdn")?.as_str()?.replace(['\n', '\t'], " "))).collect();
    fqdns.sort_by(|a, b| crate::ddi::expr::culture_cmp(a, b));
    let mut servers = vec![format!("{}\t", env.string("Strings", "AllServers")?)];
    servers.extend(fqdns.iter().map(|f| format!("{f}\t{f}")));
    let mut types = vec![format!("{}\tAll", env.string("Strings", "AllVDirTypes")?)];
    types.extend(TYPES.iter().map(|t| format!("{t}\t{t}")));
    lv.attrs.push((super::connectors::VIEWS.to_owned(), servers.join("\n")));
    lv.attrs.push((VDIR_TYPES.to_owned(), types.join("\n")));
    lv.attrs.push((SERVER_LIST.to_owned(), answer));
    Ok(())
}

/// `IsReadOnly`, the legends and `EditCommandUrl`/`EditButtonText` are properties; the other markup attributes go to the element.
const SCHEDULER_PROPS: [&str; 7] = ["id", "runat", "editcommandurl", "editbuttontext", "isreadonly", "legendfortruevalue", "legendforfalsevalue"];

/// `SchedulerControl.CreateChildControls` / `BuildScriptDescriptor`: the empty grid the script fills, the edit button and
/// the texts of the hours and days. Hour labels follow the user's time format; the other names are those of en-US.
pub(super) fn scheduler(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    if !cx.env.culture.eq_ignore_ascii_case("en-US") {
        return unsupported("the schedule control outside of en-US");
    }
    let id = c.cid.clone();
    let root = format!("{id}_rootContainerId");
    let button = format!("{id}_btnEditSchedule");
    cx.w.add_attr("id", &id);
    for (k, v) in &c.attrs {
        if !SCHEDULER_PROPS.iter().any(|p| k.eq_ignore_ascii_case(p)) && !k.contains('\u{0}') {
            cx.w.add_attr(k, v);
        }
    }
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &root);
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.write("<br/>");
    let url = c.attr("EditCommandUrl").unwrap_or("");
    if !url.is_empty() {
        cx.w.add_attr("id", &format!("{id}_pnlEditSchedule"));
        cx.w.add_attr("class", "UMEditButtonDiv");
        if let Some(roles) = c.attr("SetRoles") {
            cx.w.add_attr("NoRoleState", "Hide");
            cx.w.add_attr("SetRoles", roles);
        }
        cx.w.render_begin_tag("div");
        let text = match c.attr("EditButtonText") {
            Some(t) => t.to_owned(),
            None => cx.env.string("Strings", "EditCommandText")?,
        };
        super::mobile::icon_button_html(cx, &button, "umSchedulerButton", &text);
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();

    let time_format = user_time_format(cx)?;
    // the quoted literals of the pattern are left out
    let pattern: String = time_format.split('\'').step_by(2).collect();
    // `HH`, `hh`, `H`, `h` in this order
    let (two, twenty_four) = if pattern.contains("HH") {
        (true, true)
    } else if pattern.contains("hh") {
        (true, false)
    } else if pattern.contains('H') {
        (false, true)
    } else {
        (false, false)
    };
    let hour = |h: u32| {
        let h = if twenty_four { h } else { (h + 11) % 12 + 1 };
        if two { format!("{h:02}") } else { h.to_string() }
    };
    let list = |items: Vec<String>| format!("[{}]", items.iter().map(|s| js_json(s)).collect::<Vec<_>>().join(","));
    let mut d = Desc::default();
    d.raw("RootContainer", format!("$get({})", js_json(&root)));
    d.str("LegendForTrueValueText", c.attr("LegendForTrueValue").unwrap_or(""));
    d.str("LegendForFalseValueText", c.attr("LegendForFalseValue").unwrap_or(""));
    d.bool("IsReadOnly", c.attr("IsReadOnly").is_some_and(|v| v.eq_ignore_ascii_case("true")));
    d.bool("Is24HourUserLocale", twenty_four);
    d.raw("DayMapping", "[0,1,2,3,4,5,6]");
    d.raw("HourStrings", list((0..24).map(hour).collect()));
    d.raw("PartHourStrings", list(["0", "15", "30", "45"].map(str::to_owned).to_vec()));
    // the short time pattern of en-US, `h:mm tt`
    let slot = |n: u32| {
        let (h, m) = (n / 4 % 24, n % 4 * 15);
        format!("{}:{m:02} {}", (h + 11) % 12 + 1, if h < 12 { "AM" } else { "PM" })
    };
    d.raw("TimeSlotStrings", list((0..97).map(slot).collect()));
    d.raw("DayStrings", list(["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"].map(str::to_owned).to_vec()));
    d.raw("ShortestDayStrings", list(["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"].map(str::to_owned).to_vec()));
    if !url.is_empty() {
        d.raw("EditButton", format!("$get({})", js_json(&button)));
        d.str("EditCommandUrl", &super::inputs::resolve_client_url(cx, url));
    }
    super::ecp::create(cx, "SchedulerControl", &d, Some(&id));
    Ok(())
}

/// `RbacPrincipal.TimeFormat`, as the host reports it.
fn user_time_format(cx: &Ctx) -> Res<String> {
    let answer = (cx.env.preload)("UserPreferences", "", "", "");
    let format = answer.and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok()).and_then(|v| Some(v.get("TimeFormat")?.as_str()?.to_owned()));
    match format {
        Some(f) => Ok(f),
        None => unsupported("the user's regional settings are not available"),
    }
}
