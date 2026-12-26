//! `/ecp/Customize/CalendarAppearance.svc`, `CalendarReminder.svc`, `CalendarWorkflow.svc`: the Calendar options page's data.

use super::{Results, executing_identity, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;

pub const APPEARANCE: &str = "/ecp/customize/calendarappearance.svc";
pub const REMINDER: &str = "/ecp/customize/calendarreminder.svc";
pub const WORKFLOW: &str = "/ecp/customize/calendarworkflow.svc";

const GET: &str = "Get-MailboxCalendarConfiguration";
const SET: &str = "Set-MailboxCalendarConfiguration";
const GET_ROLE: &str = "Get-MailboxCalendarConfiguration?Identity@R:Self";
const SET_ROLE: &str = "Get-MailboxCalendarConfiguration?Identity@R:Self+Set-MailboxCalendarConfiguration?Identity@W:Self";
const WF_GET_ROLE: &str = "Get-CalendarProcessing?Identity@R:Self";
const WF_SET_ROLE: &str = "Get-CalendarProcessing?Identity@R:Self+Set-CalendarProcessing?Identity@W:Self";
/// `DecodedDirectionMark` (the left-to-right mark).
const LRM: char = '\u{200E}';

pub fn is_path(path: &str) -> bool {
    matches!(path, APPEARANCE | REMINDER | WORKFLOW)
}

pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let methods: &[&str] = if path == APPEARANCE || path == WORKFLOW { &["GetObject", "SetObject", "UpdateObject"] } else { &["GetObject", "SetObject"] };
    let Some(m) = methods.iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    let args = parse_args(m, body)?;
    let workflow = path == WORKFLOW;
    let (get_role, set_role) = if workflow { (WF_GET_ROLE, WF_SET_ROLE) } else { (GET_ROLE, SET_ROLE) };
    if !host.is_in_role(if *m == "GetObject" { get_role } else { set_role }) {
        return Err(Fault::denied());
    }
    // `identity = Identity.FromExecutingUserId()`: the identity of the request is never used, so no request reaches another mailbox.
    let id = executing_identity(host).await;
    let ident = host.executing_user().0;
    let row = if workflow { "CalendarWorkflowConfiguration" } else if path == APPEARANCE { "CalendarAppearanceConfiguration" } else { "CalendarReminderConfiguration" };
    let mut r = Results::new(row);
    let (get, set) = if workflow { ("Get-CalendarProcessing", "Set-CalendarProcessing") } else { (GET, SET) };
    match *m {
        "SetObject" => {
            let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
            let params = if workflow { workflow_parameters(&ident, props) } else { set_parameters(&ident, props, path == APPEARANCE) };
            // the cmdlet runs when the client changed something (`SetObjectProperties.ModifiedParameters`)
            if params.len() > 1 && r.run(host, set, params).await.is_none() {
                return Ok(Some(r.json()));
            }
        }
        "UpdateObject" => {
            // `CalendarAppearance.UpdateObject`: the working hours move to the time zone of the user; `CalendarWorkflow.UpdateObject`:
            // `AutomateProcessing = AutoUpdate`.
            let params = if workflow {
                vec![("Identity".to_owned(), Value::Str(ident.clone())), ("AutomateProcessing".to_owned(), Value::Str("AutoUpdate".to_owned()))]
            } else {
                vec![("Identity".to_owned(), Value::Str(ident.clone())), ("WorkingHoursTimeZone".to_owned(), Value::Str(host.time_zone().await.unwrap_or_else(|| "UTC".to_owned())))]
            };
            if r.run(host, set, params).await.is_none() {
                return Ok(Some(r.json()));
            }
        }
        _ => {}
    }
    if let Some(objs) = r.run(host, get, vec![("Identity".to_owned(), Value::Str(ident))]).await
        && let Some(o) = objs.into_iter().next()
    {
        let field = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
        let text = |n: &str| field(n).map(|v| v.to_text()).unwrap_or_default();
        let flag = |n: &str| V::Bool(matches!(field(n), Some(V::Bool(true))) || text(n).eq_ignore_ascii_case("true"));
        let members = if workflow {
            vec![
                ("AddNewRequestsTentatively".to_owned(), flag("AddNewRequestsTentatively")),
                ("AutomateProcessing".to_owned(), V::Str(text("AutomateProcessing"))),
                ("ProcessExternalMeetingMessages".to_owned(), flag("ProcessExternalMeetingMessages")),
                ("RemoveForwardedMeetingNotifications".to_owned(), flag("RemoveForwardedMeetingNotifications")),
                ("RemoveOldMeetingMessages".to_owned(), flag("RemoveOldMeetingMessages")),
            ]
        } else if path == APPEARANCE {
            appearance_members(host, &o).await
        } else {
            let minutes = span_minutes(&text("DefaultReminderTime"));
            vec![
                ("DefaultReminderTime".to_owned(), V::Id { raw: minutes.to_string(), display: reminder_text(host, minutes) }),
                ("ReminderSoundEnabled".to_owned(), flag("ReminderSoundEnabled")),
                ("RemindersEnabled".to_owned(), flag("RemindersEnabled")),
            ]
        };
        r.output.push((format!("{row}:ECP"), id, members));
    }
    Ok(Some(r.json()))
}

/// The members of `CalendarAppearanceConfiguration`, in the order `DataContractJsonSerializer` writes them (alphabetical).
async fn appearance_members(host: &LiveHost, o: &[(String, V)]) -> Vec<(String, V)> {
    let field = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
    let text = |n: &str| field(n).map(|v| v.to_text()).unwrap_or_default();
    let flag = |n: &str| V::Bool(matches!(field(n), Some(V::Bool(true))) || text(n).eq_ignore_ascii_case("true"));
    let int = |n: &str| match text(n).as_str() {
        "FirstFourDayWeek" => 2,
        "FirstFullWeek" => 3,
        // `FirstWeekOfYear` getter: LegacyNotSet is 1
        _ => 1,
    };
    let week_start = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"].iter().position(|d| *d == text("WeekStartDay")).unwrap_or(0) as i64;
    let work_zone = text("WorkingHoursTimeZone");
    let user_zone = host.time_zone().await;
    // `RbacPrincipal.UserTimeZone` is null when the user chose none: the server's zone is shown
    let current = user_zone.clone().unwrap_or_else(|| "UTC".to_owned());
    let different = user_zone.as_ref().is_some_and(|z| *z != work_zone);
    let bidi = |s: &str| s.replace('(', "&#x200E;(").replace(')', ")&#x200E;");
    let label = host.table_string("OwaOptionStrings", "TimeZoneLabelText").unwrap_or_default().replace("{0}", &bidi(&ex_owa::time_zone_display_name(&work_zone)));
    let note = host.table_string("OwaOptionStrings", "UpdateTimeZoneNoteLinkText").unwrap_or_default().replace("{0}", &bidi(&ex_owa::time_zone_display_name(&current)));
    let time_format = user_time_format(host).await;
    let hours = |n: &str| {
        let minutes = span_minutes(&text(n));
        V::Id { raw: minutes.to_string(), display: format_time(&time_format, minutes) }
    };
    vec![
        ("FirstWeekOfYear".to_owned(), V::Int(int("FirstWeekOfYear"))),
        ("IsTimeZoneDifferent".to_owned(), V::Bool(different)),
        ("ShowWeekNumbers".to_owned(), flag("ShowWeekNumbers")),
        ("TimeIncrement".to_owned(), V::Str(if text("TimeIncrement") == "FifteenMinutes" { "15" } else { "30" }.to_owned())),
        ("UpdateTimeZoneNoteLink".to_owned(), V::Str(note)),
        ("WeekStartDay".to_owned(), V::Int(week_start)),
        ("WorkDays".to_owned(), V::Int(days_bits(&text("WorkDays")))),
        ("WorkingHoursEndTime".to_owned(), hours("WorkingHoursEndTime")),
        ("WorkingHoursStartTime".to_owned(), hours("WorkingHoursStartTime")),
        ("WorkingHoursTimeZone".to_owned(), V::Str(label)),
    ]
}

/// `DaysOfWeek` text (`Monday, Wednesday`, `Weekdays`, `AllDays`) as its flags.
fn days_bits(s: &str) -> i64 {
    s.split(',')
        .map(|n| match n.trim() {
            "Sunday" => 1,
            "Monday" => 2,
            "Tuesday" => 4,
            "Wednesday" => 8,
            "Thursday" => 16,
            "Friday" => 32,
            "Weekdays" => 62,
            "Saturday" => 64,
            "WeekendDays" => 65,
            "AllDays" => 127,
            _ => 0,
        })
        .fold(0, |a, b| a | b)
}

/// The whole minutes of a `TimeSpan` text (`[d.]hh:mm:ss`).
fn span_minutes(s: &str) -> i64 {
    let (days, clock) = s.split_once('.').filter(|(d, _)| d.chars().all(|c| c.is_ascii_digit())).map_or((0, s), |(d, c)| (d.parse::<i64>().unwrap_or(0), c));
    let mut it = clock.split(':').map(|p| p.parse::<i64>().unwrap_or(0));
    days * 1440 + it.next().unwrap_or(0) * 60 + it.next().unwrap_or(0)
}

/// A `TimeSpan` of whole minutes as the cmdlet's parameter text.
fn span_text(minutes: i64) -> String {
    let (sign, m) = (if minutes < 0 { "-" } else { "" }, minutes.unsigned_abs());
    format!("{sign}{}.{:02}:{:02}:00", m / 1440, m % 1440 / 60, m % 60)
}

/// `RbacPrincipal.TimeFormat`: the user's time pattern.
async fn user_time_format(host: &LiveHost) -> String {
    let Ok(account) = host.state.store.account(host.rbac.account).await else { return "h:mm tt".to_owned() };
    let reg = ex_owa::load_regional(&host.state, &account).await;
    let first = |l: &str| l.split(", ").next().unwrap_or_default().to_owned();
    let default = ex_directory::culture_formats::lookup(reg.culture_or_default()).map_or_else(|| "h:mm tt".to_owned(), |(_, t)| first(t));
    ex_owa::option_text(&host.state, &account, "timeformat").await.filter(|s| !s.is_empty()).unwrap_or(default)
}

/// `DateTime.ToString(pattern)` for a time of day: `h`, `hh`, `H`, `HH`, `m`, `mm`, `s`, `ss`, `t`, `tt`, quoted text and
/// literals (the AM/PM designators of the invariant culture).
fn format_time(pattern: &str, minutes: i64) -> String {
    let (h, m) = (minutes / 60 % 24, minutes % 60);
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let run = chars[i..].iter().take_while(|x| **x == c).count();
        match c {
            'h' => out.push_str(&if run == 1 { format!("{}", if h % 12 == 0 { 12 } else { h % 12 }) } else { format!("{:02}", if h % 12 == 0 { 12 } else { h % 12 }) }),
            'H' => out.push_str(&if run == 1 { format!("{h}") } else { format!("{h:02}") }),
            'm' => out.push_str(&if run == 1 { format!("{m}") } else { format!("{m:02}") }),
            's' => out.push_str(if run == 1 { "0" } else { "00" }),
            't' => out.push_str(if run == 1 { if h < 12 { "A" } else { "P" } } else if h < 12 { "AM" } else { "PM" }),
            '\'' | '"' => {
                let end = chars[i + 1..].iter().position(|x| *x == c).map_or(chars.len(), |p| i + 1 + p);
                out.extend(&chars[i + 1..end]);
                i = end + 1;
                continue;
            }
            '\\' if i + 1 < chars.len() => {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            _ => out.extend(std::iter::repeat_n(c, run)),
        }
        i += run;
    }
    out
}

/// `CalendarReminderConfiguration.ReminderTime`: weeks, days, hours and minutes, each part in direction marks.
fn reminder_text(host: &LiveHost, total: i64) -> String {
    let unit = |n: i64, one: &str, many: &str| {
        let name = host.table_string("OwaOptionStrings", if n > 1 { many } else { one }).unwrap_or_default();
        if n > 0 { format!("{LRM}{n} {name} {LRM}") } else { String::new() }
    };
    format!(
        "{}{}{}{}",
        unit(total / 10080, "Week", "Weeks"),
        unit(total % 10080 / 1440, "Day", "Days"),
        unit(total % 10080 % 1440 / 60, "Hour", "Hours"),
        unit(total % 10080 % 1440 % 60, "Minute", "Minutes")
    )
}

/// The cmdlet parameters of the members of `SetCalendarAppearanceConfiguration` / `SetCalendarReminderConfiguration` the client sent
/// (`Identity` first). Times are minutes (`TimeSpan.FromMinutes`).
fn set_parameters(ident: &str, props: &serde_json::Value, appearance: bool) -> Vec<(String, Value)> {
    let mut p = vec![("Identity".to_owned(), Value::Str(ident.to_owned()))];
    let Some(o) = props.as_object() else { return p };
    let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
    let ints: &[&str] = if appearance { &["WorkDays", "WeekStartDay", "FirstWeekOfYear"] } else { &[] };
    let spans: &[&str] = if appearance { &["WorkingHoursStartTime", "WorkingHoursEndTime"] } else { &["DefaultReminderTime"] };
    let bools: &[&str] = if appearance { &["ShowWeekNumbers"] } else { &["RemindersEnabled", "ReminderSoundEnabled"] };
    // the order of the object (`SetMailboxCalendarConfiguration` binds in the order the members were assigned; the cmdlet validates in its own)
    for n in ints {
        if let Some(v) = get(n) {
            p.push(((*n).to_owned(), Value::Str(v.as_i64().unwrap_or(0).to_string())));
        }
    }
    for n in spans {
        if let Some(v) = get(n) {
            p.push(((*n).to_owned(), Value::Str(span_text(v.as_i64().unwrap_or(0)))));
        }
    }
    for n in bools {
        if let Some(v) = get(n) {
            p.push(((*n).to_owned(), Value::Bool(v.as_bool().unwrap_or(false))));
        }
    }
    if appearance {
        for n in ["WorkingHoursTimeZone", "TimeIncrement"] {
            if let Some(v) = get(n)
                && let Some(s) = v.as_str()
            {
                p.push((n.to_owned(), Value::Str(s.to_owned())));
            }
        }
    }
    p
}

/// `SetCalendarWorkflowConfiguration`: the members the client sent.
fn workflow_parameters(ident: &str, props: &serde_json::Value) -> Vec<(String, Value)> {
    let mut p = vec![("Identity".to_owned(), Value::Str(ident.to_owned()))];
    let Some(o) = props.as_object() else { return p };
    let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
    if let Some(v) = get("AutomateProcessing").and_then(|v| v.as_str()) {
        p.push(("AutomateProcessing".to_owned(), Value::Str(v.to_owned())));
    }
    for n in ["RemoveOldMeetingMessages", "AddNewRequestsTentatively", "ProcessExternalMeetingMessages", "RemoveForwardedMeetingNotifications"] {
        if let Some(v) = get(n) {
            p.push((n.to_owned(), Value::Bool(v.as_bool().unwrap_or(false))));
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_patterns_format_like_dotnet() {
        assert_eq!(format_time("h:mm tt", 17 * 60), "5:00 PM");
        assert_eq!(format_time("h:mm tt", 570), "9:30 AM");
        assert_eq!(format_time("h:mm tt", 0), "12:00 AM");
        assert_eq!(format_time("HH:mm", 9 * 60 + 5), "09:05");
        assert_eq!(format_time("H.mm 'Uhr'", 15 * 60), "15.00 Uhr");
    }

    #[test]
    fn spans_and_flags_round_trip() {
        assert_eq!(span_minutes("1.02:00:00"), 1560);
        assert_eq!(span_minutes("00:15:00"), 15);
        assert_eq!(span_text(1560), "1.02:00:00");
        assert_eq!(days_bits("Monday, Wednesday"), 10);
        assert_eq!(days_bits("Weekdays"), 62);
        assert_eq!(days_bits("None"), 0);
    }
}
