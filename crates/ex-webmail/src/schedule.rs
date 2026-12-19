//! `POST /me/calendar/getSchedule`: free/busy of mailboxes for the new-event form, shaped like Microsoft Graph's
//! `scheduleInformation` (with the mailbox's `workingHours`, from its WorkHours message), and `POST /me/findMeetingTimes`: the
//! suggested times of Exchange's `MeetingSuggester` (`ex_cal::suggest`) in Graph's `meetingTimeSuggestion` shape.
//!
//! The rules are EWS `GetUserAvailability`'s (`FreeBusyPermission.DetermineAllowedAccess`): the caller's own mailbox
//! and mailboxes they have full access to show everything; otherwise the Calendar folder's rights decide:
//! `FreeBusyDetailed` adds subject and location (not of private items), `FreeBusySimple` gives busy times only, and
//! without either the schedule is an error. The window is at most 62 days, the interval 5..=1440 minutes
//! (`MergedFreeBusyIntervalInMinutes`); cancelled and declined meetings and free time do not count.

use crate::api::{error, ok_json, store_error};
use crate::calendar::{MAX_WINDOW_DAYS, json_body};
use crate::event::{self, OutZone, bad};
use axum::{body::Body, http::StatusCode, response::Response};
use chrono::{DateTime, Duration, Utc};
use ex_cal::suggest::{self, Attendee, Busy, Kind, Quality};
use std::sync::Arc;
use ex_cal::busy::{self, BusyOptions};
use ex_pim::{CalendarItem, Sensitivity};
use ex_store::{Account, AccountKind, Folder, FolderRole, folder_rights as fr};
use ex_owa::shared_options as so;
use serde_json::{Value, json};

/// Most mailboxes of one request (EWS: `MaximumQueryMailboxes`, 100).
const MAX_SCHEDULES: usize = 100;
/// Most busy periods of one mailbox (EWS `GetUserAvailability`: `ErrorResultSetTooBig` above 1000 calendar events).
const MAX_EVENTS: usize = 1000;
const MAX_REQUEST: usize = 64 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    None,
    Simple,
    Detail,
    Owner,
}

fn failed(address: &str, code: &str, message: &str) -> Value {
    json!({ "scheduleId": address, "error": { "responseCode": code, "message": message } })
}

/// The mailbox an address names, its Calendar and what the caller may see of it (EWS: `FreeBusyPermission.DetermineAllowedAccess`);
/// the error code and text of the schedule entry otherwise. Not a mailbox of this server, a public folder mailbox, a mailbox
/// without a Calendar and one the caller has no free/busy rights on are errors.
pub(crate) async fn resolve(snap: &ex_directory::Snapshot, account: &Account, address: &str, state: &ex_http::AppState) -> Result<(i64, Folder, Level), (&'static str, &'static str)> {
    let target = snap.account_for_address(address).and_then(|id| snap.account(id)).filter(|a| a.kind != AccountKind::Public);
    let Some(target) = target else { return Err(("ErrorMailRecipientNotFound", "The mailbox was not found.")) };
    let Ok(cal) = state.store.folder_by_role(target.id, FolderRole::Calendar).await else { return Err(("ErrorNoCalendar", "The target user does not have a calendar.")) };
    let access = snap.mailbox_access(account.id, target.id);
    let level = if target.id == account.id || access.owner || access.full_access {
        Level::Owner
    } else {
        let rights = snap.folder_access(Some(account.id), target.id, cal.id, Some(FolderRole::Calendar)).rights;
        if rights & fr::FREE_BUSY_DETAILED != 0 {
            Level::Detail
        } else if rights & fr::FREE_BUSY_SIMPLE != 0 {
            Level::Simple
        } else {
            Level::None
        }
    };
    if level == Level::None {
        return Err(("ErrorNoFreeBusyAccess", "You do not have permission to see this calendar's free/busy information."));
    }
    Ok((target.id, cal, level))
}

/// The working hours of a mailbox as Exchange reads them (`WorkingHoursAdapter.InternalFill`: the WorkHours message of its
/// Calendar); without one Monday to Friday 8:00 to 17:00 in the mailbox's own time zone.
async fn effective_hours(state: &ex_http::AppState, account_id: i64) -> (u8, u16, u16, ex_store::WorkHoursZone) {
    let w = state.store.working_hours(account_id).await.unwrap_or_default();
    if !w.is_default {
        return (w.days, w.start_minutes, w.end_minutes, w.time_zone);
    }
    let zone = match state.store.account(account_id).await {
        Ok(a) => so::load_regional(state, &a).await.time_zone_or_default().to_owned(),
        Err(_) => "UTC".to_owned(),
    };
    (62, 480, 1020, so::work_hours_zone(&zone))
}

/// Graph's `workingHours` of a mailbox, and (exmail's addition for the Scheduling assistant, which has no time zone database
/// for Windows names) `workSegments`: the working periods inside `[from, to)` as times in the zone the answer is shown in.
pub(crate) async fn working_hours_json(state: &ex_http::AppState, account_id: i64, from: DateTime<Utc>, to: DateTime<Utc>, out: &OutZone) -> (Value, Value) {
    let (days, start, end, zone) = effective_hours(state, account_id).await;
    let segments = work_segments(days, start, end, &zone, from, to)
        .into_iter()
        .map(|(a, b)| json!({ "start": event::dtz_json(a, out), "end": event::dtz_json(b, out) }))
        .collect::<Vec<_>>();
    (hours_json(days, start, end, &zone), json!(segments))
}

/// The working periods of the hours inside `[from, to)`, in UTC: per local day of the hours' zone that is a working day, from
/// the start to the end time (the zone's DST applies; a customized zone uses its stored rules).
pub(crate) fn work_segments(days: u8, start: u16, end: u16, zone: &ex_store::WorkHoursZone, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    use chrono::{Datelike, NaiveTime};
    let named = (!so::is_custom_zone(&zone.name)).then(|| ex_cal::Zone::resolve(&zone.name).unwrap_or_else(ex_cal::Zone::utc));
    let to_local = |t: DateTime<Utc>| match &named {
        Some(z) => z.to_local(t),
        None => t.naive_utc() + Duration::minutes(so::stored_zone_offset(zone, t)),
    };
    let to_utc = |n: chrono::NaiveDateTime| match &named {
        Some(z) => z.local_to_utc(n),
        None => {
            let guess = n.and_utc() - Duration::minutes(so::stored_zone_offset(zone, n.and_utc()));
            n.and_utc() - Duration::minutes(so::stored_zone_offset(zone, guess))
        }
    };
    if start >= end {
        return vec![];
    }
    let mut out = Vec::new();
    let mut d = to_local(from).date() - Duration::days(1);
    let last = to_local(to).date() + Duration::days(1);
    while d <= last && out.len() < 400 {
        if days & (1 << d.weekday().num_days_from_sunday()) != 0 {
            let at = |m: u16| d.and_time(NaiveTime::MIN) + Duration::minutes(i64::from(m));
            let (a, b) = (to_utc(at(start)).max(from), to_utc(at(end)).min(to));
            if a < b {
                out.push((a, b));
            }
        }
        d += Duration::days(1);
    }
    out
}

const DAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

pub(crate) fn day_names(mask: u8) -> Value {
    json!(DAYS.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, n)| *n).collect::<Vec<_>>())
}

pub(crate) fn clock(minutes: u16) -> String {
    format!("{:02}:{:02}:00.0000000", minutes / 60, minutes % 60)
}

/// A transition of a stored zone as Graph's `customTimeZone` writes it (`daylightOffset` / `standardOffset`).
fn transition_json(t: &ex_store::ZoneTransition) -> Value {
    let mut d = t.date.split('/').skip(1);
    let (month, week): (u32, u32) = (d.next().and_then(|m| m.parse().ok()).unwrap_or(0), d.next().and_then(|m| m.parse().ok()).unwrap_or(0));
    if month == 0 {
        return Value::Null;
    }
    json!({ "time": format!("{}.0000000", t.time), "dayOccurrence": week, "dayOfWeek": DAYS.get(usize::try_from(t.day_of_week).unwrap_or(7)).copied().unwrap_or("sunday"), "month": month, "year": 0 })
}

/// The stored zone of working hours: a named zone, or the customized zone's rules. as `customTimeZone`.
pub(crate) fn hours_zone_json(z: &ex_store::WorkHoursZone) -> Value {
    if so::is_custom_zone(&z.name) {
        return json!({
            "@odata.type": "#microsoft.graph.customTimeZone", "bias": -z.bias, "name": so::CUSTOM_ZONE_NAME,
            "standardOffset": transition_json(&z.standard), "daylightOffset": transition_json(&z.daylight),
        });
    }
    json!({ "name": z.name })
}

pub(crate) fn hours_json(days: u8, start: u16, end: u16, zone: &ex_store::WorkHoursZone) -> Value {
    json!({ "daysOfWeek": day_names(days), "startTime": clock(start), "endTime": clock(end), "timeZone": hours_zone_json(zone) })
}

pub async fn get_schedule(state: &ex_http::AppState, account: &Account, body: Body, out: &OutZone) -> Response {
    let o = match json_body(body, MAX_REQUEST).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(list) = o.get("schedules").and_then(Value::as_array).filter(|l| !l.is_empty()) else {
        return bad("ErrorInvalidParameter", "schedules is required.");
    };
    if list.len() > MAX_SCHEDULES {
        return bad("ErrorInvalidParameter", &format!("At most {MAX_SCHEDULES} schedules."));
    }
    let mut addresses = Vec::new();
    for a in list {
        match a.as_str().map(str::trim).filter(|a| !a.is_empty() && a.len() <= event::MAX_ADDRESS) {
            Some(a) => addresses.push(a.to_owned()),
            None => return bad("ErrorInvalidParameter", "A schedule must be an e-mail address."),
        }
    }
    let (Some(s), Some(e)) = (o.get("startTime"), o.get("endTime")) else {
        return bad("ErrorInvalidParameter", "startTime and endTime are required.");
    };
    let (from, to) = match (event::parse_dtz(s, "startTime"), event::parse_dtz(e, "endTime")) {
        (Ok(a), Ok(b)) => (a.0, b.0),
        (Err(r), _) | (_, Err(r)) => return r,
    };
    if to <= from {
        return bad("ErrorInvalidParameter", "endTime must be after startTime.");
    }
    if to - from > Duration::days(MAX_WINDOW_DAYS) {
        return bad("ErrorInvalidParameter", &format!("The time window may span at most {MAX_WINDOW_DAYS} days."));
    }
    let interval = match o.get("availabilityViewInterval") {
        None | Some(Value::Null) => 30,
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| busy::valid_merged_interval(*n)) {
            Some(n) => n,
            None => return bad("ErrorInvalidParameter", "availabilityViewInterval must be 5 to 1440 minutes."),
        },
    };
    let snap = match ex_http::directory(state).snapshot().await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "directory unavailable for getSchedule");
            return error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.");
        }
    };
    let mut value = Vec::new();
    for address in &addresses {
        let (target, cal, level) = match resolve(&snap, account, address, state).await {
            Ok(t) => t,
            Err((code, message)) => {
                value.push(failed(address, code, message));
                continue;
            }
        };
        let items = match state.store.calendar_window(target, cal.id, from, to).await {
            Ok(i) => i,
            Err(e) => return store_error(e),
        };
        let cals: Vec<CalendarItem> = items.iter().filter(|i| i.blob.is_none() && ex_assist::calendar::is_calendar_class(&i.item_class)).map(|i| CalendarItem::from_props(&i.props)).collect();
        let intervals = busy::busy_intervals(&cals, from, to, &BusyOptions::default());
        if intervals.len() > MAX_EVENTS {
            value.push(failed(address, "ErrorResultSetTooBig", "The result set contains too many calendar entries."));
            continue;
        }
        let blocks = busy::merge(&intervals);
        let items: Vec<Value> = intervals
            .iter()
            .map(|b| {
                let c = &cals[b.item];
                let exception = c.exceptions.iter().find(|x| x.original_start == Some(b.original_start));
                let sensitivity = exception.map_or(c.sensitivity, |x| x.sensitivity);
                let private = sensitivity != Sensitivity::Normal;
                let mut v = json!({
                    "isPrivate": private,
                    "status": event::show_as_name(b.status),
                    "start": event::dtz_json(b.start, out),
                    "end": event::dtz_json(b.end, out),
                });
                let detail = level == Level::Owner || (level == Level::Detail && !private);
                if detail {
                    let subject = exception.filter(|x| !x.subject.is_empty()).map_or(c.subject.as_str(), |x| x.subject.as_str());
                    let location = exception.filter(|x| !x.location.is_empty()).map_or(c.location.as_str(), |x| x.location.as_str());
                    v["subject"] = json!(subject);
                    v["location"] = json!(location);
                }
                v
            })
            .collect();
        let (working_hours, work_segments) = working_hours_json(state, target, from, to, out).await;
        value.push(json!({
            "scheduleId": address,
            "availabilityView": busy::merged_free_busy(&blocks, from, to, interval),
            "scheduleItems": items,
            "workingHours": working_hours,
            "workSegments": work_segments,
        }));
    }
    ok_json(json!({ "value": value }))
}

// ---------------------------------------------------------------------------------------------- findMeetingTimes

/// Most candidates one answer holds.
const MAX_CANDIDATES: usize = 100;
/// Most time slots of one request.
const MAX_SLOTS: usize = 8;

/// An ISO 8601 duration (`PT30M`, `PT1H30M`, `P1D`) in whole minutes.
fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim().to_ascii_uppercase();
    let rest = s.strip_prefix('P')?;
    let (date, time) = rest.split_once('T').unwrap_or((rest, ""));
    let mut minutes = 0i64;
    let mut take = |part: &str, units: &[(char, i64)]| -> Option<()> {
        let mut num = String::new();
        for c in part.chars() {
            if c.is_ascii_digit() {
                num.push(c);
                continue;
            }
            let unit = units.iter().find(|(u, _)| *u == c)?.1;
            minutes = minutes.checked_add(num.parse::<i64>().ok()?.checked_mul(unit)?)?;
            num.clear();
        }
        num.is_empty().then_some(())
    };
    take(date, &[('D', 1440), ('W', 10080)])?;
    // Seconds are whole minutes only (the suggestions work in half hours).
    take(time, &[('H', 60), ('M', 1)])?;
    (minutes > 0).then_some(minutes)
}

fn availability_name(b: Busy) -> &'static str {
    match b {
        Busy::Free => "free",
        Busy::Tentative => "tentative",
        Busy::Busy => "busy",
        Busy::Oof => "oof",
        Busy::WorkingElsewhere => "workingElsewhere",
        Busy::NoData => "unknown",
    }
}

/// The working hours of a mailbox as the suggestions use them (in its zone, the stored rules when the zone is the customized
/// one); a mailbox whose hours are invalid counts all day as working time (`AttendeeWorkHours(null)`).
async fn suggest_hours(state: &ex_http::AppState, account_id: i64) -> suggest::WorkHours {
    let (days, start, end, zone) = effective_hours(state, account_id).await;
    let to_local: Arc<dyn Fn(DateTime<Utc>) -> chrono::NaiveDateTime + Send + Sync> = if so::is_custom_zone(&zone.name) {
        Arc::new(move |t| t.naive_utc() + Duration::minutes(so::stored_zone_offset(&zone, t)))
    } else {
        let z = ex_cal::Zone::resolve(&zone.name).unwrap_or_else(ex_cal::Zone::utc);
        Arc::new(move |t| z.to_local(t))
    };
    suggest::WorkHours::new(days, start, end, to_local).unwrap_or_else(suggest::WorkHours::unrestricted)
}

struct Person {
    kind: Kind,
    graph_type: &'static str,
    address: String,
    name: String,
}

/// `POST /me/findMeetingTimes`: the times at which the organizer (the caller) and the attendees can meet.
pub async fn find_meeting_times(state: &ex_http::AppState, account: &Account, body: Body) -> Response {
    let o = match json_body(body, MAX_REQUEST).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    // The people: the organizer first, then the attendees (the organizer's own address once).
    let organizer_optional = o.get("isOrganizerOptional").and_then(Value::as_bool).unwrap_or(false);
    let mut people = vec![Person { kind: if organizer_optional { Kind::Optional } else { Kind::Organizer }, graph_type: "required", address: account.primary_address.clone(), name: String::new() }];
    if let Some(list) = o.get("attendees") {
        let Some(list) = list.as_array().filter(|l| l.len() <= MAX_SCHEDULES) else { return bad("ErrorInvalidParameter", &format!("attendees must be a list of at most {MAX_SCHEDULES}.")) };
        for a in list {
            let Some(address) = a["emailAddress"]["address"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= event::MAX_ADDRESS) else {
                return bad("ErrorInvalidParameter", "An attendee needs an emailAddress.address.");
            };
            let (kind, graph_type) = match a["type"].as_str().unwrap_or("required") {
                "required" => (Kind::Required, "required"),
                "optional" => (Kind::Optional, "optional"),
                "resource" => (Kind::Room, "resource"),
                _ => return bad("ErrorInvalidParameter", "An attendee's type is required, optional or resource."),
            };
            if people.iter().any(|p| p.address.eq_ignore_ascii_case(address)) {
                continue;
            }
            let name = a["emailAddress"]["name"].as_str().unwrap_or_default().chars().take(256).collect();
            people.push(Person { kind, graph_type, address: address.to_owned(), name });
        }
    }
    let duration = match o.get("meetingDuration") {
        None | Some(Value::Null) => 30,
        Some(v) => match v.as_str().and_then(parse_duration) {
            Some(d) => d,
            None => return bad("ErrorInvalidParameter", "meetingDuration must be an ISO 8601 duration such as PT1H."),
        },
    };
    let max_candidates = match o.get("maxCandidates") {
        None | Some(Value::Null) => 20,
        Some(v) => match v.as_u64().filter(|n| (1..=MAX_CANDIDATES as u64).contains(n)) {
            Some(n) => n as usize,
            None => return bad("ErrorInvalidParameter", &format!("maxCandidates must be 1 to {MAX_CANDIDATES}.")),
        },
    };
    let reasons = o.get("returnSuggestionReasons").and_then(Value::as_bool).unwrap_or(false);
    // Graph: 0..100 is the share of attendees that must be free; anything else (its default is 200) leaves it to the service,
    // which here is the original's minimum suggestion quality (Fair).
    let percent = o.get("minimumAttendeePercentage").and_then(Value::as_f64).filter(|p| (1.0..=100.0).contains(p));
    // Graph's activity domain: `work` (default) only in working hours; `personal` and `unrestricted` also outside.
    let domain = o["timeConstraint"]["activityDomain"].as_str().unwrap_or("work");
    if !matches!(domain, "work" | "personal" | "unrestricted") {
        return bad("ErrorInvalidParameter", "activityDomain must be work, personal or unrestricted.");
    }
    let options = suggest::Options {
        meeting_duration: duration,
        min_quality: if percent.is_some() { Quality::Poor } else { Quality::Fair },
        max_non_work_results_per_day: if domain == "work" { 0 } else { 48 },
        ..suggest::Options::default()
    };
    if let Err(m) = options.validate() {
        return bad("ErrorInvalidParameter", m);
    }
    // The windows: whole days of the zone of each slot's start (the original wants midnights).
    let slots = match o["timeConstraint"]["timeslots"].as_array() {
        Some(l) if !l.is_empty() && l.len() <= MAX_SLOTS => l.clone(),
        _ => return bad("ErrorInvalidParameter", &format!("timeConstraint.timeslots needs 1 to {MAX_SLOTS} time slots.")),
    };
    let snap = match ex_http::directory(state).snapshot().await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "directory unavailable for findMeetingTimes");
            return error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.");
        }
    };
    let mut hours = Vec::new();
    let mut targets = Vec::new();
    for p in &people {
        let t = resolve(&snap, account, &p.address, state).await.ok();
        hours.push(match &t {
            Some((id, _, _)) => suggest_hours(state, *id).await,
            None => suggest::WorkHours::unrestricted(),
        });
        targets.push(t);
    }
    let now = Utc::now();
    let mut found: Vec<(suggest::Suggestion, String, OutZone)> = Vec::new();
    for slot in &slots {
        let (Some(s), Some(e)) = (slot.get("start"), slot.get("end")) else { return bad("ErrorInvalidParameter", "A time slot needs start and end.") };
        let ((start, zone, name), (end, _, _)) = match (event::parse_dtz(s, "start"), event::parse_dtz(e, "end")) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(r), _) | (_, Err(r)) => return r,
        };
        if end <= start {
            return bad("ErrorInvalidParameter", "A time slot must end after it starts.");
        }
        let first_day = zone.to_local(start).date();
        let last_day = zone.to_local(end - Duration::seconds(1)).date();
        if (last_day - first_day).num_days() + 1 > MAX_WINDOW_DAYS {
            return bad("ErrorInvalidParameter", &format!("A time slot may span at most {MAX_WINDOW_DAYS} days."));
        }
        let day_start = |d: chrono::NaiveDate| zone.local_to_utc(d.and_time(chrono::NaiveTime::MIN));
        let (window_start, window_end) = (day_start(first_day), day_start(last_day + Duration::days(1)));
        let mut attendees = Vec::with_capacity(people.len());
        for (i, p) in people.iter().enumerate() {
            // No access or no such mailbox: no data (the original counts such an attendee out).
            let mut merged = String::new();
            if let Some((id, cal, _)) = &targets[i] {
                let items = match state.store.calendar_window(*id, cal.id, window_start, window_end).await {
                    Ok(i) => i,
                    Err(e) => return store_error(e),
                };
                let cals: Vec<CalendarItem> = items.iter().filter(|i| i.blob.is_none() && ex_assist::calendar::is_calendar_class(&i.item_class)).map(|i| CalendarItem::from_props(&i.props)).collect();
                let blocks = busy::merge(&busy::busy_intervals(&cals, window_start, window_end, &BusyOptions::default()));
                merged = busy::merged_free_busy(&blocks, window_start, window_end, suggest::SLOT as u32);
            }
            attendees.push(Attendee { kind: p.kind, exclude_conflict: false, merged, work: hours[i].clone() });
        }
        let out = OutZone { zone: zone.clone(), name: name.clone(), applied: false };
        for day in suggest::suggest(window_start, window_end, first_day, &day_start, &attendees, &options, now, None) {
            for sg in day.suggestions {
                // Only starts inside the slot (the days are whole).
                if sg.start >= start && sg.start + Duration::minutes(duration) <= end && !found.iter().any(|(f, _, _)| f.start == sg.start) {
                    found.push((sg, name.clone(), OutZone { zone: out.zone.clone(), name: out.name.clone(), applied: false }));
                }
            }
        }
    }
    if let Some(p) = percent {
        found.retain(|(sg, _, _)| {
            let known: Vec<&Busy> = sg.busy.iter().enumerate().filter(|(i, b)| matches!(people[*i].kind, Kind::Organizer | Kind::Required | Kind::Optional) && **b != Busy::NoData).map(|(_, b)| b).collect();
            known.is_empty() || known.iter().filter(|b| ***b == Busy::Free).count() as f64 * 100.0 / known.len() as f64 >= p
        });
    }
    // Best first (the original's rating), then by time.
    found.sort_by(|a, b| a.0.rating.cmp(&b.0.rating).then(a.0.start.cmp(&b.0.start)));
    found.truncate(max_candidates);
    let suggestions: Vec<Value> = found
        .iter()
        .enumerate()
        .map(|(n, (sg, _, out))| {
            let mut v = json!({
                "confidence": ((1.0 - sg.weighted_pct_req_conflicts).clamp(0.0, 1.0) * 100.0).round(),
                "order": n + 1,
                "organizerAvailability": availability_name(sg.busy[0]),
                "attendeeAvailability": people.iter().enumerate().skip(1).map(|(i, p)| json!({
                    "attendee": { "type": p.graph_type, "emailAddress": { "address": p.address, "name": p.name } },
                    "availability": availability_name(sg.busy[i]),
                })).collect::<Vec<_>>(),
                "locations": [],
                "meetingTimeSlot": { "start": event::dtz_json(sg.start, out), "end": event::dtz_json(sg.start + Duration::minutes(duration), out) },
            });
            if reasons {
                v["suggestionReason"] = json!(match sg.quality {
                    Quality::Excellent => "Suggested because everyone is available.",
                    Quality::Good => "Suggested because most attendees are available.",
                    _ => "Suggested because it is one of the best available times.",
                });
            }
            v
        })
        .collect();
    let empty = if !suggestions.is_empty() {
        ""
    } else if people.len() > 1 {
        "attendeesUnavailable"
    } else {
        "organizerUnavailable"
    };
    ok_json(json!({ "emptySuggestionsReason": empty, "meetingTimeSuggestions": suggestions }))
}

#[cfg(test)]
mod tests {
    use super::parse_duration;

    #[test]
    fn iso_durations() {
        assert_eq!(parse_duration("PT30M"), Some(30));
        assert_eq!(parse_duration("PT1H30M"), Some(90));
        assert_eq!(parse_duration("P1D"), Some(1440));
        assert_eq!(parse_duration("pt2h"), Some(120));
        for bad in ["", "30", "PT", "PT1X", "PT-1H", "PT1.5H", "P", "PTM"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }
}
