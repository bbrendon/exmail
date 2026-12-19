//! Where Exchange keeps the calendar options (`Get/Set-MailboxCalendarConfiguration`) besides the working hours.
//!
//! `MailboxCalendarConfiguration.Read/Save` use two `UserConfigurationDictionaryAdapter`s:
//! - the members of `mailboxProperties` are entries of the `OWA.UserOptions` dictionary of the mailbox, the entry key being the
//!   schema property's name (`weekstartday`, `hourincrement`, `enablereminders`, `ShowWeekNumbers`'s `showweeknumbers`,
//!   `DefaultMeetingDuration`, ...), the value as `StoreValueConverter.ConvertValueToStore` makes it (enumerations as
//!   `Integer32`, booleans `Boolean`, text `String`); only members that were modified are written;
//! - `DefaultReminderTime` (`piRemindDefault`, a `TimeSpan` stored as whole minutes) is an entry of the `Calendar` configuration
//!   of the Calendar folder (`UserConfigurationHelper.GetCalendarConfiguration`).
//!
//! exmail kept all of them in the account setting `owa.calendar_options` before; [`crate::options_migration`] copies them
//! over once, that setting is no longer read.
//!
//! Not stored here (the older copy ignored them too): `WeatherLocations` and `LocalEventsLocation`, which the client sends as
//! objects (Exchange stores `WeatherLocation` / `LocalEventsLocation` strings).

use crate::owa_user_options::{Kind, stored_form, typed};
use ex_http::AppState;
use ex_store::{Account, FolderRole};
use serde_json::{Map, Value, json};

/// `MailboxCalendarConfiguration` member, `OWA.UserOptions` key (the schema property's name), stored type
pub(crate) const CALENDAR_OPTIONS: &[(&str, &str, Kind)] = &[
    ("WeekStartDay", "weekstartday", Kind::Int),
    ("ShowWeekNumbers", "showweeknumbers", Kind::Bool),
    ("FirstWeekOfYear", "firstweekofyear", Kind::Int),
    ("TimeIncrement", "hourincrement", Kind::Int),
    ("RemindersEnabled", "enablereminders", Kind::Bool),
    ("ReminderSoundEnabled", "enableremindersound", Kind::Bool),
    ("WeatherEnabled", "WeatherEnabled", Kind::Int),
    ("WeatherUnit", "WeatherUnit", Kind::Int),
    ("WeatherLocationBookmark", "WeatherLocationBookmark", Kind::Int),
    ("DefaultMeetingDuration", "DefaultMeetingDuration", Kind::Int),
    ("AgendaMailEnabled", "AgendaMailEnabled", Kind::Bool),
    ("SkipAgendaMailOnFreeDays", "SkipAgendaMailOnFreeDays", Kind::Bool),
    ("DailyAgendaMailSchedule", "DailyAgendaMailSchedule", Kind::Int),
    ("AgendaMailIntroductionEnabled", "AgendaMailIntroductionEnabled", Kind::Bool),
    ("EventsFromEmailEnabled", "EventsFromEmailEnabled", Kind::Bool),
    ("CreateEventsFromEmailAsPrivate", "CreateEventsFromEmailAsPrivate", Kind::Bool),
    ("FlightEventsFromEmailEnabled", "FlightEventsFromEmailEnabled", Kind::Bool),
    ("DiningEventsFromEmailEnabled", "DiningEventsFromEmailEnabled", Kind::Bool),
    ("EntertainmentEventsFromEmailEnabled", "EntertainmentEventsFromEmailEnabled", Kind::Bool),
    ("HotelEventsFromEmailEnabled", "HotelEventsFromEmailEnabled", Kind::Bool),
    ("RentalCarEventsFromEmailEnabled", "RentalCarEventsFromEmailEnabled", Kind::Bool),
    ("PackageDeliveryEventsFromEmailEnabled", "PackageDeliveryEventsFromEmailEnabled", Kind::Bool),
    ("InvoiceEventsFromEmailEnabled", "InvoiceEventsFromEmailEnabled", Kind::Bool),
    ("UseBrightCalendarColorThemeInOwa", "UseBrightCalendarColorThemeInOwa", Kind::Bool),
    ("CalendarFeedsPreferredLanguage", "CalendarFeedsPreferredLanguage", Kind::Str),
    ("CalendarFeedsPreferredRegion", "CalendarFeedsPreferredRegion", Kind::Str),
    ("CalendarFeedsRootPageId", "CalendarFeedsRootPageId", Kind::Str),
    ("LocalEventsEnabled", "LocalEventsEnabled", Kind::Int),
    ("ConversationalSchedulingEnabled", "ConversationalSchedulingEnabled", Kind::Bool),
    ("AgendaPaneEnabled", "AgendaPaneEnabled", Kind::Bool),
];

/// Members that may be null (their value removes the entry): the strings and the nullable boolean.
const NULLABLE: &[&str] = &["CalendarFeedsPreferredLanguage", "CalendarFeedsPreferredRegion", "CalendarFeedsRootPageId", "PackageDeliveryEventsFromEmailEnabled"];

/// The configuration of the Calendar folder that holds the default reminder time, and its entry.
pub(crate) const CALENDAR_CONFIG: &str = "Calendar";
pub(crate) const REMINDER_KEY: &str = "piRemindDefault";
/// `CalendarReminderTimeSpanConstraint.MaxCalendarReminderTimeSpan` (1059202 days 23:59) in minutes.
const MAX_REMINDER_MINUTES: i64 = 1_059_202 * 1440 + 23 * 60 + 59;

/// The value of a member as `MailboxCalendarConfiguration` shows it; `None` when the stored entry is not usable (the member
/// keeps its default).
fn member_value(member: &str, key: &str, kind: Kind, entry: &Value) -> Option<Value> {
    let v = typed(kind, key, entry)?;
    // A value outside the enumeration is
    // replaced by the culture's (lab: a stored 9 reads as Sunday; `hourincrement` 20 is read as it is).
    match member {
        "WeekStartDay" => v.as_i64().filter(|d| (0..=6).contains(d)).map(Value::from),
        "FirstWeekOfYear" => v.as_i64().filter(|d| (0..=3).contains(d)).map(Value::from),
        _ => Some(v),
    }
}

/// The calendar options the mailbox holds (members by `MailboxCalendarConfiguration` name, without the defaults and the working
/// hours).
pub async fn calendar_options(state: &AppState, acct: &Account) -> Map<String, Value> {
    let mut out = Map::new();
    let dict = ex_ews::mailbox_option_entries(&state.store, acct.id).await.unwrap_or_default();
    for (member, key, kind) in CALENDAR_OPTIONS {
        if let Some(v) = dict.iter().find(|(k, _)| k == key).and_then(|(_, e)| member_value(member, key, *kind, e)) {
            out.insert((*member).to_owned(), v);
        }
    }
    let cal = ex_ews::folder_config_entries(&state.store, acct.id, FolderRole::Calendar, CALENDAR_CONFIG).await.unwrap_or_default();
    if let Some(m) = cal.iter().find(|(k, _)| k == REMINDER_KEY).and_then(|(_, e)| typed(Kind::Int, REMINDER_KEY, e)).and_then(|v| v.as_i64()).filter(|m| (0..=MAX_REMINDER_MINUTES).contains(m)) {
        out.insert("DefaultReminderTime".into(), json!(m));
    }
    out
}

/// Writes the given members (by `MailboxCalendarConfiguration` name): only these, each as its entry, in one save per
/// configuration. Members that are not calendar options or not of their type are left out.
pub async fn set_calendar_options(state: &AppState, acct: &Account, values: &[(String, Value)]) -> Result<(), ex_store::Error> {
    let mut out: Vec<(&str, &str, String)> = Vec::new();
    let mut reminder: Option<String> = None;
    let mut remove: Vec<&str> = Vec::new();
    for (member, v) in values {
        if v.is_null() {
            if let Some((_, key, _)) = CALENDAR_OPTIONS.iter().find(|(m, _, _)| m == member).filter(|(m, _, _)| NULLABLE.contains(m)) {
                remove.push(key);
            }
        } else if member == "DefaultReminderTime" {
            if let Some(m) = v.as_i64().filter(|m| (0..=MAX_REMINDER_MINUTES).contains(m)).and_then(|m| i32::try_from(m).ok()) {
                reminder = Some(m.to_string());
            }
        } else if let Some((_, key, kind)) = CALENDAR_OPTIONS.iter().find(|(m, _, _)| m == member)
            && let Some((ty, text)) = stored_form(*kind, v)
        {
            let text = match member.as_str() {
                "WeekStartDay" if !matches!(v.as_i64(), Some(0..=6)) => "0".to_owned(),
                "FirstWeekOfYear" if !matches!(v.as_i64(), Some(0..=3)) => "1".to_owned(),
                _ => text,
            };
            out.push((key, ty, text));
        }
    }
    if !remove.is_empty() {
        ex_ews::remove_mailbox_options(&state.store, acct.id, &remove).await?;
    }
    if !out.is_empty() {
        let borrowed: Vec<(&str, &str, &str)> = out.iter().map(|(k, t, v)| (*k, *t, v.as_str())).collect();
        ex_ews::set_mailbox_options(&state.store, acct.id, &borrowed).await?;
    }
    if let Some(m) = reminder {
        ex_ews::set_folder_config_entries(&state.store, acct.id, FolderRole::Calendar, CALENDAR_CONFIG, &[(REMINDER_KEY, "Integer32", &m)]).await?;
    }
    Ok(())
}

/// `CalendarReminderTimeSpanConstraint.Validate` for a `DefaultReminderTime` of `minutes`: the fault text, or `None` when valid.
// Lab: a negative reminder is a DataValidationException with the message below (`TimeSpan.ToString` of the value).
pub(crate) fn reminder_fault(minutes: i64) -> Option<String> {
    let text = |m: i64| crate::options_mail::time_span(m);
    if minutes < 0 {
        return Some(format!("The value \"{}\" is invalid. The calendar reminder time can't be a negative number.", text(minutes)));
    }
    (minutes > MAX_REMINDER_MINUTES).then(|| format!("The value \"{}\" is too large.", text(minutes)))
}

/// The members of `UserOptionsType` (the boot data) that the calendar options fill under another name or form.
// Lab (reatest2, 2026-12-14): `HourIncrement` is `hourincrement`, `DefaultReminderTimeInMinutes` the `piRemindDefault` minutes,
// `FirstWeekOfYear` the `CalendarWeekRule` of the stored `FirstWeekRules` (FirstDay 1 is 0, FirstFullWeek 3 is 1,
// FirstFourDayWeek 2 is 2); the members that share a name show as they are.
pub(crate) fn boot_members(cal: &Map<String, Value>) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    if let Some(v) = cal.get("TimeIncrement") {
        out.push(("HourIncrement", v.clone()));
    }
    if let Some(v) = cal.get("DefaultReminderTime") {
        out.push(("DefaultReminderTimeInMinutes", v.clone()));
    }
    if let Some(rule) = cal.get("FirstWeekOfYear").and_then(Value::as_i64) {
        out.push(("FirstWeekOfYear", json!(match rule { 3 => 1, 2 => 2, _ => 0 })));
    }
    out
}
