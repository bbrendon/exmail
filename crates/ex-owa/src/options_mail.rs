//! Options → Mail and Calendar: `Set-MailboxMessageConfiguration`, `Get/Set-MailboxCalendarConfiguration` and
//! `Get/Set-MailboxJunkEmailConfiguration`.
//!
//! The message options are entries of the `OWA.UserOptions` dictionary and the working hours the `WorkHours` message of the
//! Calendar, as in Exchange (`owa_user_options.rs`). The other calendar options are `OWA.UserOptions` entries too, and the
//! default reminder time an entry of the Calendar folder's `Calendar` configuration (`owa_calendar_options.rs`), over the
//! lab's defaults. What the client needs at start reaches it through `GetOwaUserConfiguration`'s `UserOptions`
//! ([`apply_to_user_options`]). The junk e-mail lists are the `junk_email` account setting that SMTP delivery and EWS
//! `MarkAsJunk` read.
//!
//! `owa.message_options` and `owa.calendar_options` are exmail's older copies: they are no longer read or written
//! (`options_migration.rs` moved them once).

use crate::{
    Req,
    actions::Answer,
    options::{failure, normalize_message_html, success},
};
use ex_http::AppState;
use ex_store::{Account, WorkingHours};
use serde_json::{Map, Value, json};

/// exmail's older copy of the message options (read only by the one-time migration).
pub const MESSAGE_KEY: &str = "owa.message_options";
/// exmail's older copy of the calendar options (read only by the one-time migration).
pub const CALENDAR_KEY: &str = "owa.calendar_options";
pub const JUNK_KEY: &str = "junk_email";
const SET_VERSION: &str = "V2017_08_18";
const CALENDAR_GET_VERSION: &str = "V2017_07_11";

pub(crate) async fn stored(state: &AppState, acct: &Account, key: &str) -> Map<String, Value> {
    match state.store.get_config(acct.id, key).await {
        Ok(Some(Value::Object(m))) => m,
        _ => Map::new(),
    }
}

fn same_kind(a: &Value, b: &Value) -> bool {
    matches!((a, b), (Value::Bool(_), Value::Bool(_)) | (Value::String(_), Value::String(_)) | (Value::Number(_), Value::Number(_)))
        || (a.is_null() && !b.is_object())
}

fn merge(into: &mut Value, over: &Map<String, Value>) {
    if let Some(m) = into.as_object_mut() {
        for (k, v) in over {
            if m.contains_key(k) {
                m.insert(k.clone(), v.clone());
            }
        }
    }
}

/// What `GetOwaUserConfiguration`'s `UserOptions` takes from the options pages: the mail options of the `OWA.UserOptions`
/// dictionary, the calendar options every member the two option sets share by name, and the working hours of the
/// `WorkHours` message in the mailbox's time zone (`UserOptions.TimeZone`, set before this runs).
pub(crate) async fn apply_to_user_options(state: &AppState, acct: &Account, u: &mut Value) {
    crate::owa_user_options::apply_message_options(state, acct, u).await;
    let cal = crate::owa_calendar_options::calendar_options(state, acct).await;
    merge(u, &cal);
    if let Some(m) = u.as_object_mut() {
        for (k, v) in crate::owa_calendar_options::boot_members(&cal) {
            m.insert(k.into(), v);
        }
    }
    let zone = u["TimeZone"].as_str().unwrap_or("UTC").to_owned();
    if let (Ok(w), Some(m)) = (state.store.working_hours(acct.id).await, u.as_object_mut()) {
        m.insert("WorkingHours".into(), crate::owa_user_options::boot_working_hours(&w, &zone));
    }
    crate::userprefs::apply_layout(state, acct, u).await;
    if let (Some(t), Some(m)) = (crate::options_account::theme_storage_id(state, acct).await, u.as_object_mut()) {
        m.insert("ThemeStorageId".into(), json!(t));
    }
}

fn fault_range(v: &Value, lo: i64, hi: i64) -> Answer {
    Answer::FaultOwned("DataValidationException", format!("The property, ({v}), is out of range. The valid range is from {lo} to {hi}."))
}

/// `SetMailboxMessageConfigurationCommand`: each member of the request that is a message option replaces the stored one.
pub(crate) async fn set_message(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(o) = req.get("Options").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type SetMailboxMessageConfigurationRequest");
    };
    let defaults = crate::clientcalls::message_defaults();
    let mut keep: Vec<(String, Value)> = Vec::new();
    for (k, v) in o {
        let Some(d) = defaults.get(k) else { continue };
        if !same_kind(d, v) {
            return Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false));
        }
        if k == "DefaultFontSize" && !v.as_i64().is_some_and(|n| (1..=72).contains(&n)) {
            return fault_range(v, 1, 72);
        }
        let v = match (k.as_str(), v.as_str()) {
            ("SignatureHtml", Some(h)) => json!(normalize_message_html(h)),
            _ => v.clone(),
        };
        keep.push((k.clone(), v));
    }
    match crate::owa_user_options::set_message_options(&r.state, acct, &keep).await {
        Ok(()) => Answer::Json(success(SET_VERSION, json!({}))),
        Err(_) => Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false)),
    }
}

// ---------------------------------------------------------------------------------------------------------------- calendar

fn calendar_defaults() -> Value {
    json!({
        "AgendaMailEnabled": false, "AgendaMailIntroductionEnabled": true, "AgendaPaneEnabled": true, "CalendarFeedsPreferredLanguage": null,
        "CalendarFeedsPreferredRegion": null, "CalendarFeedsRootPageId": null, "ConversationalSchedulingEnabled": true,
        "CreateEventsFromEmailAsPrivate": true, "DailyAgendaMailSchedule": 0, "DefaultMeetingDuration": 30, "DefaultReminderTime": 15,
        "DiningEventsFromEmailEnabled": true, "EntertainmentEventsFromEmailEnabled": true, "EventsFromEmailEnabled": true,
        "FirstWeekOfYear": 1, "FlightEventsFromEmailEnabled": true, "HotelEventsFromEmailEnabled": true, "InvoiceEventsFromEmailEnabled": true,
        "LocalEventsEnabled": 0, "LocalEventsLocation": null, "PackageDeliveryEventsFromEmailEnabled": false, "ReminderSoundEnabled": true,
        "RemindersEnabled": true, "RentalCarEventsFromEmailEnabled": true, "ShowWeekNumbers": false, "SkipAgendaMailOnFreeDays": true,
        "TimeIncrement": 30, "UseBrightCalendarColorThemeInOwa": false, "WeatherEnabled": 0, "WeatherLocationBookmark": 0,
        "WeatherLocations": [], "WeatherUnit": 0, "WeekStartDay": 0, "WorkDays": 62, "WorkingHoursEndTime": 1020, "WorkingHoursStartTime": 480,
    })
}

/// The members of `MailboxCalendarConfiguration` that are the working hours (`WorkingHoursSchema`), kept in the `WorkHours`
/// message (they were never `OWA.UserOptions` entries).
pub(crate) const WORKING_HOURS_MEMBERS: &[&str] = &["WorkDays", "WorkingHoursStartTime", "WorkingHoursEndTime", "WorkingHoursTimeZone"];

fn zone_json(id: &str) -> Value {
    // A stored zone that is not one of the server's (or differs from it) is the customized time zone.
    if crate::owa_user_options::is_custom_zone(id) {
        return json!({"DisplayName": crate::owa_user_options::CUSTOM_ZONE_NAME, "TimeZoneId": crate::owa_user_options::CUSTOM_ZONE_ID});
    }
    json!({"DisplayName": crate::owa_user_options::zone_display_name(id), "TimeZoneId": id})
}

pub(crate) async fn get_calendar(r: &Req, acct: &Account) -> Answer {
    let mut o = calendar_defaults();
    merge(&mut o, &crate::owa_calendar_options::calendar_options(&r.state, acct).await);
    let zone = crate::regional::load(&r.state, acct).await.time_zone_or_default().to_owned();
    let display = crate::actions::time_zones().into_iter().find(|(_, key)| *key == zone).map_or_else(|| zone.clone(), |(name, _)| name);
    let (cur_id, cur_name) = if zone == "UTC" { ("tzone://Microsoft/Utc".to_owned(), "UTC".to_owned()) } else { (zone.clone(), display.clone()) };
    // The WorkHours message of the Calendar; without one the schema defaults,
    // whose time zone is Pacific Standard Time (lab: a mailbox without working hours shows it whatever its own zone is).
    let w = r.state.store.working_hours(acct.id).await.unwrap_or_default();
    let (days, start, end, work_zone) = if w.is_default {
        (crate::owa_user_options::DEFAULT_WORK_DAYS, crate::owa_user_options::DEFAULT_WORK_START, crate::owa_user_options::DEFAULT_WORK_END, crate::owa_user_options::DEFAULT_WORK_ZONE.to_owned())
    } else {
        (w.days, w.start_minutes, w.end_minutes, w.time_zone.name.clone())
    };
    if let Some(m) = o.as_object_mut() {
        m.insert("CurrentTimeZone".into(), json!({"DisplayName": cur_name, "TimeZoneId": cur_id}));
        m.insert("WorkDays".into(), json!(days));
        m.insert("WorkingHoursStartTime".into(), json!(start));
        m.insert("WorkingHoursEndTime".into(), json!(end));
        m.insert("WorkingHoursTimeZone".into(), zone_json(&work_zone));
    }
    Answer::Json(success(CALENDAR_GET_VERSION, json!({"Options": o})))
}

/// A `TimeSpan` as .NET writes it (`[-][d.]hh:mm:ss`).
pub(crate) fn time_span(minutes: i64) -> String {
    let sign = if minutes < 0 { "-" } else { "" };
    let m = minutes.unsigned_abs();
    let (d, h, mm) = (m / 1440, m % 1440 / 60, m % 60);
    if d > 0 { format!("{sign}{d}.{h:02}:{mm:02}:00") } else { format!("{sign}{h:02}:{mm:02}:00") }
}

/// `SetMailboxCalendarConfigurationCommand` / `Set-MailboxCalendarConfiguration`: the working hours go to the `WorkHours`
/// message (`WorkingHoursAdapter.InternalSave`, which runs on every save: a mailbox without the message gets one, in the
/// requested time zone or the schema's Pacific Standard Time), the other members replace the stored ones.
pub(crate) async fn set_calendar(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(o) = req.get("Options").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type SetMailboxCalendarConfigurationRequest");
    };
    let mut minutes = [None, None];
    for (i, k) in ["WorkingHoursStartTime", "WorkingHoursEndTime"].into_iter().enumerate() {
        let Some(v) = o.get(k) else { continue };
        let Some(n) = v.as_i64() else { return Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false)) };
        if !(0..1440).contains(&n) {
            return Answer::FaultOwned("DataValidationException", format!("The property, ({}), is out of range. The valid range is from 00:00:00 to 23:59:59.9999999.", time_span(n)));
        }
        minutes[i] = Some(n as u16);
    }
    let work_days = match o.get("WorkDays") {
        None => None,
        Some(v) => match v.as_u64().filter(|d| *d <= 0x7F) {
            Some(d) => Some(d as u8),
            None => return Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false)),
        },
    };
    // Lab: an unknown zone id is a FormatException "The time zone specified is not valid.", a negative
    // reminder a DataValidationException (`CalendarReminderTimeSpanConstraint`).
    if let Some(m) = o.get("DefaultReminderTime").and_then(Value::as_i64)
        && let Some(text) = crate::owa_calendar_options::reminder_fault(m)
    {
        return Answer::FaultOwned("DataValidationException", text);
    }
    let work_zone = match o.get("WorkingHoursTimeZone") {
        None | Some(Value::Null) => None,
        Some(z) => match z["TimeZoneId"].as_str().filter(|id| crate::regional::valid_time_zone(id)) {
            Some(id) => Some(id.to_owned()),
            None => return Answer::FaultOwned("FormatException", "The time zone specified is not valid.".to_owned()),
        },
    };
    let keep: Vec<(String, Value)> = o.iter().filter(|(k, _)| !WORKING_HOURS_MEMBERS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    let Ok(exists) = r.state.store.has_working_hours_message(acct.id).await else { return Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false)) };
    let current = r.state.store.working_hours(acct.id).await.unwrap_or_default();
    let current_default = current.is_default;
    let mut w = if exists && !current_default {
        current
    } else {
        WorkingHours { days: crate::owa_user_options::DEFAULT_WORK_DAYS, start_minutes: crate::owa_user_options::DEFAULT_WORK_START, end_minutes: crate::owa_user_options::DEFAULT_WORK_END, time_zone: crate::owa_user_options::work_hours_zone(crate::owa_user_options::DEFAULT_WORK_ZONE), is_default: false }
    };
    let before = (exists && !current_default).then(|| w.clone());
    w.days = work_days.unwrap_or(w.days);
    w.start_minutes = minutes[0].unwrap_or(w.start_minutes);
    w.end_minutes = minutes[1].unwrap_or(w.end_minutes);
    if w.start_minutes > w.end_minutes {
        return Answer::Json(failure(SET_VERSION, 2, "The end time that you entered occurs before the start time. The start time must occur before the end time.", false));
    }
    if let Some(z) = work_zone {
        w.time_zone = crate::owa_user_options::work_hours_zone(&z);
    } else if crate::owa_user_options::is_custom_zone(&w.time_zone.name) {
        // The stored zone of an unknown name is read as the custom zone (`StorageWorkingHours.TryLoadFrom`) and saved
        // under that id (`WorkHoursInCalendar.Create` names the zone `timeZone.Id`); the rules stay.
        w.time_zone.name = crate::owa_user_options::CUSTOM_ZONE_ID.to_owned();
    }
    w.is_default = false;
    // An unchanged message is left as it is (`StorageWorkingHours.SaveTo` writes the same document again).
    if before.as_ref() != Some(&w) && r.state.store.set_working_hours(acct.id, &w).await.is_err() {
        return Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false));
    }
    match crate::owa_calendar_options::set_calendar_options(&r.state, acct, &keep).await {
        Ok(()) => Answer::Json(success(SET_VERSION, json!({}))),
        Err(_) => Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false)),
    }
}

// ------------------------------------------------------------------------------------------------------------------ junk

const MAX_ENTRY: usize = 512;
pub const MAX_TRUSTED: usize = 1024;
pub const MAX_BLOCKED: usize = 65535;

/// An SMTP address or a domain (`JunkEmailCollection` entry).
pub fn valid_entry(s: &str) -> bool {
    let ok = |d: &str| !d.is_empty() && d.contains('.') && !d.contains('@') && !d.starts_with('.') && !d.ends_with('.');
    !s.chars().any(|c| c.is_whitespace() || c.is_control()) && s.len() <= MAX_ENTRY && s.split_once('@').map_or_else(|| ok(s), |(l, d)| !l.is_empty() && ok(d))
}

pub(crate) async fn get_junk(r: &Req, acct: &Account) -> Answer {
    let c = stored(&r.state, acct, JUNK_KEY).await;
    let list = |k: &str| c.get(k).cloned().filter(Value::is_array).unwrap_or_else(|| json!([]));
    // Senders and recipients read as
    // one list (senders first, no duplicates, a leading `@` dropped); lab: both members answer the same list.
    let mut merged: Vec<String> = Vec::new();
    for e in ["TrustedSendersAndDomains", "TrustedRecipientsAndDomains"].iter().flat_map(|k| list(k).as_array().cloned().unwrap_or_default()) {
        let e = e.as_str().unwrap_or_default().trim_start_matches('@').to_owned();
        if !merged.iter().any(|x| x.eq_ignore_ascii_case(&e)) {
            merged.push(e);
        }
    }
    let flag = |k: &str, d: bool| c.get(k).and_then(Value::as_bool).unwrap_or(d);
    let o = json!({
        "BlockedSendersAndDomains": list("BlockedSendersAndDomains"), "ContactsTrusted": flag("ContactsTrusted", false), "Enabled": flag("Enabled", true),
        "TrustedListsOnly": flag("TrustedListsOnly", false), "TrustedRecipientsAndDomains": merged, "TrustedSendersAndDomains": merged,
    });
    Answer::Json(success(SET_VERSION, json!({"Options": o})))
}

/// `SetMailboxJunkEmailConfigurationCommand`: the three lists and the flags the request carries replace the stored ones.
pub(crate) async fn set_junk(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(o) = req.get("Options").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type SetMailboxJunkEmailConfigurationRequest");
    };
    let mut c = stored(&r.state, acct, JUNK_KEY).await;
    let read = c.clone();
    let mut given = Vec::new();
    for (k, label, max) in [("BlockedSendersAndDomains", "Blocked Senders", MAX_BLOCKED), ("TrustedSendersAndDomains", "Safe Senders", MAX_TRUSTED), ("TrustedRecipientsAndDomains", "Safe Recipients", MAX_TRUSTED)] {
        if k == "TrustedRecipientsAndDomains" {
            continue;
        }
        let Some(list) = o.get(k).and_then(Value::as_array) else { continue };
        let mut out: Vec<String> = Vec::new();
        for e in list.iter().filter_map(Value::as_str) {
            if !valid_entry(e) {
                let msg = format!("Property validation failed. Property = {k} (System.String)\r\nError = \"{e}\" is an invalid address and can't be added to {label}..");
                return Answer::Json(failure(SET_VERSION, 2, &msg, false));
            }
            if !out.iter().any(|x| x.eq_ignore_ascii_case(e)) {
                out.push(e.to_owned());
            }
        }
        if out.len() > max {
            let msg = format!("Property validation failed. Property = {k} (System.String)\r\nError = The list of {label} is too long..");
            return Answer::Json(failure(SET_VERSION, 2, &msg, false));
        }
        if k == "TrustedSendersAndDomains" {
            c.insert("TrustedRecipientsAndDomains".into(), json!(out));
            given.push("TrustedRecipientsAndDomains");
        }
        given.push(k);
        c.insert(k.into(), json!(out));
    }
    for k in ["ContactsTrusted", "Enabled", "TrustedListsOnly"] {
        if let Some(b) = o.get(k).and_then(Value::as_bool) {
            c.insert(k.into(), json!(b));
        }
    }
    match r.state.store.save_junk_config(acct.id, JUNK_KEY, read, c, &given).await {
        Ok(()) => Answer::Json(success(SET_VERSION, json!({}))),
        Err(_) => Answer::Json(failure(SET_VERSION, 0, "Unexpected error.", false)),
    }
}

/// `AddTrustedSender`: adds the sender of a message to the safe senders list; true when it was added or was there already.
pub(crate) async fn add_trusted_sender(r: &Req, acct: &Account, req: &Value) -> Answer {
    let ids = ex_ews::EwsIds::new(acct);
    let Some(row) = req["itemId"]["Id"].as_str().and_then(|i| ids.item_store_id(i)) else {
        return Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.");
    };
    let Ok(item) = r.state.store.item(acct.id, row).await else { return Answer::Json(json!(false)) };
    let from = item.from_addr.trim();
    let sender = from.rsplit_once('<').map_or(from, |(_, a)| a.trim_end_matches('>')).trim().to_owned();
    if sender.is_empty() || !valid_entry(&sender) {
        return Answer::Json(json!(false));
    }
    if r.state.store.addresses(acct.id).await.unwrap_or_default().iter().any(|a| a.eq_ignore_ascii_case(&sender)) || sender.eq_ignore_ascii_case(&acct.primary_address) {
        return Answer::Json(json!(false));
    }
    let mut c = stored(&r.state, acct, JUNK_KEY).await;
    let mut list: Vec<String> = c.get("TrustedSendersAndDomains").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
    if list.iter().any(|e| e.eq_ignore_ascii_case(&sender)) {
        return Answer::Json(json!(true));
    }
    if list.len() >= MAX_TRUSTED {
        return Answer::Json(json!(false));
    }
    let read = c.clone();
    list.push(sender);
    // Only the senders list is touched (`TrustedSenderEmailCollection`).
    c.insert("TrustedSendersAndDomains".into(), json!(list));
    Answer::Json(json!(r.state.store.save_junk_config(acct.id, JUNK_KEY, read, c, &[]).await.is_ok()))
}
