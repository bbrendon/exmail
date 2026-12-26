//! The Calendar options page (slice 12d): `DaysOfWeekSelector`, the two `Properties` subclasses that carry an extra web service method
//! (`CalendarAppearanceProperties`, `CalendarWorkflowProperties`) and the code behind of the slabs that fill drop-down lists
//! (`CalendarAppearanceSlab.Page_Load`, `CalendarReminderSlab.Page_Load`).
//! Trace: `analysis/112-ecp-options-trace.md` section 13.

use super::ecp::{Desc, create};
use super::engine::{Builder, Ctl, K, Res, unsupported};
use super::render::Ctx;

pub const TAGS: [&str; 1] = ["ecp:daysofweekselector"];

/// The script type of the `Properties` subclasses of this page (`SUBTYPE` values).
pub const APPEARANCE: &str = "CalendarAppearanceProperties";
pub const WORKFLOW: &str = "CalendarWorkflowProperties";

/// `(id of the extra WebServiceMethod, script type)` of a subclass.
pub fn extra_method(subtype: &str) -> Option<&'static str> {
    match subtype {
        APPEARANCE => Some("UpdateTimeZone"),
        WORKFLOW => Some("EnableAutomateProcessing"),
        _ => None,
    }
}

/// The scripts the page's controls add (`ClientScriptResource`s and the `ScriptManagerProxy` reference).
pub fn prepare(cx: &mut Ctx, tree: &[Ctl]) {
    fn walk(cx: &mut Ctx, c: &Ctl) {
        let mut push = |s: &'static str| {
            if !cx.extra_scripts.contains(&s) {
                cx.extra_scripts.push(s);
            }
        };
        if matches!(&c.k, K::Ext(t) if t == "asp:scriptreference") && c.attr("Name").is_some_and(|n| n.ends_with(".Client.OwaOptions.js")) {
            push("owa.js");
            push("toolkit-first");
        }
        if let Some(APPEARANCE | WORKFLOW) = c.attr(super::options::SUBTYPE) {
            push("calendar.js");
        }
        // `DaysOfWeekSelector`: `ClientScriptResource` Reporting.js
        if matches!(&c.k, K::Ext(t) if t == "ecp:daysofweekselector") {
            push("reporting.js");
        }
        // `ServerListView`, `VDirListView`, `VDirDetailsPane`, `DatabasesWebServiceListSource`: `ClientScriptResource` OrgSettings.js,
        // which builds on `WizardProperties.js` (lab: both on `Servers.slab`, `Databases.aspx`, `VirtualDirectories.slab`)
        if matches!(&c.k, K::Ext(t) if matches!(t.as_str(), "ecp:serverlistview" | "ecp:vdirlistview" | "ecp:vdirdetailspane" | "ecp:databaseswebservicelistsource")) {
            push("wizardproperties.js");
            push("orgsettings.js");
        }
        // `SchedulerControl`: `ClientScriptResource` WizardProperties.js
        if matches!(&c.k, K::Ext(t) if t == "ecp:schedulercontrol") {
            push("wizardproperties.js");
        }
        for k in &c.kids {
            walk(cx, k);
        }
    }
    for c in tree {
        walk(cx, c);
    }
}

/// `DaysOfWeekSelector`: a `div` with seven wrapper `div`s each holding a check box (ids `ctl01`, `ctl03`... of the control) and the script
/// descriptor with the seven check boxes.
pub fn render(cx: &mut Ctx, c: &Ctl, _tag: &str) -> Res<()> {
    for (k, _) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" | "cssclass" => {}
            k if super::options::is_meta(k) => {}
            other => return unsupported(format!("DaysOfWeekSelector attribute {other}")),
        }
    }
    const DAYS: [(&str, &str); 7] = [
        ("Sunday", "SundayCheckBoxText"),
        ("Monday", "MondayCheckBoxText"),
        ("Tuesday", "TuesdayCheckBoxText"),
        ("Wednesday", "WednesdayCheckBoxText"),
        ("Thursday", "ThursdayCheckBoxText"),
        ("Friday", "FridayCheckBoxText"),
        ("Saturday", "SaturdayCheckBoxText"),
    ];
    let mut texts = Vec::new();
    for (_, key) in DAYS {
        texts.push(cx.env.string("OwaOptionStrings", key)?);
    }
    let name = super::render::uid_in(cx, c);
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    cx.w.render_begin_tag("div");
    let mut d = Desc::default();
    for (i, (day, _)) in DAYS.iter().enumerate() {
        let id = format!("{}_ctl{:02}", c.cid, 2 * i + 1);
        cx.w.render_begin_tag("div");
        cx.w.add_attr("id", &id);
        cx.w.add_attr("type", "checkbox");
        cx.w.add_attr("name", &format!("{name}$ctl{:02}", 2 * i + 1));
        cx.w.render_begin_tag("input");
        cx.w.render_end_tag();
        cx.w.add_attr("for", &id);
        cx.w.render_begin_tag("label");
        cx.w.write(&super::engine::encode_text(&texts[i]));
        cx.w.render_end_tag();
        cx.w.render_end_tag();
        d.raw(&format!("Chk{day}"), format!("$get(\"{id}\")"));
    }
    cx.w.render_end_tag();
    create(cx, "DaysOfWeekSelector", &d, Some(&c.cid));
    Ok(())
}

fn item(text: String, value: String) -> Ctl {
    Ctl { k: K::Ext("asp:listitem".to_owned()), id: None, cid: String::new(), attrs: vec![("Text".to_owned(), text), ("Value".to_owned(), value)], kids: Vec::new(), visible: true }
}

fn find_mut<'a>(kids: &'a mut [Ctl], id: &str) -> Option<&'a mut Ctl> {
    kids.iter_mut().find_map(|k| k.find_mut(id))
}

/// `RbacPrincipal.TimeFormat` of the user, as the host reports it.
fn time_format(b: &Builder) -> Res<String> {
    let Some(j) = (b.env.preload)("UserPreferences", "", "", "") else { return unsupported("the user's regional settings are not available") };
    let v: serde_json::Value = serde_json::from_str(&j).map_err(|_| super::engine::Unsupported("UserPreferences".into()))?;
    match v.get("TimeFormat").and_then(|x| x.as_str()) {
        Some(f) => Ok(f.to_owned()),
        None => unsupported("UserPreferences"),
    }
}

/// `LocalizedDescriptionAttribute.FromEnum` of the enums of the page: the texts are the library's `ServerStrings` (`LocDescription`).
fn server_string(b: &Builder, key: &str) -> Res<String> {
    match ex_core::managed_resources::storage_string(b.env.client_dir, b.env.culture, key) {
        Some(s) => Ok(s),
        None => unsupported(format!("string ServerStrings.{key} not available")),
    }
}

/// The code behind of the slab classes of the page, applied to the control tree of the user control.
pub fn on_load(b: &Builder, class: &str, kids: &mut [Ctl]) -> Res<()> {
    if class.ends_with(".CalendarAppearanceSlab") {
        // `Enum.GetValues(typeof(DayOfWeek))`, the text is the enum name for the en-US culture
        const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        if !b.env.culture.eq_ignore_ascii_case("en-US") {
            return unsupported("the calendar options outside of en-US");
        }
        if let Some(dd) = find_mut(kids, "ddlWeekStartDay") {
            dd.kids.extend(DAYS.iter().enumerate().map(|(i, d)| item((*d).to_owned(), i.to_string())));
        }
        // `FirstWeekRules` without `LegacyNotSet` (0)
        if let Some(dd) = find_mut(kids, "ddlFirstWeekOfYear") {
            for (v, key) in [(1, "FirstDay"), (2, "FirstFourDayWeek"), (3, "FirstFullWeek")] {
                dd.kids.push(item(server_string(b, key)?, v.to_string()));
            }
        }
        let fmt = time_format(b)?;
        let text = |m: u32| super::options_controls::time_text(&fmt, m).ok_or_else(|| super::engine::Unsupported("time format".into()));
        if let Some(dd) = find_mut(kids, "ddlWorkingHoursStartTime") {
            for m in (0..=1410).step_by(30) {
                dd.kids.push(item(text(m)?, m.to_string()));
            }
        }
        if let Some(dd) = find_mut(kids, "ddlWorkingHoursEndTime") {
            for m in (30..=1410).step_by(30) {
                dd.kids.push(item(text(m)?, m.to_string()));
            }
            dd.kids.push(item(text(1439)?, "1439".to_owned()));
        }
    } else if class.ends_with(".CalendarReminderSlab")
        && let Some(dd) = find_mut(kids, "ddlDefaultReminderTime")
    {
        // `CalendarReminder` values and their `LocDescription` keys
        const REMINDERS: [(u32, &str); 16] = [
            (0, "ZeroMinutes"),
            (5, "FiveMinutes"),
            (10, "TenMinutes"),
            (15, "FifteenMinutes"),
            (30, "ThirtyMinutes"),
            (60, "OneHours"),
            (120, "TwoHours"),
            (180, "ThreeHours"),
            (240, "FourHours"),
            (480, "EightHours"),
            (720, "TwelveHours"),
            (1440, "OneDays"),
            (2880, "TwoDays"),
            (4320, "ThreeDays"),
            (10080, "OneWeeks"),
            (20160, "TwoWeeks"),
        ];
        for (v, key) in REMINDERS {
            dd.kids.push(item(server_string(b, key)?, v.to_string()));
        }
    }
    Ok(())
}
