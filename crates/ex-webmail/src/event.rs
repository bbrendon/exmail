//! Microsoft Graph's `event` resource and the typed calendar item of `ex-pim`, both ways.
//!
//! Times: an item keeps its start and end in UTC plus the zone the client gave (`CalendarItem::timezone`, stored by
//! its Windows name like EWS clients store it, the IANA name when there is no Windows one); recurrences expand in that
//! zone (`ex_cal::Series`), so a series keeps its wall-clock time across DST changes. Output is in the zone the client
//! asks for with `Prefer: outlook.timezone="..."` (IANA or Windows name), UTC otherwise. An all-day event starts and
//! ends at midnight in its own zone, and is shown on its own dates in any zone (Graph's floating all-day events).

use crate::api::error;
use axum::{http::{HeaderMap, StatusCode}, response::Response};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use ex_cal::{Occurrence, Series, Zone};
use ex_pim::{
    Attendee, AttendeeKind, BodyKind, BusyStatus, CalendarItem, Importance, Person, Recurrence, RecurrencePattern, RecurrenceRange, ResponseStatus, Sensitivity, Weekday,
};
use ex_store::{Account, Item};
use serde_json::{Map, Value, json};

/// Longest subject and location (Exchange truncates `PidTagSubject` for display at 255; we refuse longer ones).
pub(crate) const MAX_TEXT: usize = 255;
/// Most attendees of one event.
pub(crate) const MAX_ATTENDEES: usize = 500;
/// Most categories and the longest one.
const MAX_CATEGORIES: usize = 50;
/// Longest e-mail address (RFC 5321 path limit).
pub(crate) const MAX_ADDRESS: usize = 320;
/// Characters of `bodyPreview`.
const PREVIEW_CHARS: usize = 255;
/// Most occurrences of a numbered series and the largest interval (Outlook's limits: 999).
const MAX_OCCURRENCES: u32 = 999;
const MAX_INTERVAL: u32 = 999;
/// Longest event.
const MAX_DURATION_DAYS: i64 = 5 * 366;
/// Longest reminder lead time in minutes (EWS accepts up to 2629800, five years).
const MAX_REMINDER: u64 = 2_629_800;

pub(crate) fn bad(code: &str, message: &str) -> Response {
    error(StatusCode::BAD_REQUEST, code, message)
}

// ---------------------------------------------------------------------------------------------- time zones

/// The output zone from `Prefer: outlook.timezone="<IANA or Windows name>"`: the zone and the name echoed in every
/// `dateTimeTimeZone`. Unknown zones fall back to UTC (`applied` false: no `Preference-Applied`).
pub(crate) struct OutZone {
    pub zone: Zone,
    pub name: String,
    pub applied: bool,
}

pub(crate) fn prefer_zone(headers: &HeaderMap) -> OutZone {
    for v in headers.get_all("prefer").iter().filter_map(|v| v.to_str().ok()) {
        for part in v.split(',') {
            let Some((k, val)) = part.split_once('=') else { continue };
            if !k.trim().eq_ignore_ascii_case("outlook.timezone") {
                continue;
            }
            let name = val.trim().trim_matches('"').trim();
            if name.is_empty() || name.len() > 100 {
                continue;
            }
            if let Some(zone) = Zone::resolve(name) {
                return OutZone { zone, name: name.to_owned(), applied: true };
            }
        }
    }
    OutZone { zone: Zone::utc(), name: "UTC".into(), applied: false }
}

/// The zone a client names in a `dateTimeTimeZone`, and the name stored on the item (Windows name when there is one).
pub(crate) fn input_zone(name: &str) -> Result<(Zone, String), Response> {
    let name = name.trim();
    if name.len() > 100 {
        return Err(bad("ErrorTimeZone", "The time zone name is too long."));
    }
    let zone = Zone::resolve(name).ok_or_else(|| bad("ErrorTimeZone", &format!("The time zone '{name}' is not supported.")))?;
    let stored = zone.windows_name().or_else(|| zone.iana_name().map(str::to_owned)).unwrap_or_else(|| zone.name());
    Ok((zone, stored))
}

/// Exchange's date range (`ExDateTime`: 1601..=4500); anything outside is refused before date arithmetic can overflow.
pub(crate) fn sane(t: DateTime<Utc>) -> bool {
    (1601..=4500).contains(&t.year())
}

fn parse_naive(s: &str) -> Option<NaiveDateTime> {
    for f in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(s, f) {
            return Some(n);
        }
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().map(|d| d.and_time(NaiveTime::MIN))
}

/// A query-string instant (`startDateTime`): RFC 3339 with an offset, or without one as UTC.
pub(crate) fn parse_instant(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if s.len() > 40 {
        return None;
    }
    let t = DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc)).ok().or_else(|| parse_naive(s).map(|n| n.and_utc()))?;
    sane(t).then_some(t)
}

/// A `dateTimeTimeZone` object: the instant, the zone and the zone's stored name. An offset or `Z` in `dateTime`
/// wins over `timeZone` for the instant.
pub(crate) fn parse_dtz(v: &Value, field: &str) -> Result<(DateTime<Utc>, Zone, String), Response> {
    let invalid = || bad("ErrorInvalidDateTime", &format!("{field} must be {{\"dateTime\":..,\"timeZone\":..}}."));
    let o = v.as_object().ok_or_else(invalid)?;
    let dt = o.get("dateTime").and_then(Value::as_str).filter(|s| s.len() <= 40).ok_or_else(invalid)?.trim();
    let tz = match o.get("timeZone") {
        None | Some(Value::Null) => "UTC",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err(invalid()),
    };
    let (zone, stored) = input_zone(if tz.trim().is_empty() { "UTC" } else { tz })?;
    let t = match DateTime::parse_from_rfc3339(dt) {
        Ok(d) => d.with_timezone(&Utc),
        Err(_) => {
            let n = parse_naive(dt).ok_or_else(invalid)?;
            if !(1601..=4500).contains(&n.year()) {
                return Err(bad("ErrorInvalidDateTime", &format!("{field} is out of range.")));
            }
            zone.local_to_utc(n)
        }
    };
    if !sane(t) {
        return Err(bad("ErrorInvalidDateTime", &format!("{field} is out of range.")));
    }
    Ok((t, zone, stored))
}

/// Graph's local time text: `2026-12-14T09:00:00.0000000`.
fn local_text(n: NaiveDateTime) -> String {
    format!("{}.{:07}", n.format("%Y-%m-%dT%H:%M:%S"), n.nanosecond() % 1_000_000_000 / 100)
}

pub(crate) fn dtz_json(t: DateTime<Utc>, out: &OutZone) -> Value {
    json!({ "dateTime": local_text(out.zone.to_local(t)), "timeZone": out.name })
}

/// An all-day boundary: midnight of its date in the item's zone, shown as that date in any zone.
fn all_day_json(t: DateTime<Utc>, item_zone: &Zone, out: &OutZone) -> Value {
    let l = item_zone.to_local(t);
    let date = if l.time() == NaiveTime::MIN { l.date() } else { t.date_naive() };
    json!({ "dateTime": local_text(date.and_time(NaiveTime::MIN)), "timeZone": out.name })
}

pub(crate) fn utc_text(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

// ---------------------------------------------------------------------------------------------- names

fn show_as(b: BusyStatus) -> &'static str {
    match b {
        BusyStatus::Free => "free",
        BusyStatus::Tentative => "tentative",
        BusyStatus::Busy => "busy",
        BusyStatus::OutOfOffice => "oof",
        BusyStatus::WorkingElsewhere => "workingElsewhere",
    }
}

pub(crate) fn show_as_name(b: BusyStatus) -> &'static str {
    show_as(b)
}

fn parse_show_as(s: &str) -> Option<BusyStatus> {
    Some(match s {
        "free" => BusyStatus::Free,
        "tentative" => BusyStatus::Tentative,
        "busy" | "unknown" => BusyStatus::Busy,
        "oof" => BusyStatus::OutOfOffice,
        "workingElsewhere" => BusyStatus::WorkingElsewhere,
        _ => return None,
    })
}

fn response_name(r: ResponseStatus) -> &'static str {
    match r {
        ResponseStatus::Unknown => "none",
        ResponseStatus::Organizer => "organizer",
        ResponseStatus::Tentative => "tentativelyAccepted",
        ResponseStatus::Accepted => "accepted",
        ResponseStatus::Declined => "declined",
        ResponseStatus::NotResponded => "notResponded",
    }
}

fn sensitivity_name(s: Sensitivity) -> &'static str {
    match s {
        Sensitivity::Normal => "normal",
        Sensitivity::Personal => "personal",
        Sensitivity::Private => "private",
        Sensitivity::Confidential => "confidential",
    }
}

pub(crate) fn parse_sensitivity(s: &str) -> Option<Sensitivity> {
    Some(match s {
        "normal" => Sensitivity::Normal,
        "personal" => Sensitivity::Personal,
        "private" => Sensitivity::Private,
        "confidential" => Sensitivity::Confidential,
        _ => return None,
    })
}

fn importance_name(i: Importance) -> &'static str {
    match i {
        Importance::Low => "low",
        Importance::Normal => "normal",
        Importance::High => "high",
    }
}

fn parse_importance(s: &str) -> Option<Importance> {
    Some(match s {
        "low" => Importance::Low,
        "normal" => Importance::Normal,
        "high" => Importance::High,
        _ => return None,
    })
}

const INDEXES: [&str; 5] = ["first", "second", "third", "fourth", "last"];

fn day_name(d: Weekday) -> String {
    d.name().to_ascii_lowercase()
}

// ---------------------------------------------------------------------------------------------- output

/// The occurrence of a series as an item of its own: the series' values with the exception's over them.
pub(crate) fn occurrence_cal(series: &CalendarItem, o: &Occurrence) -> CalendarItem {
    let mut occ = match o.exception.and_then(|i| series.exceptions.get(i)) {
        Some(e) => e.applied_to(series),
        None => {
            let mut x = series.clone();
            x.recurrence = None;
            x.exceptions.clear();
            x.deleted_occurrences.clear();
            x
        }
    };
    occ.start = Some(o.start);
    occ.end = Some(o.end);
    occ.all_day = o.all_day;
    occ
}

/// Id of an occurrence: `<item id>.<original start, Unix seconds>`.
pub(crate) fn occurrence_id(item: i64, original: DateTime<Utc>) -> String {
    format!("{item}.{}", original.timestamp())
}

/// `<item id>` or `<item id>.<original start>`.
pub(crate) fn parse_event_id(s: &str) -> Option<(i64, Option<DateTime<Utc>>)> {
    if s.is_empty() || s.len() > 48 {
        return None;
    }
    let (item, occ) = match s.split_once('.') {
        Some((i, o)) => (i, Some(o)),
        None => (s, None),
    };
    let item: i64 = item.parse().ok().filter(|n| *n > 0)?;
    let occ = match occ {
        None => None,
        Some(o) => Some(o.parse::<i64>().ok().and_then(|t| DateTime::from_timestamp(t, 0)).filter(|t| sane(*t))?),
    };
    Some((item, occ))
}

/// Who the item says organizes it: the organizer of a meeting, the owner for an appointment.
fn organizer_of(c: &CalendarItem, owner: &Account) -> Person {
    c.organizer.clone().filter(|o| !o.email.is_empty()).unwrap_or_else(|| Person { name: owner.display_name.clone(), email: owner.primary_address.clone() })
}

fn owns(owner: &Account, email: &str) -> bool {
    owner.primary_address.eq_ignore_ascii_case(email.trim())
}

/// The owner organizes the item (their own appointment or meeting, not one they were invited to).
pub(crate) fn is_organizer(c: &CalendarItem, owner: &Account) -> bool {
    !c.is_received && c.organizer.as_ref().is_none_or(|o| o.email.is_empty() || owns(owner, &o.email))
}

fn body_json(c: &CalendarItem) -> (Value, String) {
    match &c.body {
        Some(b) if b.kind == BodyKind::Html => {
            // The body of an invitation comes from somebody else: the same filter as OWA's, external images blocked.
            let (clean, _) = ex_owa::htmlfilter::filter(&b.text, true);
            (json!({ "contentType": "html", "content": clean }), b.as_plain())
        }
        Some(b) => (json!({ "contentType": "text", "content": b.text }), b.text.clone()),
        None => (json!({ "contentType": "text", "content": "" }), String::new()),
    }
}

fn preview(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(PREVIEW_CHARS).collect()
}

fn recurrence_json(c: &CalendarItem, r: &Recurrence) -> Value {
    let zone = Zone::for_item(c);
    let start_date = c.start.map(|s| if c.all_day { all_day_date(&zone, s) } else { zone.to_local(s).date() });
    let days = |d: &[Weekday]| d.iter().map(|d| day_name(*d)).collect::<Vec<_>>();
    let index = |w: u8| INDEXES.get(usize::from(w.clamp(1, 5)) - 1).copied().unwrap_or("first");
    let (kind, days_of_week, day_of_month, month, idx) = match &r.pattern {
        RecurrencePattern::Daily => ("daily", vec![], 0, 0, "first"),
        RecurrencePattern::Weekly { days: d } => ("weekly", days(d), 0, 0, "first"),
        RecurrencePattern::MonthlyByDate { day } => ("absoluteMonthly", vec![], *day, 0, "first"),
        RecurrencePattern::MonthlyByWeekday { week, days: d } => ("relativeMonthly", days(d), 0, 0, index(*week)),
        RecurrencePattern::YearlyByDate { month, day } => ("absoluteYearly", vec![], *day, *month, "first"),
        RecurrencePattern::YearlyByWeekday { month, week, days: d } => ("relativeYearly", days(d), 0, *month, index(*week)),
    };
    let (range_type, end_date, count) = match &r.range {
        RecurrenceRange::NoEnd => ("noEnd", "0001-01-01".to_owned(), 0),
        RecurrenceRange::Count { occurrences } => ("numbered", "0001-01-01".to_owned(), *occurrences),
        RecurrenceRange::Until { date } => {
            let d = if date.time() == NaiveTime::MIN { date.date_naive() } else { zone.to_local(*date).date() };
            ("endDate", d.format("%Y-%m-%d").to_string(), 0)
        }
    };
    json!({
        "pattern": {
            "type": kind,
            "interval": r.interval.max(1),
            "month": month,
            "dayOfMonth": day_of_month,
            "daysOfWeek": days_of_week,
            "firstDayOfWeek": day_name(r.first_day_of_week.unwrap_or(Weekday::Sunday)),
            "index": idx,
        },
        "range": {
            "type": range_type,
            "startDate": start_date.map(|d| d.format("%Y-%m-%d").to_string()),
            "endDate": end_date,
            "recurrenceTimeZone": c.timezone.clone().unwrap_or_else(|| "UTC".into()),
            "numberOfOccurrences": count,
        },
    })
}

fn all_day_date(zone: &Zone, t: DateTime<Utc>) -> NaiveDate {
    let l = zone.to_local(t);
    if l.time() == NaiveTime::MIN { l.date() } else { t.date_naive() }
}

/// What kind of event a JSON object stands for.
pub(crate) enum Shape<'a> {
    /// A single appointment or the master of a series.
    Item,
    /// One occurrence of the series (`o`); `series` is the master.
    Occurrence { series: &'a CalendarItem, o: &'a Occurrence },
}

/// The Graph `event` of a stored calendar item (or of one occurrence of it).
pub(crate) fn event_json(owner: &Account, item: &Item, stored: &CalendarItem, shape: Shape<'_>, out: &OutZone) -> Value {
    let occ_cal;
    let (c, id, kind, master, original) = match shape {
        Shape::Item => (stored, item.id.to_string(), if stored.recurrence.is_some() { "seriesMaster" } else { "singleInstance" }, None, None),
        Shape::Occurrence { series, o } => {
            occ_cal = occurrence_cal(series, o);
            (&occ_cal, occurrence_id(item.id, o.original_start), if o.exception.is_some() { "exception" } else { "occurrence" }, Some(item.id.to_string()), Some(o.original_start))
        }
    };
    let zone = Zone::for_item(c);
    let end_zone = Zone::end_for_item(c);
    let (start, end) = match (c.start, c.end) {
        (Some(s), e) => (s, e.unwrap_or(s)),
        (None, _) => (item.received_at, item.received_at),
    };
    let (start_json, end_json) = if c.all_day { (all_day_json(start, &zone, out), all_day_json(end, &end_zone, out)) } else { (dtz_json(start, out), dtz_json(end, out)) };
    let organizer = organizer_of(c, owner);
    let is_org = is_organizer(c, owner);
    let detail = |email: &str| stored.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(email));
    let attendees: Vec<Value> = c
        .attendees
        .iter()
        .map(|a| {
            let kind = match a.kind {
                AttendeeKind::Required => "required",
                AttendeeKind::Optional => "optional",
                AttendeeKind::Resource => "resource",
            };
            let time = detail(&a.email).and_then(|d| d.reply_time).map(utc_text).unwrap_or_else(|| "0001-01-01T00:00:00Z".into());
            json!({ "type": kind, "status": { "response": response_name(a.response), "time": time }, "emailAddress": { "name": a.name, "address": a.email } })
        })
        .collect();
    let my_response = if is_org {
        ResponseStatus::Organizer
    } else {
        c.my_response.unwrap_or(ResponseStatus::NotResponded)
    };
    let (body, plain) = body_json(c);
    let reminder = c.reminder_minutes;
    let mut v = json!({
        "id": id,
        "type": kind,
        "seriesMasterId": master,
        "originalStart": original.map(utc_text),
        "iCalUId": c.uid,
        "changeKey": item.modseq.to_string(),
        "createdDateTime": utc_text(item.received_at),
        "lastModifiedDateTime": stored.last_modified.map(utc_text),
        "subject": c.subject,
        "bodyPreview": preview(&plain),
        "body": body,
        "start": start_json,
        "end": end_json,
        "originalStartTimeZone": c.timezone.clone().unwrap_or_else(|| "UTC".into()),
        "originalEndTimeZone": c.end_timezone.clone().or_else(|| c.timezone.clone()).unwrap_or_else(|| "UTC".into()),
        "isAllDay": c.all_day,
        "location": { "displayName": c.location, "locationType": "default" },
        "attendees": attendees,
        "organizer": { "emailAddress": { "name": organizer.name, "address": organizer.email } },
        "isOrganizer": is_org,
        "responseStatus": { "response": response_name(my_response), "time": c.reply_time.map(utc_text).unwrap_or_else(|| "0001-01-01T00:00:00Z".into()) },
        "responseRequested": c.response_requested.unwrap_or(true),
        "allowNewTimeProposals": c.allow_new_time_proposal.unwrap_or(true),
        "showAs": show_as(c.busy),
        "isReminderOn": reminder.is_some(),
        "reminderMinutesBeforeStart": reminder.unwrap_or(15),
        "sensitivity": sensitivity_name(c.sensitivity),
        "importance": importance_name(c.importance),
        "categories": c.categories,
        "isCancelled": c.is_cancelled,
        "isDraft": is_org && c.is_meeting && !c.meeting_request_sent,
        "isOnlineMeeting": false,
        "onlineMeetingProvider": "unknown",
        "onlineMeeting": null,
        "hasAttachments": !c.attachments.is_empty(),
        "hideAttendees": false,
        "recurrence": null,
    });
    // Only the master carries the pattern.
    if kind == "seriesMaster"
        && let Some(r) = &stored.recurrence
    {
        v["recurrence"] = recurrence_json(stored, r);
    }
    v
}

// ---------------------------------------------------------------------------------------------- input

fn string_field<'a>(o: &'a Map<String, Value>, k: &str, max: usize) -> Result<Option<&'a str>, Response> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(Some(s.as_str())),
        Some(Value::String(_)) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} is too long."))),
        Some(_) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} must be a string."))),
    }
}

fn bool_field(o: &Map<String, Value>, k: &str) -> Result<Option<bool>, Response> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} must be true or false."))),
    }
}

/// A Graph `itemBody` `{contentType, content}`.
pub(crate) fn parse_body(v: &Value, max: usize) -> Result<Option<ex_pim::Body>, Response> {
    if v.is_null() {
        return Ok(None);
    }
    let o = v.as_object().ok_or_else(|| bad("ErrorPropertyValidationFailure", "body must be {contentType, content}."))?;
    let content = string_field(o, "content", max)?.unwrap_or_default();
    let html = match string_field(o, "contentType", 16)? {
        None => false,
        Some(t) if t.eq_ignore_ascii_case("html") => true,
        Some(t) if t.eq_ignore_ascii_case("text") => false,
        Some(_) => return Err(bad("ErrorPropertyValidationFailure", "contentType must be text or html.")),
    };
    Ok((!content.is_empty()).then(|| if html { ex_pim::Body::html(content) } else { ex_pim::Body::text(content) }))
}

/// A `recipient`-like `{emailAddress:{name,address}}`: the trimmed address (it must look like one) and the name.
pub(crate) fn parse_email_address(v: &Value) -> Option<(String, String)> {
    let e = v.get("emailAddress").unwrap_or(v);
    let address = e.get("address")?.as_str()?.trim();
    let name = e.get("name").and_then(Value::as_str).unwrap_or("").trim();
    let ok = !address.is_empty() && address.len() <= MAX_ADDRESS && address.contains('@') && !address.chars().any(|c| c.is_whitespace() || c.is_control() || "<>\",;".contains(c));
    (ok && name.chars().count() <= MAX_TEXT).then(|| (address.to_owned(), name.to_owned()))
}

fn parse_attendees(v: &Value, old: &CalendarItem) -> Result<Vec<Attendee>, Response> {
    let list = v.as_array().ok_or_else(|| bad("ErrorPropertyValidationFailure", "attendees must be a list."))?;
    if list.len() > MAX_ATTENDEES {
        return Err(bad("ErrorPropertyValidationFailure", &format!("At most {MAX_ATTENDEES} attendees.")));
    }
    let mut out: Vec<Attendee> = Vec::new();
    for a in list {
        let (email, name) = parse_email_address(a).ok_or_else(|| bad("ErrorInvalidRecipients", "An attendee has no valid e-mail address."))?;
        let kind = match a.get("type").and_then(Value::as_str) {
            None | Some("required") => AttendeeKind::Required,
            Some("optional") => AttendeeKind::Optional,
            Some("resource") => AttendeeKind::Resource,
            Some(_) => return Err(bad("ErrorPropertyValidationFailure", "An attendee type must be required, optional or resource.")),
        };
        if out.iter().any(|x| x.email.eq_ignore_ascii_case(&email)) {
            continue;
        }
        // The answers are the attendees' own: a client never sets them.
        let response = old.attendees.iter().find(|o| o.email.eq_ignore_ascii_case(&email)).map(|o| o.response).unwrap_or_default();
        out.push(Attendee { name, email, kind, response });
    }
    Ok(out)
}

fn parse_days(v: Option<&Value>) -> Result<Vec<Weekday>, Response> {
    let mut out = Vec::new();
    for d in v.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default().iter().take(7) {
        let day = d.as_str().and_then(Weekday::parse).ok_or_else(|| bad("ErrorInvalidRecurrence", "daysOfWeek holds an unknown day."))?;
        if !out.contains(&day) {
            out.push(day);
        }
    }
    out.sort();
    Ok(out)
}

/// A Graph `patternedRecurrence`. The series starts with the event; `range.startDate` is not used.
fn parse_recurrence(v: &Value, zone: &Zone) -> Result<Option<Recurrence>, Response> {
    if v.is_null() {
        return Ok(None);
    }
    let invalid = |m: &str| bad("ErrorInvalidRecurrence", m);
    let p = v.get("pattern").and_then(Value::as_object).ok_or_else(|| invalid("recurrence.pattern is required."))?;
    let r = v.get("range").and_then(Value::as_object).ok_or_else(|| invalid("recurrence.range is required."))?;
    let num = |o: &Map<String, Value>, k: &str| o.get(k).and_then(Value::as_u64).unwrap_or(0);
    let interval = match num(p, "interval") {
        0 => 1,
        n if n <= u64::from(MAX_INTERVAL) => n as u32,
        _ => return Err(invalid("recurrence.pattern.interval is too large.")),
    };
    let days = parse_days(p.get("daysOfWeek"))?;
    let day_of_month = num(p, "dayOfMonth");
    let month = num(p, "month");
    let week = match p.get("index").and_then(Value::as_str) {
        None => 1,
        Some(i) => INDEXES.iter().position(|x| x.eq_ignore_ascii_case(i)).ok_or_else(|| invalid("recurrence.pattern.index is unknown."))? as u8 + 1,
    };
    let need_days = || if days.is_empty() { Err(invalid("recurrence.pattern.daysOfWeek is required.")) } else { Ok(days.clone()) };
    let need_dom = || if (1..=31).contains(&day_of_month) { Ok(day_of_month as u8) } else { Err(invalid("recurrence.pattern.dayOfMonth must be 1 to 31.")) };
    let need_month = || if (1..=12).contains(&month) { Ok(month as u8) } else { Err(invalid("recurrence.pattern.month must be 1 to 12.")) };
    let pattern = match p.get("type").and_then(Value::as_str).unwrap_or("") {
        "daily" => RecurrencePattern::Daily,
        "weekly" => RecurrencePattern::Weekly { days: need_days()? },
        "absoluteMonthly" => RecurrencePattern::MonthlyByDate { day: need_dom()? },
        "relativeMonthly" => RecurrencePattern::MonthlyByWeekday { week, days: need_days()? },
        "absoluteYearly" => RecurrencePattern::YearlyByDate { month: need_month()?, day: need_dom()? },
        "relativeYearly" => RecurrencePattern::YearlyByWeekday { month: need_month()?, week, days: need_days()? },
        _ => return Err(invalid("recurrence.pattern.type is unknown.")),
    };
    let first_day_of_week = match p.get("firstDayOfWeek").and_then(Value::as_str) {
        None => None,
        Some(d) => Some(Weekday::parse(d).ok_or_else(|| invalid("recurrence.pattern.firstDayOfWeek is unknown."))?),
    };
    let range = match r.get("type").and_then(Value::as_str).unwrap_or("") {
        "noEnd" => RecurrenceRange::NoEnd,
        "numbered" => match num(r, "numberOfOccurrences") {
            n @ 1.. if n <= u64::from(MAX_OCCURRENCES) => RecurrenceRange::Count { occurrences: n as u32 },
            _ => return Err(invalid("recurrence.range.numberOfOccurrences must be 1 to 999.")),
        },
        "endDate" => {
            let d = r.get("endDate").and_then(Value::as_str).and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()).filter(|d| (1601..=4500).contains(&d.year()));
            let d = d.ok_or_else(|| invalid("recurrence.range.endDate must be a date (YYYY-MM-DD)."))?;
            // Midnight in the series zone: the whole local day is part of the series.
            RecurrenceRange::Until { date: zone.local_to_utc(d.and_time(NaiveTime::MIN)) }
        }
        _ => return Err(invalid("recurrence.range.type is unknown.")),
    };
    Ok(Some(Recurrence { pattern, interval, range, first_day_of_week }))
}

/// Applies a Graph event object (a POST body, or the fields of a PATCH) to `c`. `old` holds the item before (the
/// attendees' answers come from it). `occurrence`: the fields of one occurrence (no recurrence).
pub(crate) fn apply(c: &mut CalendarItem, o: &Map<String, Value>, old: &CalendarItem, creating: bool, occurrence: bool, max_body: usize) -> Result<(), Response> {
    if let Some(s) = string_field(o, "subject", MAX_TEXT)? {
        c.subject = s.to_owned();
    }
    if let Some(b) = o.get("body") {
        c.body = parse_body(b, max_body)?;
    }
    if let Some(l) = o.get("location") {
        c.location = match l {
            Value::Null => String::new(),
            Value::Object(m) => string_field(m, "displayName", MAX_TEXT)?.unwrap_or_default().to_owned(),
            _ => return Err(bad("ErrorPropertyValidationFailure", "location must be {displayName}.")),
        };
    }
    if let Some(a) = o.get("attendees") {
        if occurrence {
            return Err(bad("ErrorInvalidOperation", "The attendees of one occurrence cannot be changed; change the series."));
        }
        c.attendees = if a.is_null() { Vec::new() } else { parse_attendees(a, old)? };
    }
    if let Some(s) = string_field(o, "showAs", 32)? {
        c.busy = parse_show_as(s).ok_or_else(|| bad("ErrorPropertyValidationFailure", "showAs is unknown."))?;
    }
    if let Some(s) = string_field(o, "sensitivity", 32)? {
        c.sensitivity = parse_sensitivity(s).ok_or_else(|| bad("ErrorPropertyValidationFailure", "sensitivity is unknown."))?;
    }
    if let Some(s) = string_field(o, "importance", 16)? {
        c.importance = parse_importance(s).ok_or_else(|| bad("ErrorPropertyValidationFailure", "importance is unknown."))?;
    }
    if let Some(cats) = o.get("categories") {
        let list = match cats {
            Value::Null => Vec::new(),
            Value::Array(a) if a.len() <= MAX_CATEGORIES => {
                let mut v: Vec<String> = Vec::new();
                for x in a {
                    let s = x.as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= MAX_TEXT).ok_or_else(|| bad("ErrorPropertyValidationFailure", "A category must be a non-empty string."))?;
                    if !v.iter().any(|y| y.eq_ignore_ascii_case(s)) {
                        v.push(s.to_owned());
                    }
                }
                v
            }
            _ => return Err(bad("ErrorPropertyValidationFailure", &format!("categories must be a list of at most {MAX_CATEGORIES}."))),
        };
        c.categories = list;
    }
    if bool_field(o, "isOnlineMeeting")? == Some(true) || o.get("onlineMeetingProvider").and_then(Value::as_str).is_some_and(|p| p != "unknown") {
        return Err(bad("ErrorInvalidOperation", "Online meetings are not available."));
    }
    if let Some(b) = bool_field(o, "responseRequested")? {
        c.response_requested = Some(b);
    }
    if let Some(b) = bool_field(o, "allowNewTimeProposals")? {
        c.allow_new_time_proposal = Some(b);
    }
    // Reminder: `isReminderOn` and the lead time; a new event has one of 15 minutes.
    let minutes = match o.get("reminderMinutesBeforeStart") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().filter(|m| *m <= MAX_REMINDER).ok_or_else(|| bad("ErrorPropertyValidationFailure", "reminderMinutesBeforeStart is out of range."))? as u32),
    };
    match bool_field(o, "isReminderOn")? {
        Some(false) => c.reminder_minutes = None,
        Some(true) => c.reminder_minutes = Some(minutes.or(c.reminder_minutes).unwrap_or(15)),
        None if minutes.is_some() && c.reminder_minutes.is_some() => c.reminder_minutes = minutes,
        None => {}
    }
    // Times.
    let all_day = bool_field(o, "isAllDay")?.unwrap_or(c.all_day);
    let start = o.get("start").map(|v| parse_dtz(v, "start")).transpose()?;
    let end = o.get("end").map(|v| parse_dtz(v, "end")).transpose()?;
    if creating && (start.is_none() || end.is_none()) {
        return Err(bad("ErrorPropertyValidationFailure", "start and end are required."));
    }
    let times_changed = start.is_some() || end.is_some() || all_day != c.all_day;
    if let Some((t, _, name)) = &start {
        c.start = Some(*t);
        if !occurrence {
            c.timezone = Some(name.clone());
        }
    }
    if let Some((t, _, name)) = &end {
        c.end = Some(*t);
        if !occurrence {
            c.end_timezone = (Some(name) != c.timezone.as_ref()).then(|| name.clone());
        }
    }
    if start.is_some() && !occurrence {
        // A zone given by name replaces a rule-based one.
        c.time_zone_rules = None;
    }
    c.all_day = all_day;
    let (Some(s), Some(e)) = (c.start, c.end) else {
        return Err(bad("ErrorPropertyValidationFailure", "start and end are required."));
    };
    if times_changed {
        if e < s {
            return Err(bad("ErrorCalendarEndDateIsEarlierThanStartDate", "The end date occurs before the start date."));
        }
        if e - s > Duration::days(MAX_DURATION_DAYS) {
            return Err(bad("ErrorCalendarDurationIsTooLong", "The duration of the calendar item is too long."));
        }
        if c.all_day {
            let zs = start.as_ref().map(|x| x.1.clone()).unwrap_or_else(|| Zone::for_item(c));
            let ze = end.as_ref().map(|x| x.1.clone()).unwrap_or_else(|| Zone::end_for_item(c));
            if zs.to_local(s).time() != NaiveTime::MIN || ze.to_local(e).time() != NaiveTime::MIN || e <= s {
                return Err(bad("ErrorPropertyValidationFailure", "An all-day event starts and ends at midnight, and lasts at least a day."));
            }
        }
    }
    if let Some(r) = o.get("recurrence") {
        if occurrence {
            return Err(bad("ErrorInvalidOperation", "An occurrence has no recurrence of its own."));
        }
        let zone = Zone::for_item(c);
        c.recurrence = parse_recurrence(r, &zone)?;
    }
    if c.recurrence.is_some() && !occurrence {
        // A change of the pattern or of the series' times drops the modified and deleted occurrences.
        if old.recurrence != c.recurrence || (!creating && (old.start != c.start || old.end != c.end || old.all_day != c.all_day)) {
            c.exceptions.clear();
            c.deleted_occurrences.clear();
        }
        if Series::from_item(c).is_err() {
            return Err(bad("ErrorInvalidRecurrence", "The recurrence pattern is not valid for this event."));
        }
    } else if !occurrence {
        c.exceptions.clear();
        c.deleted_occurrences.clear();
    }
    Ok(())
}

/// The fields of a change the attendees see (the organizer sends an update only for those).
pub(crate) fn meeting_changed(old: &CalendarItem, new: &CalendarItem) -> bool {
    let people = |c: &CalendarItem| {
        let mut v: Vec<(String, AttendeeKind)> = c.attendees.iter().map(|a| (a.email.to_ascii_lowercase(), a.kind)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    old.subject != new.subject
        || old.body != new.body
        || old.location != new.location
        || old.start != new.start
        || old.end != new.end
        || old.all_day != new.all_day
        || old.timezone != new.timezone
        || old.recurrence != new.recurrence
        || old.sensitivity != new.sensitivity
        || old.importance != new.importance
        || old.response_requested != new.response_requested
        || old.allow_new_time_proposal != new.allow_new_time_proposal
        || people(old) != people(new)
}

/// A new item's iCalendar UID, as EWS makes it (`merge_view`: an upper-case UUID).
pub(crate) fn new_uid() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // A clock-based fallback is still unique enough for a UID.
        b[..16].copy_from_slice(&Utc::now().timestamp_nanos_opt().unwrap_or_default().to_le_bytes().repeat(2));
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_reject_garbage() {
        let t = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        assert_eq!(parse_event_id(&occurrence_id(42, t)), Some((42, Some(t))));
        assert_eq!(parse_event_id("42"), Some((42, None)));
        for bad in ["", "0", "-1", "x", "1.x", "1.", "1.99999999999999999", "1.2.3", &"9".repeat(60)] {
            assert_eq!(parse_event_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn dtz_parses_zones_and_refuses_nonsense() {
        let v = json!({"dateTime": "2026-07-01T09:00:00.0000000", "timeZone": "W. Europe Standard Time"});
        let (t, _, name) = parse_dtz(&v, "start").ok().unwrap();
        assert_eq!(utc_text(t), "2026-07-01T07:00:00Z");
        assert_eq!(name, "W. Europe Standard Time");
        let (t, _, name) = parse_dtz(&json!({"dateTime": "2026-01-01T09:00:00", "timeZone": "Europe/Berlin"}), "start").ok().unwrap();
        assert_eq!((utc_text(t), name.as_str()), ("2026-01-01T08:00:00Z".into(), "W. Europe Standard Time"));
        for bad in [json!({"dateTime": "99999-01-01T00:00:00"}), json!({"dateTime": "1000-01-01T00:00:00"}), json!({"dateTime": "x"}), json!({"dateTime": "2026-01-01T00:00:00", "timeZone": "Mars/Base"}), json!(5)] {
            assert!(parse_dtz(&bad, "start").is_err(), "{bad}");
        }
        assert!(parse_instant("2026-01-01T00:00:00Z").is_some());
        assert!(parse_instant("9999-01-01T00:00:00Z").is_none());
    }

    #[test]
    fn uid_is_an_upper_case_uuid() {
        let u = new_uid();
        assert_eq!(u.len(), 36);
        assert!(u.chars().all(|c| c == '-' || c.is_ascii_digit() || c.is_ascii_uppercase()));
        assert_ne!(u, new_uid());
    }
}
