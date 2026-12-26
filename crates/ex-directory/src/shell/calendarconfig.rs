//! `Get-MailboxCalendarConfiguration` and `Set-MailboxCalendarConfiguration`: the user's own calendar options (the Options >
//! Calendar page of the control panel, OWA's calendar options).
//!
//! The stores
//! are the ones OWA uses (`ex-owa` `owa_calendar_options.rs`, `options_mail.rs`), through `ex_store::userconfig`.
//! Validation texts, defaults and the property order are the lab's (`analysis/112-ecp-options-trace.md` section 10).
//!
//! The Set cmdlet has the parameters the lab shows (the weather, events-from-email, local events and calendar feed members are
//! not parameters of this build's cmdlet for a Role Based Access Control user; Get returns them with the stored value or the
//! schema default).
//!
//! Not ported: `SetMailboxCalendarConfiguration.HandleAgendaMailSet` (the agenda mail timer item) and the
//! `ReminderSettingsAssistant` run; setting `AgendaMailEnabled` stores the flag only (exmail sends no agenda mail).

use super::args::{Kind, Param, p};
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::Target;
use ex_store::{FolderRole, WorkHoursZone, WorkingHours};
use serde_json::Value;

const CALENDAR_CONFIG: &str = "Calendar";
const REMINDER_KEY: &str = "piRemindDefault";
/// `CalendarReminderTimeSpanConstraint.MaxCalendarReminderTimeSpan` (1059202 days 23:59) in minutes.
const MAX_REMINDER_MINUTES: i64 = 1_059_202 * 1440 + 23 * 60 + 59;
/// `WorkingHoursSchema` defaults: Monday to Friday, 8:00 to 17:00, Pacific Standard Time.
pub const DEFAULT_WORK_DAYS: u8 = 62;
pub const DEFAULT_WORK_START: u16 = 480;
pub const DEFAULT_WORK_END: u16 = 1020;
pub const DEFAULT_WORK_ZONE: &str = "Pacific Standard Time";
pub const CUSTOM_ZONE_ID: &str = "tzone://Microsoft/Custom";

const DAY_NAMES: &[(&str, i64)] = &[("Sunday", 0), ("Monday", 1), ("Tuesday", 2), ("Wednesday", 3), ("Thursday", 4), ("Friday", 5), ("Saturday", 6)];
const WEEK_RULES: &[(&str, i64)] = &[("LegacyNotSet", 0), ("FirstDay", 1), ("FirstFourDayWeek", 2), ("FirstFullWeek", 3)];
const INCREMENT: &[(&str, i64)] = &[("FifteenMinutes", 15), ("ThirtyMinutes", 30)];
const WEATHER_ENABLED: &[(&str, i64)] = &[("FirstRun", 0), ("Disabled", 1), ("Enabled", 2)];
const WEATHER_UNIT: &[(&str, i64)] = &[("Default", 0), ("Celsius", 1), ("Fahrenheit", 2)];
const AGENDA: &[(&str, i64)] = &[("Default", 0), ("AM", 1), ("PM", 2)];
/// `Microsoft.Exchange.Data.DaysOfWeek` (a flags enumeration).
const DAYS_OF_WEEK: &[(&str, i64)] = &[
    ("None", 0),
    ("Sunday", 1),
    ("Monday", 2),
    ("Tuesday", 4),
    ("Wednesday", 8),
    ("Thursday", 16),
    ("Friday", 32),
    ("Weekdays", 62),
    ("Saturday", 64),
    ("WeekendDays", 65),
    ("AllDays", 127),
];

/// The kind of a stored entry.
#[derive(Clone, Copy)]
enum K {
    B(bool),
    /// An enumeration: its table, the default value.
    E(&'static [(&'static str, i64)], i64),
    I(i64),
    S,
}

/// Where a member of the object comes from.
enum Src {
    /// An entry of `OWA.UserOptions` (the key).
    Dict(&'static str, K),
    Hours,
    Reminder,
    /// Never stored here: the value shown.
    Fixed(Cell),
}

use K::{B, E, I, S};

/// `MailboxCalendarConfigurationSchema` in the order of the object (lab `Get-MailboxCalendarConfiguration | fl *`).
fn members() -> Vec<(&'static str, Src)> {
    use Src::{Dict, Fixed};
    vec![
        ("WorkDays", Src::Hours),
        ("WorkingHoursStartTime", Src::Hours),
        ("WorkingHoursEndTime", Src::Hours),
        ("WorkingHoursTimeZone", Src::Hours),
        ("WeekStartDay", Dict("weekstartday", E(DAY_NAMES, 0))),
        ("ShowWeekNumbers", Dict("showweeknumbers", B(false))),
        ("FirstWeekOfYear", Dict("firstweekofyear", E(WEEK_RULES, 1))),
        ("TimeIncrement", Dict("hourincrement", E(INCREMENT, 30))),
        ("RemindersEnabled", Dict("enablereminders", B(true))),
        ("ReminderSoundEnabled", Dict("enableremindersound", B(true))),
        ("DefaultReminderTime", Src::Reminder),
        ("WeatherEnabled", Dict("WeatherEnabled", E(WEATHER_ENABLED, 0))),
        ("WeatherUnit", Dict("WeatherUnit", E(WEATHER_UNIT, 0))),
        ("WeatherLocations", Fixed(Cell::Multi(Vec::new()))),
        ("WeatherLocationBookmark", Dict("WeatherLocationBookmark", I(0))),
        ("DefaultMeetingDuration", Dict("DefaultMeetingDuration", I(30))),
        ("AgendaMailEnabled", Dict("AgendaMailEnabled", B(false))),
        ("SkipAgendaMailOnFreeDays", Dict("SkipAgendaMailOnFreeDays", B(true))),
        ("DailyAgendaMailSchedule", Dict("DailyAgendaMailSchedule", E(AGENDA, 0))),
        ("AgendaMailIntroductionEnabled", Dict("AgendaMailIntroductionEnabled", B(true))),
        ("EventsFromEmailEnabled", Dict("EventsFromEmailEnabled", B(true))),
        ("EventsFromEmailDelegateChecked", Dict("EventsFromEmailDelegateChecked", B(false))),
        ("EventsFromEmailShadowMailboxChecked", Dict("EventsFromEmailShadowMailboxChecked", B(false))),
        ("ReportEventsCreatedFromEmailEnabled", Dict("ReportEventsCreatedFromEmailEnabled", B(true))),
        ("CreateEventsFromEmailAsPrivate", Dict("CreateEventsFromEmailAsPrivate", B(true))),
        ("FlightEventsFromEmailEnabled", Dict("FlightEventsFromEmailEnabled", B(true))),
        ("DiningEventsFromEmailEnabled", Dict("DiningEventsFromEmailEnabled", B(true))),
        ("HotelEventsFromEmailEnabled", Dict("HotelEventsFromEmailEnabled", B(true))),
        ("RentalCarEventsFromEmailEnabled", Dict("RentalCarEventsFromEmailEnabled", B(true))),
        ("EntertainmentEventsFromEmailEnabled", Dict("EntertainmentEventsFromEmailEnabled", B(true))),
        ("PackageDeliveryEventsFromEmailEnabled", Dict("PackageDeliveryEventsFromEmailEnabled", B(false))),
        ("InvoiceEventsFromEmailEnabled", Dict("InvoiceEventsFromEmailEnabled", B(true))),
        ("UseBrightCalendarColorThemeInOwa", Dict("UseBrightCalendarColorThemeInOwa", B(false))),
        ("CalendarFeedsPreferredLanguage", Dict("CalendarFeedsPreferredLanguage", S)),
        ("CalendarFeedsPreferredRegion", Dict("CalendarFeedsPreferredRegion", S)),
        ("CalendarFeedsRootPageId", Dict("CalendarFeedsRootPageId", S)),
        ("ConversationalSchedulingEnabled", Dict("ConversationalSchedulingEnabled", B(true))),
        // `UserConfigurationObject` members that are always on for this build's mailbox
        ("IsMailboxSectionEnabled", Fixed(Cell::Bool(true))),
        ("IsCalendarSectionEnabled", Fixed(Cell::Bool(true))),
        ("IsWorkingHoursSectionEnabled", Fixed(Cell::Bool(true))),
        ("LocalEventsEnabled", Dict("LocalEventsEnabled", E(WEATHER_ENABLED, 0))),
        ("LocalEventsLocation", Fixed(Cell::Empty)),
        ("AgendaPaneEnabled", Dict("AgendaPaneEnabled", B(true))),
    ]
}

fn mailbox_of(ctx: &Ctx<'_>, snap: &crate::snapshot::Snapshot, ident: &str) -> Result<i64, Error> {
    match lookup::find_one(ctx, snap, ident, Scope::Mailbox, Miss::Object, Many::Entries) {
        Ok(Target::Account(id)) => Ok(id),
        _ => Err(Error::new(format!("The specified mailbox \"{ident}\" doesn't exist."))),
    }
}

// ---- stored entries ----------------------------------------------------------------------------------------------------------

/// `StoreValueConverter.ConvertValueFromStore`: an entry of another type than the member's keeps the default.
fn typed(k: K, e: &Value) -> Option<Value> {
    let (ty, raw) = (e["type"].as_str()?, e["values"][0].as_str()?);
    match k {
        B(_) => (ty == "Boolean").then(|| raw.to_ascii_lowercase()).filter(|r| r == "true" || r == "false").map(|r| Value::Bool(r == "true")),
        E(..) | I(_) => matches!(ty, "Integer32" | "UnsignedInteger32" | "Integer64" | "UnsignedInteger64" | "Byte").then(|| raw.trim().parse::<i64>().ok()).flatten().map(Value::from),
        S => (ty == "String").then(|| Value::String(raw.to_owned())),
    }
}

/// A `TimeSpan` as .NET writes it (`[-][d.]hh:mm:ss`).
fn time_span(minutes: i64) -> String {
    let sign = if minutes < 0 { "-" } else { "" };
    let m = minutes.unsigned_abs();
    let (d, h, mm) = (m / 1440, m % 1440 / 60, m % 60);
    if d > 0 { format!("{sign}{d}.{h:02}:{mm:02}:00") } else { format!("{sign}{h:02}:{mm:02}:00") }
}

/// A flags enumeration as `Enum.ToString` writes it: the largest members first, listed in ascending order.
fn flags_text(table: &[(&str, i64)], v: i64) -> String {
    if v == 0 {
        return "None".into();
    }
    let mut rest = v;
    let mut names: Vec<&str> = Vec::new();
    let mut sorted: Vec<&(&str, i64)> = table.iter().filter(|(_, n)| *n != 0).collect();
    sorted.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (name, n) in sorted {
        if rest & n == *n {
            names.push(name);
            rest &= !n;
        }
    }
    names.reverse();
    names.join(", ")
}

fn enum_text(table: &[(&str, i64)], v: i64) -> String {
    table.iter().find(|(_, n)| *n == v).map_or_else(|| v.to_string(), |(name, _)| (*name).to_owned())
}

/// A member's value read from the dictionary.
fn dict_cell(dict: &[(String, Value)], key: &str, k: K) -> Cell {
    let stored = dict.iter().find(|(n, _)| n == key).and_then(|(_, e)| typed(k, e));
    match k {
        B(d) => Cell::Bool(stored.and_then(|v| v.as_bool()).unwrap_or(d)),
        I(d) => Cell::Int(stored.and_then(|v| v.as_i64()).unwrap_or(d)),
        // A stored value outside the enumeration
        // is replaced by the culture's (lab: a stored 9 reads as Sunday); `hourincrement` is shown as it is stored.
        E(table, d) => {
            let n = stored.and_then(|v| v.as_i64()).filter(|n| key != "weekstartday" || (0..=6).contains(n)).filter(|n| key != "firstweekofyear" || (0..=3).contains(n)).unwrap_or(d);
            Cell::text(enum_text(table, n))
        }
        S => Cell::text(stored.and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()),
    }
}

async fn dictionary(ctx: &Ctx<'_>, id: i64) -> Result<Vec<(String, Value)>, Error> {
    Ok(ex_store::userconfig::mailbox_option_entries(ctx.store, id).await?)
}

/// The stored working hours of the mailbox as `(days, start, end, zone name)`; the schema defaults when there is no message.
async fn hours(ctx: &Ctx<'_>, id: i64) -> Result<(u8, u16, u16, String), Error> {
    let w = ctx.store.working_hours(id).await?;
    Ok(if w.is_default { (DEFAULT_WORK_DAYS, DEFAULT_WORK_START, DEFAULT_WORK_END, DEFAULT_WORK_ZONE.to_owned()) } else { (w.days, w.start_minutes, w.end_minutes, w.time_zone.name) })
}

/// A working hours zone name that is not a zone of the server is the customized time zone.
fn zone_text(name: &str) -> String {
    if name.is_empty() || name.eq_ignore_ascii_case(CUSTOM_ZONE_ID) || ex_cal::Zone::resolve(name).is_none() { CUSTOM_ZONE_ID.to_owned() } else { name.to_owned() }
}

async fn reminder_minutes(ctx: &Ctx<'_>, id: i64) -> Result<i64, Error> {
    let cal = ex_store::userconfig::folder_config_entries(ctx.store, id, FolderRole::Calendar, CALENDAR_CONFIG).await?;
    Ok(cal.iter().find(|(k, _)| k == REMINDER_KEY).and_then(|(_, e)| typed(I(15), e)).and_then(|v| v.as_i64()).filter(|m| (0..=MAX_REMINDER_MINUTES).contains(m)).unwrap_or(15))
}

pub fn get_params() -> Vec<Param> {
    vec![p("Identity", Kind::Str).req()]
}

pub fn set_params() -> Vec<Param> {
    // The parameters the lab's cmdlet has (analysis/112-ecp-options-trace.md section 10).
    vec![
        p("Identity", Kind::Str).req(),
        p("WorkDays", Kind::Str),
        p("WorkingHoursStartTime", Kind::Str),
        p("WorkingHoursEndTime", Kind::Str),
        p("WorkingHoursTimeZone", Kind::Str),
        p("WeekStartDay", Kind::Str),
        p("ShowWeekNumbers", Kind::Bool),
        p("FirstWeekOfYear", Kind::Str),
        p("TimeIncrement", Kind::Str),
        p("RemindersEnabled", Kind::Bool),
        p("ReminderSoundEnabled", Kind::Bool),
        p("DefaultReminderTime", Kind::Str),
        p("DefaultMeetingDuration", Kind::Int),
        p("AgendaMailEnabled", Kind::Bool),
        p("SkipAgendaMailOnFreeDays", Kind::Bool),
        p("DailyAgendaMailSchedule", Kind::Str),
        p("UseBrightCalendarColorThemeInOwa", Kind::Bool),
        p("ConversationalSchedulingEnabled", Kind::Bool),
    ]
}

pub(crate) async fn get_calendar(ctx: &mut Ctx<'_>, b: super::args::Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;
    let dict = dictionary(ctx, id).await?;
    let (days, start, end, zone) = hours(ctx, id).await?;
    let reminder = reminder_minutes(ctx, id).await?;
    let mut o = Obj::new();
    for (name, src) in members() {
        let cell = match src {
            Src::Dict(key, k) => dict_cell(&dict, key, k),
            Src::Hours => match name {
                "WorkDays" => Cell::text(flags_text(DAYS_OF_WEEK, i64::from(days))),
                "WorkingHoursStartTime" => Cell::text(time_span(i64::from(start))),
                "WorkingHoursEndTime" => Cell::text(time_span(i64::from(end))),
                _ => Cell::text(zone_text(&zone)),
            },
            Src::Reminder => Cell::text(time_span(reminder)),
            Src::Fixed(c) => c,
        };
        o = o.with(name, cell);
    }
    let identity = ctx.env.identity(snap.account(id).map(|a| a.name()).unwrap_or_default());
    Ok(Out::list(vec![o.with("Identity", Cell::text(identity)).with("IsValid", Cell::Bool(true)).with("ObjectState", Cell::text("New"))]))
}

// ---- Set ---------------------------------------------------------------------------------------------------------------------

fn transform_error(param: &str, v: &str, ty: &str, why: &str) -> Error {
    Error::new(format!("Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{v}\" to type \"{ty}\". {why}"))
}

fn bind_error(param: &str, why: &str) -> Error {
    Error::new(format!("Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"{why}\""))
}

/// An enumeration argument: a member name (any case) or a number that is a member (`Enum` conversion of PowerShell).
fn enum_arg(param: &str, ty: &str, table: &[(&str, i64)], v: &str) -> Result<i64, Error> {
    let t = v.trim();
    if let Some((_, n)) = table.iter().find(|(name, _)| name.eq_ignore_ascii_case(t)) {
        return Ok(*n);
    }
    if let Ok(n) = t.parse::<i64>()
        && table.iter().any(|(_, m)| *m == n)
    {
        return Ok(n);
    }
    let names: Vec<&str> = table.iter().map(|(n, _)| *n).collect();
    if t.parse::<i64>().is_ok() {
        return Err(transform_error(
            param,
            v,
            ty,
            &format!("due to enumeration values that are not valid. Specify one of the following enumeration values and try again. The possible enumeration values are \"{}\".", names.join(",")),
        ));
    }
    Err(transform_error(param, v, ty, &format!("Error: \"Unable to match the identifier name {t} to a valid enumerator name. Specify one of the following enumerator names and try again:\n{}\"", names.join(", "))))
}

/// `Microsoft.Exchange.Data.DaysOfWeek`: names separated by commas, or a number made of the members' bits.
fn days_arg(v: &str) -> Result<u8, Error> {
    const TY: &str = "Microsoft.Exchange.Data.DaysOfWeek";
    let t = v.trim();
    if let Ok(n) = t.parse::<i64>() {
        return u8::try_from(n).ok().filter(|n| *n <= 127).ok_or_else(|| {
            let names: Vec<&str> = DAYS_OF_WEEK.iter().map(|(n, _)| *n).collect();
            transform_error("WorkDays", v, TY, &format!("due to enumeration values that are not valid. Specify one of the following enumeration values and try again. The possible enumeration values are \"{}\".", names.join(",")))
        });
    }
    let mut bits = 0i64;
    for part in t.split(',') {
        bits |= enum_arg("WorkDays", TY, DAYS_OF_WEEK, part).map_err(|_| {
            let names: Vec<&str> = DAYS_OF_WEEK.iter().map(|(n, _)| *n).collect();
            transform_error("WorkDays", v, TY, &format!("Error: \"Unable to match the identifier name {} to a valid enumerator name. Specify one of the following enumerator names and try again:\n{}\"", part.trim(), names.join(", ")))
        })?;
    }
    Ok(bits as u8)
}

/// `TimeSpan.Parse` as PowerShell converts a string: `[-][d.]hh:mm[:ss[.fffffff]]`, or a number of days. Whole minutes, seconds
/// and the rest of the fraction apart: `(minutes, has_seconds_or_fraction)`.
fn time_span_arg(param: &str, v: &str) -> Result<(i64, bool), Error> {
    let bad = || transform_error(param, v, "System.TimeSpan", "Error: \"String was not recognized as a valid TimeSpan.\"");
    let t = v.trim();
    let (neg, t) = t.strip_prefix('-').map_or((false, t), |r| (true, r));
    let (days, clock) = match t.split_once(':') {
        None => return t.parse::<u32>().map(|d| (i64::from(d) * 1440 * if neg { -1 } else { 1 }, false)).map_err(|_| bad()),
        Some((head, tail)) => match head.split_once('.') {
            Some((d, h)) => (d.parse::<i64>().map_err(|_| bad())?, format!("{h}:{tail}")),
            None => (0, format!("{head}:{tail}")),
        },
    };
    let parts: Vec<&str> = clock.split(':').collect();
    let num = |x: &str| x.parse::<i64>().map_err(|_| bad());
    let (mut days, mut h, mut m) = (days, num(parts[0])?, num(parts.get(1).copied().unwrap_or(""))?);
    let mut sub = false;
    if parts.len() > 3 {
        return Err(bad());
    }
    // .NET: `a:b:c` is hours:minutes:seconds, and days:hours:minutes when the first number is no hour (lab: "24:00:00" is 24 days).
    if parts.len() == 3 && h >= 24 && !t.contains('.') {
        days = h;
        (h, m) = (m, num(parts[2])?);
    } else if let Some(s) = parts.get(2) {
        let (sec, frac) = s.split_once('.').unwrap_or((s, ""));
        let sec = sec.parse::<i64>().map_err(|_| bad())?;
        if !(0..60).contains(&sec) || !frac.chars().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        sub = sec != 0 || frac.chars().any(|c| c != '0');
    }
    if !(0..24).contains(&h) || !(0..60).contains(&m) || days < 0 {
        return Err(bad());
    }
    let minutes = days * 1440 + h * 60 + m;
    Ok((if neg { -minutes } else { minutes }, sub))
}

/// `CalendarReminderTimeSpanConstraint.Validate`.
// Lab: a negative value, a value with seconds, and a value above the maximum have these texts.
fn reminder_fault(text: &str, minutes: i64, sub: bool) -> Option<String> {
    if minutes < 0 {
        return Some(format!("The value \"{}\" is invalid. The calendar reminder time can't be a negative number.", time_span(minutes)));
    }
    if sub {
        return Some(format!("The value \"{text}\" is invalid. The calendar reminder time shouldn't include seconds or milliseconds."));
    }
    (minutes > MAX_REMINDER_MINUTES).then(|| format!("The value \"{}\" is too large.", time_span(minutes)))
}

/// The stored form of the dictionary members changed by the request: `(key, type, text)`.
fn dict_entry(key: &'static str, k: K, v: &str) -> (&'static str, &'static str, String) {
    match k {
        B(_) => (key, "Boolean", v.to_owned()),
        E(..) | I(_) => (key, "Integer32", v.to_owned()),
        S => (key, "String", v.to_owned()),
    }
}

pub(crate) async fn set_calendar(ctx: &mut Ctx<'_>, b: super::args::Bound) -> Result<Out, Error> {
    let snap = ctx.snapshot().await?;
    let id = mailbox_of(ctx, &snap, b.str("Identity").unwrap_or_default())?;

    // Parameter binding, in the order of the object (the first member that is refused ends the command).
    let mut work_days: Option<u8> = None;
    let mut times: [Option<u16>; 2] = [None, None];
    let mut zone: Option<String> = None;
    let mut reminder: Option<i64> = None;
    let mut set: Vec<(&'static str, &'static str, String)> = Vec::new();
    let mut first_week: Option<i64> = None;
    for (name, src) in members() {
        if !b.has(name) {
            continue;
        }
        match (name, &src) {
            ("WorkDays", _) => work_days = Some(days_arg(b.str(name).unwrap_or_default())?),
            ("WorkingHoursStartTime" | "WorkingHoursEndTime", _) => {
                let v = b.str(name).unwrap_or_default();
                let (m, _) = time_span_arg(name, v)?;
                if !(0..1440).contains(&m) {
                    let shown = if m < 0 { time_span(m) } else if m >= 1440 { format!("{}.{:02}:{:02}:00", m / 1440, m % 1440 / 60, m % 60) } else { time_span(m) };
                    return Err(bind_error(name, &format!("The property, ({shown}), is out of range. The valid range is from 00:00:00 to 23:59:59.9999999.")));
                }
                times[usize::from(name == "WorkingHoursEndTime")] = Some(m as u16);
            }
            ("WorkingHoursTimeZone", _) => {
                let z = b.str(name).unwrap_or_default();
                if ex_cal::Zone::resolve(z).is_none() {
                    return Err(transform_error(name, z, "Microsoft.Exchange.Data.Storage.Management.ExTimeZoneValue", "Error: \"The time zone specified is not valid.\""));
                }
                zone = Some(z.to_owned());
            }
            ("DefaultReminderTime", _) => {
                let v = b.str(name).unwrap_or_default();
                let (m, sub) = time_span_arg(name, v)?;
                if let Some(why) = reminder_fault(v.trim(), m, sub) {
                    return Err(bind_error(name, &why));
                }
                reminder = Some(m);
            }
            (_, Src::Dict(key, k)) => match name {
                "WeekStartDay" => set.push(dict_entry(key, *k, &enum_arg(name, "Microsoft.Exchange.Data.Storage.Management.DayOfWeek", DAY_NAMES, b.str(name).unwrap_or_default())?.to_string())),
                "FirstWeekOfYear" => {
                    let n = enum_arg(name, "Microsoft.Exchange.Data.Storage.Management.FirstWeekRules", WEEK_RULES, b.str(name).unwrap_or_default())?;
                    first_week = Some(n);
                    set.push(dict_entry(key, *k, &n.to_string()));
                }
                "TimeIncrement" => set.push(dict_entry(key, *k, &enum_arg(name, "Microsoft.Exchange.Data.Storage.Management.HourIncrement", INCREMENT, b.str(name).unwrap_or_default())?.to_string())),
                "DailyAgendaMailSchedule" => set.push(dict_entry(key, *k, &enum_arg(name, "Microsoft.Exchange.Data.Storage.Management.AgendaMailSchedule", AGENDA, b.str(name).unwrap_or_default())?.to_string())),
                "DefaultMeetingDuration" => {
                    let n = b.int(name).unwrap_or(0);
                    if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&n) {
                        return Err(transform_error(name, &n.to_string(), "System.Int32", "Error: \"Value was either too large or too small for an Int32.\""));
                    }
                    if n < 0 {
                        return Err(bind_error(name, "The default meeting duration can't be set to fewer than zero minutes."));
                    }
                    set.push(dict_entry(key, *k, &n.to_string()));
                }
                _ => {
                    if let Some(v) = b.bool(name) {
                        set.push(dict_entry(key, *k, if v { "True" } else { "False" }));
                    }
                }
            },
            _ => {}
        }
    }
    if first_week == Some(0) {
        return Err(Error::new("\"LegacyNotSet\" isn't a valid value for the \"FirstWeekOfYear\" parameter. The allowed values are: FirstDay, FirstFourDayWeek, FirstFullWeek.".to_owned()));
    }

    // The working hours: `WorkingHoursAdapter.InternalSave` runs on every save (a mailbox without the message gets one, in the
    // requested time zone or the schema's Pacific Standard Time).
    let exists = ctx.store.has_working_hours_message(id).await?;
    let current = ctx.store.working_hours(id).await?;
    let usable = exists && !current.is_default;
    let mut w = if usable {
        current.clone()
    } else {
        WorkingHours { days: DEFAULT_WORK_DAYS, start_minutes: DEFAULT_WORK_START, end_minutes: DEFAULT_WORK_END, time_zone: work_hours_zone(DEFAULT_WORK_ZONE), is_default: false }
    };
    let before = usable.then(|| w.clone());
    w.days = work_days.unwrap_or(w.days);
    w.start_minutes = times[0].unwrap_or(w.start_minutes);
    w.end_minutes = times[1].unwrap_or(w.end_minutes);
    if w.start_minutes > w.end_minutes {
        return Err(Error::new("The end time that you entered occurs before the start time. The start time must occur before the end time."));
    }
    if let Some(z) = zone {
        w.time_zone = work_hours_zone(&z);
    } else if w.time_zone.name.is_empty() || ex_cal::Zone::resolve(&w.time_zone.name).is_none() {
        // The stored zone of an unknown name is read as the custom zone and saved under that id; the rules stay.
        w.time_zone.name = CUSTOM_ZONE_ID.to_owned();
    }
    w.is_default = false;
    if before.as_ref() != Some(&w) {
        ctx.store.set_working_hours(id, &w).await?;
    }
    if !set.is_empty() {
        let borrowed: Vec<(&str, &str, &str)> = set.iter().map(|(k, t, v)| (*k, *t, v.as_str())).collect();
        ex_store::userconfig::set_mailbox_options(ctx.store, id, &borrowed).await?;
    }
    if let Some(m) = reminder {
        // The `piRemindDefault` entry of the Calendar configuration (whole minutes).
        ex_store::userconfig::set_folder_config_entries(ctx.store, id, FolderRole::Calendar, CALENDAR_CONFIG, &[(REMINDER_KEY, "Integer32", &m.to_string())]).await?;
    }
    Ok(Out::none())
}

/// The `WorkHoursVersion1/TimeZone` of a Windows zone (`StorageWorkingHours.Create(ExTimeZone ...)`): the zone's bias and
/// its current daylight saving rule as `SYSTEMTIME`s (`ChangeDate.Date` is `yy/MM/dd`, the day being the week of the month).
pub fn work_hours_zone(name: &str) -> WorkHoursZone {
    use chrono::Datelike;
    use ex_store::ZoneTransition;
    let year = chrono::Utc::now().year();
    let rules = ex_cal::Zone::resolve(name).map(|z| z.to_rules(year)).unwrap_or_default();
    let rule = rules.rules.iter().rev().find(|r| r.from_year <= year).or(rules.rules.first()).cloned().unwrap_or_default();
    let dst = rule.standard_start.is_some() && rule.daylight_start.is_some();
    let transition = |bias: i32, t: Option<&ex_pim::ZoneTransition>| match t.filter(|_| dst) {
        Some(t) => ZoneTransition {
            bias,
            time: format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second),
            date: format!("{:02}/{:02}/{:02}", t.year.unwrap_or(0) % 100, t.month, t.day.unwrap_or(t.week)),
            day_of_week: t.weekday as i16,
        },
        None => ZoneTransition { bias: 0, time: "00:00:00".into(), date: "00/00/00".into(), day_of_week: 0 },
    };
    WorkHoursZone { name: name.to_owned(), bias: rule.bias, standard: transition(rule.standard_bias, rule.standard_start.as_ref()), daylight: transition(rule.daylight_bias, rule.daylight_start.as_ref()) }
}
